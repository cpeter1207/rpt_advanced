#!/usr/bin/env bash
# Exercise package ownership and edition changes in an isolated dpkg root.
set -euo pipefail
cd "$(dirname "$0")/.."
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
root=$scratch/root
mkdir -p "$root/var/lib/dpkg/updates"
touch "$root/var/lib/dpkg/status"
for version in 1.0.0-1 1.0.1-1; do
    bash build-package.sh "$version" "$scratch"
done
manual=usr/share/doc/rpt-advanced-doc/index.html
for version in 1.0.0-1 1.0.1-1 1.0.0-1; do
    archive=$scratch/rpt-advanced-doc_${version}_all.deb
    # Debian slim excludes documentation in its global dpkg configuration.
    dpkg --root="$root" --path-include="/usr/share/doc/rpt-advanced-doc/*" \
        --path-include="/usr/share/man/*/rpt*" -i "$archive"
    test "$(dpkg-query --admindir="$root/var/lib/dpkg" -W -f='${Version}' rpt-advanced-doc)" = "$version"
    dpkg-deb --fsys-tarfile "$archive" | tar -xO "./$manual" | cmp - "$root/$manual"
done
dpkg --root="$root" -r rpt-advanced-doc
test ! -e "$root/$manual"
