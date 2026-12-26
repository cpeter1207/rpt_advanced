#!/bin/bash
# Registrar-only handoff in the authenticated ordinary signed sibling.
# The separate reviewed outer driver MUST provision and authenticate the
# candidate/test executable and toolchain, signed archive cohort, namespace,
# actual installed account, active stock ASL socket, and fresh profile directory.
# This wrapper neither installs anything nor starts/stops nor changes any unit.
set -euo pipefail
umask 077
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
[[ $# == 0 && $EUID == 0 && ${RPTADV_SIGNED_COMPANION:-} == 1 ]]
[[ $(cat /proc/1/comm) == systemd && $(uname -m) == x86_64 ]]
[[ $(dpkg --print-architecture) == amd64 && $(ls -A /sys/class/net) == lo ]]
[[ ! -e /dev/kvm && ! -e /dev/snd && ! -e /dev/vda ]]
[[ -z ${LD_PRELOAD-} && -z ${LD_LIBRARY_PATH-} ]]

readonly root=/fixture
readonly workspace=/workspace/controller
readonly packages=$root/managed-signed
readonly inputs=$root/registrar-inputs
readonly profiles=$root/registrar-profiles
readonly result=$root/registrar-receipt
readonly helper=$workspace/tests/signed_companion_registrar_only.sh
readonly archive=$inputs/rpt-advanced-asl-gateway_0.1.0~alpha5-1_amd64.deb
readonly unit=rpt-advanced-asl-register
readonly socket=/run/$unit.sock
[[ $(pwd -P) == "$workspace" ]]
for directory in "$root" "$workspace" "$packages" "$inputs"; do
    [[ -d $directory && ! -L $directory && $(stat -c %u "$directory") == 0 ]]
    mode=$(stat -c %a "$directory")
    (( (8#$mode & 022) == 0 ))
done
for file in "$root/outer-net" "$root/outer-pid" "$inputs/parent-netns" "$helper"; do
    [[ -f $file && ! -L $file && $(stat -c %u "$file") == 0 ]]
    mode=$(stat -c %a "$file")
    (( (8#$mode & 022) == 0 ))
done
for ns in net pid; do
    current=$(readlink "/proc/self/ns/$ns")
    [[ $current == "$(readlink "/proc/1/ns/$ns")" ]]
    [[ $current != "$(cat "$root/outer-$ns")" ]]
done
cmp "$root/outer-net" "$inputs/parent-netns"

# Re-use the exact already authenticated ordinary signed cohort manifest.
# Only the ordinary ASL dependency subset must be installed for this case;
# no newer media package or changes to the old full runner are required.
printf '%s  %s\n' 952676e246acbbff189dc8e8844d768240f8ac8815f0907fff022b2cc031a3fb "$packages/SHA256SUMS" | sha256sum --strict -c -
(cd "$packages" && sha256sum --strict -c SHA256SUMS)
shopt -s nullglob
dependencies=("$packages"/rpt-advanced-asl-gateway_*.deb
    "$packages"/librptadv-iax2-client2_*.deb
    "$packages"/librptadv-jitter-adapter1_*.deb
    "$packages"/librptadv-codec-*.deb
    "$packages"/librptadv-gateway-pcm1_*.deb)
(( ${#dependencies[@]} == 14 ))
for deb in "${dependencies[@]}"; do
    package=$(dpkg-deb -f "$deb" Package)
    version=$(dpkg-deb -f "$deb" Version)
    [[ $(dpkg-query -W -f='${Status} ${Architecture} ${Version}' "$package") == "install ok installed amd64 $version" ]]
    [[ -z $(dpkg --verify "$package") ]]
done
[[ -z $(dpkg --audit) ]]
cmp "$archive" "$packages/rpt-advanced-asl-gateway_0.1.0~alpha5-1_amd64.deb"
for path in "/usr/lib/systemd/system/$unit.socket" \
    "/usr/lib/systemd/system/$unit@.service" /usr/libexec/rpt-advanced-asl-gateway; do
    [[ -f $path && ! -L $path ]]
    cmp "$path" <(dpkg-deb --fsys-tarfile "$archive" | tar -xOf - ".$path")
done
[[ $(systemctl show -p FragmentPath --value "$unit.socket") == "/usr/lib/systemd/system/$unit.socket" ]]
[[ $(systemctl show -p FragmentPath --value "$unit@ordinary-check.service") == "/usr/lib/systemd/system/$unit@.service" ]]
[[ -z $(systemctl show -p DropInPaths --value "$unit.socket") ]]
[[ -z $(systemctl show -p DropInPaths --value "$unit@ordinary-check.service") ]]
[[ $(systemctl show -p Accept --value "$unit.socket") == yes ]]
[[ $(systemctl show -p Type --value "$unit@ordinary-check.service") == notify ]]
[[ $(systemctl show -p DynamicUser --value "$unit@ordinary-check.service") == yes ]]
systemctl is-active --quiet "$unit.socket"

station=$(id -u rpt-advanced)
group=$(id -g rpt-advanced)
api=$(id -u rpt-advanced-api)
[[ $station != 0 && $station != 65534 && $station != "$api" ]]
[[ -S $socket && ! -L $socket && $(stat -c %u:%a "$socket") == "$station:600" ]]
ss -xlpnH | awk -v expected="$socket" '$5 == expected {count++; if ($0 ~ /"systemd",pid=1,/) owned++} END {exit !(count == 1 && owned == 1)}'
[[ -d $profiles && ! -L $profiles && $(stat -c %u:%a "$profiles") == "$station:700" ]]
[[ -z $(ls -A "$profiles") && ! -e $result && ! -L $result ]]

# Use the ordinary service account, never root or an emulated identity.
# The approved guest driver already established all paths and permissions.
# No account, group, service or trust configuration is changed.
timeout 30s setpriv --reuid="$station" --regid="$group" --clear-groups --no-new-privs \
    env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C \
    RPTADV_SIGNED_COMPANION=1 /bin/bash "$helper"

records=("$profiles"/registrar-installed-*.profraw)
(( ${#records[@]} > 0 ))
for record in "${records[@]}" "$profiles/result.log" "$profiles/registrar.profdata"; do
    [[ -s $record && -f $record && ! -L $record && $(stat -c %u:%h "$record") == "$station:1" ]]
done
grep -Fx 'test allstarlink::registration::managed::installed_lifecycle_tests::installed_registrar_starts_and_retires_on_loopback ... ok' "$profiles/result.log"
grep -Eq '^test result: ok\. 1 passed; 0 failed; 0 ignored;' "$profiles/result.log"
# Export remains the authenticated outer driver's responsibility. Bind the
# exact executable, helper, fresh profiles and evidence in an explicit receipt.
(
    set -o noclobber
    {
        echo ASL_SIGNED_REGISTRAR_LIFECYCLE_PASS
        sha256sum "$inputs/peer-support-test" "$inputs/llvm-profdata" "$helper" \
            "${records[@]}" "$profiles/result.log" "$profiles/registrar.profdata"
    } >"$result"
)
cat "$result"
