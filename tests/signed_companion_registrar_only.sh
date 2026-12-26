#!/bin/bash
# Separate signed ASL registrar-only coverage case. The old managed 41-case
# runner remains unchanged. This helper is called only *inside* the freshly
# authenticated companion sibling, already as the installed station account.
# The reviewed outer driver owns package verification/activation, binary
# provenance, namespace isolation and export of the resulting profile.
set -euo pipefail
umask 077
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
[[ $# == 0 && ${RPTADV_SIGNED_COMPANION:-} == 1 ]]
[[ $(cat /proc/1/comm) == systemd && $(uname -m) == x86_64 ]]
[[ $(dpkg --print-architecture) == amd64 && $(ls -A /sys/class/net) == lo ]]
[[ ! -e /dev/kvm && ! -e /dev/snd && ! -e /dev/vda ]]
[[ -z ${LD_PRELOAD-} && -z ${LD_LIBRARY_PATH-} ]]
station=$(id -u rpt-advanced)
[[ $station != 0 && $EUID == "$station" && $(id -un) == rpt-advanced ]]

# The outer driver seals these inputs before entering the service account.
# This checks the custody contract, not a substitute for its signed provenance.
readonly inputs=/fixture/registrar-inputs
readonly profiles=/fixture/registrar-profiles
readonly binary=$inputs/peer-support-test
readonly profdata=$inputs/llvm-profdata
readonly manifest=$inputs/SHA256SUMS
readonly source_parent=$inputs/parent-netns
readonly archive=$inputs/rpt-advanced-asl-gateway_0.1.0~alpha5-1_amd64.deb
readonly socket=/run/rpt-advanced-asl-register.sock
[[ -d /fixture && ! -L /fixture && $(stat -c %u /fixture) == 0 && ! -w /fixture ]]
[[ -d $inputs && ! -L $inputs && $(stat -c %u:%a "$inputs") == 0:755 ]]
for file in "$binary" "$profdata" "$manifest" "$source_parent" "$archive"; do
    [[ -f $file && ! -L $file && $(stat -c %u:%h "$file") == 0:1 && ! -w $file ]]
done
[[ -x $binary && -x $profdata ]]
# Only the two exact supplied executables are permitted in this manifest.
mapfile -t hashes <"$manifest"
[[ ${#hashes[@]} == 2 ]]
[[ ${hashes[0]} =~ ^[0-9a-f]{64}\ \ peer-support-test$ ]]
[[ ${hashes[1]} =~ ^[0-9a-f]{64}\ \ llvm-profdata$ ]]
(cd "$inputs" && sha256sum --strict -c SHA256SUMS)
parent=$(cat "$source_parent")
[[ $parent =~ ^net:\[[0-9]+\]$ && $(readlink /proc/self/ns/net) != "$parent" ]]
export RPTADV_TEST_PARENT_NETNS="$parent"

# Exact signed release archive and unchanged installed socket unit are
# independently checked again; no package or service action occurs here.
printf '%s  %s\n' 72ec1bb76072a1342f92ec21fdc40563c334fee62bcef03e496b0625fbb34ff4 "$archive" | sha256sum --strict -c -
[[ $(dpkg-query -W -f='${Status} ${Architecture} ${Version}' rpt-advanced-asl-gateway) == 'install ok installed amd64 0.1.0~alpha5-1' ]]
cmp /usr/lib/systemd/system/rpt-advanced-asl-register.socket \
    <(dpkg-deb --fsys-tarfile "$archive" | tar -xOf - ./usr/lib/systemd/system/rpt-advanced-asl-register.socket)
[[ -S $socket && ! -L $socket && $(stat -c %u:%a "$socket") == "$station:600" ]]
# Closed loopback destination only: the ignored test never expects registration
# success and no local TCP registrar or trust change is supplied.
ss -ltnH | awk '$4 ~ /:1$/ {exit 1}'

[[ -d $profiles && ! -L $profiles && $(stat -c %u:%a "$profiles") == "$station:700" ]]
[[ -z $(ls -A "$profiles") ]]
readonly test_name=allstarlink::registration::managed::installed_lifecycle_tests::installed_registrar_starts_and_retires_on_loopback
export RUST_TEST_THREADS=1
export LLVM_PROFILE_FILE="$profiles/registrar-installed-%p-%m.profraw"
"$binary" --ignored --exact "$test_name" --nocapture --test-threads=1 | tee "$profiles/result.log"
grep -Fx "test $test_name ... ok" "$profiles/result.log"
grep -Eq '^test result: ok\. 1 passed; 0 failed; 0 ignored;' "$profiles/result.log"

shopt -s nullglob
records=("$profiles"/registrar-installed-*.profraw)
(( ${#records[@]} > 0 ))
for record in "${records[@]}"; do
    [[ -s $record && -f $record && ! -L $record && $(stat -c %u:%h "$record") == "$station:1" ]]
    [[ ${record##*/} =~ ^registrar-installed-[0-9]+-[0-9]+_0\.profraw$ ]]
done
# Verify that the exact test executable is represented in these fresh profiles.
# The original .profraw files remain available for the outer driver's custody
# and candidate-bound coverage export; no general coverage gate is changed.
"$profdata" merge -sparse "${records[@]}" -o "$profiles/registrar.profdata"
build_id=$(readelf -n "$binary" | awk '/Build ID:/ {print $3}')
[[ $build_id =~ ^[0-9a-f]+$ ]]
"$profdata" show --binary-ids "$profiles/registrar.profdata" | grep -Fx "$build_id"
(cd "$inputs" && sha256sum --strict -c SHA256SUMS)
sha256sum "${records[@]}" "$profiles/result.log" "$profiles/registrar.profdata"
echo ASL_SIGNED_REGISTRAR_LIFECYCLE_PASS
