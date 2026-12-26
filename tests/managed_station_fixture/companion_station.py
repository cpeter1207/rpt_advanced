#!/usr/bin/python3
"""Companion-stage artifact preflight, not the ordinary signed gate.

The authenticated outer driver must separately supply the exact test-only
instrumented package cohort and its reviewed inventory. Normal provisioning
and a supported packaged station launch/retirement implementation are still
required. This module does not change service configuration or credentials,
and does not report a functional pass.
"""
import json
import os
import stat
import sys
from pathlib import Path

from companion_evidence import verify_artifacts


def preflight(workspace: Path, standalone: Path, profiles: Path) -> None:
    if (
        os.geteuid() != 0
        or os.environ.get("RPTADV_SIGNED_COMPANION") != "1"
        or Path("/proc/1/comm").read_text().strip() != "systemd"
        or set(os.listdir("/sys/class/net")) != {"lo"}
        or not os.environ.get("RPTADV_TEST_PARENT_NETNS")
        or os.readlink("/proc/self/ns/net")
        == os.environ.get("RPTADV_TEST_PARENT_NETNS")
        or workspace != Path.cwd()
        or workspace.resolve(strict=True) != workspace
        or profiles != Path("/fixture/companion-profiles")
        or profiles.is_symlink()
        or not profiles.is_dir()
        or any(profiles.iterdir())
        or standalone != Path("/usr/bin/rpt-advanced")
        or not standalone.is_file()
        or standalone.is_symlink()
    ):
        raise RuntimeError("requires separate authenticated isolated companion fixture")
    for ns in ("net", "pid"):
        if os.readlink(f"/proc/self/ns/{ns}") != os.readlink(f"/proc/1/ns/{ns}"):
            raise RuntimeError("fixture namespace mismatch")


def reviewed_inventory(workspace: Path, standalone: Path) -> dict:
    # The fixture driver, not this reader, authenticates the manifest and records
    # the complete test-only package/object closure. No signed release package
    # may be silently replaced by a different test-only package.
    manifest = Path("/fixture/companion-artifacts.json")
    info = manifest.lstat()
    if (not stat.S_ISREG(info.st_mode) or info.st_uid != 0
            or info.st_mode & 0o022):
        raise RuntimeError("expected reviewed root-controlled artifact inventory")
    inventory = json.loads(manifest.read_text(encoding="utf-8"))
    declared = {item["installed"] for item in inventory["objects"]}
    if (str(standalone.relative_to("/")) not in declared
            or "usr/bin/rpt-advanced-cli" not in declared):
        raise RuntimeError("candidate station and operator CLI must be in exact inventory")
    return verify_artifacts(inventory, workspace, workspace,
                            workspace / "build/stage",
                            Path("/fixture/companion-packages"), Path("/"))


def main() -> None:
    if len(sys.argv) != 4:
        raise SystemExit("expected workspace, installed standalone, and fresh companion profiles")
    workspace, standalone, profiles = map(Path, sys.argv[1:])
    preflight(workspace, standalone, profiles)
    evidence = reviewed_inventory(workspace, standalone)
    print(json.dumps(evidence, sort_keys=True), flush=True)

    # Network Hub may supply authenticated software playback terminal status;
    # it cannot witness physical waveform/PTT. The original 41-case gate is
    # still mandatory. The reviewed outer driver must provide ordinary
    # provisioning, normal packaged station launch/retirement, exact case
    # results, and separate clean-stop coverage collection. No supported
    # launcher is currently established here, so stop before service actions.
    raise RuntimeError(
        "companion packaged station lifecycle is not implemented; "
        "artifact checks alone do not authorize service start or emit a pass"
    )


if __name__ == "__main__":
    main()
