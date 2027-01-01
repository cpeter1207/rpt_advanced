#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Exercise the migration from the built maintainer script in a temporary root.
set -eu
postinst=$1
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
export DPKG_ROOT="$work/card"
mkdir -p "$DPKG_ROOT"/etc/apt/sources.list.d "$DPKG_ROOT"/etc/ssh "$DPKG_ROOT"/var/lib/dpkg \
    "$DPKG_ROOT"/usr/local/share/doc/rpt-advanced-image "$DPKG_ROOT"/usr/local/libexec/rpt-advanced-image
touch "$DPKG_ROOT/usr/local/libexec/rpt-advanced-image/provision.py"
echo custom >"$DPKG_ROOT/etc/nftables.conf"
echo untouched >"$DPKG_ROOT/etc/other"
ln -s "$work/external" "$DPKG_ROOT/etc/systemd"
mkdir -p "$work/external/system"
printf 'root root 755 /etc/ssh\n' >"$DPKG_ROOT/var/lib/dpkg/statoverride"
sed '/^# Automatically added by /,$d' "$postinst" >"$work/repair"
grep -q '^OVERLAY$' "$work/repair"
chown -R 1001:1001 "$DPKG_ROOT" "$work/external"
chown 1002:1002 "$DPKG_ROOT/etc/apt/sources.list.d"
owner() { stat -c '%u:%g' -- "$DPKG_ROOT$1"; }
sh "$work/repair" configure '0.1.0~alpha7-1'
test "$(owner /)" = 1001:1001
touch "$DPKG_ROOT/usr/local/share/doc/rpt-advanced-image/packages.json"
sh "$work/repair" configure '0.1.0~alpha7-1'
test "$(owner /)" = 0:0
test "$(owner /etc/apt)" = 0:0
test "$(owner /etc/apt/sources.list.d)" = 1002:1002
for entry in /etc/nftables.conf /etc/other /etc/ssh /etc/systemd; do
    test "$(owner "$entry")" = 1001:1001
done
test "$(stat -c %u:%g "$work/external/system")" = 1001:1001
test "$(cat "$DPKG_ROOT/etc/nftables.conf")" = custom
sh "$work/repair" configure '0.1.0~alpha8-1'
test "$(owner /)" = 0:0
