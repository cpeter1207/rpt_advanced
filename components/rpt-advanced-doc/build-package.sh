#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-or-later
set -euo pipefail
cd "$(dirname "$0")"
version=${1:?Debian version required}
out=${2:?Output directory required}
dpkg --validate-version "$version"
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(~[a-zA-Z0-9.]+)?-[0-9]+$ ]]
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-1797897600}
umask 022
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
chmod 0755 "$stage"
install -d "$stage/DEBIAN" "$out"
cat > "$stage/DEBIAN/control" <<CONTROL
Package: rpt-advanced-doc
Version: $version
Architecture: all
Multi-Arch: foreign
Maintainer: Chris Peterson <cpeter1207@users.noreply.github.com>
Section: doc
Priority: optional
Suggests: man-db
Description: offline operator manual and reference pages for RPT Advanced
 Standalone setup, station operation, linking, appliance recovery and
 command references. The HTML manual also works on a separate workstation.
CONTROL
python3 -B tools/render.py "$stage" "$version"
python3 -B tools/check.py "$stage/usr/share/doc/rpt-advanced-doc"
install -D -m 0644 copyright "$stage/usr/share/doc/rpt-advanced-doc/copyright"
dpkg-deb --root-owner-group --build "$stage" "$out/rpt-advanced-doc_${version}_all.deb"
