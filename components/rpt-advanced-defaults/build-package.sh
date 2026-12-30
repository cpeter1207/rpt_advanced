#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-or-later
set -euo pipefail
cd "$(dirname "$0")"
version=${1:?Debian version required}
out=${2:?Output directory required}
dpkg --validate-version "$version"
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(~[a-zA-Z0-9.]+)?-[0-9]+$ ]]
python3 -B validate.py defaults/factory-defaults-v1.json
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
chmod 0755 "$stage"
install -d "$stage/DEBIAN" "$out"
cat > "$stage/DEBIAN/control" <<CONTROL
Package: rpt-advanced-defaults
Version: $version
Architecture: all
Multi-Arch: foreign
Maintainer: Chris Peterson <cpeter1207@users.noreply.github.com>
Section: hamradio
Priority: optional
Description: shipped setup defaults for RPT Advanced
 Portable first-install, reset, and new-member presets. This package
 does not own or modify site configuration.
CONTROL
install -D -m 0644 defaults/factory-defaults-v1.json "$stage/usr/share/rpt-advanced/factory-defaults-v1.json"
install -D -m 0644 copyright "$stage/usr/share/doc/rpt-advanced-defaults/copyright"
dpkg-deb --root-owner-group --build "$stage" "$out/rpt-advanced-defaults_${version}_all.deb"
