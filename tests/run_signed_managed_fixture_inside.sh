#!/bin/bash
# Run the ordinary station cases alongside the actual signed socket listeners.
set -euo pipefail
umask 022
[[ $# == 7 && $EUID == 0 && $(cat /proc/1/comm) == systemd ]]
arch=$1 mode=$2 workspace=$3 reviewer=$4 cli=$5 packages=$6 profiles=$7
case "$arch:$mode" in amd64:coverage|amd64:native|arm64:native) ;; *) exit 2 ;; esac
[[ $arch == "$(dpkg --print-architecture)" && $(ls -A /sys/class/net) == lo ]]
[[ $(readlink /proc/self/ns/net) != "${RPTADV_TEST_PARENT_NETNS:?}" ]]
for ns in net pid; do
    [[ $(readlink /proc/self/ns/"$ns") == "$(readlink /proc/1/ns/"$ns")" ]]
done
[[ ! -e /dev/kvm && ! -e /dev/snd && ! -e /dev/vda && ! -e /usr/bin/rpt-advanced ]]
[[ -z ${LD_PRELOAD-} && -z ${LD_LIBRARY_PATH-} && -S /run/dbus/system_bus_socket ]]
[[ $workspace == "$(pwd -P)" && -x build/rpt-advanced ]]
[[ $reviewer == /fixture/reviewer && $cli == /fixture/rpt-advanced-cli ]]
[[ $packages == /fixture/managed-signed && $profiles == /fixture/profiles ]]
[[ -x $reviewer && -x $cli && -d $profiles && ! -L $profiles && -z $(ls -A "$profiles") ]]
[[ -x /fixture/api-entrypoint && -f /fixture/managed-fixture.service ]]
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C.UTF-8 DEBIAN_FRONTEND=noninteractive
multiarch=$(dpkg-architecture -qDEB_HOST_MULTIARCH)
sdk=/fixture/sdk/usr/lib/$multiarch
# Resolve the API from the signed SDK without passing build paths to PID 1.
LD_LIBRARY_PATH="$sdk" /fixture/api-entrypoint /usr/bin/true

echo MANAGED_STAGE_INSTALL
archives=()
for cohort in "$packages" /fixture/managed-media; do
    (cd "$cohort" && sha256sum ./*.deb | cmp - SHA256SUMS)
    archives+=("$cohort"/*.deb)
done
[[ ${#archives[@]} == 34 ]]
printf '#!/bin/sh\nexit 101\n' >/usr/sbin/policy-rc.d
chmod 0755 /usr/sbin/policy-rc.d
dpkg -i "${archives[@]}"
[[ -z $(dpkg --audit) ]]
apt-get check
declare -A installed
for deb in "${archives[@]}"; do
    name=$(dpkg-deb -f "$deb" Package)
    version=$(dpkg-deb -f "$deb" Version)
    [[ ! -v installed[$name] ]]
    installed[$name]=$version
    state=$(dpkg-query -W -f='${Status} ${Architecture} ${Version}' "$name")
    [[ $state == "install ok installed $arch $version" ]]
    changes=$(dpkg --verify "$name")
    [[ -z $changes ]]
done
for name in rpt-advanced-{phone,webrtc,asl}-gateway rpt-advanced-media; do
    [[ -v installed[$name] ]]
done
[[ -x /usr/libexec/rpt-advanced-speech ]]
lib=/usr/lib/$multiarch
for so in librptadv_gateway_pcm.so.1 librptadv_sip_adapter.so.2 librptadviax2.so.2; do
    cmp "$lib/$so" "/fixture/sdk$lib/$so"
done
station=$(id -u rpt-advanced)
api=$(id -u rpt-advanced-api)
[[ $station != "$api" && $station != 0 && $api != 0 && $station != 65534 && $api != 65534 ]]
lock=/run/rpt-advanced-phone/owners.lock
[[ -f $lock && ! -L $lock && $(stat -c %U:%G:%a "$lock") == root:rptadv-phone-owners:660 ]]
readonly -a names=(rpt-advanced-asl-{gateway,dial,register} rpt-advanced-phone-gateway rpt-advanced-webrtc-gateway)
for name in "${names[@]}"; do
    [[ $(systemctl show -p ActiveState --value "$name.socket") == inactive ]]
    [[ ! -e /run/$name.sock && ! -L /run/$name.sock ]]
    active=$(systemctl list-units --type=service --state=active,activating,deactivating --plain --no-legend --no-pager "$name@*.service")
    [[ -z $active ]]
done

systemctl daemon-reload
units=/usr/lib/systemd/system
property() {
    local value
    value=$(systemctl show -p "$2" --value "$1")
    if [[ $value != "$3" ]]; then
        printf "UNIT_PROPERTY_MISMATCH unit=%s key=%s expected_bytes=%d actual_bytes=%d\n" \
            "$1" "$2" "${#3}" "${#value}" >&2
        return 1
    fi
}
for name in "${names[@]}"; do
    socket=$name.socket
    instance=$name@ordinary-check.service
    property "$socket" FragmentPath "$units/$socket"
    property "$instance" FragmentPath "$units/$name@.service"
    property "$socket" DropInPaths ""
    property "$instance" DropInPaths ""
    property "$socket" Accept yes
    property "$instance" StandardInput socket
    property "$instance" Type notify
    property "$instance" DynamicUser yes
    property "$instance" NoNewPrivileges yes
    property "$instance" ProtectSystem strict
    property "$instance" NotifyAccess main
    case $name in
        rpt-advanced-phone-gateway) max=8192 ;;
        rpt-advanced-asl-dial|rpt-advanced-asl-register) max=16 ;;
        *) max=1 ;;
    esac
    property "$socket" MaxConnections "$max"
done
started=()
extra_started=no
cleanup() {
    local rc=$? name
    trap - EXIT ERR
    if [[ $extra_started == yes ]]; then
        systemctl stop rpt-advanced.service rpt-advanced-speech.service rpt-advanced-media.service || rc=1
    fi
    for name in "${started[@]}"; do
        systemctl stop "$name.socket" || rc=1
        instances=$(systemctl list-units --type=service --state=active,activating,deactivating --plain --no-legend --no-pager "$name@*.service") || rc=1
        while read -r id _; do
            [[ -n $id ]] || continue
            [[ $id == "$name"@*.service ]] && systemctl stop "$id" || rc=1
        done <<<"$instances"
        [[ ! -e /run/$name.sock && ! -L /run/$name.sock ]] || rc=1
    done
    return "$rc"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
for name in "${names[@]}"; do
    started+=("$name")
    systemctl start "$name.socket"
    systemctl is-active --quiet "$name.socket"
    path=/run/$name.sock
    [[ -S $path && ! -L $path && $(stat -c %u:%a "$path") == "$station:600" ]]
    ss -xlpnH | awk -v expected="$path" '$5 == expected { count++; if ($0 ~ /"systemd",pid=1,/) owned++ } END { exit !(count == 1 && owned == 1) }'
done
echo MANAGED_STAGE_CASES
(
    export RPTADV_SIGNED_MANAGED=1 RPTADV_TEST_OPERATOR_CLI="$cli"
    export RPT_ADVANCED_LIBDIR="$workspace/build" RUST_TEST_THREADS=1
    export CC="cc -I/fixture/sdk/usr/include -I/fixture/sdk/usr/include/$multiarch"
    export LD_LIBRARY_PATH="$workspace/build:$sdk"
    if [[ $mode == coverage ]]; then
        export LLVM_PROFILE_FILE="$profiles/managed-%p-%m.profraw"
    fi
    review=(/fixture/api-entrypoint /usr/bin/python3 -B tests/managed_station_fixture/run_reviews.py
            "$workspace/build/rpt-advanced" --reviewer-binary "$reviewer")
    if [[ $mode == native ]]; then
        # Release executables resolve private providers at their Debian paths.
        # Give the reviewer the staged providers in its own mount namespace.
        unshare --mount --propagation private -- /bin/bash -ec '
            source_dir=$1 destination=$2
            shift 2
            mount --bind "$source_dir" "$destination"
            mount -o remount,bind,ro "$destination"
            [[ "$source_dir" -ef "$destination" ]]
            exec "$@"
        ' bash "$workspace/build" "$lib/rpt_advanced" "${review[@]}"
    else
        "${review[@]}"
    fi
)
# Additional coverage-only cases use the same signed, isolated systemd guest.
# The mandatory ordinary 41-case review above remains unchanged.
if [[ $mode == coverage ]]; then
    echo MANAGED_STAGE_EXTRA_COVERAGE
    peer=/fixture/peer-reviewer
    standalone=/fixture/standalone-reviewer
    for binary in "$peer" "$standalone"; do
        [[ -f $binary && ! -L $binary && -x $binary ]]
    done
    export LD_LIBRARY_PATH="$workspace/build:$sdk"
    LLVM_PROFILE_FILE="$profiles/extra-ownership-managed-%p-%m.profraw" timeout 45 "$peer" --exact \
        sealed_records::systemd::tests::rejects_foreign_owned_directory_and_file \
        working_files::tests::root_lock_directories_and_files_require_the_effective_service_owner \
        secrets::tests::secrets_file_checks_the_open_descriptor_and_never_follows_symlinks \
        --nocapture --test-threads=1 | tee /fixture/ownership.log
    grep -F 'test result: ok. 3 passed; 0 failed' /fixture/ownership.log
    uid=$(id -u rpt-advanced)
    gid=$(id -g rpt-advanced)
    extra_profiles=/var/lib/rpt-advanced/coverage-extra
    [[ ! -e $extra_profiles ]]
    install -d -m700 -o "$uid" -g "$gid" "$extra_profiles"
    for pair in \
        'peer:allstarlink::registration::managed::installed_lifecycle_tests::installed_registrar_starts_and_retires_on_loopback' \
        'standalone:host_services::managed_asl::tests::installed_frontend_starts_and_retires_exact_registrar'
    do
        label=${pair%%:*}
        name=${pair#*:}
        timeout 45 setpriv --reuid="$uid" --regid="$gid" --init-groups --no-new-privs \
            env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME=/tmp LC_ALL=C.UTF-8 \
            LD_LIBRARY_PATH="$workspace/build:$sdk" \
            LLVM_PROFILE_FILE="$extra_profiles/extra-$label-managed-%p-%m.profraw" \
            RPTADV_SIGNED_COMPANION=1 RPTADV_TEST_PARENT_NETNS="$RPTADV_TEST_PARENT_NETNS" \
            "/fixture/$label-reviewer" --ignored --exact "$name" --nocapture --test-threads=1 \
            | tee "/fixture/$label-registrar.log"
        grep -F "test $name ... ok" "/fixture/$label-registrar.log"
        grep -F 'test result: ok. 1 passed; 0 failed' "/fixture/$label-registrar.log"
    done

    # Stage the exact candidate's stock controller unit only after all ordinary
    # reviews have passed. The sole test drop-in selects the exact test binary;
    # it retains the normal service account, cgroup and hardening. The signed
    # speech/media units and their executable paths are unmodified.
    [[ ! -e /usr/bin/rpt-advanced && ! -e /usr/lib/systemd/system/rpt-advanced.service ]]
    install -m755 "$workspace/build/rpt-advanced" /usr/bin/rpt-advanced
    install -Dm755 "$workspace/debian/service-stop" /usr/libexec/rpt-advanced/service-stop
    install -Dm644 "$workspace/debian/rpt-advanced.service" /usr/lib/systemd/system/rpt-advanced.service
    install -Dm644 "$workspace/examples/rpt_advanced.service.json" /etc/rpt_advanced/rpt_advanced.service.json
    install -d -m700 -o "$uid" -g "$gid" /run/rpt-advanced-control
    # The quality image includes the signed management ordering rule. The
    # minimal guest has no management package. Reject any other override.
    unset LD_LIBRARY_PATH
    systemctl daemon-reload
    property rpt-advanced.service FragmentPath /usr/lib/systemd/system/rpt-advanced.service
    property rpt-advanced.service Transient no
    management=/usr/lib/systemd/system/rpt-advanced.service.d/management.conf
    installed_overrides=
    if [[ -e $management ]]; then
        [[ -f $management && ! -L $management && ! -e /etc/rpt-advanced-management/enabled ]]
        cmp "$management" - <<'ORDERING'
[Unit]
Requires=rpt-advanced-management-offline.service
After=rpt-advanced-management-offline.service
ORDERING
        installed_overrides=$management
    fi
    property rpt-advanced.service DropInPaths "$installed_overrides"
    systemctl edit --runtime --stdin --drop-in=90-coverage-extra.conf rpt-advanced.service <<DROPIN
[Service]
ExecStart=
ExecStart=$reviewer --ignored --exact media::speech_control::promotion_tests::installed_control_discards_retired_and_superseded_selections media::speech_control::promotion_tests::installed_control_never_acknowledges_a_snapshot_superseded_during_receipt media::speech_control::promotion_tests::installed_control_suppresses_selection_retired_during_binding_or_ack media::text::tests::installed_linked_text_uses_literal_service_transport media::tests::installed_upload_uses_authenticated_media_service --nocapture --test-threads=1
Environment=LLVM_PROFILE_FILE=$extra_profiles/extra-product-managed-%p-%m.profraw
Environment=LD_LIBRARY_PATH=$workspace/build:$sdk
Environment=RPT_ADVANCED_LIBDIR=$workspace/build
Restart=no
RuntimeMaxSec=120
DROPIN
    property rpt-advanced.service FragmentPath /usr/lib/systemd/system/rpt-advanced.service
    coverage_override=/run/systemd/system/rpt-advanced.service.d/90-coverage-extra.conf
    property rpt-advanced.service DropInPaths "$coverage_override${installed_overrides:+ $installed_overrides}"
    for unit in rpt-advanced.service rpt-advanced-speech.service; do
        property "$unit" User rpt-advanced
        property "$unit" NoNewPrivileges yes
        property "$unit" ProtectSystem strict
    done
    for unit in rpt-advanced-speech.service rpt-advanced-media.service; do
        property "$unit" DropInPaths ""
    done
    extra_started=yes
    systemctl start rpt-advanced-speech.service rpt-advanced-media.service
    systemctl is-active --quiet rpt-advanced-speech.service
    systemctl is-active --quiet rpt-advanced-media.service
    [[ -S /run/rpt-advanced-speech/prepare.sock && -S /run/rpt-advanced-media/prepare.sock ]]
    systemctl start rpt-advanced.service
    deadline=$((SECONDS+120))
    while [[ $(systemctl show -p ActiveState --value rpt-advanced.service) =~ ^(active|activating|deactivating)$ ]]; do
        ((SECONDS < deadline))
        sleep 0.1
    done
    journalctl --no-pager -b -u rpt-advanced.service -o cat | tee /fixture/extra-product.log
    property rpt-advanced.service Result success
    property rpt-advanced.service ExecMainStatus 0
    grep -F 'test result: ok. 5 passed; 0 failed' /fixture/extra-product.log
    for name in installed_control_discards_retired_and_superseded_selections \
        installed_control_never_acknowledges_a_snapshot_superseded_during_receipt \
        installed_control_suppresses_selection_retired_during_binding_or_ack \
        installed_linked_text_uses_literal_service_transport installed_upload_uses_authenticated_media_service
    do
        grep -F "$name ... ok" /fixture/extra-product.log
    done
    shopt -s nullglob
    for prefix in peer standalone product; do
        generated=("$extra_profiles/extra-$prefix-managed-"*.profraw)
        (( ${#generated[@]} > 0 ))
        for record in "${generated[@]}"; do
            [[ -s $record && -f $record && ! -L $record && $(stat -c %u "$record") == "$uid" ]]
            [[ ! -e "$profiles/${record##*/}" && ! -L "$profiles/${record##*/}" ]]
            install -m600 "$record" "$profiles/${record##*/}"
        done
    done
    echo PRODUCT_REAL_SIGNED_EXTRA_COVERAGE_PASS
fi

cleanup
if [[ $mode == coverage ]]; then
    shopt -s nullglob
    records=("$profiles"/*.profraw)
    (( ${#records[@]} > 0 ))
    for record in "${records[@]}"; do
        [[ -s $record && -f $record && ! -L $record && $(stat -c %u "$record") == 0 ]]
    done
fi
echo PRODUCT_REAL_SIGNED_MANAGED_PASS
