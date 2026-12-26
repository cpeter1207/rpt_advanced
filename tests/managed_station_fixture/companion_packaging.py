"""Test-only Debian packaging verification (not a package builder).

The separate authenticated fixture driver supplies a complete reviewed manifest
and validated prior coverage-stage receipt. This module checks the staged tree
and exact instrumented objects before and after normal debhelper installation
into package directories. It intentionally never provisions or starts services.
"""
import json
import os
import stat
import sys
from pathlib import Path

from companion_evidence import digest, plain_file, require, verify_hash

TREE = Path("/fixture/companion-package-tree")
STAGE = Path("/fixture/companion-validated-stage")
BUILD = Path("/fixture/companion-build-objects")
MANIFEST = Path("/fixture/companion-prepackage.json")
RECEIPT = Path("/fixture/companion-validated-stage-receipt.json")


def reviewed_input(path):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and not info.st_mode & 0o022,
            "expected non-group/world-writable fixture input")
    require(path.resolve(strict=True) == path, "symbolic fixture input")
    return path


def inventory(root):
    require(root.resolve(strict=True) == root and root.is_dir(),
            "expected canonical stage directory")
    result = {}
    for parent, directories, files in os.walk(root, followlinks=False):
        for name in sorted(directories + files):
            path = Path(parent) / name
            info = path.lstat()
            relative = path.relative_to(root).as_posix()
            mode = stat.S_IMODE(info.st_mode)
            if stat.S_ISLNK(info.st_mode):
                target = os.readlink(path)
                require(not Path(target).is_absolute()
                        and (path.parent / target).resolve().is_relative_to(root),
                        f"stage link escapes inventory: {relative}")
                entry = {"type": "symlink", "target": target}
            elif stat.S_ISREG(info.st_mode):
                entry = {"type": "file", "mode": mode, "sha256": digest(path)}
            elif stat.S_ISDIR(info.st_mode):
                entry = {"type": "directory", "mode": mode}
            else:
                raise ValueError(f"unexpected stage entry: {relative}")
            result[relative] = entry
    return result


def preflight():
    require(Path.cwd() == TREE
            and os.environ.get("RPTADV_COMPANION_PACKAGING") == "1"
            and os.environ.get("RPTADV_SIGNED_COMPANION") == "1",
            "separate disposable companion package tree required")
    require(Path("/proc/1/comm").read_text().strip() == "systemd"
            and set(os.listdir("/sys/class/net")) == {"lo"}
            and bool(os.environ.get("RPTADV_TEST_PARENT_NETNS"))
            and os.readlink("/proc/self/ns/net")
                != os.environ.get("RPTADV_TEST_PARENT_NETNS"),
            "isolated companion package fixture required")
    for name in ("net", "pid"):
        require(os.readlink(f"/proc/self/ns/{name}")
                == os.readlink(f"/proc/1/ns/{name}"), "namespace mismatch")
    rules_source = TREE / "tests/managed_station_fixture/companion-debian.rules"
    require(digest(reviewed_input(TREE / "debian/rules"))
            == digest(reviewed_input(rules_source)),
            "use alternate rules only in the reviewed separate package tree")
    data = json.loads(reviewed_input(MANIFEST).read_text(encoding="utf-8"))
    require(data["kind"] == "companion-test-only-prepackaging",
            "missing explicit test-only packaging inventory")
    revision = data["source_revision"]
    require(isinstance(revision, str) and len(revision) == 40
            and all(ch in "0123456789abcdef" for ch in revision)
            and isinstance(data["coverage_toolchain"], str)
            and bool(data["coverage_toolchain"]),
            "missing exact candidate source/toolchain inventory")
    archive = data["source_archive_sha256"]
    require(isinstance(archive, str) and len(archive) == 64
            and all(ch in "0123456789abcdef" for ch in archive),
            "missing authenticated source archive inventory")
    verify_hash(reviewed_input(RECEIPT), data["validated_stage_receipt_sha256"])
    verify_hash(plain_file(TREE, "Cargo.lock"), data["lock_sha256"])
    verify_hash(plain_file(TREE, "debian/rpt-advanced.service"),
                data["station_unit_sha256"])
    metadata = data["normal_metadata_sha256"]
    required_metadata = {"debian/control", "debian/changelog",
                        "debian/rpt-advanced.service"}
    required_metadata.update(path.relative_to(TREE).as_posix()
                             for path in (TREE / "debian").glob("*.install"))
    require(required_metadata <= set(metadata), "incomplete normal package metadata inventory")
    for relative, expected in metadata.items():
        require(relative.startswith("debian/") and relative != "debian/rules",
                "unexpected normal package metadata path")
        verify_hash(plain_file(TREE, relative), expected)
    require(inventory(STAGE) == data["stage_inventory"],
            "validated stage inventory differs")
    objects = data["objects"]
    require(bool(objects), "missing reviewed instrumented object inventory")
    for label in ("build", "stage", "installed"):
        require(len({item[label] for item in objects}) == len(objects),
                f"duplicate {label} object")
    declared = {item["stage"] for item in objects}
    require("usr/bin/rpt-advanced" in declared and
            "usr/bin/rpt-advanced-cli" in declared,
            "station and CLI must be in instrumented object inventory")
    for item in objects:
        verify_hash(plain_file(BUILD, item["build"]), item["sha256"])
        verify_hash(plain_file(STAGE, item["stage"]), item["sha256"])
    return data


def main():
    require(len(sys.argv) == 2, "expected stage, copied-stage, or package-tree")
    action = sys.argv[1]
    data = preflight()
    if action == "stage":
        pass
    elif action == "copied-stage":
        require(inventory(TREE / "debian/tmp") == data["stage_inventory"],
                "copied package input differs from validated stage")
    elif action == "package-tree":
        plan = json.loads(plain_file(
            TREE, "tests/managed_station_fixture/companion_package_plan.json"
        ).read_text(encoding="utf-8"))
        allowed = (set(plan["minimum_candidate_runtime_packages"])
                   | set(plan["additional_normal_shipped_site_runtime_packages"]))
        for item in data["objects"]:
            package = item["package"]
            require(package in allowed, "object belongs outside test-only cohort")
            verify_hash(plain_file(TREE / "debian" / package, item["installed"]),
                        item["sha256"])
        verify_hash(plain_file(TREE / "debian/rpt-advanced",
                    "usr/lib/systemd/system/rpt-advanced.service"),
                    data["station_unit_sha256"])
        required_objects = set(plan["required_candidate_objects_from_stage"])
        require(required_objects <= {item["stage"] for item in data["objects"]},
                "missing required candidate coverage-bearing object")
        voice_prefix = "usr/share/rpt-advanced/voices/amy-low/"
        voice_files = {
            name: entry["sha256"] for name, entry in data["stage_inventory"].items()
            if name.startswith(voice_prefix) and entry["type"] == "file"
        }
        require(voice_prefix + "amy-low.sherpa.onnx" in voice_files,
                "missing validated packaged voice asset")
        for relative, expected in voice_files.items():
            verify_hash(plain_file(TREE / "debian/librptadv-speech-adapter2",
                                   relative), expected)
    else:
        raise ValueError("unexpected packaging evidence action")
    print(json.dumps({
        "kind": "companion_prepackage_byte_checks_only",
        "phase": action, "objects": len(data["objects"]), "gate_pass": False,
    }, sort_keys=True))


if __name__ == "__main__":
    main()
