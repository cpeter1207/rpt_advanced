"""Witness the installed EchoLink worker from outside the station's UID."""

import hashlib
import os
import pwd
import re
import stat
import subprocess
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path
from threading import Event

PACKAGE = "rpt-advanced-echolink-gateway"
EXECUTABLE = Path(f"/usr/libexec/{PACKAGE}")
UNIT_DIRECTORY = Path("/usr/lib/systemd/system")
SOCKET = Path(f"/run/{PACKAGE}.sock")
INSTANCE = f"{PACKAGE}@*.service"
TEMPLATE = UNIT_DIRECTORY / f"{PACKAGE}@.service"
SOCKET_UNIT = UNIT_DIRECTORY / f"{PACKAGE}.socket"


def output(*command):
    return subprocess.check_output(command, text=True, timeout=5)


def verify_source():
    """Require the signed fixture's source bytes and an isolated real PID 1."""
    if (
        os.geteuid() != 0
        or Path("/proc/1/comm").read_text().strip() != "systemd"
        or set(os.listdir("/sys/class/net")) != {"lo"}
    ):
        raise RuntimeError(
            "EchoLink witness requires a disposable loopback-only systemd"
        )
    expected = os.environ["RPTADV_TEST_ECHO_WORKER_SHA256"]
    if re.fullmatch("[0-9a-f]{64}", expected) is None:
        raise ValueError("expected signed EchoLink worker SHA-256")
    status = output("dpkg-query", "-W", "-f=${db:Status-Status}", PACKAGE)
    if status != "installed" or output("dpkg", "--verify", PACKAGE).strip():
        raise RuntimeError("signed EchoLink gateway package is not intact")
    for path in (EXECUTABLE, TEMPLATE, SOCKET_UNIT):
        if (
            not path.is_file()
            or path.is_symlink()
            or output("dpkg-query", "-S", str(path)).strip() != f"{PACKAGE}: {path}"
        ):
            raise RuntimeError(f"EchoLink fixture does not own {path}")
    with EXECUTABLE.open("rb") as worker:
        if hashlib.file_digest(worker, "sha256").hexdigest() != expected:
            raise RuntimeError("installed EchoLink worker differs from signed package")


def verify_listener(station_uid):
    """Confirm one protected listener owned by the isolated PID 1."""
    info = SOCKET.lstat()
    if (
        not stat.S_ISSOCK(info.st_mode)
        or stat.S_IMODE(info.st_mode) != 0o600
        or info.st_uid != station_uid
    ):
        raise RuntimeError("invalid packaged EchoLink listener owner or mode")
    sockets = [
        line
        for line in output("ss", "-H", "-xlpn").splitlines()
        if str(SOCKET) in line.split()
    ]
    if len(sockets) != 1 or '("systemd",pid=1,' not in sockets[0]:
        raise RuntimeError("EchoLink listener does not belong to systemd PID 1")


def worker_pid(station_uid):
    """Observe the main executable of the active packaged service instance."""
    lines = output(
        "systemctl",
        "list-units",
        "--type=service",
        "--state=active",
        "--plain",
        "--no-legend",
        "--no-pager",
        INSTANCE,
    ).splitlines()
    if len(lines) != 1:
        raise RuntimeError("expected exactly one active EchoLink worker")
    unit = lines[0].split()[0]
    report = dict(
        line.split("=", 1)
        for line in output(
            "systemctl",
            "show",
            "-p",
            "MainPID",
            "-p",
            "FragmentPath",
            "-p",
            "DynamicUser",
            "-p",
            "User",
            unit,
        ).splitlines()
    )
    pid = int(report["MainPID"])
    status = Path(f"/proc/{pid}/status")
    euid = next(
        int(line.split()[2])
        for line in status.read_text().splitlines()
        if line.startswith("Uid:")
    )
    if (
        pid <= 1
        or report["FragmentPath"] != str(TEMPLATE)
        or report["DynamicUser"] != "yes"
        or report["User"] != PACKAGE.removesuffix("-gateway")
        or euid in (0, station_uid)
        or not os.path.samefile(f"/proc/{pid}/exe", EXECUTABLE)
    ):
        raise RuntimeError("wrong EchoLink gateway process or identity")
    return pid


def observe(events, proofs, stopped, station_uid):
    """Write boot-specific receipts only after real wire audio arrives."""
    previous = None
    for boot in (1, 2):
        marker = events / f"pcm-{boot}"
        while not marker.is_file():
            if stopped.wait(0.05):
                raise RuntimeError(f"EchoLink boot {boot} produced no audio evidence")
        verify_listener(station_uid)
        pid = worker_pid(station_uid)
        if pid == previous:
            raise RuntimeError("EchoLink restarted without a new worker")
        previous = pid
        temporary = proofs / f".boot-{boot}"
        with temporary.open("x") as receipt:
            receipt.write(f"{pid}\n")
        temporary.chmod(0o644)
        temporary.rename(proofs / f"boot-{boot}")


@contextmanager
def echo_worker_witness(events, proofs):
    """Start a root observer for one paired EchoLink review and retain its verdict."""
    verify_source()
    station_uid = pwd.getpwnam("rpt-advanced").pw_uid
    verify_listener(station_uid)
    proofs.mkdir(mode=0o755)
    proofs.chmod(0o755)
    stopped = Event()
    with ThreadPoolExecutor(max_workers=1) as pool:
        result = pool.submit(observe, events, proofs, stopped, station_uid)
        try:
            yield {"RPTADV_TEST_ECHO_WORKER_PROOF_DIR": str(proofs)}
        finally:
            stopped.set()
        result.result()
