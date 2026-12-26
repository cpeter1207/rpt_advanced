"""Refresh exact warm companion production objects in a disposable clone only.

No workspace test suite, release gate, package installation, or service action.
The authenticated outer driver must bind the separate clone, exact candidate
source archive and existing branch-coverage environment. A warm manifest is
emitted only after the actual normal artifact builds and byte checks succeed.
"""
import hashlib
import json
import os
import subprocess
from pathlib import Path

from companion_evidence import digest, plain_file, require, verify_hash
from companion_packaging import inventory
from companion_stage_export import (
    WORK, BUILD, STAGE, VALIDATION, OUTPUT, OBJECTS, METADATA, MAX_JSON,
    canonical_hash, bounded_stage, write_json,
)
from companion_stage_validate import WARM, WARM_ASSETS

INPUT = WORK / "build/companion-refresh-input.json"
PRIOR = WORK / "build/companion-prior-stage"
LOG = WORK / "build/companion-refresh.log"
STATUS = WORK / "build/companion-refresh-status.json"


def bind_source(data):
    require(data["kind"] == "companion-exact-refresh-input"
            and data["disposable_clone"] is True
            and data["coverage_toolchain"] == "nightly-2025-06-24",
            "missing reviewed disposable clone/candidate inventory")
    for key, length in (("source_revision", 40), ("source_archive_sha256", 64),
                        ("clone_seed_sha256", 64), ("coverage_flags_sha256", 64)):
        value = data[key]
        require(isinstance(value, str) and len(value) == length
                and all(ch in "0123456789abcdef" for ch in value),
                f"missing exact {key} binding")
    flags = os.environ.get("RUSTFLAGS", "") + "\0" + os.environ.get(
        "CARGO_ENCODED_RUSTFLAGS", "")
    require("instrument-coverage" in flags and "coverage-options=branch" in flags
            and hashlib.sha256(flags.encode("utf-8")).hexdigest()
                == data["coverage_flags_sha256"],
            "exact reviewed branch-instrumentation flags absent or changed")
    verify_hash(plain_file(WORK, "Cargo.lock"), data["lock_sha256"])
    verify_hash(plain_file(WORK, "rust/sherpa-speech/Cargo.lock"),
                data["sherpa_lock_sha256"])
    metadata = {name: digest(plain_file(WORK, name)) for name in METADATA}
    require(metadata == data["normal_metadata_sha256"]
            and digest(plain_file(WORK, "debian/rules")) == data["normal_rules_sha256"],
            "exact normal package metadata differs")
    return metadata


def offline_assets():
    # The normal Sherpa staging script would fetch if a cache archive were
    # absent. Verify every source-declared native asset and prior seed first.
    cache = Path("/sherpa")
    require(os.environ.get("RPTADV_SHERPA_ASSET_CACHE") == str(cache)
            and not os.access(cache, os.W_OK)
            and os.uname().machine == "x86_64",
            "verified read-only native offline Sherpa cache required")
    expected = {
        "sherpa-onnx-v2.0.3-linux-x64-shared-lib.tar.bz2":
            "898e710a00ae0ed64e82d8696f65e40969e18c65e664b41fa80c52c4d865bd33",
        "piper-phonemize-v1.5.9-linux-x64-shared-lib.tar.bz2":
            "609569420d356f561e13ee6d52ed0edf7dcae225ea498f4cc68587c11d6d295c",
        "vits-piper-en_US-amy-low.tar.bz2":
            "c70f5284a09a7fd4ed203b39b2ff51cac1432b422b852eb647b481dade3cf639",
        "espeak-ng-data.tar.bz2":
            "4135ccf82e1f40613491c0874d4945ae9e9c7840933d8e25a6f9e003d9ebf533",
    }
    for name, value in expected.items():
        verify_hash(plain_file(cache, name), value)
    verify_hash(plain_file(BUILD,
        "release/build/piper-phonemize-sys-52d9e13bf7274dba/out/espeak-ng-data.tar.bz2"),
        expected["espeak-ng-data.tar.bz2"])



def preserve_stage(data):
    # The ordinary stage of the immutable original seed is never touched.
    # Only an independently authenticated disposable clone may relocate its
    # existing copy, because the later normal staging target recreates build/stage.
    expected = data["prior_stage_inventory_sha256"]
    if STAGE.exists() or STAGE.is_symlink():
        require(isinstance(expected, str), "prior clone stage not authorized")
        bounded_stage()
        require(canonical_hash(inventory(STAGE)) == expected,
                "prior clone stage differs from authenticated inventory")
        STAGE.rename(PRIOR)
        require(canonical_hash(inventory(PRIOR)) == expected,
                "retained clone stage inventory changed")
    else:
        require(expected is None, "authenticated prior clone stage missing")
    return expected


def production_objects():
    result = {}
    for name, staged, _ in OBJECTS:
        path = "release/" + name
        source = plain_file(BUILD, path)
        expected = digest(source)
        with source.open("rb") as stream:
            require(stream.read(4) == b"\x7fELF", f"non-ELF object: {name}")
        # Inspect only static ELF headers; verify both coverage-map and
        # instrumentation profile sections are actually present.
        sections = subprocess.check_output(
            ["/usr/bin/readelf", "-SW", str(source)], text=True,
        )
        require(("__llvm_covmap" in sections or ".llvm_covmap" in sections)
                and ("__llvm_prf_cnts" in sections or ".llvm_prf_cnts" in sections),
                f"missing coverage or profile section: {name}")
        if name != "rpt-advanced-cli":
            verify_hash(plain_file(WORK / "build", Path(staged).name), expected)
        result[path] = expected
    return result


def main():
    require(os.getuid() == 65534 and os.getgid() == 65534
            and Path.cwd() == WORK and not Path("/fixture").exists()
            and not os.access(WORK, os.W_OK)
            and os.access(WORK / "build", os.W_OK)
            and set(os.listdir("/sys/class/net")) == {"lo"}
            and os.environ.get("RPTADV_SIGNED_COMPANION_REFRESH") == "1"
            and os.environ.get("RPTADV_SIGNED_COMPANION_EXPORT") == "1"
            and os.environ.get("RUSTUP_TOOLCHAIN") == "nightly-2025-06-24"
            and os.environ.get("CARGO_TARGET_DIR") == str(BUILD)
            and os.environ.get("CARGO_NET_OFFLINE") == "true"
            and os.environ.get("RPT_ADVANCED_LIBDIR") == str(WORK / "build"),
            "requires separate authenticated warm native coverage builder clone")
    require(not any(path.exists() or path.is_symlink()
                    for path in (PRIOR, LOG, STATUS, WARM, VALIDATION, OUTPUT)),
            "fresh companion refresh/evidence paths required")
    refresh_input = plain_file(WORK / "build", INPUT.name)
    require(refresh_input.stat().st_size <= MAX_JSON, "oversize refresh input")
    data = json.loads(refresh_input.read_text(encoding="utf-8"))
    metadata = bind_source(data)
    offline_assets()
    prior = preserve_stage(data)
    commands = [
        ["/usr/bin/make", "-j1", "CARGO_TARGET_DIR=" + str(BUILD),
         "RUST_BUILD_SELECTION=--workspace", "all"],
        # Only the small normal C ABI prerequisite is rebuilt; this command
        # does not execute it or invoke any workspace test suite.
        ["/usr/bin/make", "-j1", "-B", "build/test_product_abi"],
    ]
    results = []
    with LOG.open("xb") as log:
        for command in commands:
            completed = subprocess.run(command, cwd=WORK, stdout=log,
                                       stderr=subprocess.STDOUT, check=False)
            results.append({"command": command, "exit_code": completed.returncode})
            if completed.returncode:
                break
    status = {
        "kind": "companion-refresh-actual-build-status",
        "source_revision": data["source_revision"],
        "source_archive_sha256": data["source_archive_sha256"],
        "clone_seed_sha256": data["clone_seed_sha256"],
        "refresh_input_sha256": digest(refresh_input),
        "prior_stage_inventory_sha256": prior,
        "builds": results,
        "build_log_sha256": digest(LOG),
        "gate_pass": False,
    }
    if len(results) != len(commands) or any(item["exit_code"] for item in results):
        write_json(STATUS, status)
        raise SystemExit("companion refresh build failed; no warm inventory emitted")

    try:
        require(bind_source(data) == metadata, "candidate inputs changed during refresh")
        if prior is not None:
            require(canonical_hash(inventory(PRIOR)) == prior,
                    "retained clone stage changed during refresh")
        require(not STAGE.exists() and not STAGE.is_symlink(),
                "unexpected stage created during artifact refresh")
        objects = production_objects()
        abi = digest(plain_file(WORK / "build", "test_product_abi"))
        assets = {name: canonical_hash(inventory(WORK / "build" / name))
                  for name in WARM_ASSETS}
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        status["evidence_error"] = type(error).__name__
        write_json(STATUS, status)
        raise

    status["evidence"] = "exact warm object inventory verified"
    write_json(STATUS, status)
    write_json(WARM, {
        "kind": "companion-exact-warm-coverage-input",
        "source_revision": data["source_revision"],
        "source_archive_sha256": data["source_archive_sha256"],
        "clone_seed_sha256": data["clone_seed_sha256"],
        "coverage_toolchain": data["coverage_toolchain"],
        "coverage_flags_sha256": data["coverage_flags_sha256"],
        "lock_sha256": data["lock_sha256"],
        "sherpa_lock_sha256": data["sherpa_lock_sha256"],
        "normal_metadata_sha256": metadata,
        "normal_rules_sha256": data["normal_rules_sha256"],
        "build_objects_sha256": objects,
        "product_abi_fixture_sha256": abi,
        "warm_asset_inventory_sha256": assets,
        "refresh_status_sha256": digest(STATUS),
        "prior_stage_inventory_sha256": prior,
        "gate_pass": False,
    })
    print("COMPANION_EXACT_WARM_INVENTORY_ONLY", digest(WARM), flush=True)


if __name__ == "__main__":
    main()
