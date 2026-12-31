#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check standalone service isolation and package boundaries."""

import json
import re
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def package_stanza(name: str) -> str:
    control = (ROOT / "debian/control").read_text(encoding="utf-8")
    for stanza in control.split("\n\n"):
        if stanza.splitlines()[0].startswith(f"Package: {name}"):
            return stanza
    raise AssertionError(f"missing Debian package stanza: {name}")


def test_standalone_service_runs_as_dedicated_unprivileged_user() -> None:
    service = (ROOT / "debian/rpt-advanced.service").read_text(encoding="utf-8")
    assert "User=rpt-advanced" in service
    assert "Group=rpt-advanced" in service
    (groups,) = (
        line.partition("=")[2]
        for line in service.splitlines()
        if line.startswith("SupplementaryGroups=")
    )
    assert set(groups.split()) == {"audio", "dialout", "rpt-advanced-media-socket"}
    assert (
        "ExecStart=/usr/bin/rpt-advanced --foreground /etc/rpt_advanced/rpt_advanced.service.json"
        in service
    )
    assert "ConditionPathExists=/etc/rpt_advanced/rpt_advanced.service.json" in service
    assert [
        line for line in service.splitlines() if line.startswith("ExecReload=")
    ] == ["ExecReload=/usr/bin/rpt-advanced-cli station-reload"]
    assert "Environment=RPT_ADVANCED_STATION_RELOAD=1" in service
    assert "RuntimeDirectory=rpt-advanced\n" in service
    assert "RuntimeDirectoryMode=0700" in service
    assert "UMask=0077" in service
    assert "RPT_ADVANCED_API_URL" not in service
    passive_sockets = {
        "rpt-advanced-asl-gateway.socket",
        "rpt-advanced-asl-dial.socket",
        "rpt-advanced-asl-register.socket",
        "rpt-advanced-echolink-gateway.socket",
        "rpt-advanced-phone-gateway.socket",
        "rpt-advanced-webrtc-gateway.socket",
    }
    preparers = {"rpt-advanced-media.service", "rpt-advanced-speech.service"}
    for property_name in ("Wants", "After"):
        socket_property = next(
            line.split("=", 1)[1]
            for line in service.splitlines()
            if line.startswith(property_name + "=")
        )
        assert passive_sockets | preparers <= set(socket_property.split())
    for line in service.splitlines():
        name, _, units = line.partition("=")
        if name in {"Requires", "Requisite", "BindsTo", "PartOf"}:
            assert preparers.isdisjoint(units.split())
    controller_package = package_stanza("rpt-advanced")
    for package in (
        "rpt-advanced-asl-gateway",
        "rpt-advanced-echolink-gateway",
        "rpt-advanced-phone-gateway",
        "rpt-advanced-webrtc-gateway",
    ):
        assert f"{package} (>=" in controller_package
    assert "rpt-advanced-webrtc-gateway@.service" not in service
    assert "RPT_ADVANCED_WEBRTC_GATEWAY" not in service
    assert "rpt-advanced.cli." not in service
    assert "ExecReload=/bin/kill" not in service
    assert "rpt-advanced-cli (= ${binary:Version})" in package_stanza("rpt-advanced")
    settings = service.splitlines()
    credentials = {
        line
        for line in settings
        if line.startswith(
            (
                "ImportCredential=",
                "LoadCredential=",
                "LoadCredentialEncrypted=",
                "SetCredential=",
                "SetCredentialEncrypted=",
            )
        )
    }
    # The vendor unit imports only store keys. Provisioning adds the explicit
    # client CA and pinned leaves; the API alone receives the server identity.
    assert credentials == {"ImportCredential=rpt-advanced.aead.*"}
    assert "ReadWritePaths=/run/rpt-advanced-control" in settings
    assert "ImportCredential=rpt-advanced.aead.*" in service
    assert "Restart=on-failure" in service
    assert "NoNewPrivileges=yes" in service
    assert "ProtectSystem=strict" in service
    assert "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK" in service


def test_standalone_package_ships_service_example_for_explicit_provisioning() -> None:
    manifest = (ROOT / "debian/rpt-advanced.install").read_text(encoding="utf-8")
    assert "usr/share/doc/rpt-advanced/**" in manifest.splitlines()
    assert all("etc/rpt_advanced" not in line for line in manifest.splitlines())
    example = json.loads((ROOT / "examples/rpt_advanced.service.json").read_bytes())
    assert example["listen"].startswith("127.0.0.1:")
    assert set(example) == {
        "store_path",
        "store_uuid",
        "write_key_id",
        "listen",
        "authorities",
        "server_chain",
        "server_key",
        "client_issuers",
        "clients",
    }
    assert all(
        set(client) == {"identity", "leaf_certificate"} for client in example["clients"]
    )


def test_only_confirmed_reboot_exit_queues_power_action() -> None:
    unit = (ROOT / "debian/rpt-advanced.service").read_text()
    for setting in (
        "Environment=RPT_ADVANCED_SERVICE_ACTIONS=1",
        "RestartForceExitStatus=75",
        "SuccessExitStatus=76",
        "ExecStopPost=!/usr/libexec/rpt-advanced/service-stop",
    ):
        assert setting in unit
    helper = ROOT / "debian/service-stop"
    assert helper.stat().st_mode & 0o111
    assert (
        "debian/service-stop usr/libexec/rpt-advanced/"
        in (ROOT / "debian/rpt-advanced.install").read_text()
    )
    script = helper.read_text()
    assert script.count("/usr/bin/systemctl") == 1
    # The test runs only the shell guard. The privileged executable is replaced before execution.
    script = script.replace("/usr/bin/systemctl", "/bin/echo")
    for enabled, result, code, status, expected in (
        ("1", "success", "exited", "76", "--no-block reboot"),
        ("1", "exit-code", "exited", "75", ""),
        ("1", "success", "exited", "0", ""),
        ("1", "success", "killed", "76", ""),
        ("1", "timeout", "exited", "76", ""),
        ("0", "success", "exited", "76", ""),
        ("", "", "", "", ""),
    ):
        run = subprocess.run(
            ["/bin/sh", "-c", script],
            env={
                "RPT_ADVANCED_SERVICE_ACTIONS": enabled,
                "SERVICE_RESULT": result,
                "EXIT_CODE": code,
                "EXIT_STATUS": status,
            },
            capture_output=True,
            text=True,
            check=True,
        )
        assert run.stdout.strip() == expected


def test_package_transition_preserves_service_ownership() -> None:
    debian = ROOT / "debian"
    rules = (debian / "rules").read_text()
    assert "--define PAIRED_TRANSITION=@debian/paired-transition" in rules
    assert "dh_installsystemd -Xrpt-advanced.service" in rules
    assert "--no-start --no-stop-on-upgrade rpt-advanced.service" in rules
    for phase in ("preinst", "prerm", "postinst", "postrm"):
        hook = (debian / f"rpt-advanced.{phase}").read_text()
        assert hook.count("#PAIRED_TRANSITION#") == hook.count("#DEBHELPER#") == 1
        assert (hook.index("#DEBHELPER#") < hook.index("#PAIRED_TRANSITION#")) == (
            phase in ("postinst", "postrm")
        )

    # As with the reboot guard, replace both service tools before running the shell.
    fake = r"""
set -e
exec 3>&1
ctl() {
    [ "$1" = show ] || exit 72
    case "$4" in
        rpt-advanced.service|rpt-advanced-speech.service|rpt-advanced-media.service) ;;
        *) exit 73 ;;
    esac
    load=loaded active=inactive pid=0 control=0 job=0 result=success rc=0
    if [ "$4" = "$unit_under_test" ]; then
        case "$state" in
            unknown) exit 1 ;;
            absent) load=not-found ;;
            absent4) load=not-found; rc=4 ;;
            absent4-minimal) load=not-found; rc=4; pid=; control=; result=; job= ;;
            absent-busy) load=not-found; rc=4; active=activating ;;
            absent-queued) load=not-found; rc=4; job=42 ;;
            absent-pid) load=not-found; rc=4; pid=31 ;;
            absent-control) load=not-found; rc=4; control=31 ;;
            absent-failed) load=not-found; rc=4; result=timeout ;;
            absent-failed-zero) load=not-found; result=timeout ;;
            masked-failed) load=masked; result=exit-code ;;
            absent-no-job)
                printf '%s\n' 'LoadState=not-found' 'ActiveState=inactive'
                return 4 ;;
            absent-error) load=not-found; rc=1 ;;
            empty-error) return 4 ;;
            loaded-error) rc=4 ;;
            masked-error) load=masked; rc=4 ;;
            masked) load=masked ;;
            running) active=active; pid=31 ;;
            queued) job=42 ;;
            crashed) active=failed ;;
            recovering) active=activating ;;
            timeout) result=timeout ;;
            main) pid=31 ;;
            control) control=32 ;;
        esac
    fi
    printf '%s\n' "LoadState=$load" "ActiveState=$active" "Result=$result" \
        "MainPID=$pid" "ControlPID=$control" "Job=$job"
    return "$rc"
}
invoke() { echo "$*" >&3; }
"""
    script = (debian / "paired-transition").read_text()
    script = script.replace("/run/systemd/system", ".")
    script = script.replace("systemctl --system", "ctl")
    script = script.replace("deb-systemd-invoke", "invoke")

    def step(phase, action, prior="old", *, fails=False, **overrides):
        run = subprocess.run(
            ["/bin/sh", "-c", fake + script, phase, action, prior],
            env={"PATH": "/nonexistent", "DPKG_MAINTSCRIPT_NAME": phase} | overrides,
            check=False,
            capture_output=True,
            text=True,
        )
        assert (run.returncode != 0) == fails, (phase, action, overrides, run.stderr)
        return run.stdout.strip()

    station = "rpt-advanced.service"
    for unit in (station, "rpt-advanced-speech.service", "rpt-advanced-media.service"):
        for state in ("inactive", "masked", "absent", "absent4", "absent4-minimal"):
            observed = {"unit_under_test": unit, "state": state}
            assert not step("preinst", "upgrade", **observed)
            assert not step("prerm", "upgrade", **observed)
            assert not step("prerm", "remove", **observed)
            assert not step("prerm", "deconfigure", **observed)
            assert not step("postinst", "configure", **observed)
        for state in (
            "absent-busy",
            "absent-queued",
            "absent-pid",
            "absent-control",
            "absent-failed",
            "absent-failed-zero",
            "masked-failed",
            "absent-no-job",
            "absent-error",
            "empty-error",
            "loaded-error",
            "masked-error",
            "crashed",
            "recovering",
            "queued",
            "timeout",
            "unknown",
            "main",
            "control",
        ):
            observed = {"unit_under_test": unit, "state": state, "fails": True}
            assert not step("preinst", "upgrade", **observed)
            assert not step("prerm", "remove", **observed)
            assert not step("prerm", "deconfigure", **observed)
    assert not step("prerm", "failed-upgrade", fails=True)
    assert not step("postinst", "abort-upgrade")
    assert not step("postinst", "abort-remove")
    assert not step("postinst", "configure", "", DPKG_ROOT="/image")
    assert step("postinst", "configure", "") == f"start {station}"


def test_running_upgrade() -> None:
    """Drive the dpkg handoff, keeping state across separate shell invocations."""
    fake = r"""
set -e
exec 3>&1
ctl() {
    case "$1" in
        show)
            if [ -f "$4" ]; then
                printf '%s\n' ActiveState=active MainPID=45
            else
                printf '%s\n' ActiveState=inactive MainPID=0
            fi
            printf '%s\n' LoadState=loaded ControlPID=0 Job= Result=success
            ;;
        start|stop)
            action=$1; shift
            echo "$action $*" >&3
            [ "$action" != "$fail" ] || return 7
            for name do
                if [ "$action" = stop ]; then
                    [ "$ignore_stop" = 1 ] || rm -f "$name"
                else
                    [ "$ignore_start" = 1 ] || : >"$name"
                fi
            done
            ;;
        *) exit 75 ;;
    esac
}
invoke() { ctl "$@"; }
"""
    script = (ROOT / "debian/paired-transition").read_text()
    script = script.replace("/run/systemd/system", ".")
    script = script.replace("/run/rpt-advanced.upgrade", "./resume")
    script = script.replace("systemctl --system", "ctl")
    script = script.replace("deb-systemd-invoke", "invoke")
    script = script.replace("/usr/sbin/policy-rc.d", "./policy")
    script = script.replace("command -v systemctl", "command -v ctl")

    with tempfile.TemporaryDirectory() as folder:

        def phase(name, action, prior="0.1.0~alpha39-1", *, fails=False, **env):
            result = subprocess.run(
                [
                    "/bin/sh",
                    "-c",
                    fake + script,
                    name,
                    action,
                    prior,
                    "0.1.0~alpha40-1",
                ],
                cwd=folder,
                env={"PATH": "/usr/bin:/bin", "DPKG_MAINTSCRIPT_NAME": name} | env,
                check=False,
                capture_output=True,
                text=True,
            )
            assert (result.returncode != 0) == fails, (name, action, result.stderr)
            return result.stdout.strip()

        station = "rpt-advanced.service"
        speech = "rpt-advanced-speech.service"
        media = "rpt-advanced-media.service"
        for unit in station, speech, media:
            (Path(folder) / unit).touch()
        for old in ("0.1.0~alpha37-1", "0.1.0~alpha38-1", "0.1.0~alpha39-1"):
            assert not phase("prerm", "failed-upgrade", old)
        assert not phase("prerm", "failed-upgrade", "0.1.0~alpha40-1", fails=True)
        assert not phase("prerm", "remove", fails=True)
        assert not phase("prerm", "deconfigure", fails=True)
        assert not phase("prerm", "upgrade")
        all_units = f"{station} {speech} {media}"
        assert phase("preinst", "upgrade") == f"stop {all_units}"
        assert not phase("preinst", "upgrade")
        assert phase("postinst", "configure") == f"start {all_units}"
        assert not phase("postinst", "configure")
        assert not (Path(folder) / "resume").exists()
        (Path(folder) / station).unlink()
        (Path(folder) / media).unlink()
        assert phase("preinst", "upgrade", fails=True, ignore_stop="1") == (
            f"stop {speech}\nstart {speech}"
        )
        assert phase("preinst", "upgrade") == f"stop {speech}"
        assert (
            phase("postinst", "configure", fails=True, fail="start")
            == f"start {speech}"
        )
        assert (
            phase("postinst", "configure", fails=True, ignore_start="1")
            == f"start {speech}"
        )
        assert phase("postinst", "configure") == f"start {speech}"
        assert not (Path(folder) / station).exists()
        assert not (Path(folder) / media).exists()
        assert not phase("preinst", "upgrade", DPKG_ROOT="/image")
        policy = Path(folder) / "policy"
        policy.write_text('#!/bin/sh\n[ "$2" != start ] || exit 101\n')
        policy.chmod(0o755)
        assert not phase("preinst", "upgrade", fails=True)
        assert not (Path(folder) / "resume").exists()
        policy.unlink()
        assert phase("preinst", "upgrade") == f"stop {speech}"
        assert phase("postinst", "abort-upgrade") == f"start {speech}"
        assert not phase("postinst", "abort-upgrade")
        assert phase("preinst", "upgrade") == f"stop {speech}"
        assert phase("postrm", "abort-upgrade", fail="start") == f"start {speech}"
        assert (Path(folder) / "resume" / speech).is_file()
        assert phase("postrm", "abort-upgrade") == f"start {speech}"
        assert not phase("postrm", "abort-upgrade")


def test_debian_install_manifests_are_not_executable_scripts() -> None:
    for name in ("rpt-advanced.install",):
        mode = (ROOT / "debian" / name).stat().st_mode
        assert mode & 0o111 == 0, f"debian/{name} must be parsed as a manifest"


def test_standalone_package_does_not_depend_on_asterisk() -> None:
    stanza = package_stanza("rpt-advanced")
    depends = stanza.split("Depends:", 1)[1].split("Description:", 1)[0]
    assert "asterisk" not in depends.lower()
    assert "app-rpt-advanced" not in depends.lower()
    source = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    assert "librptadv-iax2-client-dev (>= 0.1.0~alpha17)" in source
    assert "librptadv-iax2-client2 (>= 0.1.0~alpha17)" in depends


def test_standalone_requires_current_radio_adapters() -> None:
    control = (ROOT / "debian/control").read_text(encoding="utf-8")
    standalone = package_stanza("rpt-advanced")
    for development, runtime, minimum in (
        ("librptadvradio-dev", "librptadvradio5", "0.1.0~alpha17"),
        (
            "librptadv-portaudio-alsa-adapter-dev",
            "librptadv-portaudio-alsa-adapter2",
            "0.2.0~alpha4",
        ),
        ("librptadv-gpio-adapter-dev", "librptadv-gpio-adapter1", "0.1.0~alpha6-1"),
    ):
        assert f"{development} (>= {minimum})" in control
        assert f"{runtime} (>= {minimum})" in standalone


def test_standalone_package_grants_service_user_cmedia_usb_access() -> None:
    rules = (ROOT / "debian/rpt-advanced.udev").read_text(encoding="utf-8")
    assert 'ATTR{idVendor}=="0d8c"' in rules
    assert [
        line.split('ATTR{idProduct}=="')[1].split('"')[0]
        for line in rules.splitlines()
        if "ATTR{idProduct}==" in line
    ] == ["0012", "0013", "013c"]
    assert 'GROUP="rpt-advanced"' in rules
    assert 'MODE="0660"' in rules

    postinst = (ROOT / "debian/rpt-advanced.postinst").read_text(encoding="utf-8")
    assert "udevadm control --reload-rules" in postinst
    assert "udevadm trigger --action=change --subsystem-match=usb" in postinst
    assert "for product in 0012 0013 013c; do" in postinst
    assert '--attr-match=idProduct="$product"' in postinst
    assert "udevadm settle --timeout=10" in postinst


def test_standalone_check_builds_the_product_before_loading_it() -> None:
    multiarch = subprocess.check_output(
        ["dpkg-architecture", "-qDEB_HOST_MULTIARCH"], text=True
    ).strip()
    providers = [
        Path("/usr/lib") / multiarch / f"librptadv_{name}_adapter.so.1"
        for name in ("resolver", "jitter", "gpiod", "hwmon")
    ]
    # Include the staging recipes even when the native gate has already run them.
    changed = [arg for provider in providers for arg in ("-W", str(provider))]
    for reuse in ("0", "1"):
        plan = subprocess.check_output(
            [
                "make",
                "--no-print-directory",
                "-n",
                *changed,
                f"RPTADV_REUSE_NATIVE_RELEASE={reuse}",
                "standalone-check",
            ],
            cwd=ROOT,
            text=True,
        )
        stage = plan.find('"build/librptadv_product.so.3"')
        managed_test = re.search(
            r'(?m)^.*python3 tests/run_phone_managed_suite\.py native "[^"\n]+" '
            r"--locked -p rpt-advanced-standalone(?= |$)",
            plan,
        )
        assert managed_test is not None, "standalone tests must use the managed suite"
        assert 0 <= stage < managed_test.start(), "stage the Product before testing"
        product_build = re.search(
            r"(?m)^.*\bbuild --locked --release\b[^\n]* -p rptadv-product(?= |$)", plan
        )
        if reuse == "1":
            assert "build --locked --release" not in plan, "unexpected release build"
            boundary = stage
        else:
            assert product_build is not None, "missing Product build"
            boundary = product_build.start()
            assert boundary < stage, "build the current Product before staging"
        for provider in providers:
            copy = f'install -C -m 0755 "{provider}" "build/{provider.name}"'
            assert copy in plan[:boundary]
        assert "librptadv_sip_adapter.so.2" not in plan[boundary : managed_test.start()]


def test_shlibdeps_searches_every_private_adapter_library_directory() -> None:
    rules = (ROOT / "debian/rules").read_text(encoding="utf-8")
    assignment = next(
        line for line in rules.splitlines() if line.startswith("PRIVATE_LIB_DIRS :=")
    )
    search_path = assignment.partition(":=")[2].strip()
    assert not any(character.isspace() for character in search_path)
    assert all(path.startswith("$(CURDIR)/debian/") for path in search_path.split(":"))
    for package in (
        "librptadv-product3",
        "librptadv-file-adapter2",
        "librptadv-speech-adapter2",
        "librptadv-resolver-adapter1",
        "librptadv-jitter-adapter1",
        "librptadv-control-standalone-adapter1",
    ):
        assert (
            f"debian/{package}/usr/lib/$(DEB_HOST_MULTIARCH)/rpt_advanced" in assignment
        )


if __name__ == "__main__":
    for test in (
        test_standalone_service_runs_as_dedicated_unprivileged_user,
        test_only_confirmed_reboot_exit_queues_power_action,
        test_package_transition_preserves_service_ownership,
        test_running_upgrade,
        test_standalone_package_ships_service_example_for_explicit_provisioning,
        test_debian_install_manifests_are_not_executable_scripts,
        test_standalone_package_does_not_depend_on_asterisk,
        test_standalone_requires_current_radio_adapters,
        test_standalone_package_grants_service_user_cmedia_usb_access,
        test_standalone_check_builds_the_product_before_loading_it,
        test_shlibdeps_searches_every_private_adapter_library_directory,
    ):
        test()
    print("standalone service and package boundaries valid")
