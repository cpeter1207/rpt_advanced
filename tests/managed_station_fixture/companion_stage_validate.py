"""Targeted companion stage validation, independent of the original gate.

This source is intended only for the reviewed disposable warm coverage builder.
It does not run the full suite, install a package, or start any service. The
normal coverage-install-check target stages files under build/stage and runs
its own targeted ABI/inventory checks. An authenticated warm-build inventory
must already establish the exact instrumented bytes.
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
    canonical_hash, bounded_stage, write_json, main as export_stage,
)

WARM = WORK / "build/companion-warm-coverage-input.json"
LOG = WORK / "build/companion-validation.log"
WARM_ASSETS = ("sherpa-runtime", "espeak-ng-data", "amy-low")


def warm_bytes(data):
    """Require the prior exact coverage ELF/copy/asset inventory, not a rebuild."""
    expected = data["build_objects_sha256"]
    require(set(expected) == {"release/" + name for name, _, _ in OBJECTS},
            "unexpected warm build object inventory")
    for name, staged, _ in OBJECTS:
        path = "release/" + name
        verify_hash(plain_file(BUILD, path), expected[path])
        # The normal staging target reads these Make-produced copies except
        # for the CLI, which it installs directly from the release target.
        if name != "rpt-advanced-cli":
            copy = Path(staged).name
            verify_hash(plain_file(WORK / "build", copy), expected[path])
    verify_hash(plain_file(WORK / "build", "test_product_abi"),
                data["product_abi_fixture_sha256"])
    require(set(data["warm_asset_inventory_sha256"]) == set(WARM_ASSETS),
            "missing validated warm Sherpa/voice input inventory")
    for name in WARM_ASSETS:
        require(canonical_hash(inventory(WORK / "build" / name))
                == data["warm_asset_inventory_sha256"][name],
                f"warm asset tree differs: {name}")


def main():
    require(os.getuid() == 65534 and os.getgid() == 65534
            and Path.cwd() == WORK and not Path("/fixture").exists()
            and not os.access(WORK, os.W_OK)
            and os.access(WORK / "build", os.W_OK)
            and set(os.listdir("/sys/class/net")) == {"lo"}
            and os.environ.get("RPTADV_SIGNED_COMPANION_EXPORT") == "1"
            and os.environ.get("RUSTUP_TOOLCHAIN") == "nightly-2025-06-24"
            and os.environ.get("CARGO_TARGET_DIR") == str(BUILD)
            and os.environ.get("CARGO_NET_OFFLINE") == "true"
            and os.environ.get("RPT_ADVANCED_LIBDIR") == str(WORK / "build"),
            "requires existing isolated warm native branch-coverage builder")
    # The target recreates build/stage. Never use this driver to delete a
    # previously retained ordinary-gate stage or overwrite a receipt/export.
    require(not any(path.exists() or path.is_symlink()
                    for path in (STAGE, VALIDATION, LOG, OUTPUT)),
            "fresh companion staging and evidence paths required")
    warm_path = plain_file(WORK / "build", WARM.name)
    require(warm_path.stat().st_size <= MAX_JSON, "oversize warm inventory")
    data = json.loads(warm_path.read_text(encoding="utf-8"))
    require(data["kind"] == "companion-exact-warm-coverage-input"
            and data["coverage_toolchain"] == "nightly-2025-06-24",
            "missing independently reviewed warm coverage inventory")
    for key, length in (("source_revision", 40), ("source_archive_sha256", 64)):
        value = data[key]
        require(isinstance(value, str) and len(value) == length
                and all(ch in "0123456789abcdef" for ch in value),
                "missing exact source archive/revision binding")
    refresh = plain_file(WORK / "build", "companion-refresh-status.json")
    verify_hash(refresh, data["refresh_status_sha256"])
    require(refresh.stat().st_size <= MAX_JSON, "oversize refresh result")
    refresh_result = json.loads(refresh.read_text(encoding="utf-8"))
    require(refresh_result["kind"] == "companion-refresh-actual-build-status"
            and refresh_result["source_revision"] == data["source_revision"]
            and refresh_result["source_archive_sha256"] == data["source_archive_sha256"]
            and refresh_result["clone_seed_sha256"] == data["clone_seed_sha256"]
            and len(refresh_result["builds"]) == 2
            and all(item["exit_code"] == 0 for item in refresh_result["builds"])
            and refresh_result.get("evidence") == "exact warm object inventory verified",
            "missing successful current-candidate artifact refresh receipt")
    flags = os.environ.get("RUSTFLAGS", "") + "\0" + os.environ.get(
        "CARGO_ENCODED_RUSTFLAGS", "")
    require(hashlib.sha256(flags.encode("utf-8")).hexdigest()
            == data["coverage_flags_sha256"], "coverage flags changed after refresh")
    prior = WORK / "build/companion-prior-stage"
    prior_hash = data["prior_stage_inventory_sha256"]
    require(refresh_result["prior_stage_inventory_sha256"] == prior_hash,
            "retained prior clone stage binding differs")
    if prior_hash is not None:
        require(canonical_hash(inventory(prior)) == prior_hash,
                "retained prior clone stage changed")
    else:
        require(not prior.exists() and not prior.is_symlink(),
                "unexpected prior clone stage")
    verify_hash(plain_file(WORK, "Cargo.lock"), data["lock_sha256"])
    verify_hash(plain_file(WORK, "rust/sherpa-speech/Cargo.lock"),
                data["sherpa_lock_sha256"])
    metadata = {name: digest(plain_file(WORK, name)) for name in METADATA}
    require(metadata == data["normal_metadata_sha256"]
            and digest(plain_file(WORK, "debian/rules")) == data["normal_rules_sha256"],
            "normal package metadata differs from reviewed warm build")
    warm_bytes(data)

    # GNU make's documented --assume-old applies only to prerequisites whose
    # exact warm bytes were just verified. Pass the same options to recursive
    # Make because coverage-install-check invokes the normal DESTDIR staging
    # recipe. The targeted ABI test and three inventory/package checks still
    # execute normally; no workspace test suite is invoked.
    reuse = ("--assume-old=rust-build", "--assume-old=sherpa-build",
             "--assume-old=build/test_product_abi")
    recursive = "MAKE=/usr/bin/make " + " ".join(reuse)
    command = ["/usr/bin/make", "-j1", *reuse, recursive,
               "CARGO_TARGET_DIR=" + str(BUILD), "coverage-install-check"]
    with LOG.open("xb") as output:
        completed = subprocess.run(command, cwd=WORK, stdout=output,
                                   stderr=subprocess.STDOUT, check=False)
    receipt = {
        "kind": "companion-coverage-install-check",
        "exit_code": completed.returncode,
        "command": command,
        "warm_input_sha256": digest(warm_path),
        "validation_log_sha256": digest(LOG),
        "source_revision": data["source_revision"],
        "source_archive_sha256": data["source_archive_sha256"],
        "coverage_toolchain": data["coverage_toolchain"],
        "lock_sha256": data["lock_sha256"],
        "sherpa_lock_sha256": data["sherpa_lock_sha256"],
        "normal_metadata_sha256": metadata,
        "normal_rules_sha256": data["normal_rules_sha256"],
        "build_objects_sha256": data["build_objects_sha256"],
        "gate_pass": False,
    }
    if completed.returncode != 0:
        write_json(VALIDATION, receipt)
        raise SystemExit(completed.returncode)

    try:
        # A successful target alone is insufficient: recheck no warm bytes
        # changed; bind the exact resulting stage and compare every ELF.
        warm_bytes(data)
        verify_hash(plain_file(WORK, "Cargo.lock"), data["lock_sha256"])
        verify_hash(plain_file(WORK, "rust/sherpa-speech/Cargo.lock"),
                    data["sherpa_lock_sha256"])
        require(metadata == {name: digest(plain_file(WORK, name)) for name in METADATA}
                and digest(plain_file(WORK, "debian/rules")) == data["normal_rules_sha256"],
                "normal package metadata changed during targeted validation")
        bounded_stage()
        for name, staged, _ in OBJECTS:
            verify_hash(plain_file(STAGE, staged),
                        data["build_objects_sha256"]["release/" + name])
        receipt["stage_inventory_sha256"] = canonical_hash(inventory(STAGE))
    except (OSError, ValueError, KeyError) as error:
        # Preserve the actual target exit status, but never emit the success
        # schema expected by the exporter when post-validation evidence fails.
        receipt["kind"] = "companion-coverage-install-check-evidence-failed"
        receipt["evidence_error"] = type(error).__name__
        write_json(VALIDATION, receipt)
        raise
    write_json(VALIDATION, receipt)
    export_stage()
    from companion_transfer import seal
    seal()


if __name__ == "__main__":
    main()
