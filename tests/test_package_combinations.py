#!/usr/bin/env python3
"""Check Standalone dependencies, ownership and upgrade safety."""

import os
import re
import subprocess
from email import message_from_string
from pathlib import Path

import tomllib

ROOT = Path(__file__).resolve().parents[1]


def package_stanzas() -> dict[str, str]:
    paragraphs = re.split(r"\n{2,}", (ROOT / "debian/control").read_text())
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

    assert "asterisk" not in standalone
    assert "app-rpt-advanced" not in standalone
    assert "app-rpt-advanced" not in stanzas
    assert "librptadv-control-asterisk-adapter1" not in stanzas
    assert "librptadv-control-asterisk-adapter-dev" not in stanzas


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

    assert "usr/bin/rpt-advanced" in standalone
    sip = "usr/lib/*/rpt_advanced/librptadv_sip_adapter.so.2"
    assert sip not in standalone
    assert not any(
        "asterisk/modules/app_rpt_advanced.so" in item for item in standalone
    )
    assert not (ROOT / "debian/app-rpt-advanced.install").exists()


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
    ):
        assert package in runtime


def require_direct_dependencies(
    stanza: str, field: str, *required_clauses: str
) -> None:
    fields = message_from_string(stanza).get_all(field)
    assert fields and len(fields) == 1
    clauses = [" ".join(item.split()) for item in fields[0].split(",")]
    # A substring match also accepts a test-only profile or an alternative.
    for required in required_clauses:
        name = required.split()[0]
        matches = [clause for clause in clauses if name in clause.split()]
        assert matches == [required], (required, matches)


def require_locked_release(package: str, version: str, repo: str, rev: str) -> None:
    locked = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    candidates = [row for row in locked if row["name"] == package]
    assert len(candidates) == 1, candidates
    assert candidates[0]["source"] == f"git+{repo}?rev={rev}#{rev}"
    assert candidates[0]["version"] == version


def test_standalone_requires_paired_media_providers() -> None:
    package = "rptadv-media-ipc"
    repo = "https://github.com/cpeter1207/rpt-advanced-media"
    rev = "fbed68c70ab11b8ef5a604ef5e5cd6c340c1e550"
    require_locked_release(package, "0.1.0-alpha1", repo, rev)
    product = tomllib.loads((ROOT / "rust/product/Cargo.toml").read_text())
    linux = product["target"]['cfg(target_os = "linux")']
    assert linux["dependencies"][package] == {
        "git": repo,
        "rev": rev,
        "features": ["speech-peer"],
    }

    client = (ROOT / "rust/crosspoint-client/build.rs").read_text()
    assert '"--atleast-version=0.1.2"' in client, "crosspoint SDK floor"
    source = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    stanzas = package_stanzas()
    require_direct_dependencies(
        source,
        "Build-Depends",
        "librptadv-audio-crosspoint-dev (>= 0.1.2)",
        "librptadvmedia-dev (>= 0.1.0~alpha3-1)",
    )
    require_direct_dependencies(
        stanzas["rpt-advanced"],
        "Depends",
        "rpt-advanced-media (>= 0.1.3)",
        "librptadv-file-adapter2 (= ${binary:Version})",
        "librptadv-speech-adapter2 (= ${binary:Version})",
    )
    require_direct_dependencies(
        stanzas["librptadv-product3"], "Depends", "librptadvmedia1 (>= 0.1.0~alpha3-1)"
    )


def test_network_build_profiles_keep_the_required_sdks() -> None:
    paragraph = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    require_direct_dependencies(
        paragraph,
        "Build-Depends",
        "librptadv-gateway-pcm-dev (>= 0.1.0~alpha7-2)",
        "librptadv-echo-ipc-dev (>= 0.1.0~alpha3-2)",
        "librptadv-gpio-adapter-dev (>= 0.1.0~alpha6-1)",
        "librptadv-iax2-client-dev (>= 0.1.0~alpha17)",
        "libgpiod-dev (>= 2.2)",
        "librptadv-sip-adapter-dev (>= 0.1.0~alpha1-1) <!nocheck>",
        "librptadvecholink1 (>= 0.1.0~alpha5-1) <!nocheck>",
    )


def test_pcm_sdk_tracks_the_reviewed_release_for_every_host() -> None:
    package = "rptadv-gateway-pcm-sdk"
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
    for name in (package, "rptadv-echo-ipc"):
        (entry,) = (row for row in lock if row["name"] == name)
        assert "source" not in entry
    for host, alias in (
        ("standalone", "gateway_pcm"),
        ("product", "rptadv-gateway-media-sdk"),
        ("private-phone-host", package),
    ):
        manifest = tomllib.loads((ROOT / "rust" / host / "Cargo.toml").read_text())
        if host == "product":
            manifest = manifest["target"]['cfg(target_os = "linux")']
        sdk = manifest["dependencies"][alias]
        assert sdk.get("package", alias) == package, host
        assert sdk["path"] == "/usr/share/rpt-advanced/sdk/gateway-pcm-sdk", host
        assert not sdk.get("optional", False), host


def pcm_recipe_include(makefile: str, **env: str) -> str:
    # Ask only an extra, prerequisite-free target about its recipe environment.
    # Do not inherit the invoking gate's exported SDK settings or MAKEFLAGS.
    target = "__rptadv_pcm_recipe_environment"
    probe = (
        f".PHONY: {target}\n{target}:\n"
        "\t@printf '%s\\n' \"$$RPTADV_GATEWAY_PCM_INCLUDE\"\n"
    )
    return subprocess.check_output(
        ["make", "--no-print-directory", "-s", "-f", makefile, "-f", "-", target],
        cwd=ROOT,
        text=True,
        input=probe,
        env={"PATH": os.environ["PATH"], "LC_ALL": "C", **env},
    ).strip()


def test_make_exports_installed_pcm_and_supports_an_explicit_sdk() -> None:
    assert pcm_recipe_include("Makefile") == "/usr/include"
    staged = "/staged-sdk/usr/include"
    selected = pcm_recipe_include("Makefile", RPTADV_GATEWAY_PCM_INCLUDE=staged)
    assert selected == staged


def test_debian_uses_installed_pcm_with_or_without_tests() -> None:
    for profile, options in (("", ""), ("", "nocheck"), ("nocheck", "nocheck")):
        exported = pcm_recipe_include(
            "debian/rules",
            DEB_BUILD_PROFILES=profile,
            DEB_BUILD_OPTIONS=options,
            RPTADV_GATEWAY_PCM_INCLUDE="/unrelated/include",
        )
        assert exported == "/usr/include", (profile, options, exported)
        selected = pcm_recipe_include("Makefile", RPTADV_GATEWAY_PCM_INCLUDE=exported)
        assert selected == exported


def test_standalone_requires_asl_alpha5_with_webrtc_and_pcm_alpha4() -> None:
    source = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    runtime = depends(package_stanzas()["rpt-advanced"])
    assert "librptadv-gateway-pcm-dev (>= 0.1.0~alpha7-2)" in source
    assert "librptadv-gateway-pcm1 (>= 0.1.0~alpha4-1)" in runtime
    # Require a direct dependency. The alpha4 worker lacks the watchdog.
    assert "rpt-advanced-asl-gateway (>= 0.1.0~alpha4-1)" not in runtime
    clauses = [clause.strip() for clause in runtime.split(",")]
    assert "rpt-advanced-asl-gateway (>= 0.1.0~alpha5-1)" in clauses
    assert "rpt-advanced-webrtc-gateway (>= 0.1.0~alpha4-1)" in runtime


def test_sip_signaling_is_owned_by_the_external_provider() -> None:
    stanzas = package_stanzas()
    source = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    assert "librptadv-sip-adapter-dev (>= 0.1.0~alpha1-1) <!nocheck>" in source
    assert "libsofia-sip-ua-dev" not in source
    controller = depends(stanzas["rpt-advanced"])
    assert "rpt-advanced-phone-gateway (>= 0.1.0~alpha3-1)" in controller
    assert "libsofia-sip-ua0" not in controller
    assert "librptadv-sip-adapter2" not in controller
    for path in (ROOT / "debian").glob("*.install"):
        assert "librptadv_sip_adapter.so" not in path.read_text(), path
        assert "rptadv_sip_adapter.h" not in path.read_text(), path
    assert not (ROOT / "rust/sip-adapter").exists()


def test_standalone_installs_the_external_echolink_gateway() -> None:
    stanzas = package_stanzas()
    for host in ("rpt-advanced",):
        assert "rpt-advanced-echolink-gateway (>= 0.1.0~alpha2-1)" in depends(
            stanzas[host]
        )
        assert "librptadvecholink1" not in depends(stanzas[host])
    assert "librptadvecholink" not in depends(stanzas["librptadv-product3"])


def test_radio_product_dependency_does_not_require_the_asterisk_integration() -> None:
    stanzas = package_stanzas()
    source = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    assert "libusbradioplus-product-dev (>= 0.1.0~alpha41-1)" in source
    standalone = depends(stanzas["rpt-advanced"])
    assert "libusbradioplus-product1 (>= 0.1.0~alpha41-1)" in standalone
    assert "usbradioplus" not in standalone.replace("libusbradioplus-product1", "")
    for package in ("librptadv-product3",):
        assert "usbradioplus" not in depends(stanzas[package]).replace(
            "libusbradioplus-product1", ""
        )
        assert "librptadv-resolver-adapter1" not in depends(stanzas[package])
    # Product3 owns WebRTC playout in the standalone host.
    assert "librptadv-jitter-adapter1 (= ${binary:version})" in depends(
        stanzas["librptadv-product3"]
    )
    assert "libusbradioplus-product1 (>= 0.1.0~alpha41-1)" in depends(
        stanzas["librptadv-product3"]
    )
    assert "libusbradioplus-product-dev (>= 0.1.0~alpha41-1)" in depends(
        stanzas["librptadv-product-dev"]
    )


def test_codec_packages_require_the_provenance_release() -> None:
    stanzas = package_stanzas()
    source = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    minimum = "0.1.0~alpha2"
    assert "librptadv-codec-dev (>= 0.1.0~alpha3-1.deb13)" in source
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


def test_standalone_requires_the_shared_v1_english_pack() -> None:
    stanzas = package_stanzas()
    product = depends(stanzas["librptadv-product3"])
    assert "librptadv-product3 (= ${binary:version})" in depends(
        stanzas["rpt-advanced"]
    )
    assert "rpt-advanced-lang-en-us (>= 1.0.0-1)" in product
    assert "rpt-advanced-lang-en-us (<< 2~)" in product
    source = (ROOT / "debian/control").read_text().split("\n\n", 1)[0]
    assert "rpt-advanced-lang-en-us (>= 1.0.0-1) <!nocheck>" in source
    assert "rpt-advanced-lang-en-us (<< 2~) <!nocheck>" in source
    assert "rpt-advanced-lang-en-us" not in stanzas
    assert all(
        ".ftl" not in path.read_text() for path in (ROOT / "debian").glob("*.install")
    )
    assert not (ROOT / "messages/en-US.ftl").exists()
    assert "messages/en-US.ftl" not in (ROOT / "Makefile").read_text()


def test_jitter_runtime_and_development_manifests() -> None:
    stanzas = package_stanzas()
    runtime = stanzas["librptadv-jitter-adapter1"]
    assert "librptadv-system-jitter1 (>= 0.1.1)" in depends(runtime)
    assert "librptadv-system-jitter-dev" in depends(
        stanzas["librptadv-jitter-adapter-dev"]
    )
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
    assert "librptadv-system-resolver1 (>= 0.1.0)" in depends(
        stanzas["librptadv-resolver-adapter1"]
    )
    assert "librptadv-system-resolver-dev" in depends(
        stanzas["librptadv-resolver-adapter-dev"]
    )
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
    for host in ("rpt-advanced",):
        assert "rpt-advanced-api (>= 0.1.0~alpha3-1)" in depends(stanzas[host])
        assert "rpt-advanced-watchdog" not in depends(stanzas[host])
        assert "Breaks: rpt-advanced-watchdog (<< 0.1.0~alpha4-1)" in stanzas[host]
    assert "rpt-advanced-api" not in stanzas["librptadv-product3"]
    assert "rpt-advanced-watchdog" not in stanzas["librptadv-product3"]


def test_site_packages_are_optional_and_separately_installable() -> None:
    stanzas = package_stanzas()
    for name in ("gpiod", "hwmon"):
        runtime = f"librptadv-{name}-adapter1"
        assert f"librptadv-system-{name}1 (>= 0.1.1)" in depends(stanzas[runtime])
        sdk = stanzas[f"librptadv-{name}-adapter-dev"]
        assert f"librptadv-system-{name}-dev" in depends(sdk)
        assert f"{runtime} (= ${{binary:version}})" in depends(
            stanzas[f"librptadv-{name}-adapter-dev"]
        )
        for entry in ("rpt-advanced", "librptadv-product3"):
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


def test_retired_host_is_not_implicitly_removed_or_replaced() -> None:
    # Existing app packages retain their version-locked cohort; a later binary
    # must neither replace them nor present itself as an automatic migration.
    retired = ("app-rpt-advanced", "librptadv-control-asterisk-adapter1")
    control = (ROOT / "debian/control").read_text()
    for line in control.splitlines():
        if line.startswith(("Breaks:", "Conflicts:", "Replaces:", "Provides:")):
            assert not any(name in line for name in retired), line
    rules = (ROOT / "debian/rules").read_text()
    assert "dh-sequence-asterisk" not in control
    assert "DEB_BUILD_PROFILES" not in rules
    for path in (ROOT / "debian").iterdir():
        if path.suffix in (".postinst", ".preinst", ".postrm", ".prerm"):
            contents = path.read_text()
            assert not any(name in contents for name in retired), path.name


if __name__ == "__main__":
    tests = (
        test_standalone_package_is_independent_from_asterisk_adapter,
        test_operator_cli_installs_independently_from_radio_hosts,
        test_each_install_set_contains_only_its_entrypoint,
        test_standalone_package_declares_its_native_runtime_providers,
        test_standalone_requires_paired_media_providers,
        test_network_build_profiles_keep_the_required_sdks,
        test_pcm_sdk_tracks_the_reviewed_release_for_every_host,
        test_make_exports_installed_pcm_and_supports_an_explicit_sdk,
        test_debian_uses_installed_pcm_with_or_without_tests,
        test_standalone_requires_asl_alpha5_with_webrtc_and_pcm_alpha4,
        test_codec_packages_require_the_provenance_release,
        test_sip_signaling_is_owned_by_the_external_provider,
        test_standalone_installs_the_external_echolink_gateway,
        test_radio_product_dependency_does_not_require_the_asterisk_integration,
        test_standalone_package_declares_its_service_account_provisioner,
        test_standalone_service_allows_only_the_fixed_api_socket_directory,
        test_retired_host_is_not_implicitly_removed_or_replaced,
        test_resolver_runtime_and_development_manifests,
        test_standalone_requires_the_shared_v1_english_pack,
        test_jitter_runtime_and_development_manifests,
        test_factory_catalog_has_a_compatible_separate_provider,
        test_site_packages_are_optional_and_separately_installable,
        test_only_host_packages_require_the_api_and_break_old_watchdogs,
    )
    for test in tests:
        test()
    print(f"{len(tests)} standalone package-combination checks passed")
