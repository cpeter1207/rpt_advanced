#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Rebuild from the corresponding source archive, then inspect the real .deb.
set -eu
export LC_ALL=C
name=rpt-advanced-management
version=$(dpkg-parsechangelog -S Version)
release=$(printf '%s' "${version%-*}" | tr '~' '-')
test "${PACKAGE_VERSION:-$release}" = "$release"
test "$(dpkg-parsechangelog -S Source)" = "$name"
arch=$(dpkg --print-architecture)
tree="$name-$release"
mkdir -p build/debian-source
work=$(mktemp -d "$PWD/build/package.XXXXXX")
trap 'rm -rf -- "$work"' EXIT

# Like rpt_advanced's dist target, use an explicit source allowlist. The
# private design, Git history and local credentials stay out of release assets.
{
    printf '%s\n' COPYING Cargo.toml Cargo.lock rust-toolchain.toml Makefile \
        containers/quality.Dockerfile debian/changelog debian/control debian/copyright \
        debian/rules debian/rpt-advanced-management.postinst debian/source/format rust/store-maintenance/build.rs \
        rust/store-maintenance/Cargo.toml tests/prepare.sh tests/package.sh \
        tests/installed.py tests/overlay-upgrade.sh tests/management_nginx.py tests/https-pki.sh \
        tests/export_rust_coverage.py tests/production_coverage.py tests/test_coverage_export.py
    find src rust/store-maintenance/src rust/store-maintenance/tests tests \
        -type f -name '*.rs'
    find packaging/root/usr/lib/systemd/system -type f \
        \( -name '*.service' -o -name '*.timer' -o -name '*.socket' -o -name '*.conf' \)
    find packaging/root/usr/lib/tmpfiles.d packaging/root/usr/lib/sysusers.d \
        packaging/root/usr/share/rpt-advanced-management/nginx -type f -name '*.conf'
} >"$work/files"
sort -u "$work/files" >"$work/manifest"
while IFS= read -r file; do
    test -f "$file" && test ! -L "$file" || exit 1
done <"$work/manifest"
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner \
    --transform="s,^,$tree/," --verbatim-files-from --no-recursion \
    -czf "$work/$tree.tar.gz" -T "$work/manifest"
tar -xzf "$work/$tree.tar.gz" -C "$work"
(
    cd "$work/$tree"
    # The native platform run already exercised the locked workspace.
    DEB_BUILD_OPTIONS="${DEB_BUILD_OPTIONS:-} nocheck" dpkg-buildpackage -us -uc -b
)
deb="$work/${name}_${version}_${arch}.deb"
stage="$work/stage"
dpkg-deb --raw-extract "$deb" "$stage"
test "$(dpkg-deb --field "$deb" Package)" = "$name"
test "$(dpkg-deb --field "$deb" Architecture)" = "$arch"
test "$(dpkg-deb --field "$deb" Version)" = "$version"
for field in Breaks Replaces; do
    test "$(dpkg-deb --field "$deb" "$field")" = 'rpt-advanced (<< 0.1.0~alpha30-1)'
done
depends=$(dpkg-deb --field "$deb" Depends)
# The controller depends on this package. A reverse dependency would form
# a cycle and prevent standalone offline use of the tool with Product.
case $depends in *"rpt-advanced ("*) exit 1 ;; esac
for dependency in 'rpt-advanced-cli (>= 0.1.0~alpha29-1)' \
    'librptadv-product3 (>= 0.1.0~alpha29-1)' 'librptadvschedule1 (>= 0.1.0~alpha3-1)' \
    nfs-common cifs-utils fuse3 rclone; do
    printf '%s\n' "$depends" | grep -Fq "$dependency"
done
test -x "$stage/usr/bin/rpt-advanced-store"
test -x "$stage/usr/bin/$name"
readelf -d "$stage/usr/bin/$name" | grep -F 'Shared library: [librptadvschedule.so.1]'
if "$stage/usr/bin/$name" >"$work/stdout" 2>"$work/stderr"; then
    exit 1
else
    test "$?" = 1
fi
test ! -s "$work/stdout"
grep -Fxq 'management: usage' "$work/stderr"
for unit in "$name.service" "$name-job.socket" "$name-job@.service" "$name-tick.timer" \
    "$name-tick.service" "$name-offline.service" "$name-finish.service" \
    "$name-destination.service" rpt-advanced.service.d/management.conf; do
    test -f "$stage/usr/lib/systemd/system/$unit"
done
test -f "$stage/usr/lib/sysusers.d/$name.conf"
test -f "$stage/usr/lib/tmpfiles.d/$name.conf"
# A first install on an already running image cannot wait for the next boot.
# Create the service UID before tmpfiles assigns ownership of protected state.
setup=$(awk -v profile="$name.conf" '
    $1 == "systemd-sysusers" || $1 == "systemd-tmpfiles" {
        for (i = 2; i <= NF; ++i) if ($i == profile) print $1
    }' "$stage/DEBIAN/postinst" | xargs)
test "$setup" = "systemd-sysusers systemd-tmpfiles"
test -f "$stage/usr/share/$name/nginx/server.conf"
test -f "$stage/usr/share/$name/nginx/http.conf"
# Every unit, drop-in and nginx policy must retain its reviewed contents.
while IFS= read -r file; do
    case $file in
        packaging/root/*) cmp "$file" "$stage/${file#packaging/root/}" ;;
    esac
done <"$work/manifest"
# A management self-upgrade must never restart the worker that admitted it.
test ! -f "$stage/DEBIAN/preinst"
if [ "$(id -u)" = 0 ]; then sh tests/overlay-upgrade.sh "$stage/DEBIAN/postinst"; fi
calls=$(sed -n '/deb-systemd-invoke/{s/>.*//;p;}' "$stage/DEBIAN/postinst" | xargs)
test "$calls" = "deb-systemd-invoke try-restart $name.service"
python3 "$work/$tree/tests/installed.py" --stage "$stage"
# Publish only artifacts from this validated native build.
mv "$work"/*.deb build/debian-source/
mv "$work/$tree.tar.gz" build/
printf 'Verified %s %s on %s\n' "$name" "$version" "$arch"
