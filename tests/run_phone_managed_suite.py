"""Run the two socket-dependent Standalone cases once on the pinned native test ELF."""

import os
import re
import shlex
import subprocess
import sys
import tempfile
from pathlib import Path

CASES = (
    "runtime::tests::frontend_phone_group_authenticates_and_withdraws_the_actual_sip_socket",
    "runtime::tests::scoped_sip_originate_reaches_the_registered_recipient_and_releases_its_dialog",
)
STANDALONE = re.compile(r"rpt_advanced_standalone-[0-9a-f]+")


def target_runner(arguments: list[str]) -> int:
    binary, *flags = arguments
    if not STANDALONE.fullmatch(Path(binary).name):
        os.execv(binary, arguments)
    if flags:
        raise ValueError(f"unexpected Standalone harness arguments: {flags}")
    receipt = Path(os.environ["RPTADV_PHONE_FIXTURE_RECEIPT"])
    with receipt.open("x", encoding="utf-8") as stream:
        stream.write(f"{Path(binary).resolve(strict=True)}\n")
    listing = subprocess.check_output(
        [binary, "--list", "--format", "terse"], text=True
    )
    names = [line.removesuffix(": test") for line in listing.splitlines()]
    for case in CASES:
        if [name for name in names if case in name] != [case]:
            raise ValueError(f"missing or ambiguous fixture test: {case}")
    ordinary = subprocess.run(
        [binary, *(argument for case in CASES for argument in ("--skip", case))],
        check=False,
    ).returncode
    ledger = Path(os.environ["RPTADV_PHONE_PROFILE_DIRECTORY"])
    mode = os.environ["RPTADV_PHONE_FIXTURE_MODE"]
    prior = (
        set(ledger.glob("*phone-managed-*.profraw")) if mode == "coverage" else set()
    )
    managed = subprocess.run(
        [os.environ["RPTADV_PHONE_FIXTURE_RUNNER"], str(Path(binary).resolve()), mode],
        check=False,
    ).returncode
    if managed == 0 and mode == "coverage":
        returned = set(ledger.glob("*phone-managed-*.profraw")) - prior
        names = tuple(case.split("::")[-1] for case in CASES)
        if len(returned) != len(names) or any(
            len(
                [
                    file
                    for file in returned
                    if f"phone-managed-{name}-" in file.name and file.stat().st_size > 0
                ]
            )
            != 1
            for name in names
        ):
            raise ValueError(
                "missing or ambiguous profiles from the two managed phone cases"
            )
    if managed == 0:
        receipt.with_suffix(".passed").touch(exist_ok=False)
    return ordinary or managed


def suite(mode: str, cargo: str, flags: list[str]) -> int:
    if mode not in ("native", "coverage"):
        raise ValueError(f"unsupported mode: {mode}")
    runner = Path(os.environ["RPTADV_PHONE_FIXTURE_RUNNER"]).resolve(strict=True)
    if not runner.is_file() or not os.access(runner, os.X_OK):
        raise ValueError(f"not an executable managed phone fixture runner: {runner}")
    profile_dir = (
        Path(os.environ["LLVM_PROFILE_FILE"]).resolve().parent
        if mode == "coverage"
        else Path.cwd()
    )
    if mode == "coverage":
        profile_dir.mkdir(exist_ok=True, parents=True)

    version = subprocess.check_output(["rustc", "-vV"], text=True)
    (triple,) = (
        line.removeprefix("host: ")
        for line in version.splitlines()
        if line.startswith("host: ")
    )
    architecture = {
        "x86_64-unknown-linux-gnu": "amd64",
        "aarch64-unknown-linux-gnu": "arm64",
    }[triple]
    if architecture == "arm64" and (
        os.environ.get("GITHUB_ACTIONS") != "true"
        or os.environ.get("RUNNER_ARCH") != "ARM64"
    ):
        raise ValueError("ARM64 fixtures may run only on the GitHub ARM64 runner")
    if mode == "coverage" and architecture != "amd64":
        raise ValueError("managed phone Rust coverage is AMD64 only")
    cargo_runner = f"CARGO_TARGET_{triple.upper().replace('-', '_')}_RUNNER"
    if cargo_runner in os.environ:
        raise ValueError(
            f"cannot replace an existing Cargo target runner: {cargo_runner}"
        )
    if os.environ.get("CARGO_BUILD_TARGET", triple) != triple or any(
        flag == "--target" or flag.startswith("--target=") for flag in flags
    ):
        raise ValueError("managed phone tests require the native Cargo target")

    with tempfile.TemporaryDirectory(prefix="rptadv-phone-cargo-") as temp:
        tempdir = Path(temp)
        launcher = tempdir / "target-runner"
        command = shlex.join(
            (sys.executable, str(Path(__file__).resolve()), "--target-runner")
        )
        launcher.write_text(f'#!/bin/sh\nexec {command} "$@"\n', encoding="utf-8")
        launcher.chmod(0o700)
        receipt = tempdir / "standalone.receipt"
        env = os.environ | {
            cargo_runner: str(launcher),
            "RPTADV_PHONE_FIXTURE_RUNNER": str(runner),
            "RPTADV_PHONE_FIXTURE_RECEIPT": str(receipt),
            "RPTADV_PHONE_FIXTURE_MODE": mode,
            "RPTADV_PHONE_FIXTURE_CASES": "\n".join(CASES),
            "RPTADV_PHONE_EXPECTED_ARCH": architecture,
            "RPTADV_PHONE_PROFILE_DIRECTORY": str(profile_dir),
            "RPTADV_PHONE_COMPILED_WORKSPACE": str(Path.cwd()),
            "RPTADV_PHONE_DIGEST_SOURCE": str(
                Path.cwd() / "tests/sip_digest_fixture.py"
            ),
        }
        result = subprocess.run(
            [*shlex.split(cargo), "test", *flags], env=env, check=False
        )
        if not receipt.with_suffix(".passed").is_file():
            raise ValueError(
                "expected exactly one successful managed Standalone phone run"
            )
        return result.returncode


if __name__ == "__main__":
    try:
        args = sys.argv[1:]
        if args[:1] == ["--target-runner"]:
            sys.exit(target_runner(args[1:]))
        sys.exit(suite(args[0], args[1], args[2:]))
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"managed phone fixtures: {error}")
