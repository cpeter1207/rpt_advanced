# SPDX-License-Identifier: GPL-2.0-or-later
"""Replay the controller first-store fixture on a staged or installed package."""

import argparse
import hashlib
import json
import os
import subprocess
import tempfile
from pathlib import Path

# Reused from rpt_advanced e5ee3bf9, tests/store_maintenance_client.py.
STORE = "31271e86-b1d8-490a-b576-008d69fa0428"


def check_first_store(run, root: Path) -> None:
    destination = root / "first-store"
    destination.mkdir(mode=0o700)
    result = run("init", str(destination), STORE, "old")
    assert result["activation"] == "pending"
    revision = result["revision"]
    original = (destination / "state.json").read_bytes()
    state = json.loads(original)
    assert state["store_uuid"] == STORE and state["desired"]["revision"] == revision
    assert state["activation"] == {"state": "pending", "target_revision": revision}
    assert state["publication_journal"] is None and state["last_known_good"] is None
    assert state["retained_recovery"] == []

    selected = run("inspect", str(destination), STORE)
    assert selected["state_sha256"] == hashlib.sha256(original).hexdigest()
    assert selected["desired_revision"] == revision
    assert selected["last_known_good_revision"] is None
    assert selected["working_sha256"] == state["clean_working_sha256"]
    assert selected["maintenance"]["status"] == "none"
    reference = state["desired"]
    manifest_path = destination / "manifests" / (reference["manifest"] + ".json")
    manifest_bytes = manifest_path.read_bytes()
    assert hashlib.sha256(manifest_bytes).hexdigest() == reference["sha256"]
    manifest = json.loads(manifest_bytes)
    site = manifest["site_uuid"]
    assert manifest["port_keys"] == {} and "private" not in manifest
    # Released Product seeds site sections from the installed defaults package.
    catalog = Path("/usr/share/rpt-advanced/factory-defaults-v1.json")
    defaults = json.loads(catalog.read_bytes())["site"]
    expected = {
        "radio",
        "rx-audio",
        "rx-signaling",
        "tx-audio",
        "tx-signaling",
        "peer-audio",
        "telemetry-settings",
    }.intersection(defaults)
    assert len(manifest["resources"]) == 1 + len(expected)
    for identity, entry in manifest["resources"].items():
        if identity != site:
            kind = entry["kind"]
            expected.remove(kind)
            assert entry["owner"] == site
            data = (destination / entry["object"]).read_bytes()
            assert hashlib.sha256(data).hexdigest() == entry["sha256"]
            parsed = json.loads(data)
            assert parsed["id"] == identity and parsed["kind"] == kind
            assert parsed["configuration"] == defaults[kind]
    assert not expected
    row = manifest["resources"][site]
    assert row["owner"] == site and row["kind"] == "metadata"
    immutable = (destination / row["object"]).read_bytes()
    assert hashlib.sha256(immutable).hexdigest() == row["sha256"]
    assert (destination / "working/site/metadata.json").read_bytes() == immutable
    envelope = json.loads(immutable)
    assert envelope["id"] == site and envelope["kind"] == "metadata"

    run("init", str(destination), STORE, "old", success=False)
    assert (destination / "state.json").read_bytes() == original
    empty = root / "missing-key"
    empty.mkdir(mode=0o700)
    run("init", str(empty), STORE, "absent", success=False)
    assert list(empty.iterdir()) == []


def check_owner(client, owner):
    """Use the same absolute command before and after the coordinated upgrade."""
    actual = subprocess.check_output(["dpkg-query", "-S", str(client)], text=True)
    assert actual.strip() == f"{owner}: {client}", actual


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    options = parser.add_mutually_exclusive_group()
    options.add_argument("--stage", type=Path)
    options.add_argument(
        "--owner",
        choices=("rpt-advanced", "rpt-advanced-management"),
        default="rpt-advanced-management",
    )
    args = parser.parse_args()
    client = (args.stage or Path("/")) / "usr/bin/rpt-advanced-store"
    if not args.stage:
        check_owner(client, args.owner)
    with tempfile.TemporaryDirectory(prefix="management-store-") as temporary:
        root = Path(temporary)
        keys = root / "keys"
        keys.mkdir(mode=0o700)
        key = keys / "rpt-advanced.aead.old"
        key.write_bytes(bytes([9]) * 32)
        key.chmod(0o400)
        environment = dict(os.environ, CREDENTIALS_DIRECTORY=str(keys))

        def run(*arguments: str, success: bool = True) -> dict:
            result = subprocess.run(
                [str(client), *arguments],
                env=environment,
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
            assert result.returncode == (0 if success else 1), arguments[0]
            value = json.loads(result.stdout)
            assert value["status"] == ("complete" if success else "failed")
            return value

        check_first_store(run, root)
        # Verify the new command through the installed Product descriptor too.
        backup = root / "copy"
        backup.mkdir(mode=0o700)
        captured = run("backup", str(root / "first-store"), STORE, str(backup))
        assert run("verify-restore", str(backup), STORE, "old") == captured
        missing = run("verify-restore", str(backup), STORE, "absent", success=False)
        assert missing["error"] == "secrets_unavailable"
    print(f"First-store and verify-restore checks passed through {client}")


if __name__ == "__main__":
    main()
