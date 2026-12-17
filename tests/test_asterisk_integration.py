#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""! @brief Load, reload, and unload the built module in an isolated Asterisk process."""

import math
import os
import re
import shutil
import subprocess
import tempfile
import time
import wave
from pathlib import Path

from asterisk_working_store import WorkingStore


def cli(configuration: Path, command: str) -> str:
    """! @brief Execute one CLI command against the test-owned Asterisk socket.
    @param configuration Test configuration path.
    @param command Asterisk CLI command.
    @return Captured CLI output; failures raise an exception.
    """
    return subprocess.run(
        ["asterisk", "-C", str(configuration), "-rx", command],
        check=True,
        capture_output=True,
        text=True,
        timeout=30,
    ).stdout


def assert_asl_modules_absent(configuration: Path) -> None:
    """! @brief Confirm the generic module starts without known ASL3 resource modules.
    @param configuration Isolated Asterisk configuration.
    @return None; assertions reject an unexpected runtime module dependency.

    The test runs before the separate test-only radio fixture is copied into
    the module directory.  AllStarLink wire compatibility remains covered
    elsewhere; this only proves that the controller does not load ASL3's
    repeater/resource modules to start.
    """
    for module in (
        "app_rpt.so",
        "res_usbradio.so",
        "chan_usbradio.so",
        "chan_simpleusb.so",
        "chan_voter.so",
    ):
        listing = cli(configuration, f"module show like {module}")
        assert "0 modules loaded" in listing, listing


def audio_case(
    configuration: Path,
    radio_configuration: WorkingStore,
    logfile: Path,
    process: subprocess.Popen,
) -> None:
    """! @brief Exchange direct 48 kHz radios with current fixed-native settings.
    @param configuration Isolated Asterisk configuration.
    @param radio_configuration Controller configuration to replace.
    @param logfile Test-owned diagnostic output.
    @param process Running isolated Asterisk.
    @return None; assertions verify transport and duplex behavior.
    """
    offset = len(logfile.read_text(encoding="utf-8", errors="replace"))
    for name in ("full", "half"):
        radio_configuration.station(name, name, name)
        radio_configuration.telemetry(
            name,
            "identifiers",
            "periodic",
            {"morse": {"text": "E"}, "timing": {"interval_ms": 50}},
        )
        radio_configuration.enabled(name)
    cli(configuration, "module reload app_rpt_advanced.so")
    deadline = time.monotonic() + 30
    while (
        logfile.read_text(encoding="utf-8", errors="replace")[offset:].count(
            "rpt_fixture ready "
        )
        < 2
    ):
        if process.poll() is not None or time.monotonic() >= deadline:
            raise TimeoutError("radio exchange did not complete")
        time.sleep(0.1)
    for name in ("full", "half"):
        radio_configuration.remove(name)
    cli(configuration, "module reload app_rpt_advanced.so")
    records = re.findall(
        r"rpt_fixture RadioPlusAdvanced/(full|half) ticks=(\d+) "
        r"writes=(\d+) nonzero=(\d+) early=(\d+) keys=(\d+) unkeys=(\d+)",
        logfile.read_text(encoding="utf-8", errors="replace")[offset:],
    )
    assert len(records) == 2, records
    for name, *values in records:
        ticks, writes, nonzero, early, keys, unkeys = map(int, values)
        assert writes >= 30 and ticks == writes, records
        assert nonzero > 0 and keys > 0 and unkeys == keys, records
        assert (early > 0) == (name == "full"), records
    print(f"Asterisk direct 48 kHz audio: {records}")


def media_case(configuration, radio_configuration, logfile, process) -> None:
    """! @brief Verify real file preparation and carrier-triggered Morse output.
    @param configuration Isolated Asterisk CLI configuration.
    @param radio_configuration Controller configuration path.
    @param logfile Fixture observations.
    @param process Test-owned running Asterisk.
    @return None; assertions require both prepared and fallback audio.
    """
    source = radio_configuration.directory / "identifier.wav"
    with wave.open(str(source), "wb") as output:
        output.setparams((1, 2, 48000, 0, "NONE", "not compressed"))
        output.writeframes(
            b"".join(
                round(2345 * math.sin(math.tau * 1450 * index / 48000)).to_bytes(
                    2, "little", signed=True
                )
                for index in range(48000)
            )
        )
    offset = len(logfile.read_text(encoding="utf-8", errors="replace"))
    radio_configuration.station("media", "media")
    radio_configuration.telemetry(
        "media",
        "identifiers",
        "periodic",
        {
            "file": str(source),
            "morse": {"text": "E", "frequency_hz": 800},
            "timing": {"interval_ms": 50},
            "regardless_of_activity": True,
        },
    )
    radio_configuration.enabled("media")
    cli(configuration, "module reload app_rpt_advanced.so")
    deadline = time.monotonic() + 30
    while (
        "rpt_fixture ready RadioPlusAdvanced/media"
        not in logfile.read_text(encoding="utf-8", errors="replace")[offset:]
    ):
        if process.poll() is not None or time.monotonic() >= deadline:
            raise TimeoutError("prepared identifier exchange did not complete")
        time.sleep(0.1)
    radio_configuration.remove("media")
    cli(configuration, "module reload app_rpt_advanced.so")
    records = re.findall(
        r"rpt_fixture media file=(\d+) morse=(\d+)",
        logfile.read_text(encoding="utf-8", errors="replace")[offset:],
    )
    assert len(records) == 1 and all(int(value) > 0 for value in records[0]), records
    print(f"Asterisk prepared-file and receive Morse fallback: {records}")


def announcement_case(configuration, radio_configuration, logfile, process) -> None:
    """! @brief Verify a periodic announcement waits for half-duplex receiver release.
    @param configuration Isolated Asterisk configuration.
    @param radio_configuration Controller configuration path.
    @param logfile Fixture observations.
    @param process Test-owned running Asterisk.
    @return None; assertions require balanced post-receive Morse transmission.
    """
    offset = len(logfile.read_text(encoding="utf-8", errors="replace"))
    radio_configuration.station("half", "half", "half")
    radio_configuration.profile(
        "half", "tx/signaling/", {"ptt": {"timing": {"hang_ms": 20}}}
    )
    radio_configuration.telemetry(
        "half",
        "announcements",
        "idle",
        {"timing": {"interval_ms": 50}, "morse": {"text": "E"}},
    )
    radio_configuration.enabled("half")
    cli(configuration, "module reload app_rpt_advanced.so")
    deadline = time.monotonic() + 30
    while (
        "rpt_fixture ready RadioPlusAdvanced/half"
        not in logfile.read_text(encoding="utf-8", errors="replace")[offset:]
    ):
        if process.poll() is not None or time.monotonic() >= deadline:
            raise TimeoutError("periodic announcement exchange did not complete")
        time.sleep(0.1)
    radio_configuration.remove("half")
    cli(configuration, "module reload app_rpt_advanced.so")
    records = re.findall(
        r"rpt_fixture RadioPlusAdvanced/half ticks=(\d+) writes=(\d+) "
        r"nonzero=(\d+) early=(\d+) keys=(\d+) unkeys=(\d+)",
        logfile.read_text(encoding="utf-8", errors="replace")[offset:],
    )
    assert len(records) == 1, records
    ticks, writes, nonzero, early, keys, unkeys = map(int, records[0])
    assert ticks >= writes >= 30 and nonzero > 0 and early == 0, records
    # A short fixture interval deliberately permits more than one idle cycle.
    assert keys == unkeys and keys > 0, records
    print(f"Asterisk half-duplex periodic announcement: {records}")


def main() -> None:
    """! @brief Verify the real module ABI and always stop the test-owned process.
    @return None; failures raise an exception.
    """
    with tempfile.TemporaryDirectory(prefix="rpt-advanced-asterisk-") as temporary:
        directory = Path(temporary)
        module_directory = Path(os.environ["RPT_TEST_MODULE_DIR"])
        configuration = directory / "asterisk.conf"
        configuration.write_text(
            "[directories]\n"
            f"astetcdir => {directory}\n"
            f"astmoddir => {module_directory}\n"
            f"astrundir => {directory}\n"
            f"astlogdir => {directory}\n"
            f"astvarlibdir => {directory}\n"
            f"astdbdir => {directory}\n"
            f"astspooldir => {directory}\n",
            encoding="utf-8",
        )
        (directory / "modules.conf").write_text(
            "[modules]\nautoload=no\nload=app_rpt_advanced.so\n", encoding="utf-8"
        )
        radio_configuration = WorkingStore(directory)
        logfile = directory / "console.log"
        with radio_configuration.api(), logfile.open("w", encoding="utf-8") as output:
            process = subprocess.Popen(
                ["asterisk", "-f", "-C", str(configuration)],
                stdin=subprocess.DEVNULL,
                env=radio_configuration.environment,
                **radio_configuration.station_process,
                stdout=output,
                stderr=subprocess.STDOUT,
            )
            try:
                deadline = time.monotonic() + 90
                while not (directory / "asterisk.ctl").exists():
                    if process.poll() is not None:
                        raise RuntimeError("test Asterisk exited during startup")
                    if time.monotonic() >= deadline:
                        raise TimeoutError(
                            "test Asterisk did not create its control socket"
                        )
                    time.sleep(0.1)
                while True:
                    try:
                        listing = cli(
                            configuration, "module show like app_rpt_advanced"
                        )
                    except subprocess.CalledProcessError:
                        listing = ""
                    if (
                        "app_rpt_advanced.so" in listing
                        and "Running" in listing
                        and "Not Running" not in listing
                    ):
                        break
                    if process.poll() is not None or time.monotonic() >= deadline:
                        raise RuntimeError(f"module did not start: {listing}")
                    time.sleep(0.1)
                assert_asl_modules_absent(configuration)
                radio_configuration.start()
                radio_configuration.station("usb", "full")
                previously_disabled = radio_configuration.disabled_revision("usb")
                radio_configuration.enabled("usb", reject=True)
                cli(configuration, "module reload app_rpt_advanced.so")
                listing = cli(configuration, "module show like app_rpt_advanced")
                assert "Running" in listing and "Not Running" not in listing, listing
                # No driver is loaded: the rejected active node must not replace
                # the original disabled configuration. Restore a valid reload
                # before testing a fresh module load in this same process.
                radio_configuration.restore_disabled("usb", previously_disabled)
                radio_configuration.enabled("usb", False)
                cli(configuration, "module reload app_rpt_advanced.so")
                cli(configuration, "module unload app_rpt_advanced.so")
                listing = cli(configuration, "module show like app_rpt_advanced")
                assert "0 modules loaded" in listing, listing
                cli(configuration, "module load app_rpt_advanced.so")
                listing = cli(configuration, "module show like app_rpt_advanced")
                assert (
                    "Running" in listing
                    and "Not Running" not in listing
                    and process.poll() is None
                ), listing
                # The fixture is copied only into this test's staging tree; it is
                # not an install artifact and cannot access USB hardware.
                shutil.copyfile(
                    "build/chan_rpt_fixture.so",
                    module_directory / "chan_rpt_fixture.so",
                )
                cli(configuration, "module load chan_rpt_fixture.so")
                radio_configuration.start()
                audio_case(configuration, radio_configuration, logfile, process)
                announcement_case(configuration, radio_configuration, logfile, process)
                media_case(configuration, radio_configuration, logfile, process)
                cli(configuration, "module unload chan_rpt_fixture.so")
                assert "0 modules loaded" in cli(
                    configuration, "module show like chan_rpt_fixture"
                )
            except BaseException:
                print(logfile.read_text(encoding="utf-8", errors="replace"))
                raise
            finally:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=30)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=30)
        print("isolated Asterisk load/reload/unload integration passed")


if __name__ == "__main__":
    main()
