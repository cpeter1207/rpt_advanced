#!/usr/bin/env python3
"""Check that standalone and Asterisk packages remain independently installable."""

from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def package_stanzas() -> dict[str, str]:
    paragraphs = (ROOT / "debian/control").read_text().split("\n\n")
    return {
        paragraph.splitlines()[0].removeprefix("Package: "): paragraph
        for paragraph in paragraphs
        if paragraph.startswith("Package: ")
    }


def depends(stanza: str) -> str:
    lines = stanza.splitlines()
    start = next(
        index for index, line in enumerate(lines) if line.startswith("Depends:")
    )
    value = [lines[start].partition(":")[2].strip()]
    for line in lines[start + 1 :]:
        if not line.startswith((" ", "\t")):
            break
        value.append(line.strip())
    return " ".join(value).lower()


def test_standalone_package_is_independent_from_asterisk_adapter() -> None:
    stanzas = package_stanzas()
    standalone = depends(stanzas["rpt-advanced"])
    adapter = depends(stanzas["app-rpt-advanced"])

    assert "asterisk" not in standalone
    assert "app-rpt-advanced" not in standalone
    assert all(dep.strip().split()[0] != "rpt-advanced" for dep in adapter.split(","))
    assert "${asterisk:depends}" in adapter


def test_operator_cli_installs_independently_from_radio_hosts() -> None:
    stanzas = package_stanzas()
    assert "rpt-advanced-cli" in stanzas, "operator CLI needs a separate Debian package"
    deps = depends(stanzas["rpt-advanced-cli"])
    assert all(
        name not in deps
        for name in ("asterisk", "librptadv", "usbradioplus", "rpt-advanced")
    )
    files = (ROOT / "debian/rpt-advanced-cli.install").read_text().splitlines()
    assert files == ["usr/bin/rpt-advanced-cli"]
    for other in (ROOT / "debian").glob("*.install"):
        if other.name != "rpt-advanced-cli.install":
            assert "usr/bin/rpt-advanced-cli" not in other.read_text().splitlines()


def test_each_install_set_contains_only_its_entrypoint() -> None:
    standalone = (ROOT / "debian/rpt-advanced.install").read_text().splitlines()
    adapter = (ROOT / "debian/app-rpt-advanced.install").read_text().splitlines()

    assert "usr/bin/rpt-advanced" in standalone
    sip = "usr/lib/*/rpt_advanced/librptadv_sip_adapter.so.2"
    assert sip in standalone and sip not in adapter
    assert not any(
        "asterisk/modules/app_rpt_advanced.so" in item for item in standalone
    )
    assert any("asterisk/modules/app_rpt_advanced.so" in item for item in adapter)
    assert not any(item == "usr/bin/rpt-advanced" for item in adapter)


def test_standalone_package_declares_its_native_runtime_providers() -> None:
    runtime = depends(package_stanzas()["rpt-advanced"])

    for package in (
        "libusbradioplus-product1",
        "librptadv-portaudio-alsa-adapter2",
        "librptadv-gpio-adapter1",
        "librptadv-ffmpeg-adapter1",
        "librptadv-iax2-client2",
        "librptadv-resolver-adapter1",
        "librptadv-jitter-adapter1",
        "libsofia-sip-ua0 (>= 1.13.19)",
    ):
        assert package in runtime


def test_either_host_installs_the_dynamically_loaded_echolink_runtime() -> None:
    stanzas = package_stanzas()
    for host in ("rpt-advanced", "app-rpt-advanced"):
        assert "librptadvecholink1 (>= 0.1.0~alpha3-1)" in depends(stanzas[host])
    assert "librptadvecholink" not in depends(stanzas["librptadv-product3"])


def test_radio_product_dependency_does_not_require_the_asterisk_integration() -> None:
    stanzas = package_stanzas()
    source = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    assert "libusbradioplus-product-dev (>= 0.1.0~alpha40-1)" in source
    assert "Suggests: usbradioplus (>= 0.1.0~alpha40-1)" in stanzas["app-rpt-advanced"]
    standalone = depends(stanzas["rpt-advanced"])
    assert "libusbradioplus-product1 (>= 0.1.0~alpha40-1)" in standalone
    assert "usbradioplus" not in standalone.replace("libusbradioplus-product1", "")
    for package in ("app-rpt-advanced", "librptadv-product3"):
        assert "usbradioplus" not in depends(stanzas[package]).replace(
            "libusbradioplus-product1", ""
        )
        assert "librptadv-resolver-adapter1" not in depends(stanzas[package])
    assert "librptadv-jitter-adapter1" not in depends(stanzas["app-rpt-advanced"])
    # Product3 owns WebRTC playout in both entrypoints.
    assert "librptadv-jitter-adapter1 (= ${binary:version})" in depends(
        stanzas["librptadv-product3"]
    )
    assert "libusbradioplus-product1 (>= 0.1.0~alpha40-1)" in depends(
        stanzas["librptadv-product3"]
    )
    assert "libusbradioplus-product-dev (>= 0.1.0~alpha40-1)" in depends(
        stanzas["librptadv-product-dev"]
    )


def test_codec_packages_require_the_provenance_release() -> None:
    stanzas = package_stanzas()
    source = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    minimum = "0.1.0~alpha2"
    assert f"librptadv-codec-dev (>= {minimum})" in source
    runtime = depends(stanzas["rpt-advanced"])
    for codec in (
        "g711",
        "pcm",
        "gsm",
        "speex",
        "opus",
        "ffmpeg",
        "bcg729",
        "ilbc",
        "spandsp",
        "dialogic",
    ):
        assert f"librptadv-codec-{codec}1 (>= {minimum})" in runtime
    assert f"librptadv-codec-opus1 (>= {minimum})" in depends(
        stanzas["librptadv-product3"]
    )


def test_factory_catalog_has_a_compatible_separate_provider() -> None:
    stanzas = package_stanzas()
    product = depends(stanzas["librptadv-product3"])
    assert "rpt-advanced-defaults (>= 1.0.0-1)" in product
    assert "rpt-advanced-defaults (<< 2~)" in product
    assert "rpt-advanced-defaults" not in stanzas
    assert all(
        "factory-defaults-v1.json" not in path.read_text()
        for path in (ROOT / "debian").glob("*.install")
    )


def test_both_hosts_require_the_compatible_english_pack() -> None:
    stanzas = package_stanzas()
    for name in ("rpt-advanced", "app-rpt-advanced"):
        assert "librptadv-product3 (= ${binary:version})" in depends(stanzas[name])
    product = depends(stanzas["librptadv-product3"])
    assert "rpt-advanced-lang-en-us (>= 1.0.0-1)" in product
    assert "rpt-advanced-lang-en-us (<< 2~)" in product
    assert all(
        "messages/v1" not in path.read_text()
        for path in (ROOT / "debian").glob("*.install")
    )


def test_jitter_runtime_and_development_manifests() -> None:
    stanzas = package_stanzas()
    runtime = stanzas["librptadv-jitter-adapter1"]
    assert "${shlibs:depends}" in depends(runtime)
    assert "librptadv-jitter-adapter1 (= ${binary:version})" in depends(
        stanzas["librptadv-jitter-adapter-dev"]
    )
    assert (
        ROOT / "debian/librptadv-jitter-adapter1.install"
    ).read_text().splitlines() == [
        "usr/lib/*/rpt_advanced/librptadv_jitter_adapter.so.1*"
    ]
    assert set(
        (ROOT / "debian/librptadv-jitter-adapter-dev.install").read_text().splitlines()
    ) == {
        "usr/include/rpt_advanced/jitter/rptadv_jitter_adapter.h",
        "usr/lib/*/rpt_advanced/librptadv_jitter_adapter.so",
        "usr/lib/*/pkgconfig/rptadv_jitter_adapter.pc",
    }


def test_resolver_runtime_and_development_manifests() -> None:
    stanzas = package_stanzas()
    assert "librptadv-resolver-adapter1 (= ${binary:version})" in depends(
        stanzas["librptadv-resolver-adapter-dev"]
    )
    assert (
        ROOT / "debian/librptadv-resolver-adapter1.install"
    ).read_text().splitlines() == [
        "usr/lib/*/rpt_advanced/librptadv_resolver_adapter.so.1*"
    ]
    assert set(
        (ROOT / "debian/librptadv-resolver-adapter-dev.install")
        .read_text()
        .splitlines()
    ) == {
        "usr/include/rpt_advanced/resolver/rptadv_resolver_adapter.h",
        "usr/lib/*/rpt_advanced/librptadv_resolver_adapter.so",
    }


def test_standalone_package_declares_its_service_account_provisioner() -> None:
    runtime = depends(package_stanzas()["rpt-advanced"])
    postinst = (ROOT / "debian/rpt-advanced.postinst").read_text()

    assert "adduser" in runtime
    assert "adduser --system --group" in postinst


def test_standalone_service_allows_only_the_fixed_api_socket_directory() -> None:
    unit = (ROOT / "debian/rpt-advanced.service").read_text().splitlines()
    assert "ReadWritePaths=/run/rpt-advanced-control" in unit
    assert "ProtectSystem=strict" in unit
    assert "ImportCredential=rpt-advanced.aead.*" in unit
    assert not any(
        line.startswith("ImportCredential=rpt-advanced.tls.") for line in unit
    )
    assert not any("RPT_ADVANCED_EXTERNAL_API" in line for line in unit)


def test_only_host_packages_require_the_api_and_break_old_watchdogs() -> None:
    stanzas = package_stanzas()
    for host in ("rpt-advanced", "app-rpt-advanced"):
        assert "rpt-advanced-api (>= 0.1.0~alpha3-1)" in depends(stanzas[host])
        assert "rpt-advanced-watchdog" not in depends(stanzas[host])
        assert "Breaks: rpt-advanced-watchdog (<< 0.1.0~alpha4-1)" in stanzas[host]
    assert "rpt-advanced-api" not in stanzas["librptadv-product3"]
    assert "rpt-advanced-watchdog" not in stanzas["librptadv-product3"]


def test_site_packages_are_optional_and_separately_installable() -> None:
    stanzas = package_stanzas()
    for name in ("gpiod", "hwmon"):
        runtime = f"librptadv-{name}-adapter1"
        assert "${shlibs:depends}" in depends(stanzas[runtime])
        assert f"{runtime} (= ${{binary:version}})" in depends(
            stanzas[f"librptadv-{name}-adapter-dev"]
        )
        for entry in ("rpt-advanced", "app-rpt-advanced", "librptadv-product3"):
            assert runtime not in depends(stanzas[entry])
        assert (ROOT / f"debian/{runtime}.install").read_text().splitlines() == [
            f"usr/lib/*/rpt_advanced/librptadv_{name}_adapter.so.1*"
        ]
        assert set(
            (ROOT / f"debian/librptadv-{name}-adapter-dev.install")
            .read_text()
            .splitlines()
        ) == {
            f"usr/include/rpt_advanced/{name}/rptadv_{name}_adapter.h",
            f"usr/lib/*/rpt_advanced/librptadv_{name}_adapter.so",
        }


def test_standalone_build_profile_excludes_asterisk_adapter_packages() -> None:
    rules = (ROOT / "debian/rules").read_text()

    assert "filter standalone,$(DEB_BUILD_PROFILES)" in rules
    assert "-Napp-rpt-advanced" in rules
    assert "-Nlibrptadv-control-asterisk-adapter1" in rules
    assert "-Nlibrptadv-control-asterisk-adapter-dev" in rules


if __name__ == "__main__":
    tests = (
        test_standalone_package_is_independent_from_asterisk_adapter,
        test_operator_cli_installs_independently_from_radio_hosts,
        test_each_install_set_contains_only_its_entrypoint,
        test_standalone_package_declares_its_native_runtime_providers,
        test_codec_packages_require_the_provenance_release,
        test_either_host_installs_the_dynamically_loaded_echolink_runtime,
        test_radio_product_dependency_does_not_require_the_asterisk_integration,
        test_standalone_package_declares_its_service_account_provisioner,
        test_standalone_service_allows_only_the_fixed_api_socket_directory,
        test_standalone_build_profile_excludes_asterisk_adapter_packages,
        test_resolver_runtime_and_development_manifests,
        test_jitter_runtime_and_development_manifests,
        test_factory_catalog_has_a_compatible_separate_provider,
        test_both_hosts_require_the_compatible_english_pack,
        test_site_packages_are_optional_and_separately_installable,
        test_only_host_packages_require_the_api_and_break_old_watchdogs,
    )
    for test in tests:
        test()
    print(f"{len(tests)} standalone package-combination checks passed")
