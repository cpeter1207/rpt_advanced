#!/usr/bin/env bash
# Inside an already isolated, disposable real-systemd guest.
# TEST is the Cargo-native executable; inputs list includes its and verifier's hashes.
set -euo pipefail
if [[ $# != 6 ]]; then
    echo "usage: $0 EXPECTED_ARCH TEST MODE INPUT_DIRECTORY COMPILED_WORKSPACE PROFILE_DIRECTORY" >&2
    exit 2
fi
architecture=$1
test_elf=$2
mode=$3
input=$4
workspace=$5
profiles=$6
[[ $architecture == amd64 || $architecture == arm64 ]]
[[ $mode == coverage || $mode == native ]]
[[ $mode == native || $architecture == amd64 ]]
test "$(id -u)" = 0
test "$(cat /proc/1/comm)" = systemd
test "$(dpkg --print-architecture)" = "$architecture"
test "$(ls /sys/class/net)" = lo
test -f "$test_elf"
test -f "$workspace/tests/sip_digest_fixture.py"
test -d "$workspace/rust/standalone"
cd "$input"
sha256sum --strict -c phone-inputs.sha256
printf '#!/bin/sh\nexit 101\n' > /usr/sbin/policy-rc.d
chmod +x /usr/sbin/policy-rc.d
dpkg -i "$input"/phone-deb-*.deb
for pkg in rpt-advanced-phone-gateway librptadv-sip-adapter2; do
    test -z "$(dpkg --verify "$pkg")"
    test "$(dpkg-query -W -f='${db:Status-Abbrev}' "$pkg")" = 'ii '
    test "$(dpkg-query -W -f='${Architecture}' "$pkg")" = "$architecture"
done
systemctl daemon-reload
systemctl start rpt-advanced-phone-gateway.socket
trap 'systemctl stop rpt-advanced-phone-gateway.socket' EXIT
systemctl is-active --quiet rpt-advanced-phone-gateway.socket
test "$(stat -c %u:%a /run/rpt-advanced-phone-gateway.sock)" = "$(id -u rpt-advanced):600"
ss -xlpn | grep '/run/rpt-advanced-phone-gateway.sock' | grep 'pid=1,'
if [[ $mode == coverage ]]; then
    mkdir -m 0700 "$profiles"
    chown rpt-advanced "$profiles"
fi
chmod 0755 "$test_elf"
mapfile -t names <"$input/phone-cases"
[[ ${#names[@]} == 2 && ${names[0]} != "${names[1]}" ]]
for name in "${names[@]}"; do
    [[ $name =~ ^runtime::tests::[a-z_]+$ ]]
done
status=0
for case_name in "${names[@]}"; do
    name=${case_name##*::}
    spec=()
    if [[ $mode == coverage ]]; then
        spec+=("LLVM_PROFILE_FILE=$profiles/phone-managed-$name-%p-%m.profraw")
    fi
    runuser -u rpt-advanced -- env "${spec[@]}" "$test_elf"         "$case_name" --exact --nocapture || status=1
done
if ((status)); then
    journalctl --no-pager -q -b -u 'rpt-advanced-phone-gateway@*' || true
    exit "$status"
fi
if [[ $mode == coverage ]]; then
    for case_name in "${names[@]}"; do
        name=${case_name##*::}
        set -- "$profiles"/phone-managed-"$name"-*.profraw
        [[ $# == 1 && -s $1 ]]
        cp -- "$1" "$input/"
    done
fi
echo PHONE_EXACT_SYSTEMD_BOTH_PASS
