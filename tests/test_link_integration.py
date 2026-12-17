#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""! @brief Exchange real IAX audio between two isolated rpt_advanced processes."""

import contextlib
import os
import re
import socket
import subprocess
import tempfile
import time
from pathlib import Path

from asterisk_working_store import WorkingStore
from test_asterisk_integration import cli as asterisk_cli

# Map test labels to actual UUIDs only when sending commands to their owned controller.
stores = {}


def cli(configuration, command):
    words = command.split()
    if len(words) > 3 and words[:2] == ["rpt_advanced", "link"]:
        store = stores[configuration]
        if words[3] in store.ports:
            words[3] = store.identity(words[3])
        command = " ".join(words)
    return asterisk_cli(configuration, command)


@contextlib.contextmanager
def reserve_udp_port():
    """! @brief Reserve an IPv4 loopback UDP port until the server launches.
    @return Context yielding the bound socket and its port number.
    """
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as endpoint:
        endpoint.bind(("127.0.0.1", 0))
        yield endpoint, endpoint.getsockname()[1]


def reverse_ready(channels: str, status: str, node: str) -> bool:
    """Require the previous IAX call to be gone before reversing its direction."""
    return (
        "IAX2/" not in channels
        and f"rpt_advanced: {node} has no active links\n" in status
    )


def verify_reverse_ready() -> None:
    """An empty Asterisk channel list must not mask a retained controller peer."""
    states = [
        ("", "rpt_advanced: 508422 has 1 link\n"),
        ("", "rpt_advanced: 508422 has no active links\n"),
    ]
    assert [
        reverse_ready(channels, status, "508422") for channels, status in states
    ] == [
        False,
        True,
    ]


@contextlib.contextmanager
def server(
    directory,
    modules,
    node,
    peer,
    listener,
    peer_port,
    codec,
    radio,
    load_resample=True,
    denied=False,
):
    """! @brief Own an isolated IAX/radio server and always terminate it.
    @param directory Test-owned configuration directory.
    @param modules Staged installed module directory.
    @param node Local node identity.
    @param peer Remote node identity.
    @param listener Reserved local IAX UDP socket, released immediately before launch.
    @param peer_port Remote IAX UDP port.
    @param codec Permitted IAX codec.
    @param radio Phased synthetic receiver name.
    @param load_resample Whether to load Asterisk's rate translator for a control case.
    @param denied Select a scoped ACL that rejects this peer.
    @return Context yielding CLI configuration and output log paths.
    Channel reservation precedes activation and owner publication. Require the
    fixture's callback-ready marker plus installed-controller status before yielding.
    """
    local_port = listener.getsockname()[1]
    directory.mkdir()
    configuration = directory / "asterisk.conf"
    configuration.write_text(
        "[directories]\n"
        + "".join(
            f"{name} => {directory}\n"
            for name in (
                "astetcdir",
                "astrundir",
                "astlogdir",
                "astvarlibdir",
                "astdbdir",
                "astspooldir",
            )
        )
        + f"astmoddir => {modules}\n",
        encoding="utf-8",
    )
    module_names = [
        "res_crypto",
        "res_timing_timerfd",
        "codec_ulaw",
        "func_channel",
        "pbx_config",
        "chan_iax2",
        "chan_rpt_fixture",
        "app_rpt_advanced",
    ]
    if load_resample:
        module_names.insert(3, "codec_resample")
    (directory / "modules.conf").write_text(
        "[modules]\nautoload=no\n"
        + "".join(f"load={name}.so\n" for name in module_names),
        encoding="utf-8",
    )
    (directory / "iax.conf").write_text(
        f"[general]\nbindport={local_port}\nbindaddr=127.0.0.1\ndisallow=all\nallow={codec}\n"
        "[radio]\ntype=user\ncontext=incoming\nrequirecalltoken=no\n"
        f"disallow=all\nallow={codec}\n",
        encoding="utf-8",
    )
    (directory / "extensions.conf").write_text(
        f"[incoming]\nexten => {node},1,RptAdvanced({node})\n", encoding="utf-8"
    )
    store = WorkingStore(directory)
    stores[configuration] = store
    logfile = directory / "console.log"
    with store.api(), logfile.open("w", encoding="utf-8") as output:
        listener.close()
        process = subprocess.Popen(
            ["asterisk", "-f", "-C", str(configuration)],
            stdin=subprocess.DEVNULL,
            env=store.environment,
            **store.station_process,
            stdout=output,
            stderr=subprocess.STDOUT,
        )
        try:
            deadline = time.monotonic() + 30
            store.start()
            store.station(node, radio, "half")
            store.asl(node, local_port, peer, peer_port, denied)
            store.enabled(node)
            while True:
                if process.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError("network test Asterisk did not start")
                if (directory / "asterisk.ctl").exists():
                    try:
                        if (
                            f"rpt_fixture ready RadioPlusAdvanced/{radio}"
                            in logfile.read_text(encoding="utf-8", errors="replace")
                            and "RadioPlusAdvanced"
                            in cli(configuration, "core show channels concise")
                            and "local-rx:"
                            in cli(configuration, f"rpt_advanced link status {node}")
                        ):
                            break
                    except subprocess.CalledProcessError:
                        pass
                time.sleep(0.1)
            yield configuration, logfile
        except BaseException:
            print(
                f"Asterisk fixture {radio} codec={codec} local_port={local_port} "
                f"peer_port={peer_port} pid={process.pid}",
                flush=True,
            )
            print(logfile.read_text(encoding="utf-8", errors="replace"))
            raise
        finally:
            stores.pop(configuration, None)
            process.terminate()
            try:
                process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=30)


def same_server(modules):
    """! @brief Verify one Asterisk process can originate and admit its own IAX call.
    @param modules Staged module directory.
    @return None; assertions require both node endpoints and complete cleanup.
    """
    with (
        tempfile.TemporaryDirectory(prefix="rpt-advanced-same-server-") as temporary,
        reserve_udp_port() as (listener, endpoint),
    ):
        Path(temporary).chmod(0o711)
        directory = Path(temporary) / "server"
        with server(
            directory,
            modules,
            "524950",
            "508422",
            listener,
            endpoint,
            "ulaw",
            "network-a",
        ) as (configuration, _):
            (directory / "extensions.conf").write_text(
                "[incoming]\n"
                "exten => 524950,1,RptAdvanced(524950)\n"
                "exten => 508422,1,RptAdvanced(508422)\n",
                encoding="utf-8",
            )
            store = stores[configuration]
            store.station("508422", "network-b", "half")
            store.asl("508422", endpoint, "524950", endpoint)
            store.enabled("508422")
            cli(configuration, "dialplan reload")
            cli(configuration, "module reload app_rpt_advanced.so")
            result = cli(configuration, "rpt_advanced link connect 524950 508422")
            assert "completed" in result, result
            channels = cli(configuration, "core show channels concise")
            assert channels.count("IAX2/") >= 2, channels
            result = cli(configuration, "rpt_advanced link disconnect 524950 508422")
            assert "completed" in result, result
            deadline = time.monotonic() + 5
            while "IAX2/" in cli(configuration, "core show channels concise"):
                assert time.monotonic() < deadline, "same-server peer was not released"
                time.sleep(0.05)
            print("same-server IAX admission and disconnect passed")


def assert_iax_native_codec(configuration, codec):
    """! @brief Assert that every active IAX channel retained the negotiated wire codec.
    @param configuration Isolated Asterisk configuration file.
    @param codec Expected IAX native codec name.
    @return None; assertions require at least one matching channel and exact native formats.
    """
    channels = [
        line.partition("!")[0]
        for line in cli(configuration, "core show channels concise").splitlines()
        if line.startswith("IAX2/")
    ]
    assert channels, "no IAX channels were active"
    for channel in channels:
        detail = cli(configuration, f"core show channel {channel}")
        native = next(
            line
            for line in detail.splitlines()
            if line.strip().startswith("NativeFormats:")
        )
        assert codec in native, detail


def rate_adapter(modules):
    """! @brief Bridge legacy and wideband wire rates without codec_resample.
    @param modules Staged installed module directory.
    @return None; assertions require bidirectional peer audio at native local rate.
    """
    for codec in ("ulaw", "slin16"):
        with (
            tempfile.TemporaryDirectory(
                prefix="rpt-advanced-rate-adapter-"
            ) as temporary,
            reserve_udp_port() as (first_listener, first_port),
            reserve_udp_port() as (second_listener, second_port),
        ):
            directory = Path(temporary)
            directory.chmod(0o711)
            with (
                server(
                    directory / "a",
                    modules,
                    "524950",
                    "508422",
                    first_listener,
                    second_port,
                    codec,
                    "network-a",
                    load_resample=False,
                ) as first,
                server(
                    directory / "b",
                    modules,
                    "508422",
                    "524950",
                    second_listener,
                    first_port,
                    codec,
                    "network-b",
                    load_resample=False,
                ) as second,
            ):
                result = cli(first[0], "rpt_advanced link connect 524950 508422")
                assert "completed" in result, result
                time.sleep(3)
                for configuration, _ in (first, second):
                    assert_iax_native_codec(configuration, codec)
                result = cli(first[0], "rpt_advanced link disconnect 524950 508422")
                assert "completed" in result, result
                deadline = time.monotonic() + 5
                while True:
                    states = [
                        (
                            stores[configuration].identity(node),
                            cli(configuration, "core show channels concise"),
                            cli(configuration, f"rpt_advanced link status {node}"),
                        )
                        for configuration, node in (
                            (first[0], "524950"),
                            (second[0], "508422"),
                        )
                    ]
                    if all(
                        reverse_ready(channels, status, node)
                        for node, channels, status in states
                    ):
                        break
                    assert time.monotonic() < deadline, (
                        f"peer was not released before reverse dial: {states}"
                    )
                    time.sleep(0.05)
                result = cli(second[0], "rpt_advanced link connect 508422 524950")
                assert "completed" in result, result
                time.sleep(3)
                for configuration, _ in (first, second):
                    assert_iax_native_codec(configuration, codec)
                for configuration, _ in (first, second):
                    for key in list(stores[configuration].ports):
                        stores[configuration].remove(key)
                    cli(configuration, "module reload app_rpt_advanced.so")
                for configuration, logfile in (first, second):
                    recorded = re.findall(
                        r"rpt_fixture network remote=(\d+)",
                        logfile.read_text(encoding="utf-8"),
                    )
                    assert recorded and int(recorded[-1]) > 0, logfile.read_text()
                    assert "IAX2/" not in cli(
                        configuration, "core show channels concise"
                    )
                print(
                    f"native 48 kHz to {codec} peer-rate adapter passed without codec_resample"
                )


def dtmf_links(modules):
    """! @brief Decode real PCM tones to connect and disconnect an IAX peer.
    @param modules Staged module directory.
    @return None; both actions must arise from the synthetic receiver's tones.
    """
    with (
        tempfile.TemporaryDirectory(prefix="rpt-advanced-dtmf-") as temporary,
        reserve_udp_port() as (first_listener, first_port),
        reserve_udp_port() as (second_listener, second_port),
    ):
        directory = Path(temporary)
        directory.chmod(0o711)
        with (
            server(
                directory / "b",
                modules,
                "508422",
                "524950",
                second_listener,
                first_port,
                "ulaw",
                "network-b",
            ) as second,
            server(
                directory / "a",
                modules,
                "524950",
                "508422",
                first_listener,
                second_port,
                "ulaw",
                "network-dtmf",
            ) as first,
        ):
            endpoints = (
                (first[0], "524950", "508422"),
                (second[0], "508422", "524950"),
            )

            def observations():
                return [
                    (
                        stores[configuration].identity(local),
                        remote,
                        cli(configuration, f"rpt_advanced link status {local}"),
                        cli(configuration, "core show channels concise"),
                    )
                    for configuration, local, remote in endpoints
                ]

            # Only receiver PCM originates an action. Provisional IAX channels alone
            # do not prove that either controller admitted the opposite station.
            deadline = time.monotonic() + 15
            while True:
                observed = observations()
                if all(
                    f"  {remote}: transceive rx-missing=" in status
                    and any(line.startswith("IAX2/") for line in channels.splitlines())
                    for _, remote, status, channels in observed
                ):
                    break
                assert time.monotonic() < deadline, ("DTMF connect", observed)
                time.sleep(0.1)

            origin = stores[first[0]]
            path = f"/api/v1/status/ports/{origin.identity('524950')}/"
            expected = {
                "selected_count": 1,
                "removed_count": 1,
                "peer_nodes": ["508422"],
            }
            deadline = time.monotonic() + 15
            while True:
                observed = observations()
                code, _, body = origin.request("GET", path)
                assert code == 200, (path, code)
                receipt = body["status"]["last_disconnect"]
                if receipt == expected and all(
                    reverse_ready(channels, status, local)
                    for local, _, status, channels in observed
                ):
                    break
                assert time.monotonic() < deadline, (
                    "DTMF disconnect",
                    observed,
                    receipt,
                )
                time.sleep(0.1)
            print(
                "received DTMF connect/hash and disconnect/timeout at fixed 48 kHz passed"
            )


def main():
    """! @brief Test narrowband and wideband IAX audio plus connected reload cleanup.
    @return None; assertions require bidirectional remote audio.
    """
    verify_reverse_ready()
    modules = Path(os.environ["RPT_TEST_MODULE_DIR"]).resolve()
    candidates = list(Path("/usr/lib").glob("*/asterisk/modules/chan_iax2.so"))
    candidates += list(Path("/usr/lib/asterisk/modules").glob("chan_iax2.so"))
    assert candidates, "ASL3 test image lacks IAX2"
    for library in candidates[0].parent.glob("*.so"):
        destination = modules / library.name
        if not destination.exists():
            destination.symlink_to(library)
    for codec in ("ulaw", "slin16"):
        with (
            tempfile.TemporaryDirectory(prefix="rpt-advanced-iax-") as temporary,
            reserve_udp_port() as (first_listener, first_port),
            reserve_udp_port() as (second_listener, second_port),
        ):
            directory = Path(temporary)
            directory.chmod(0o711)
            with (
                server(
                    directory / "a",
                    modules,
                    "524950",
                    "508422",
                    first_listener,
                    second_port,
                    codec,
                    "network-a",
                ) as first,
                server(
                    directory / "b",
                    modules,
                    "508422",
                    "524950",
                    second_listener,
                    first_port,
                    codec,
                    "network-b",
                    denied=True,
                ) as second,
            ):
                for configuration, _ in (first, second):
                    cli(configuration, "iax2 set debug on")
                rejected = cli(first[0], "rpt_advanced link connect 524950 508422")
                assert "failed" in rejected, rejected
                receiver = stores[second[0]]
                collection = receiver.ports["508422"] + "protocols/allstarlink/"
                account = receiver.request("GET", collection)[2]["_links"]["item"][0][
                    "href"
                ]
                values = {
                    "node_number": 508422,
                    "iax": {"registration_url": "", "local_port": second_port},
                    "directory_file": "",
                    "lookup_method": "file",
                    "static_nodes": {
                        "524950": {
                            "host": "127.0.0.1",
                            "port": first_port,
                            "source": "127.0.0.1",
                        }
                    },
                }
                receiver.edit("PUT", account, {"configuration": values})
                reloaded = cli(second[0], "module reload app_rpt_advanced.so")
                # Asterisk's CLI exit status does not report module reload failure.
                assert "reloaded successfully" in reloaded, reloaded
                result = cli(first[0], "rpt_advanced link connect 524950 508422")
                if "completed" not in result:
                    for configuration, node in (
                        (first[0], "524950"),
                        (second[0], "508422"),
                    ):
                        for command in (
                            "core show channels concise",
                            "iax2 show channels",
                            f"rpt_advanced link status {node}",
                        ):
                            print(configuration, command, cli(configuration, command))
                assert "completed" in result, result
                for configuration, _ in (first, second):
                    cli(configuration, "iax2 set debug off")
                time.sleep(3)
                for configuration, _ in (first, second):
                    channels = cli(configuration, "core show channels concise")
                    assert "IAX2/" in channels, channels
                for _ in range(6):
                    for configuration, _ in (first, second):
                        cli(configuration, "module reload app_rpt_advanced.so")
                    time.sleep(0.03)
                    for configuration, _ in (first, second):
                        assert "IAX2/" in cli(
                            configuration, "core show channels concise"
                        )
                result = cli(first[0], "rpt_advanced link disconnect 524950 508422")
                assert "completed" in result, result
                deadline = time.monotonic() + 5
                while True:
                    states = [
                        (
                            stores[configuration].identity(node),
                            cli(configuration, "core show channels concise"),
                            cli(configuration, f"rpt_advanced link status {node}"),
                        )
                        for configuration, node in (
                            (first[0], "524950"),
                            (second[0], "508422"),
                        )
                    ]
                    if all(
                        reverse_ready(channels, status, node)
                        for node, channels, status in states
                    ):
                        break
                    assert time.monotonic() < deadline, (
                        f"remote peer was not reaped: {states}"
                    )
                    time.sleep(0.05)
                result = cli(second[0], "rpt_advanced link connect 508422 524950")
                assert "completed" in result, result
                time.sleep(1)
                for configuration, _ in (first, second):
                    for key in list(stores[configuration].ports):
                        stores[configuration].remove(key)
                    cli(configuration, "module reload app_rpt_advanced.so")
                for configuration, logfile in (first, second):
                    recorded = re.findall(
                        r"rpt_fixture network remote=(\d+)", logfile.read_text()
                    )
                    assert recorded and int(recorded[-1]) > 0, logfile.read_text()
                    assert "IAX2/" not in cli(
                        configuration, "core show channels concise"
                    )
                print(f"bidirectional IAX {codec} audio and connected reload passed")
    same_server(modules)
    rate_adapter(modules)
    dtmf_links(modules)


if __name__ == "__main__":
    main()
