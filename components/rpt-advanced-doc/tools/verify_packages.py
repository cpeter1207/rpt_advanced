"""Check the signed-reference AMD64 package set before reviewing offline usage."""
import hashlib
import subprocess
import sys
from pathlib import Path

from check import edition


def verify(directory):
    # Use only the named inputs. Never install packages or execute their scripts.
    for name, (version, arch, expected) in edition().items():
        path = directory / f"{name}.deb"
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"Missing regular package: {path}")
        with path.open("rb") as source:
            digest = hashlib.file_digest(source, "sha256").hexdigest()
        if digest != expected:
            raise ValueError(f"{name} does not match the signed reference for {version}")
        fields = subprocess.check_output(
            ["dpkg-deb", "--field", path, "Package", "Version", "Architecture"],
            text=True,
        ).splitlines()
        if dict(row.split(": ", 1) for row in fields) != {
            "Package": name, "Version": version, "Architecture": arch,
        }:
            raise ValueError(f"Unexpected Debian metadata for {name}")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("Usage: verify_packages.py DIRECTORY")
    try:
        verify(Path(sys.argv[1]).resolve(strict=True))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        raise SystemExit(str(error)) from error
