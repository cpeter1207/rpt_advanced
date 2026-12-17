# SPDX-License-Identifier: GPL-2.0-or-later
"""Supervise the installed API under its real account in disposable host tests."""

import os
import pwd
import shutil
import socket
import stat
import subprocess
import sysconfig
import threading
import uuid
from contextlib import contextmanager
from pathlib import Path

API_BINARY = Path("/usr/bin/rpt-advanced-api")


@contextmanager
def installed_api(directory, credentials, socket_directory, station_account):
    if not API_BINARY.is_file():
        raise FileNotFoundError(
            "native API fixtures require signed rpt-advanced-api alpha3"
        )
    account = pwd.getpwnam("rpt-advanced-api")
    address = f"rpt-fixture-api-{uuid.uuid4().hex}"
    log = directory / "api.log"
    environment = {
        "CREDENTIALS_DIRECTORY": str(credentials),
        "NOTIFY_SOCKET": "@" + address,
        "RPT_ADVANCED_STATION_ACCOUNT": station_account,
        "RPT_ADVANCED_STATION_RUNTIME_DIRECTORY": str(socket_directory),
    }
    # Only the sealed sibling has an extracted SDK instead of installed libraries.
    if Path("/fixture/rpt-advanced-api.sysusers").is_file():
        library = Path("/fixture/sdk/usr/lib") / sysconfig.get_config_var("MULTIARCH")
        if not (library / "librptadvcontrollerapi.so.1").is_file():
            raise FileNotFoundError(
                "signed controller API library missing from sibling SDK"
            )
        environment["LD_LIBRARY_PATH"] = str(library)
    with (
        socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as notify,
        log.open("wb") as output,
    ):
        notify.bind("\0" + address)
        notify.settimeout(15)
        process = subprocess.Popen(
            [API_BINARY],
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.STDOUT,
            user=account.pw_uid,
            group=account.pw_gid,
            extra_groups=(),
        )
        stop = threading.Event()
        worker = None

        def drain_watchdog():
            while not stop.is_set():
                try:
                    notify.recv(64)
                except TimeoutError:
                    pass

        try:
            assert notify.recv(64) == b"READY=1"
            notify.settimeout(0.2)
            worker = threading.Thread(target=drain_watchdog)
            worker.start()
            yield
            assert process.poll() is None, "the separate test API stopped"
        except BaseException:
            print(log.read_text(encoding="utf-8", errors="replace"), flush=True)
            raise
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
            stop.set()
            if worker is not None:
                worker.join()


def owned_directory(path, uid, gid, mode):
    path.mkdir(mode=0o700)
    os.chown(path, uid, gid)
    path.chmod(mode)


def collect_profiles(work, destination):
    """Collect owned regular profile files after the unprivileged process exits."""
    count = 0
    directory = os.open(work, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        for name in os.listdir(directory):
            if not name.endswith(".profraw"):
                continue
            descriptor = os.open(
                name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=directory
            )
            with os.fdopen(descriptor, "rb") as source:
                assert stat.S_ISREG(os.fstat(source.fileno()).st_mode), name
                with (destination / name).open("xb") as output:
                    shutil.copyfileobj(source, output)
            count += 1
    finally:
        os.close(directory)
    return count
