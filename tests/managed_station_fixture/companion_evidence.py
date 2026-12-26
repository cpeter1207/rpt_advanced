"""Evidence-only helpers for a separately reviewed installed companion stage.

This module does not build, package, install, start, stop, or configure anything.
A reviewed outer driver must authenticate its package manifest, establish the
exact candidate's complete object inventory, and independently witness clean
service retirement and functional case results. These checks are not the
ordinary signed release gate and cannot substitute for that gate.
"""
import hashlib
import os
import re
import stat
from dataclasses import dataclass
from pathlib import Path


def require(condition, message):
    if not condition:
        raise ValueError(message)


def plain_file(root, relative):
    root = Path(root)
    relative = Path(relative)
    require(root.is_absolute() and root.resolve(strict=True) == root,
            "expected canonical artifact root")
    require(not relative.is_absolute() and ".." not in relative.parts,
            "expected relative artifact inventory path")
    result = root / relative
    require(result.resolve(strict=True) == result and result.is_file(),
            "expected regular artifact file without symbolic links")
    return result


def digest(path):
    with Path(path).open("rb") as source:
        value = hashlib.sha256()
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            value.update(chunk)
    return value.hexdigest()


def verify_hash(path, expected):
    require(isinstance(expected, str) and re.fullmatch(r"[0-9a-f]{64}", expected),
            "expected SHA256 in reviewed inventory")
    actual = digest(path)
    require(actual == expected, f"artifact bytes differ: {path}")
    return actual


def verify_artifacts(manifest, source_root, build_root, stage_root,
                     package_root, installed_root):
    """Verify reviewed exact-source test package inventory, without installing.

    The manifest must be authenticated by the caller. Its complete package and
    coverage-bearing object inventories are separately reviewed; this helper
    proves the listed bytes, not the authenticity/completeness of that input.
    The exact build objects are from the branch-instrumented coverage workspace;
    stage_root is the existing coverage-install-check inventory. Packaging that
    changes an object's bytes (including stripping) fails closed here.
    """
    require(manifest["kind"] == "companion-test-only",
            "not an explicitly separate test artifact")
    require(re.fullmatch(r"[0-9a-f]{40}", manifest["source_revision"])
            and bool(manifest["coverage_toolchain"]), "missing candidate identity")
    verify_hash(plain_file(source_root, "Cargo.lock"), manifest["lock_sha256"])
    unit_expected = manifest["station_unit_sha256"]
    verify_hash(plain_file(source_root, "debian/rpt-advanced.service"),
                unit_expected)
    verify_hash(plain_file(installed_root,
                           "usr/lib/systemd/system/rpt-advanced.service"),
                unit_expected)

    package_root = Path(package_root)
    packages = manifest["packages"]
    require(isinstance(packages, dict) and bool(packages), "no test package inventory")
    require(all(Path(name).name == name and name.endswith(".deb")
                for name in packages), "invalid package inventory name")
    require({p.name for p in package_root.glob("*.deb")} == set(packages),
            "test package inventory differs")
    for name, expected in packages.items():
        verify_hash(plain_file(package_root, name), expected)

    objects = manifest["objects"]
    require(isinstance(objects, list) and bool(objects), "no coverage-bearing inventory")
    for label in ("build", "stage", "installed"):
        require(len({item[label] for item in objects}) == len(objects),
                f"duplicate {label} object")
    for item in objects:
        expected = item["sha256"]
        for root, label in ((build_root, "build"), (stage_root, "stage"),
                            (installed_root, "installed")):
            path = plain_file(root, item[label])
            with path.open("rb") as stream:
                require(stream.read(4) == b"\x7fELF", f"not an ELF object: {path}")
            verify_hash(path, expected)
    return {
        "kind": "companion_artifact_byte_checks_only",
        "source_revision": manifest["source_revision"],
        "coverage_toolchain": manifest["coverage_toolchain"],
        "package_count": len(packages),
        "object_count": len(objects),
        "station_unit_sha256": unit_expected,
        "gate_pass": False,
    }


@dataclass(frozen=True)
class CoverageWindow:
    directory: Path
    case: str
    device: int
    inode: int

    @classmethod
    def open(cls, directory, case):
        """Record an already existing, empty, approved writable case directory.

        This returns a coverage-only environment value for the reviewed service
        launcher; it changes no unit, ownership, permissions, or service state.
        """
        directory = Path(directory)
        require(directory.is_absolute() and directory.resolve(strict=True) == directory,
                "noncanonical profile directory")
        require(re.fullmatch(r"[a-z0-9][a-z0-9-]*", case), "invalid case name")
        current = directory.stat()
        require(stat.S_ISDIR(current.st_mode) and not any(directory.iterdir()),
                "case profile directory must already exist and be empty")
        return cls(directory, case, current.st_dev, current.st_ino)

    @property
    def llvm_profile_file(self):
        return str(self.directory / f"{self.case}-%p-%m.profraw")

    def record(self):
        """Inventory fresh raw evidence after externally witnessed retirement.

        This does not witness clean retirement, verify LLVM object association,
        merge profiles, or assert that any functional case passed. The collector
        is deliberately separate from the ordinary signed gate.
        """
        current = self.directory.stat()
        require(self.directory.resolve(strict=True) == self.directory
                and (current.st_dev, current.st_ino) == (self.device, self.inode),
                "profile directory replaced")
        result = []
        for path in sorted(self.directory.iterdir()):
            name = path.name
            require(name.startswith(self.case + "-") and name.endswith(".profraw")
                    and path.resolve(strict=True) == path
                    and stat.S_ISREG(path.lstat().st_mode),
                    "unexpected case profile entry")
            size = path.stat().st_size
            require(size > 0, "empty raw profile")
            result.append({"name": name, "bytes": size, "sha256": digest(path)})
        require(bool(result), "no fresh raw profiles")
        return {
            "kind": "companion_raw_profile_inventory_only",
            "case": self.case,
            "profiles": result,
            "gate_pass": False,
        }



def verify_network_hub_receipts(lines):
    """Validate the separately reviewed media scenario's software-only records.

    The caller must establish that these are actual captured results of the
    authenticated companion scenario (not manually generated text) and must
    independently witness normal clean service retirement. This parser checks
    exact case inventory, terminal duration evidence, and the retirement
    record, but cannot witness physical waveform, PTT, or service execution.
    """
    prefix = "COMPANION_MEDIA_"
    records = [line.strip() for line in lines if line.startswith(prefix)]
    kinds = ("FILE", "UPLOAD", "SPEECH")
    require(len(records) == 4
            and records[-1] == "COMPANION_MEDIA_NETWORK_HUB_RETIRE_PASS",
            "incomplete or duplicate Network Hub receipt inventory")
    result = []
    for kind, line in zip(kinds, records[:3]):
        pattern = (
            rf"COMPANION_MEDIA_{kind}_NETWORK_HUB_PASS "
            r"event=(\S+) generation=(\S+) "
            r"software_samples=([0-9]+) elapsed_seconds=([0-9]+\.[0-9]{3})"
        )
        match = re.fullmatch(pattern, line)
        require(match is not None, f"malformed or out-of-order {kind} receipt")
        event, generation, raw_samples, raw_elapsed = match.groups()
        samples, elapsed = int(raw_samples), float(raw_elapsed)
        if kind in ("FILE", "UPLOAD"):
            require(abs(samples - 19200) <= 1920, f"{kind} software sample range")
        else:
            require(4800 <= samples <= 720000, "SPEECH software sample range")
        # The scenario prints elapsed rounded to milliseconds.
        require(elapsed + 0.001 >= max(0.0, samples / 48000 - 0.20),
                f"{kind} duration advanced faster than real time")
        result.append({
            "case": kind.lower(), "event": event, "generation": generation,
            "software_samples": samples, "elapsed_seconds": elapsed,
        })
    require(len({item["event"] for item in result}) == len(kinds),
            "duplicate announcement event")
    return {
        "kind": "companion_network_hub_software_receipt_inventory_only",
        "cases": result,
        "retirement_record_present": True,
        "physical_waveform_witnessed": False,
        "ptt_witnessed": False,
        "gate_pass": False,
    }
