#!/usr/bin/python3 -IB
"""Run just the terminal SIP review's real foreground process as a systemd peer."""

import json
import os
import pwd
import re
import select
import shutil
import signal
import stat
import subprocess
import sys
import sysconfig
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path
from uuid import UUID

ACCOUNT = "rpt-advanced"
STATION = "rpt-advanced.service"
SPEECH = "rpt-advanced-speech.service"
CASE = "standalone-managed-phone-progress-terminal"
TOOLS = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C.UTF-8"}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def command(*args):
    return subprocess.check_output(args, env=TOOLS, text=True, timeout=5).strip()


def show(unit):
    names = (
        "ActiveState,SubState,MainPID,ExecMainPID,ExecMainCode,ExecMainStatus,"
        "InvocationID,Result,FragmentPath,DropInPaths,User,Group,Transient"
    )
    report = command("systemctl", "show", "--all", "--property", names, unit)
    return dict(line.split("=", 1) for line in report.splitlines())


def running(unit):
    state = show(unit)
    pid = int(state["MainPID"])
    token = state["InvocationID"]
    require(
        state["ActiveState"] == "active"
        and state["SubState"] == "running"
        and state["User"] == state["Group"] == ACCOUNT
        and pid > 1
        and state["ExecMainPID"] == str(pid)
        and re.fullmatch("[0-9a-f]{32}", token)
        and int(token, 16),
        f"wrong active peer for {unit}",
    )
    return pid, token


def exited(pid, token):
    state = show(STATION)
    require(
        state["InvocationID"] == token
        and state["Transient"] == "yes"
        and state["ExecMainPID"] == str(pid),
        "station invocation changed",
    )
    if state["SubState"] == "running":
        return False
    require(
        state["ActiveState"] == "active"
        and state["SubState"] == "exited"
        and state["MainPID"] == "0"
        and state["ExecMainCode"] == "1"
        and state["ExecMainStatus"] == "0"
        and state["Result"] == "success",
        "foreground did not exit normally",
    )
    return True


def transaction(work, name):
    # Only this UUID crosses from the reviewer to the unprivileged launcher.
    identity = UUID(name.removeprefix("rptadv-transaction-"))
    require(
        identity.version == 4 and name == f"rptadv-transaction-{identity}",
        "invalid terminal fixture transaction",
    )
    root = work / name
    keys = root / "keys"
    require(
        keys.resolve(strict=True) == keys
        and keys.stat().st_uid == os.geteuid()
        and stat.S_IMODE(keys.stat().st_mode) == 0o500
        and not os.path.lexists(keys / "rpt-advanced.tls.server-key"),
        "wrong station credential directory",
    )
    return {
        "CREDENTIALS_DIRECTORY": str(keys),
        "RPTADV_TEST_PHONE_AUDIO": str(root / "phone-programme.txt"),
        "RPTADV_TEST_SIP_IDLE_RTP": "1",
        "RPTADV_TEST_SIP_PROGRESS_PCM": str(root / "progress.pcm"),
        "RPTADV_TEST_SIP_PROGRESS_PTT": str(root / "progress.ptt"),
        "RPTADV_TEST_PHONE_PROGRESS_WITNESS": "1",
    }


def child():
    base = Path(__file__).parent
    work = base / "work"
    fifo = base / "terminal.fifo"
    document = base / "operator/managed-phone-dial.json"
    uid = pwd.getpwnam(ACCOUNT).pw_uid
    require(
        uid == os.geteuid() != 0
        and Path.cwd() == work
        and base.stat().st_uid == 0
        and stat.S_ISFIFO(fifo.lstat().st_mode)
        and fifo.stat().st_uid == uid
        and stat.S_IMODE(fifo.stat().st_mode) == 0o600,
        "expected the private terminal review",
    )
    plan = base / "terminal.json"
    if sys.argv[1:] == ["--station"]:
        require(os.getppid() == 1, "station must be launched by systemd")
        with fifo.open("rb") as source:
            name = source.read(64).decode("ascii")
        binary, env, pid, token = json.loads(plan.read_text())
        require(
            os.getpid() == pid and os.environ["INVOCATION_ID"] == token,
            "wrong service invocation",
        )
        env.update(transaction(work, name), INVOCATION_ID=token)
        os.execve(binary, [binary, "--foreground", str(document)], env)

    require(sys.argv[1:] == ["--foreground", str(document)], "unexpected command")
    name = Path(os.environ["CREDENTIALS_DIRECTORY"]).parent.name
    binary, env, pid, token = json.loads(plan.read_text())
    expected = env | transaction(work, name)
    require(
        all(os.environ.get(k) == v for k, v in expected.items() if k not in TOOLS)
        and os.environ["RPTADV_HAL_REVIEW_CASE"] == CASE,
        "terminal foreground inputs changed",
    )
    # Native Foreground owns this proxy child. Its TERM must target precisely
    # the service main process, even if an unexpected replacement occurs.
    signals = {signal.SIGTERM}
    signal.pthread_sigmask(signal.SIG_BLOCK, signals)
    fd = os.pidfd_open(pid)
    try:
        require(running(STATION) == (pid, token), "stale foreground")
        with fifo.open("wb") as target:
            target.write(name.encode("ascii"))
        poll = select.poll()
        poll.register(fd, select.POLLIN)
        while signal.sigtimedwait(signals, 0.05) is None:
            require(not poll.poll(0), "unexpected foreground exit")
        require(
            running(STATION) == (pid, token)
            and os.path.samefile(f"/proc/{pid}/exe", binary),
            "wrong foreground executable",
        )
        signal.pidfd_send_signal(fd, signal.SIGTERM)
        poll.poll()
        while not exited(pid, token):
            time.sleep(0.01)
    finally:
        os.close(fd)


def service_environment(stage, work, case):
    control = work.parent / "control"
    providers = stage / "providers"
    env = {
        **TOOLS,
        "HOME": str(work),
        "TMPDIR": str(work),
        "RPT_ADVANCED_STATION_RUNTIME_DIRECTORY": str(control),
        "RPTADV_SHERPA_WORKER": str(providers / "speech-worker"),
        "LD_LIBRARY_PATH": os.pathsep.join(
            [str(providers), *filter(None, case.get("LD_LIBRARY_PATH", "").split(":"))]
        ),
    }
    for key in ("RPT_ADVANCED_LIBDIR", "LLVM_PROFILE_FILE"):
        if key in case:
            env[key] = case[key]
    return env


@contextmanager
def terminal_station(stage, case_work, standalone, case_environment):
    """Called inside paired_api after setting the case's LLVM profile path."""
    base = case_work.parent
    account = pwd.getpwnam(ACCOUNT)
    require(
        os.geteuid() == 0
        and account.pw_uid != 0
        and case_environment.get("RPTADV_SIGNED_MANAGED") == "1"
        and case_environment.get("RPTADV_HAL_REVIEW_CASE") == CASE
        and Path("/proc/1/comm").read_text().strip() == "systemd"
        and set(os.listdir("/sys/class/net")) == {"lo"}
        and Path("/run/dbus/system_bus_socket").is_socket()
        and Path("/run/rpt-advanced-phone-gateway.sock").is_socket()
        and re.fullmatch(r"/run/rpa-[a-zA-Z0-9_-]+/p[0-9]+/work", str(case_work))
        and case_work.resolve(strict=True) == case_work
        and base.parent == stage
        and case_work.stat().st_uid == account.pw_uid
        and stat.S_IMODE(case_work.stat().st_mode) == 0o700,
        "requires a disposable signed systemd sibling and isolated station",
    )
    env = service_environment(stage, case_work, case_environment)
    helper = Path(env["RPTADV_SHERPA_WORKER"])
    for path in (stage, base, helper.parent, helper, standalone, Path(__file__)):
        require(
            path.resolve(strict=True) == path
            and path.stat().st_uid == 0
            and not path.stat().st_mode & 0o022,
            "fixture source must be root controlled",
        )
    require(
        case_environment["RPTADV_SHERPA_WORKER"] == str(helper)
        and case_environment["RPTADV_TEST_STANDALONE_BIN"] == str(standalone)
        and standalone.name == ACCOUNT
        and helper.is_file()
        and standalone.is_file(),
        "wrong terminal helper or foreground",
    )
    before = show(SPEECH)
    require(
        before["ActiveState"] == "inactive"
        and before["MainPID"] == "0"
        and before["FragmentPath"] == f"/usr/lib/systemd/system/{SPEECH}"
        and not before["DropInPaths"],
        "expected the inactive installed speech unit",
    )
    proxy = base / "terminal-foreground"
    with proxy.open("xb") as dst, Path(__file__).open("rb") as src:
        shutil.copyfileobj(src, dst)
    proxy.chmod(0o755)
    fifo = base / "terminal.fifo"
    os.mkfifo(fifo, 0o600)
    os.chown(fifo, account.pw_uid, account.pw_gid)
    override = Path("/run/systemd/system") / f"{SPEECH}.d"
    settings = override / "terminal.conf"
    with ExitStack() as cleanup:
        override.mkdir(mode=0o700)
        cleanup.callback(command, "systemctl", "daemon-reload")
        cleanup.callback(override.rmdir)
        with settings.open("x") as stream:
            cleanup.callback(settings.unlink)
            stream.write(
                f"[Service]\nEnvironment=RPTADV_SHERPA_WORKER={helper}\n"
                f"ReadWritePaths={case_work}\n"
            )
        command("systemctl", "daemon-reload")
        require(show(SPEECH)["DropInPaths"] == str(settings), "unexpected override")
        cleanup.callback(command, "systemctl", "stop", SPEECH)
        command("systemctl", "start", SPEECH)
        speech = running(SPEECH)
        require(
            os.path.samefile(
                f"/proc/{speech[0]}/exe", "/usr/libexec/rpt-advanced-speech"
            ),
            "unexpected speech binary",
        )
        # PID 1 creates the station separately from the reviewer. Give it the
        # same private provider directory as its parent test when one is mounted.
        multiarch = sysconfig.get_config_var("MULTIARCH")
        private = Path("/usr/lib") / multiarch / "rpt_advanced"
        provider_mount = []
        if private.is_dir() and private.samefile(standalone.parent):
            provider_mount.append(
                f"--property=BindReadOnlyPaths={standalone.parent}:{private}"
            )
        command(
            "systemd-run",
            "--quiet",
            f"--unit={STATION}",
            "--property=Type=exec",
            "--property=RemainAfterExit=yes",
            f"--property=User={ACCOUNT}",
            f"--property=Group={ACCOUNT}",
            "--property=NoNewPrivileges=yes",
            "--property=CapabilityBoundingSet=",
            "--property=PrivateDevices=yes",
            *provider_mount,
            "--property=PrivateTmp=yes",
            "--property=ProtectHome=yes",
            "--property=ProtectSystem=strict",
            "--property=UMask=0077",
            f"--working-directory={case_work}",
            f"--property=ReadWritePaths={case_work} {base / 'control'}",
            str(proxy),
            "--station",
        )
        cleanup.callback(command, "systemctl", "stop", STATION)
        pid, token = running(STATION)
        if provider_mount:
            station_private = Path(f"/proc/{pid}/root") / private.relative_to("/")
            require(
                station_private.samefile(standalone.parent), "wrong station providers"
            )
        with (base / "terminal.json").open("x") as plan:
            os.fchmod(plan.fileno(), 0o640)
            os.fchown(plan.fileno(), 0, account.pw_gid)
            json.dump([str(standalone), env, pid, token], plan)
        case_environment["RPTADV_TEST_STANDALONE_BIN"] = str(proxy)
        yield
        require(exited(pid, token), "station did not exit")
        require(running(SPEECH) == speech, "speech worker was replaced")


if __name__ == "__main__":
    child()
