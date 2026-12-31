#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-or-later
set -euo pipefail
if (( EUID != 0 )); then
    exec unshare --user --map-root-user bash "$0" "$@"
fi
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
catalog=usr/share/rpt-advanced/factory-defaults-v1.json
version=1.0.0-1
if [[ -n ${QUALIFIED_DEB:-} ]]; then
    package=$QUALIFIED_DEB
    version=$(cat VERSION)
else
    bash build-package.sh "$version" "$work"
    package="$work/rpt-advanced-defaults_${version}_all.deb"
fi
test "$(dpkg-deb -f "$package" Package)" = rpt-advanced-defaults
test "$(dpkg-deb -f "$package" Architecture)" = all
test "$(dpkg-deb -f "$package" Version)" = "$version"
test "$(dpkg-deb --fsys-tarfile "$package" | tar -tvf - ./ | sed -n '1{s/ .*//;p}')" = drwxr-xr-x
mkdir -p "$work/root/var/lib/dpkg" "$work/root/var/lib/rpt-advanced"
: > "$work/root/var/lib/dpkg/status"
printf 'site data must be preserved\n' > "$work/root/var/lib/rpt-advanced/operator-data"
dpkg_safe() {
    dpkg --root="$work/root" --log="$work/dpkg.log" --force-bad-path "$@"
}
assert_site() {
    grep -qx 'site data must be preserved' "$work/root/var/lib/rpt-advanced/operator-data"
}
install_and_check() {
    dpkg_safe -i "$1"
    cmp "$2" "$work/root/$catalog"
    assert_site
}
install_and_check "$package" defaults/factory-defaults-v1.json
cp -R defaults build-package.sh validate.py copyright "$work/"
python3 - "$work/defaults/factory-defaults-v1.json" <<'PY'
import json
import sys
from pathlib import Path

path = Path(sys.argv[1])
doc = json.loads(path.read_text(encoding="utf-8"))
doc["new_identifier_interval_ms"] = 240_000
path.write_text(json.dumps(doc), encoding="utf-8")
PY
next_version="${version%-*}-$(( ${version##*-} + 1 ))"
(cd "$work" && bash build-package.sh "$next_version" "$work")
new_package="$work/rpt-advanced-defaults_${next_version}_all.deb"
install_and_check "$new_package" "$work/defaults/factory-defaults-v1.json"
dpkg_safe --purge rpt-advanced-defaults
test ! -e "$work/root/$catalog"
assert_site
install_and_check "$new_package" "$work/defaults/factory-defaults-v1.json"
