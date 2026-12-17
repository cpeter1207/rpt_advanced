"""Run the disposable coturn fixture on a private loopback-only network."""

import base64
import hmac
import json
import os
import pwd
import re
import secrets
import shlex
import socket
import subprocess
import sys
import tempfile
import time
from collections import Counter
from contextlib import contextmanager
from pathlib import Path

PORT = 3478
TLS_PORT = 5349
TCP_PEER_TEST = (
    "rustls_lifecycle::authenticated_tls_connects_a_tcp_peer_on_a_distinct_socket"
)


def openssl(*args, directory):
    subprocess.run(
        ["openssl", *args], cwd=directory, stdout=subprocess.DEVNULL, check=True
    )


def pki(directory):
    openssl(
        "req",
        "-new",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-nodes",
        "-x509",
        "-days",
        "1",
        "-subj",
        "/CN=TURN fixture root",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-addext",
        "keyUsage=critical,keyCertSign",
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
        directory=directory,
    )
    openssl(
        "req",
        "-new",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-nodes",
        "-subj",
        "/CN=localhost",
        "-keyout",
        "server.key",
        "-out",
        "server.csr",
        directory=directory,
    )
    (directory / "server.ext").write_text(
        "basicConstraints=critical,CA:FALSE\n"
        "keyUsage=critical,digitalSignature\n"
        "extendedKeyUsage=serverAuth\n"
        "subjectAltName=DNS:localhost\n",
        encoding="ascii",
    )
    openssl(
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "1",
        "-extfile",
        "server.ext",
        "-out",
        "server.pem",
        directory=directory,
    )
    openssl(
        "x509",
        "-in",
        "ca.pem",
        "-outform",
        "DER",
        "-out",
        "ca.der",
        directory=directory,
    )


def start_configuration(directory, *, tcp_peer):
    os.umask(0o077)
    pki(directory)
    secret = secrets.token_hex(32)
    config = directory / "turnserver.conf"
    peer_transport = "" if tcp_peer else "no-tcp-relay\n"
    config.write_text(
        f"listening-port={PORT}\n"
        f"tls-listening-port={TLS_PORT}\n"
        "listening-ip=127.0.0.1\n"
        "relay-ip=127.0.0.1\n"
        "min-port=49160\n"
        "max-port=49175\n"
        "realm=turn-fixture.test\n"
        "no-cli\n"
        "no-dtls\n"
        f"{peer_transport}"
        "allow-loopback-peers\n"
        "no-multicast-peers\n"
        "relay-threads=1\n"
        "fingerprint\n"
        "verbose\n"
        "use-auth-secret\n"
        f"static-auth-secret={secret}\n"
        f"cert={directory / 'server.pem'}\n"
        f"pkey={directory / 'server.key'}\n"
        f"pidfile={directory / 'turnserver.pid'}\n"
        f"userdb={directory / 'turn.sqlite'}\n"
        "simple-log\n"
        "log-file=stdout\n",
        encoding="ascii",
    )
    expiry = int(time.time()) + 120
    for leg in ("udp", "tcp", "tls"):
        user = f"{expiry}:fixture-{leg}-{secrets.token_hex(4)}"
        password = base64.b64encode(hmac.digest(secret.encode(), user.encode(), "sha1"))
        (directory / f"{leg}.credentials").write_bytes(
            user.encode() + b"\n" + password + b"\n"
        )
    return config


def wait_ready(server):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline and server.poll() is None:
        try:
            with (
                socket.create_connection(("127.0.0.1", PORT), timeout=0.1),
                socket.create_connection(("127.0.0.1", TLS_PORT), timeout=0.1),
            ):
                return
        except OSError:
            time.sleep(0.03)
    raise RuntimeError("isolated TURN listener never became ready")


def report_failure(log_path):
    messages = re.compile(
        r"user <[0-9]+:fixture-(udp|tcp|tls)-[a-f0-9]+>: incoming packet "
        r"([A-Z_]+) processed, (success|error [0-9]{3})"
    )
    counts = Counter()
    with log_path.open("rb") as source:
        for line in source:
            outcome = messages.search(line.decode("utf-8", errors="replace"))
            if outcome:
                counts["/".join(outcome.groups())] += 1
    print(
        "coturn processing counts " + json.dumps(counts, sort_keys=True),
        file=sys.stderr,
    )


@contextmanager
def serve_coturn(turnserver, *, tcp_peer, account=None):
    with tempfile.TemporaryDirectory(prefix="rpt-turn-probe-") as temporary:
        directory = Path(temporary)
        config = start_configuration(directory, tcp_peer=tcp_peer)
        identity = {}
        if account is not None:
            uid, gid = account
            assert uid != 0 and gid != 0
            # The relay owns its directory and server key, not the operator inputs.
            for path in (
                directory,
                config,
                directory / "server.pem",
                directory / "server.key",
            ):
                os.chown(path, uid, gid)
            identity = {"user": uid, "group": gid, "extra_groups": ()}
        log_path = directory / "coturn.log"
        with log_path.open("wb") as log:
            server = subprocess.Popen(
                [turnserver, "-c", config],
                cwd=directory,
                stdout=log,
                stderr=subprocess.STDOUT,
                **identity,
            )
            try:
                wait_ready(server)
                yield directory
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                report_failure(log_path)
                raise
            finally:
                if server.poll() is None:
                    server.terminate()
                    try:
                        server.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        server.kill()
                        server.wait(timeout=3)


def run_coturn(turnserver, test, *, tcp_peer):
    selection = "--exact" if tcp_peer else "--skip"
    with serve_coturn(turnserver, tcp_peer=tcp_peer) as directory:
        environment = {**os.environ, "RPTADV_TURN_FIXTURE_DIR": str(directory)}
        profile = None
        if profiles := environment.get("RPTADV_TURN_COVERAGE_DIRECTORY"):
            transport = "tcp" if tcp_peer else "udp"
            profile = Path(profiles) / f"webrtc-relay-{transport}.profraw"
            profile.unlink(missing_ok=True)
            environment["LLVM_PROFILE_FILE"] = str(profile)
        subprocess.run(
            [test, "--ignored", "--nocapture", selection, TCP_PEER_TEST],
            env=environment,
            check=True,
            timeout=60,
        )
        if profile is not None and (
            not profile.is_file() or profile.stat().st_size == 0
        ):
            raise RuntimeError(
                f"TURN suite produced no coverage profile: {profile.name}"
            )


def require_loopback():
    interfaces = {
        line.split(":", 1)[0].strip()
        for line in Path("/proc/net/dev").read_text().splitlines()[2:]
    }
    if interfaces != {"lo"}:
        raise RuntimeError("refusing to start coturn outside a loopback-only namespace")
    link = subprocess.run(
        ["ip", "-j", "link", "show", "dev", "lo"], capture_output=True, check=True
    )
    if "UP" not in json.loads(link.stdout)[0]["flags"]:
        subprocess.run(["ip", "link", "set", "dev", "lo", "up"], check=True)


def product_inside(turnserver, reviewer, standalone, native_runner):
    require_loopback()
    if os.geteuid() != 0:
        raise RuntimeError("paired Product TURN requires a disposable root launcher")
    native_runner = Path(native_runner).resolve(strict=True)
    checkout = native_runner.parents[2].stat()
    uid, gid = checkout.st_uid, checkout.st_gid
    if uid == 0 or gid == 0:
        account = pwd.getpwnam("nobody")
        uid, gid = account.pw_uid, account.pw_gid
    sys.path.insert(0, str(native_runner.parent))
    from run_reviews import review

    with serve_coturn(turnserver, tcp_peer=False, account=(uid, gid)) as directory:
        status = review(Path(reviewer), Path(standalone), turn_fixture=directory)
        if status:
            raise subprocess.CalledProcessError(status, reviewer)


def inside(turnserver, test, *product):
    require_loopback()
    ignored = subprocess.run(
        [test, "--list", "--ignored"],
        capture_output=True,
        text=True,
        check=True,
        timeout=5,
    ).stdout.splitlines()
    if f"{TCP_PEER_TEST}: test" not in ignored:
        raise RuntimeError("the TURN test binary lacks the required TCP peer fixture")
    run_coturn(turnserver, test, tcp_peer=False)
    run_coturn(turnserver, test, tcp_peer=True)
    if product:
        # The paired fixture supervises separate relay, station and API users.
        profiles = Path(os.environ["RPTADV_TURN_COVERAGE_DIRECTORY"]) / "product"
        profiles.mkdir(mode=0o700)
        subprocess.run(
            [
                sys.executable,
                "-B",
                Path(__file__).resolve(),
                "--product-inside",
                turnserver,
                *product,
            ],
            env={
                **os.environ,
                "LLVM_PROFILE_FILE": str(profiles / "product-turn-%p-%m.profraw"),
            },
            check=True,
            timeout=90,
        )


def coverage(cargo, runner):
    """Select the same instrumented test built by the workspace coverage pass."""
    command = shlex.split(cargo) + [
        "test",
        "--locked",
        "--release",
        "--workspace",
        "--all-targets",
        "--no-run",
        "--message-format=json",
    ]
    compiled = subprocess.run(command, stdout=subprocess.PIPE, text=True, check=True)
    artifacts = [
        (row["target"]["name"], row["executable"])
        for row in map(json.loads, compiled.stdout.splitlines())
        if row["reason"] == "compiler-artifact"
        and row["target"]["name"] in {"webrtc_relay", "rptadv_product"}
        and (
            row["target"]["name"] == "rptadv_product"
            or row["target"]["kind"] == ["test"]
        )
        and row["profile"]["test"]
        and row["executable"]
    ]
    tests = dict(artifacts)
    if len(artifacts) != 2 or tests.keys() != {"webrtc_relay", "rptadv_product"}:
        raise RuntimeError("missing exact TURN or Product coverage test executable")
    subprocess.run(
        [
            "sh",
            runner,
            Path(__file__).resolve(),
            Path(tests["webrtc_relay"]).resolve(strict=True),
            Path(tests["rptadv_product"]).resolve(strict=True),
        ],
        check=True,
    )


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--coverage":
        coverage(sys.argv[2], sys.argv[3])
        return
    if len(sys.argv) in (4, 7) and sys.argv[1] == "--inside":
        inside(*sys.argv[2:])
        return
    if len(sys.argv) == 6 and sys.argv[1] == "--product-inside":
        product_inside(*sys.argv[2:])
        return
    if len(sys.argv) != 3:
        raise SystemExit(f"usage: {sys.argv[0]} /path/to/turnserver /path/to/turn-test")
    turnserver, test = (str(Path(arg).resolve(strict=True)) for arg in sys.argv[1:])
    subprocess.run(
        [
            "unshare",
            "--user",
            "--map-root-user",
            "--net",
            "--pid",
            "--fork",
            "--kill-child=SIGKILL",
            sys.executable,
            Path(__file__).resolve(),
            "--inside",
            turnserver,
            test,
        ],
        check=True,
        timeout=75,
    )


if __name__ == "__main__":
    main()
