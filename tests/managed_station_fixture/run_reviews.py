"""Run native standalone HAL reviews with in-process device substitutes."""

import argparse
import json
import os
import pwd
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import sysconfig
import tempfile
from contextlib import ExitStack, contextmanager, suppress
from pathlib import Path

REVIEW = "configuration_transaction::tests::http::authenticated_edits_and_receipts_use_the_selected_store"
MANAGED_CASE = "standalone-managed"
TERMINAL_CASE = "standalone-managed-phone-progress-terminal"
MAINTENANCE_CASE = "native-maintenance-session"
DEVICE_CLAIMS_CASE = "native-commissioning-device-claims"
BOOTSTRAP_CASES = (
    "managed-bootstrap",
    "managed-bootstrap-webrtc",
    "managed-maintenance",
    "managed-offline-first",
    "inspection-r1",
)
CASES = (
    *BOOTSTRAP_CASES,
    MANAGED_CASE,
    "standalone-private-pending",
    "standalone-operator-dtmf",
    "standalone-managed-commissioning",
    "standalone-managed-commissioning-audio-shapes",
    "standalone-managed-asl-activation",
    "standalone-managed-asl-originate",
    "standalone-managed-asl-permanent",
    "standalone-managed-webrtc-receive-only",
    "standalone-managed-webrtc-transceive",
    "standalone-managed-phone-dial",
    "standalone-managed-phone-pending",
    "standalone-managed-phone-hangup",
    "standalone-managed-phone-idle-rtp",
    "standalone-managed-phone-rtp-handover",
    "standalone-managed-phone-progress",
    TERMINAL_CASE,
    "standalone-managed-phone-incoming",
    "standalone-managed-phone-prompt-clock",
    "standalone-managed-phone-login-timers",
    "standalone-managed-phone-login-barge",
    "standalone-managed-phone-mix-minus",
    "native-private-authorized",
    "native-private-mailbox-access",
    "native-private-mailbox-suspended",
    "native-private-unowned-mailbox",
    "native-private-wideband-l16",
    "equipment-inventory",
    DEVICE_CLAIMS_CASE,
    "native-private-outgoing-publication-retry",
    "native-private-auto-attach",
    "native-private-registration-retirement",
    "native-private-retained-vad",
    "native-private-managed-iax",
    "native-private-inband",
)
PROVIDERS = (
    ("audio.c", "librptadv_portaudio_alsa_adapter.so.2", "-pthread"),
    ("gpio.c", "librptadv_gpio_adapter.so.1"),
)
SOURCES = Path(__file__).resolve().parent


def cargo_reviewer(cargo: str, release: bool, *, workspace: bool = False) -> Path:
    """Find the product reviewer, reusing the pinned coverage binary if given."""
    if workspace:
        selection = ["--workspace", "--all-targets"]
    elif release and (pinned := os.environ.get("RPTADV_COVERAGE_REVIEWER")):
        executable = Path(pinned).resolve(strict=True)
        if not executable.is_file() or not os.access(executable, os.X_OK):
            raise ValueError(f"not an executable coverage reviewer: {executable}")
        return executable
    else:
        selection = ["-p", "rptadv-product", "--lib"]
    (reviewer,) = cargo_reviewers(cargo, release, selection, ("rptadv_product",))
    return reviewer


def cargo_reviewers(
    cargo: str, release: bool, selection: list[str], names: tuple[str, ...]
) -> tuple[Path, ...]:
    """Select exact test artifacts from one Cargo query, without executing a suite."""
    command = shlex.split(cargo) + [
        "test",
        "--locked",
        *selection,
        "--no-run",
        "--message-format=json",
    ]
    if release:
        command.append("--release")
    compiled = subprocess.run(command, stdout=subprocess.PIPE, text=True, check=True)
    artifacts = [
        row
        for row in map(json.loads, compiled.stdout.splitlines())
        if row["reason"] == "compiler-artifact"
        and row["profile"]["test"]
        and row["executable"]
    ]
    reviewers = []
    for name in names:
        (executable,) = (
            row["executable"] for row in artifacts if row["target"]["name"] == name
        )
        reviewers.append(Path(executable).resolve(strict=True))
    return tuple(reviewers)


def coverage_reviewers(cargo: str) -> tuple[Path, ...]:
    return cargo_reviewers(
        cargo,
        True,
        ["--workspace", "--all-targets"],
        ("rptadv_product", "rptadv_peer_support", "rpt_advanced_standalone"),
    )


def build_providers(directory: Path) -> None:
    compiler = shlex.split(os.environ.get("CC", "cc"))
    flags = [
        "-std=c11",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-O2",
        "-shared",
        "-fPIC",
        "-fvisibility=hidden",
        "-Wl,-z,defs",
    ]
    for source, soname, *options in PROVIDERS:
        library = directory / soname
        subprocess.run(
            [
                *compiler,
                *flags,
                *options,
                f"-Wl,-soname,{soname}",
                SOURCES / source,
                "-o",
                library,
            ],
            check=True,
        )
        library.chmod(0o755)


def run_case(command: list[str | Path], environment: dict[str, str]) -> int:
    with subprocess.Popen(
        command, cwd=environment["TMPDIR"], env=environment, start_new_session=True
    ) as child:
        status = None
        try:
            status = child.wait(timeout=100)
            return status
        finally:
            # A timeout, interruption, or unexpected failure can strand the foreground child.
            if status != 0:
                with suppress(ProcessLookupError):
                    os.killpg(child.pid, signal.SIGKILL)


@contextmanager
def paired_api(root, case):
    """Prepare a real separate API and a station-owned runtime before child spawn."""
    from api_fixture import installed_api, owned_directory

    assert os.geteuid() == 0, "paired API tests require a disposable root launcher"
    station = pwd.getpwnam("rpt-advanced")
    api = pwd.getpwnam("rpt-advanced-api")
    assert station.pw_uid not in (0, api.pw_uid)
    browser = case.startswith(
        ("standalone-managed-commissioning", "standalone-managed-webrtc")
    ) or case in {"standalone-operator-dtmf", "native-private-mailbox-suspended"}
    root.mkdir(mode=0o711)
    root.chmod(0o711)
    private = root / "pki"
    private.mkdir(mode=0o700)
    client = root / "operator"
    owned_directory(client, station.pw_uid, station.pw_gid, 0o700)
    credentials = root / "api"
    owned_directory(credentials, api.pw_uid, api.pw_gid, 0o700)
    runtime = root / "control"
    owned_directory(runtime, station.pw_uid, api.pw_gid, 0o2750)
    work = root / "work"
    owned_directory(work, station.pw_uid, station.pw_gid, 0o700)
    subprocess.run(
        ["sh", SOURCES.parent.parent / "rust/peer-support/tests/https-pki.sh", private],
        check=True,
        capture_output=True,
    )
    with socket.socket() as reserved:
        reserved.bind(("127.0.0.1", 0))
        port = reserved.getsockname()[1]
    callers = [{"identity": "cli", "leaf_certificate": "cli"}]
    profile = {
        "listen": f"127.0.0.1:{port}",
        "authorities": ["localhost", f"localhost:{port}"],
        "server_chain": ["server"],
        "server_key": "server-key",
        "client_issuers": ["client"],
        "clients": callers,
    }
    if browser:
        callers.append(
            {
                "identity": "nginx",
                "leaf_certificate": "nginx",
                "browser_principal_proxy": True,
            }
        )
        profile["origins"] = ["https://console.local"]
    (credentials / "rpt-advanced.tls.api-profile").write_text(json.dumps(profile))
    for name in ["server", "client", "cli", *(["nginx"] if browser else [])]:
        cert = private / f"{name}.pem"
        der = subprocess.check_output(
            ["openssl", "x509", "-outform", "DER", "-in", cert]
        )
        (credentials / f"rpt-advanced.tls.{name}").write_bytes(der)
    key = subprocess.check_output(
        [
            "openssl",
            "pkcs8",
            "-topk8",
            "-nocrypt",
            "-outform",
            "DER",
            "-in",
            private / "server.key",
        ]
    )
    (credentials / "rpt-advanced.tls.server-key").write_bytes(key)
    for path in credentials.iterdir():
        os.chown(path, api.pw_uid, api.pw_gid)
        path.chmod(0o400)
    credentials.chmod(0o500)
    for name in [
        "backend.pem",
        "client.pem",
        "cli.pem",
        "cli.key",
        *(["nginx.pem", "nginx.key"] if browser else []),
    ]:
        path = client / name
        shutil.copyfile(private / name, path)
        os.chown(path, station.pw_uid, station.pw_gid)
        path.chmod(0o400)
    profile_path = client / "profile.json"
    profile_path.write_text(json.dumps(profile))
    os.chown(profile_path, station.pw_uid, station.pw_gid)
    profile_path.chmod(0o400)
    with installed_api(root, credentials, runtime, "rpt-advanced"):
        yield (
            work,
            [
                "setpriv",
                f"--reuid={station.pw_uid}",
                f"--regid={station.pw_gid}",
                "--clear-groups",
            ],
            {
                "HOME": str(work),
                "TMPDIR": str(work),
                "RPTADV_TEST_PAIRED_API_PROFILE": str(profile_path),
                "RPT_ADVANCED_STATION_RUNTIME_DIRECTORY": str(runtime),
            },
        )


def review(
    reviewer: Path,
    standalone: Path,
    *,
    isolated_echo: bool = False,
    isolated_sa818: bool = False,
    turn_fixture: Path | None = None,
) -> int:
    sys.path.insert(0, str(SOURCES.parent))
    from api_fixture import collect_profiles

    if sum((isolated_echo, isolated_sa818, turn_fixture is not None)) > 1:
        raise ValueError("native isolated fixture choices are mutually exclusive")
    isolated = isolated_echo or isolated_sa818 or turn_fixture is not None
    if isolated_sa818:
        device = Path(os.environ["RPTADV_TEST_SERIAL_DEVICE"])
        serial_endpoint = device.resolve(strict=True)
        if (
            device != Path("/dev/serial/by-id/rptadv-test-sa818")
            or serial_endpoint != Path("/dev/ttyUSB127")
            or not serial_endpoint.is_char_device()
            or not 136 <= os.major(serial_endpoint.stat().st_rdev) < 144
        ):
            raise ValueError("isolated SA818 fixture UART required")
    # Both signed services see the same disposable station files with PrivateTmp.
    signed = os.environ.get("RPTADV_SIGNED_MANAGED") == "1" and not isolated
    parent = "/run" if signed else "/tmp"
    with (
        tempfile.TemporaryDirectory(prefix="rpa-", dir=parent) as temporary,
        ExitStack() as uart_fixture,
    ):
        if isolated_sa818:
            # A plausible device name alone cannot make a regular file a UART.
            decoy = Path("/dev/ttyUSB126")
            with decoy.open("xb"):
                uart_fixture.callback(decoy.unlink)
        stage = Path(temporary)
        providers = stage / "providers"
        providers.mkdir()
        providers.chmod(0o755)
        build_providers(providers)
        work = stage / "work"
        work.mkdir(mode=0o700)
        cli = os.environ.get("RPTADV_TEST_OPERATOR_CLI")
        privilege = []
        if os.geteuid() == 0:
            checkout = SOURCES.parent.parent.stat()
            uid, gid = checkout.st_uid, checkout.st_gid
            if uid == 0 or gid == 0:
                user = pwd.getpwnam("nobody")
                uid, gid = user.pw_uid, user.pw_gid
            if isolated_sa818:
                station = pwd.getpwnam("rpt-advanced")
                os.chown(serial_endpoint, station.pw_uid, station.pw_gid)
                serial_endpoint.chmod(0o600)
            stage.chmod(0o711)
            os.chown(work, uid, gid)
            privilege = [
                "setpriv",
                f"--reuid={uid}",
                f"--regid={gid}",
                "--clear-groups",
            ]
            source = SOURCES.parent.parent
            paths = [
                ("-x", reviewer),
                ("-x", standalone),
                ("-r", source / "rust/peer-support/tests/https-pki.sh"),
                ("-r", source / "tests/sip_digest_fixture.py"),
            ]
            if adapters := os.environ.get("RPT_ADVANCED_LIBDIR"):
                paths.append(("-x", Path(adapters)))
            if cli and not isolated:
                paths.append(("-x", Path(cli)))
            for mode, path in paths:
                if subprocess.run(
                    [*privilege, "test", mode, path], check=False
                ).returncode:
                    raise PermissionError(
                        f"native reviewer UID {uid} cannot access {path}"
                    )
        environment = os.environ.copy()
        environment.pop("RPTADV_HAL_TEST_CHILD", None)
        environment.pop("RPTADV_TURN_FIXTURE_DIR", None)
        environment.update(
            HOME=str(work),
            TMPDIR=str(work),
            RPTADV_TEST_STATION_EDGE=str(providers),
            RPTADV_TEST_STANDALONE_BIN=str(standalone),
        )
        adapters = Path(environment.get("RPT_ADVANCED_LIBDIR", standalone.parent))
        environment.setdefault(
            "RPTADV_SIP_TEST_PROVIDER",
            f"/usr/lib/{sysconfig.get_config_var('MULTIARCH')}/librptadv_sip_adapter.so.2",
        )
        environment.setdefault(
            "RPTADV_JITTER_TEST_PROVIDER",
            str(adapters / "librptadv_jitter_adapter.so.1"),
        )
        environment.setdefault("RPTADV_IAX_TEST_PROVIDER", "librptadviax2.so.2")
        environment.setdefault("RPTADV_G711_TEST_PROVIDER", "librptadv_codec_g711.so.1")
        template = environment.get("LLVM_PROFILE_FILE")
        if template:
            environment["LLVM_PROFILE_FILE"] = str(work / Path(template).name)
        command = [*privilege, reviewer, "--exact", REVIEW]
        inventory_env = {
            **environment,
            "LLVM_PROFILE_FILE": str(work / "inventory/list.profraw"),
        }
        inventory = subprocess.run(
            [*command, "--list"],
            env=inventory_env,
            cwd=work,
            text=True,
            stdout=subprocess.PIPE,
            check=True,
            timeout=10,
        )
        if [
            line for line in inventory.stdout.splitlines() if line.endswith(": test")
        ] != [f"{REVIEW}: test"]:
            raise RuntimeError(f"expected one native reviewer test: {inventory.stdout}")
        command.append("--nocapture")
        paired_coverage = []
        try:
            statuses = []
            if isolated_echo:
                cases = ("standalone-managed-direct-echo",)
            elif isolated_sa818:
                cases = ("standalone-managed-commissioning-serial",)
            elif turn_fixture is not None:
                cases = ("standalone-managed-webrtc-receive-only",)
            else:
                cases = CASES
            if cli and not isolated:
                cases += (MAINTENANCE_CASE,)
            for index, case in enumerate(cases):
                print(f"Native standalone review {case}", flush=True)
                case_environment = {**environment, "RPTADV_HAL_REVIEW_CASE": case}
                if template:
                    case_environment["LLVM_PROFILE_FILE"] = str(
                        work / f"{case}-{Path(template).name}"
                    )
                if case in ("equipment-inventory", DEVICE_CLAIMS_CASE):
                    previous = environment.get("LD_LIBRARY_PATH")
                    case_environment["LD_LIBRARY_PATH"] = (
                        os.pathsep.join((str(providers), previous))
                        if previous
                        else str(providers)
                    )
                if case == DEVICE_CLAIMS_CASE:
                    case_environment["RPTADV_TEST_COMMISSIONING_AUDIO"] = "claims"
                if case == MANAGED_CASE:
                    case_environment["RPT_ADVANCED_SERVICE_ACTIONS"] = "1"
                if case == TERMINAL_CASE:
                    worker = providers / "speech-worker"
                    shutil.copyfile(SOURCES / "terminal_speech_worker.py", worker)
                    worker.chmod(0o755)
                    case_environment["RPTADV_SHERPA_WORKER"] = str(worker)
                paired = case in BOOTSTRAP_CASES or case.startswith(
                    ("standalone-", "native-private-")
                )
                if paired:
                    # Keep nested Unix sockets below Linux sun_path without changing case IDs.
                    with (
                        paired_api(stage / f"p{index}", case) as (
                            case_work,
                            privilege,
                            api_environment,
                        ),
                        ExitStack() as case_fixture,
                    ):
                        case_environment.update(api_environment)
                        if isolated_echo:
                            from echo_worker_witness import echo_worker_witness

                            case_root = case_work.parent
                            event_dir = case_root / "operator" / "direct-echo-events"
                            case_environment.update(
                                case_fixture.enter_context(
                                    echo_worker_witness(
                                        event_dir,
                                        case_root / "echo-worker-proof",
                                    )
                                )
                            )
                        if turn_fixture is not None:
                            # The relay fixture is generated by the outer isolated
                            # runner. Copy only the three inputs the station reads.
                            station = pwd.getpwnam("rpt-advanced")
                            target = case_work / "turn"
                            target.mkdir(mode=0o700)
                            os.chown(target, station.pw_uid, station.pw_gid)
                            for name in (
                                "ca.der",
                                "tls.credentials",
                                "udp.credentials",
                            ):
                                source = turn_fixture / name
                                assert not source.is_symlink() and source.is_file(), (
                                    source
                                )
                                file = target / name
                                with source.open("rb") as supplied:
                                    data = supplied.read(65537)
                                assert 0 < len(data) <= 65536, source
                                file.write_bytes(data)
                                os.chown(file, station.pw_uid, station.pw_gid)
                                file.chmod(0o400)
                            case_environment["RPTADV_TURN_FIXTURE_DIR"] = str(target)
                        if template:
                            case_environment["LLVM_PROFILE_FILE"] = str(
                                case_work / f"{case}-{Path(template).name}"
                            )
                            paired_coverage.append(case_work)
                        if signed and case == TERMINAL_CASE:
                            from terminal_station import terminal_station

                            case_fixture.enter_context(
                                terminal_station(
                                    stage, case_work, standalone, case_environment
                                )
                            )
                        statuses.append(
                            run_case(
                                [
                                    *privilege,
                                    reviewer,
                                    "--exact",
                                    REVIEW,
                                    "--nocapture",
                                ],
                                case_environment,
                            )
                        )
                else:
                    statuses.append(run_case(command, case_environment))
        finally:
            if template:
                profiles = sum(
                    collect_profiles(root, Path(template).parent)
                    for root in [work, *paired_coverage]
                )
                print(
                    f"Collected {profiles} native review coverage profiles", flush=True
                )
        if template and not profiles:
            raise RuntimeError(
                "native standalone reviews produced no coverage profiles"
            )
        if signed and (
            not cli
            or cases != (*CASES, MAINTENANCE_CASE)
            or len(statuses) != len(cases)
        ):
            raise RuntimeError("incomplete signed station review")
        return int(any(statuses))


def terminate(signum, _frame):
    raise SystemExit(128 + signum)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("standalone", type=Path)
    parser.add_argument("--cargo", default="cargo")
    parser.add_argument("--release", action="store_true")
    parser.add_argument(
        "--reviewer-binary", type=Path, help="use an already compiled reviewer"
    )
    parser.add_argument(
        "--isolated-echo",
        action="store_true",
        help=(
            "run the managed EchoLink review in a supplied loopback-only network namespace; "
            "requires RPTADV_TEST_PARENT_NETNS and RPTADV_TEST_ECHO_PROVIDER"
        ),
    )
    parser.add_argument(
        "--isolated-sa818",
        action="store_true",
        help="run the managed commissioning review with the supplied isolated SA818 UART",
    )
    arguments = parser.parse_args()
    signal.signal(signal.SIGTERM, terminate)
    reviewer = arguments.reviewer_binary or cargo_reviewer(
        arguments.cargo, arguments.release
    )
    if (
        (runner := os.environ.get("RPTADV_MANAGED_FIXTURE_RUNNER"))
        and arguments.reviewer_binary is None
        and not arguments.isolated_echo
        and not arguments.isolated_sa818
    ):
        mode = "coverage" if arguments.release else "native"
        os.execvp(
            "sh",
            [
                "sh",
                runner,
                mode,
                str(reviewer.resolve(strict=True)),
                os.environ["RPTADV_TEST_OPERATOR_CLI"],
                str(arguments.standalone.resolve(strict=True)),
            ],
        )
    raise SystemExit(
        review(
            reviewer.resolve(strict=True),
            arguments.standalone.resolve(strict=True),
            isolated_echo=arguments.isolated_echo,
            isolated_sa818=arguments.isolated_sa818,
        )
    )
