"""Independent companion-only artifact handoff, no host recovery or networking.

The existing ordinary supervisor recovers fixed regular files after clean guest
exit. A separately reviewed companion supervisor may recover only the two
fixed transfer files below and authenticate their digests. This module does not
alter that supervisor, mount a disk, acquire privileges, or start services.
"""
import hashlib
import json
import os
import posixpath
import stat
import sys
import tarfile
from pathlib import Path, PurePosixPath

from companion_evidence import digest, plain_file, require, verify_hash
from companion_packaging import inventory
from companion_stage_export import OUTPUT, WORK, MAX_FILES, MAX_JSON, write_json

ARCHIVE = "companion-transfer.tar"
MANIFEST = "companion-transfer.json"
PREPACKAGE = "companion-prepackage.json"
RECEIPT = "companion-validated-stage-receipt.json"
STAGE = "companion-validated-stage"
BUILD = "companion-build-objects"
INPUT = Path("/fixture/companion-transfer-input")
DEST = Path("/fixture")
MAX_ARCHIVE = 1024 * 1024 * 1024


def load_json(path):
    require(path.stat().st_size <= MAX_JSON, "oversize transfer metadata")
    return json.loads(path.read_text(encoding="utf-8"))


def expected_members(root, data):
    """Enumerate only the complete reviewed stage, fixed metadata and ELF list."""
    result = {}
    for name in (PREPACKAGE, RECEIPT):
        path = plain_file(root, name)
        result[name] = {"type": "file", "sha256": digest(path),
                        "bytes": path.stat().st_size}
    for name in (STAGE, BUILD, BUILD + "/release"):
        path = root / name
        require(path.resolve(strict=True) == path and path.is_dir(),
                "missing ordinary transfer directory")
        result[name] = {"type": "directory"}
    stage = root / STAGE
    require(inventory(stage) == data["stage_inventory"], "validated stage differs")
    for relative, entry in data["stage_inventory"].items():
        path = stage / relative
        value = dict(entry)
        if entry["type"] == "file":
            value["bytes"] = path.stat().st_size
        result[STAGE + "/" + relative] = value
    for item in data["objects"]:
        require(item["build"].startswith("release/")
                and Path(item["build"]).parts == ("release", Path(item["build"]).name),
                "unexpected exact build object path")
        path = plain_file(root / BUILD, item["build"])
        verify_hash(path, item["sha256"])
        result[BUILD + "/" + item["build"]] = {
            "type": "file", "sha256": item["sha256"], "bytes": path.stat().st_size,
        }
    require(len(result) <= MAX_FILES + 32
            and sum(item.get("bytes", 0) for item in result.values())
                + len(result) * 2048 + 1024 * 1024 <= MAX_ARCHIVE,
            "companion handoff exceeds reviewed regular-file recovery bound")
    return result


def seal():
    require(os.getuid() == os.getgid() == 65534 and Path.cwd() == WORK
            and not Path("/fixture").exists()
            and set(os.listdir("/sys/class/net")) == {"lo"}
            and os.environ.get("RPTADV_SIGNED_COMPANION_EXPORT") == "1",
            "expected isolated unprivileged builder")
    prepackage = plain_file(OUTPUT, PREPACKAGE)
    data = load_json(prepackage)
    require(data["kind"] == "companion-test-only-prepackaging",
            "unexpected prepackaging input")
    verify_hash(plain_file(OUTPUT, RECEIPT), data["validated_stage_receipt_sha256"])
    members = expected_members(OUTPUT, data)
    archive = OUTPUT / ARCHIVE
    receipt = OUTPUT / MANIFEST
    require(not archive.exists() and not receipt.exists(), "transfer outputs already exist")
    with tarfile.open(archive, "x", dereference=False) as bundle:
        for name in sorted(members):
            bundle.add(OUTPUT / name, arcname=name, recursive=False)
    require(archive.stat().st_size <= MAX_ARCHIVE, "archive exceeds recovery bound")
    write_json(receipt, {
        "kind": "companion-bounded-transfer-inventory-only",
        "archive_sha256": digest(archive), "archive_bytes": archive.stat().st_size,
        "source_archive_sha256": data["source_archive_sha256"],
        "prepackage_sha256": digest(prepackage),
        "validated_stage_receipt_sha256": data["validated_stage_receipt_sha256"],
        "members": members, "gate_pass": False,
    })
    print("COMPANION_TRANSFER_INVENTORY_ONLY", digest(receipt), digest(archive), flush=True)


def consume():
    # Only the independently authenticated outer recovery can authorize the
    # two fixed inputs. No other source/archive path is accepted.
    require(os.environ.get("RPTADV_SIGNED_COMPANION_TRANSFER") == "1"
            and Path("/proc/1/comm").read_text().strip() == "systemd"
            and set(os.listdir("/sys/class/net")) == {"lo"}
            and bool(os.environ.get("RPTADV_TEST_PARENT_NETNS"))
            and os.readlink("/proc/self/ns/net")
                != os.environ.get("RPTADV_TEST_PARENT_NETNS"),
            "expected separate isolated companion fixture")
    for namespace in ("net", "pid"):
        require(os.readlink(f"/proc/self/ns/{namespace}")
                == os.readlink(f"/proc/1/ns/{namespace}"), "namespace mismatch")
    authorized = plain_file(INPUT, "authenticated-transfer.json")
    info = authorized.stat()
    require(info.st_uid == 0 and not info.st_mode & 0o022,
            "missing reviewed authenticated outer receipt")
    binding = load_json(authorized)
    manifest = plain_file(INPUT, MANIFEST)
    archive = plain_file(INPUT, ARCHIVE)
    verify_hash(manifest, binding["transfer_manifest_sha256"])
    verify_hash(archive, binding["archive_sha256"])
    data = load_json(manifest)
    require(data["kind"] == "companion-bounded-transfer-inventory-only"
            and data["source_archive_sha256"] == binding["source_archive_sha256"]
            and data["archive_sha256"] == binding["archive_sha256"]
            and archive.stat().st_size == data["archive_bytes"] <= MAX_ARCHIVE,
            "authenticated transfer binding differs")
    expected = data["members"]
    require(len(expected) <= MAX_FILES + 32, "oversize member inventory")
    with tarfile.open(archive, "r:") as bundle:
        members = bundle.getmembers()
        require(len(members) == len(expected), "unexpected archive member count")
        names = set()
        for member in members:
            name = member.name
            path = PurePosixPath(name)
            require(not path.is_absolute() and path.as_posix() == name and name != "." and ".." not in path.parts
                    and name in expected and name not in names,
                    "unlisted/duplicate transfer member")
            names.add(name)
            entry = expected[name]
            for parent in path.parents:
                if parent.as_posix() == ".":
                    continue
                require(expected.get(parent.as_posix(), {}).get("type") == "directory",
                        "member has non-directory parent")
            if "mode" in entry:
                require(member.mode == entry["mode"] and not member.mode & 0o7000,
                        "stage mode differs or has special bits")
            if entry["type"] == "directory":
                require(member.isdir(), "directory inventory differs")
            elif entry["type"] == "symlink":
                require(member.issym() and member.linkname == entry["target"],
                        "stage symlink differs")
                target = posixpath.normpath(posixpath.join(posixpath.dirname(name), member.linkname))
                require(name.startswith(STAGE + "/") and not PurePosixPath(member.linkname).is_absolute()
                        and target.startswith(STAGE + "/"), "stage symlink escapes stage")
            elif entry["type"] == "file":
                require(member.isfile() and member.size == entry["bytes"],
                        "regular member differs")
                with bundle.extractfile(member) as source:
                    value = hashlib.sha256()
                    for chunk in iter(lambda: source.read(1024 * 1024), b""):
                        value.update(chunk)
                require(value.hexdigest() == entry["sha256"], "member bytes differ")
            else:
                raise ValueError("unexpected transfer entry type")
        require(names == set(expected), "incomplete transfer members")
        prepackage = json.load(bundle.extractfile(PREPACKAGE))
        require(canonical_manifest_paths(prepackage) == names,
                "archive member set differs from exact package-stage plan")
        require(expected[PREPACKAGE]["sha256"] == data["prepackage_sha256"]
                and expected[RECEIPT]["sha256"]
                    == prepackage["validated_stage_receipt_sha256"]
                    == data["validated_stage_receipt_sha256"]
                and prepackage["source_archive_sha256"] == data["source_archive_sha256"],
                "prepackaging receipt binding differs")
        # No overwrite or arbitrary extraction destination. The standard data
        # filter refuses dangerous links/special entries and does not restore
        # archive ownership. Exact stage modes/bytes are checked afterward.
        require(all(not (DEST / name).exists() and not (DEST / name).is_symlink()
                    for name in (PREPACKAGE, RECEIPT, STAGE, BUILD)),
                "companion artifact destination must be fresh")
        bundle.extractall(path=DEST, members=members, filter="data")
    require(expected_members(DEST, prepackage) == expected,
            "materialized exact companion inputs differ from archive inventory")
    print("COMPANION_TRANSFER_INPUTS_VERIFIED_ONLY", digest(manifest), flush=True)


def canonical_manifest_paths(data):
    require(data["kind"] == "companion-test-only-prepackaging",
            "unexpected prepackaging manifest")
    names = {PREPACKAGE, RECEIPT, STAGE, BUILD, BUILD + "/release"}
    for relative in data["stage_inventory"]:
        path = PurePosixPath(relative)
        require(not path.is_absolute() and ".." not in path.parts
                and path.as_posix() == relative and relative != ".",
                "unexpected stage inventory path")
        names.add(STAGE + "/" + relative)
    for item in data["objects"]:
        path = PurePosixPath(item["build"])
        require(len(path.parts) == 2 and path.parts[0] == "release"
                and path.parts[1] not in (".", ".."), "unexpected build object path")
        names.add(BUILD + "/" + item["build"])
    return names


if __name__ == "__main__":
    require(len(sys.argv) == 2 and sys.argv[1] in ("seal", "consume"),
            "expected companion transfer mode")
    (seal if sys.argv[1] == "seal" else consume)()
