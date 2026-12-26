#!/bin/bash
# Separate, opt-in companion stage. The existing signed 41-case gate is not replaced.
# This entry point requires an independently reviewed authenticated disposable
# package driver. No package installation or service lifecycle occurs here.
set -euo pipefail
umask 077
[[ $# == 3 && $EUID == 0 && ${RPTADV_SIGNED_COMPANION:-} == 1 ]]
workspace=$1
cli=$2
profiles=$3
[[ $(cat /proc/1/comm) == systemd && $(ls -A /sys/class/net) == lo ]]
[[ $(readlink /proc/self/ns/net) != "${RPTADV_TEST_PARENT_NETNS:?}" ]]
for ns in net pid; do
    [[ $(readlink /proc/self/ns/"$ns") == "$(readlink /proc/1/ns/"$ns")" ]]
done
[[ ! -e /dev/kvm && ! -e /dev/snd && ! -e /dev/vda ]]
[[ -z ${LD_PRELOAD-} && -z ${LD_LIBRARY_PATH-} && -S /run/dbus/system_bus_socket ]]
[[ $(dpkg --print-architecture) == amd64 ]]
[[ $workspace == "$(pwd -P)" && -d build/stage ]]
[[ $cli == /usr/bin/rpt-advanced-cli && -x $cli && ! -L $cli ]]
[[ -x /usr/bin/rpt-advanced && ! -L /usr/bin/rpt-advanced ]]
[[ $profiles == /fixture/companion-profiles && -d $profiles && ! -L $profiles && -z $(ls -A "$profiles") ]]
[[ -x /fixture/api-entrypoint && -f /fixture/managed-fixture.service ]]
# Check already authenticated released companion archive state. The outer
# driver's authenticated manifest provenance remains mandatory.
archives=()
for cohort in /fixture/managed-signed /fixture/managed-media; do
    (cd "$cohort" && sha256sum ./*.deb | cmp - SHA256SUMS)
    archives+=("$cohort"/*.deb)
done
[[ ${#archives[@]} == 34 && -z $(dpkg --audit) ]]
declare -A released_names
for deb in "${archives[@]}"; do
    package=$(dpkg-deb -f "$deb" Package)
    version=$(dpkg-deb -f "$deb" Version)
    [[ ! -v released_names[$package] ]]
    released_names[$package]=$version
    [[ $(dpkg-query -W -f='${Status} ${Architecture} ${Version}' "$package") == "install ok installed amd64 $version" ]]
    [[ -z $(dpkg --verify "$package") ]]
done
[[ -r /usr/share/rpt-advanced/voices/amy-low/amy-low.sherpa.onnx ]]
# The ordinary cohort does not contain the management/store package. The
# reviewed driver must authenticate this exact package in its disposable guest.
management=/fixture/companion-management/rpt-advanced-management_0.1.0~alpha4-1_amd64.deb
[[ -f $management && ! -L $management ]]
printf '%s  %s\n' 328ee0396b7c96ca91b1ba69136ea98840be8438b3d9e780dcd721bbb8c2a04d "$management" | sha256sum --strict -c -
[[ $(dpkg-query -W -f='${Status} ${Architecture} ${Version}' rpt-advanced-management) == "install ok installed amd64 0.1.0~alpha4-1" ]]
[[ -z $(dpkg --verify rpt-advanced-management) && -x /usr/bin/rpt-advanced-store ]]
# Exact instrumented test packages need a reviewed separate manifest. If the
# package closure overlaps a released companion package, fail closed; the
# driver must first resolve/document that inventory boundary, not silently
# substitute a package and label it as an unchanged released companion.
[[ -f /fixture/companion-artifacts.json && ! -L /fixture/companion-artifacts.json ]]
[[ -d /fixture/companion-packages && ! -L /fixture/companion-packages ]]
shopt -s nullglob
candidate=(/fixture/companion-packages/*.deb)
(( ${#candidate[@]} > 0 ))
declare -A candidate_names
for deb in "${candidate[@]}"; do
    package=$(dpkg-deb -f "$deb" Package)
    version=$(dpkg-deb -f "$deb" Version)
    [[ ! -v released_names[$package] && ! -v candidate_names[$package] ]]
    candidate_names[$package]=$version
    [[ $(dpkg-query -W -f='${Status} ${Architecture} ${Version}' "$package") == "install ok installed amd64 $version" ]]
    [[ -z $(dpkg --verify "$package") ]]
done
[[ -v candidate_names[rpt-advanced] && -v candidate_names[rpt-advanced-cli] ]]
[[ -f tests/managed_station_fixture/companion_media.py ]]
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C.UTF-8
export RPTADV_TEST_OPERATOR_CLI="$cli"
exec /usr/bin/python3 -B tests/managed_station_fixture/companion_station.py "$workspace" /usr/bin/rpt-advanced "$profiles"
