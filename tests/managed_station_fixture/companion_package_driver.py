"""Independent test-only package artifact driver; not an installed fixture.

Only invoke after an authenticated outer driver has provisioned the separate
package tree, exact validated stage, build object mirror and reviewed receipt.
The prior ordinary signed runner does not export this stage and is untouched.
This driver never installs packages or executes maintainer scripts/services.
"""
import hashlib
import json
import os
import stat
import subprocess
import tarfile
from pathlib import Path

from companion_evidence import digest, plain_file, require
from companion_packaging import TREE, preflight

OUTPUT = Path("/fixture/companion-packages")
SEALED = Path("/fixture/companion-artifacts.json")


def archive_field(archive, field):
    return subprocess.check_output(
        ["/usr/bin/dpkg-deb", "-f", str(archive), field], text=True
    ).strip()


def verify_archive(archive, expected):
    """Read only listed members from normal Debian archives; no extraction."""
    found = {}
    with subprocess.Popen(
        ["/usr/bin/dpkg-deb", "--fsys-tarfile", str(archive)],
        stdout=subprocess.PIPE,
    ) as child:
        with tarfile.open(fileobj=child.stdout, mode="r|") as stream:
            for member in stream:
                name = Path(member.name).as_posix()
                if name.startswith("./"):
                    name = name[2:]
                if name not in expected:
                    continue
                require(member.isfile() and name not in found,
                        "missing regular or duplicate object/archive member")
                source = stream.extractfile(member)
                require(source is not None, "missing expected archive object")
                with source:
                    value = hashlib.sha256()
                    for block in iter(lambda: source.read(1024 * 1024), b""):
                        value.update(block)
                    found[name] = value.hexdigest()
        require(child.wait() == 0, "could not read normal package archive")
    require(found == expected, f"packaged object/asset identity differs: {archive.name}")


def main():
    data = preflight()
    require(os.geteuid() != 0, "normal unprivileged artifact builder required")
    require(OUTPUT.is_dir() and OUTPUT.resolve(strict=True) == OUTPUT
            and not any(OUTPUT.iterdir()) and not SEALED.exists(),
            "fresh separate companion package outputs required")
    require(not any(TREE.parent.glob("*.deb"))
            and not any(TREE.parent.glob("*.changes"))
            and not any(TREE.parent.glob("*.buildinfo")),
            "ordinary package output parent must be empty of package artifacts")
    rules = plain_file(TREE, "debian/rules")
    require(stat.S_IMODE(rules.stat().st_mode) & 0o111
            and digest(rules) == digest(plain_file(
                TREE, "tests/managed_station_fixture/companion-debian.rules")),
            "reviewed alternate rules must already be selected in disposable tree")
    plan = json.loads(plain_file(
        TREE, "tests/managed_station_fixture/companion_package_plan.json"
    ).read_text(encoding="utf-8"))
    expected_names = (
        set(plan["minimum_candidate_runtime_packages"])
        | set(plan["additional_normal_shipped_site_runtime_packages"])
        | set(plan["normal_development_package_outputs"])
    )
    expected_objects = {name: {} for name in expected_names}
    for item in data["objects"]:
        package = item["package"]
        require(package in expected_objects, "unexpected candidate package")
        expected_objects[package][item["installed"]] = item["sha256"]
    expected_objects["rpt-advanced"]["usr/lib/systemd/system/rpt-advanced.service"] = (
        data["station_unit_sha256"]
    )
    for name, entry in data["stage_inventory"].items():
        if name.startswith("usr/share/rpt-advanced/voices/amy-low/")                 and entry["type"] == "file":
            expected_objects["librptadv-speech-adapter2"][name] = entry["sha256"]

    # Normal debhelper packaging in the separately reviewed disposable tree.
    # Do not use -R on the original checkout: dh recursively invokes debian/rules.
    # Existing exact coverage-stage evidence replaces duplicate build/test steps.
    subprocess.run(
        ["/usr/bin/dpkg-buildpackage", "--build=binary", "--no-pre-clean", "--no-sign"],
        check=True, cwd=TREE,
    )
    found = {}
    archive_paths = sorted(TREE.parent.glob("*.deb"))
    for archive in archive_paths:
        require(archive.resolve(strict=True) == archive and archive.is_file(),
                "unexpected nonregular archive output")
        name = archive_field(archive, "Package")
        require(name in expected_names and name not in found,
                "unexpected or duplicate test package output")
        require(archive_field(archive, "Architecture") == "amd64"
                and archive_field(archive, "Version")
                == plan["source_version_from_debian_changelog"],
                "unexpected candidate package architecture/version")
        verify_archive(archive, expected_objects[name])
        found[name] = archive
    require(set(found) == expected_names, "incomplete normal candidate package inventory")
    metadata_paths = [
        *TREE.parent.glob("*.changes"), *TREE.parent.glob("*.buildinfo")
    ]
    require(sum(p.suffix == ".changes" for p in metadata_paths) == 1
            and sum(p.suffix == ".buildinfo" for p in metadata_paths) == 1,
            "missing or ambiguous normal package build metadata")
    require(all(p.resolve(strict=True) == p and p.is_file() for p in metadata_paths),
            "unexpected package build metadata")
    require(not any(OUTPUT.iterdir()) and not SEALED.exists(),
            "companion artifact destination changed")

    # This is a separate unsigned test-artifact manifest for later sealing by
    # the authenticated fixture driver, not a normal signed release index.
    manifest = {
        "kind": "companion-test-only",
        "source_revision": data["source_revision"],
        "source_archive_sha256": data["source_archive_sha256"],
        "coverage_toolchain": data["coverage_toolchain"],
        "lock_sha256": data["lock_sha256"],
        "station_unit_sha256": data["station_unit_sha256"],
        "objects": data["objects"],
        "packages": {archive.name: digest(archive) for archive in archive_paths},
        "normal_build_metadata": {path.name: digest(path) for path in metadata_paths},
        "gate_pass": False,
    }
    for path in [*archive_paths, *metadata_paths]:
        target = OUTPUT / path.name
        require(not target.exists(), "unexpected existing package output")
        path.rename(target)
    with SEALED.open("x", encoding="utf-8") as destination:
        json.dump(manifest, destination, sort_keys=True, indent=2)
        destination.write("\n")
    print("COMPANION_TEST_ARTIFACT_INVENTORY_ONLY", len(manifest["packages"]))


if __name__ == "__main__":
    main()
