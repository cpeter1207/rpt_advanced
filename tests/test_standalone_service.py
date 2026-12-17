#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check standalone service isolation and package boundaries."""

import json
import subprocess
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
    assert "SupplementaryGroups=audio dialout" in service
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


def test_debian_install_manifests_are_not_executable_scripts() -> None:
    for name in ("rpt-advanced.install", "app-rpt-advanced.install"):
        mode = (ROOT / "debian" / name).stat().st_mode
        assert mode & 0o111 == 0, f"debian/{name} must be parsed as a manifest"


def test_standalone_package_does_not_depend_on_asterisk() -> None:
    stanza = package_stanza("rpt-advanced")
    depends = stanza.split("Depends:", 1)[1].split("Description:", 1)[0]
    assert "asterisk" not in depends.lower()
    assert "app-rpt-advanced" not in depends.lower()
    assert "librptadv-iax2-client2 (>= 0.1.0~alpha16)" in depends


def test_standalone_requires_current_radio_adapters() -> None:
    control = (ROOT / "debian/control").read_text(encoding="utf-8")
    standalone = package_stanza("rpt-advanced")
    for development, runtime, minimum in (
        ("librptadvradio-dev", "librptadvradio5", "0.1.0~alpha16"),
        (
            "librptadv-portaudio-alsa-adapter-dev",
            "librptadv-portaudio-alsa-adapter2",
            "0.2.0~alpha4",
        ),
        ("librptadv-gpio-adapter-dev", "librptadv-gpio-adapter1", "0.1.0~alpha5"),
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


def test_asterisk_adapter_is_separately_installable() -> None:
    stanza = package_stanza("app-rpt-advanced")
    assert "${asterisk:Depends}" in stanza
    assert "usr/lib/*/asterisk/modules/app_rpt_advanced.so" in (
        ROOT / "debian/app-rpt-advanced.install"
    ).read_text(encoding="utf-8")


def test_standalone_build_profile_omits_asterisk_build_and_adapter() -> None:
    control = (ROOT / "debian/control").read_text(encoding="utf-8")
    rules = (ROOT / "debian/rules").read_text(encoding="utf-8")
    assert "dh-sequence-asterisk <!standalone>" in control
    assert "filter standalone,$(DEB_BUILD_PROFILES)" in rules
    assert "-Napp-rpt-advanced" in rules
    assert "-Nlibrptadv-control-asterisk-adapter1" in rules
    assert "standalone-build" in rules
    assert "standalone-install" in rules


def test_standalone_check_builds_the_product_before_loading_it() -> None:
    plan = subprocess.check_output(
        ["make", "--no-print-directory", "-n", "standalone-check"],
        cwd=ROOT,
        text=True,
    )
    build = plan.find("build --locked --release -p rpt-advanced-standalone")
    stage = plan.find('"build/librptadv_product.so.3"')
    test = plan.find("test --locked -p rpt-advanced-standalone")
    assert 0 <= build < stage < test, "standalone tests need the current shared product"
    assert "-p rptadv-resolver-adapter" in plan[:test]
    assert "-p rptadv-jitter-adapter" in plan[:test]
    assert "-p rptadv-sip-adapter" in plan[:test]
    assert "resolver" in plan[stage:test], (
        "resolver must be staged before provider loading"
    )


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
        "librptadv-control-asterisk-adapter1",
        "librptadv-control-standalone-adapter1",
    ):
        assert (
            f"debian/{package}/usr/lib/$(DEB_HOST_MULTIARCH)/rpt_advanced" in assignment
        )


if __name__ == "__main__":
    for test in (
        test_standalone_service_runs_as_dedicated_unprivileged_user,
        test_only_confirmed_reboot_exit_queues_power_action,
        test_standalone_package_ships_service_example_for_explicit_provisioning,
        test_debian_install_manifests_are_not_executable_scripts,
        test_standalone_package_does_not_depend_on_asterisk,
        test_standalone_requires_current_radio_adapters,
        test_standalone_package_grants_service_user_cmedia_usb_access,
        test_asterisk_adapter_is_separately_installable,
        test_standalone_build_profile_omits_asterisk_build_and_adapter,
        test_standalone_check_builds_the_product_before_loading_it,
        test_shlibdeps_searches_every_private_adapter_library_directory,
    ):
        test()
    print("standalone service and package boundaries valid")
