"""Independent export of an already validated exact companion coverage stage.

Run only in the reviewed isolated coverage builder, after a separately witnessed
coverage-install-check. The old signed ordinary broker is not used or changed.
The output is test-artifact input for separate authenticated outer transfer,
not proof of successful functional or release coverage.
"""
import hashlib
import json
import os
import shutil
import stat
from pathlib import Path

from companion_evidence import digest, plain_file, require, verify_hash
from companion_packaging import inventory

WORK = Path("/workspace/controller")
STAGE = WORK / "build/stage"
BUILD = Path("/target/llvm-cov-target")
VALIDATION = WORK / "build/companion-validation.json"
OUTPUT = Path("/target/companion-stage-export")

# Bounded export: the exact normal coverage-bearing object inventory, not an
# arbitrary tree of compiler/cache output. Paths are from the existing Makefile.
LIB = "usr/lib/x86_64-linux-gnu/rpt_advanced"
OBJECTS = (
    ("rpt-advanced", "usr/bin/rpt-advanced", "rpt-advanced"),
    ("rpt-advanced-cli", "usr/bin/rpt-advanced-cli", "rpt-advanced-cli"),
    ("librptadv_product.so", LIB + "/librptadv_product.so.3", "librptadv-product3"),
    ("librptadv_file_adapter.so", LIB + "/librptadv_file_adapter.so.2",
     "librptadv-file-adapter2"),
    ("librptadv_speech_adapter.so", LIB + "/librptadv_speech_adapter.so.2",
     "librptadv-speech-adapter2"),
    ("librptadv_control_standalone_adapter.so",
     LIB + "/librptadv_control_standalone_adapter.so.1",
     "librptadv-control-standalone-adapter1"),
    ("librptadv_resolver_adapter.so", LIB + "/librptadv_resolver_adapter.so.1",
     "librptadv-resolver-adapter1"),
    ("librptadv_jitter_adapter.so", LIB + "/librptadv_jitter_adapter.so.1",
     "librptadv-jitter-adapter1"),
    ("librptadv_gpiod_adapter.so", LIB + "/librptadv_gpiod_adapter.so.1",
     "librptadv-gpiod-adapter1"),
    ("librptadv_hwmon_adapter.so", LIB + "/librptadv_hwmon_adapter.so.1",
     "librptadv-hwmon-adapter1"),
    ("sherpa-speech", LIB + "/sherpa/sherpa-speech", "librptadv-speech-adapter2"),
)

# Only normal checked-in Debian package metadata; no runtime settings, system
# credential directories, home files, or broad host paths.
METADATA = (
    "debian/accounts/dex-boundary.nft", "debian/accounts/no-ssh.conf",
    "debian/accounts/rpt-advanced-accounts.service", "debian/accounts/rpt-advanced-console",
    "debian/accounts/rpt-advanced-dex-boundary.service", "debian/accounts/service.py",
    "debian/changelog", "debian/control", "debian/copyright",
    "debian/librptadv-control-standalone-adapter-dev.install",
    "debian/librptadv-control-standalone-adapter1.install",
    "debian/librptadv-file-adapter-dev.install", "debian/librptadv-file-adapter2.install",
    "debian/librptadv-gpiod-adapter-dev.install", "debian/librptadv-gpiod-adapter1.install",
    "debian/librptadv-hwmon-adapter-dev.install", "debian/librptadv-hwmon-adapter1.install",
    "debian/librptadv-jitter-adapter-dev.install", "debian/librptadv-jitter-adapter1.install",
    "debian/librptadv-product-dev.install", "debian/librptadv-product3.install",
    "debian/librptadv-resolver-adapter-dev.install", "debian/librptadv-resolver-adapter1.install",
    "debian/librptadv-speech-adapter-dev.install", "debian/librptadv-speech-adapter2.install",
    "debian/nginx/controller-api-location.conf", "debian/nginx/controller-forwarded.conf",
    "debian/nginx/controller-http.conf", "debian/nginx/controller-local.conf",
    "debian/nginx/controller-pam.conf", "debian/nginx/controller-server.conf",
    "debian/nginx/oauth2-proxy.cfg.example", "debian/paired-transition",
    "debian/prepare-sherpa-assets.sh", "debian/rpt-advanced-cli.install",
    "debian/rpt-advanced-cli.postinst", "debian/rpt-advanced.install",
    "debian/rpt-advanced.postrm",
    "debian/rpt-advanced.postinst", "debian/rpt-advanced.preinst", "debian/rpt-advanced.prerm",
    "debian/rpt-advanced.service", "debian/rpt-advanced.udev",
    "debian/rptadv_jitter_adapter.pc.in", "debian/service-stop", "debian/source/format",
)

MAX_FILES = 20000
MAX_BYTES = 2 * 1024 * 1024 * 1024
MAX_JSON = 32 * 1024 * 1024


def canonical_bytes(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode("utf-8")


def canonical_hash(value):
    return hashlib.sha256(canonical_bytes(value)).hexdigest()


def write_json(path, value):
    encoded = canonical_bytes(value)
    require(len(encoded) <= MAX_JSON, "export manifest exceeds bound")
    with path.open("xb") as destination:
        destination.write(encoded + b"\n")


def bounded_stage():
    require(STAGE.resolve(strict=True) == STAGE and STAGE.is_dir(),
            "expected ordinary validated coverage stage")
    count = size = 0
    for parent, directories, files in os.walk(STAGE, followlinks=False):
        for name in directories + files:
            info = (Path(parent) / name).lstat()
            count += 1
            if stat.S_ISREG(info.st_mode):
                size += info.st_size
            elif not (stat.S_ISDIR(info.st_mode) or stat.S_ISLNK(info.st_mode)):
                raise ValueError("unexpected nonordinary stage entry")
            require(count <= MAX_FILES and size <= MAX_BYTES,
                    "coverage stage exceeds reviewed export bound")
    return size


def main():
    require(os.getuid() == 65534 and os.getgid() == 65534
            and Path.cwd() == WORK and not Path("/fixture").exists()
            and not os.access(WORK, os.W_OK)
            and os.access(WORK / "build", os.W_OK)
            and set(os.listdir("/sys/class/net")) == {"lo"}
            and os.environ.get("RPTADV_SIGNED_COMPANION_EXPORT") == "1",
            "requires existing isolated unprivileged coverage builder")
    require(not OUTPUT.exists() and OUTPUT.parent.resolve(strict=True) == OUTPUT.parent,
            "fresh approved export directory required")
    # The caller must independently attest successful coverage-install-check.
    # The old ordinary builder did not emit this input; never infer a pass from
    # mere stage existence or from the prior ordinary reviewer receipt.
    validation_path = plain_file(WORK / "build", VALIDATION.name)
    require(validation_path.stat().st_size <= MAX_JSON, "oversize validation receipt")
    validation = json.loads(validation_path.read_text(encoding="utf-8"))
    require(validation["kind"] == "companion-coverage-install-check"
            and validation["exit_code"] == 0, "missing targeted stage validation")
    source_revision = validation["source_revision"]
    require(isinstance(source_revision, str) and len(source_revision) == 40
            and all(ch in "0123456789abcdef" for ch in source_revision)
            and validation["coverage_toolchain"] == "nightly-2025-06-24",
            "missing exact candidate revision/toolchain")
    source_archive_sha256 = validation["source_archive_sha256"]
    require(isinstance(source_archive_sha256, str) and len(source_archive_sha256) == 64
            and all(ch in "0123456789abcdef" for ch in source_archive_sha256),
            "missing authenticated outer source archive binding")
    lock = digest(plain_file(WORK, "Cargo.lock"))
    sherpa_lock = digest(plain_file(WORK, "rust/sherpa-speech/Cargo.lock"))
    require(validation["lock_sha256"] == lock
            and validation["sherpa_lock_sha256"] == sherpa_lock,
            "candidate lock differs")

    size = bounded_stage()
    stage_inventory = inventory(STAGE)
    stage_hash = canonical_hash(stage_inventory)
    require(stage_hash == validation["stage_inventory_sha256"],
            "stage differs from targeted validation input")
    plan = json.loads(plain_file(
        WORK, "tests/managed_station_fixture/companion_package_plan.json"
    ).read_text(encoding="utf-8"))
    require(set(plan["required_candidate_objects_from_stage"])
            <= {path for _, path, _ in OBJECTS},
            "export object inventory disagrees with package plan")
    require(plan["source_version_from_debian_changelog"] == "0.1.0~alpha37-1",
            "unexpected test package plan version")
    metadata = {name: digest(plain_file(WORK, name)) for name in METADATA}
    normal_rules = digest(plain_file(WORK, "debian/rules"))
    require(validation["normal_metadata_sha256"] == metadata
            and validation["normal_rules_sha256"] == normal_rules,
            "normal packaging metadata differs from validation")

    objects = []
    for name, staged, package in OBJECTS:
        build = "release/" + name
        source = plain_file(BUILD, build)
        installed = plain_file(STAGE, staged)
        expected = validation["build_objects_sha256"].get(build)
        verify_hash(source, expected)
        verify_hash(installed, expected)
        with source.open("rb") as stream:
            require(stream.read(4) == b"\x7fELF", "non-ELF listed coverage object")
        size += source.stat().st_size
        require(size <= MAX_BYTES, "complete export exceeds reviewed bound")
        objects.append({"build": build, "stage": staged, "installed": staged,
                        "package": package, "sha256": expected})
    require(set(validation["build_objects_sha256"])
            == {item["build"] for item in objects},
            "unexpected validated object inventory")

    # Create only the new approved output tree. Copy stage links as links,
    # never follow a stage link into another directory; inventory() already
    # rejected escaping links. Preserve source artifact modes and bytes.
    OUTPUT.mkdir()
    stage_out = OUTPUT / "companion-validated-stage"
    build_out = OUTPUT / "companion-build-objects"
    shutil.copytree(STAGE, stage_out, symlinks=True)
    require(inventory(stage_out) == stage_inventory,
            "exported stage inventory changed")
    (build_out / "release").mkdir(parents=True)
    for item in objects:
        target = build_out / item["build"]
        shutil.copy2(plain_file(BUILD, item["build"]), target)
        verify_hash(target, item["sha256"])

    receipt = {
        "kind": "companion_validated_stage_inventory_only",
        "upstream_validation_sha256": digest(validation_path),
        "source_revision": source_revision,
        "source_archive_sha256": source_archive_sha256,
        "coverage_toolchain": validation["coverage_toolchain"],
        "lock_sha256": lock, "sherpa_lock_sha256": sherpa_lock,
        "normal_rules_sha256": normal_rules,
        "stage_inventory_sha256": stage_hash,
        "objects_sha256": canonical_hash(objects),
        "gate_pass": False,
    }
    receipt_path = OUTPUT / "companion-validated-stage-receipt.json"
    write_json(receipt_path, receipt)
    prepackage = {
        "kind": "companion-test-only-prepackaging",
        "source_revision": source_revision,
        "source_archive_sha256": source_archive_sha256,
        "coverage_toolchain": validation["coverage_toolchain"],
        "lock_sha256": lock,
        "sherpa_lock_sha256": sherpa_lock,
        "station_unit_sha256": metadata["debian/rpt-advanced.service"],
        "normal_metadata_sha256": metadata,
        "normal_rules_sha256": normal_rules,
        "validated_stage_receipt_sha256": digest(receipt_path),
        "stage_inventory": stage_inventory,
        "objects": objects,
        "gate_pass": False,
    }
    manifest = OUTPUT / "companion-prepackage.json"
    write_json(manifest, prepackage)
    print("COMPANION_STAGE_EXPORT_INVENTORY_ONLY",
          digest(manifest), digest(receipt_path), flush=True)


if __name__ == "__main__":
    main()
