# RPT Advanced operator manual

Use this manual to set up a Standalone station, check its audio and links, and recover a saved configuration. It covers Debian 13 on 64-bit Raspberry Pi and Intel or AMD PCs.

## Choose your starting point

- **New Standalone station** — [Install the packages and provision a station](install.md). Prepare the local credentials before starting the service.
- **Existing station** — [Inspect and change the configuration](configuration.md). Check the active revision after an apply or reload.
- **SD appliance** — [Use the console and plan recovery](appliance.md). Check the image and package versions before starting a migration.

## Operate the station

[Radio operation](implementation-status.md) covers station identification, audio and controls. For network calls, choose [AllStarLink](allstarlink-status.md) or [EchoLink](echolink.md). On a half-duplex station, use a controlled remote audio return to check playback. A local repeat is only expected when the station is configured to repeat.

These releases are alpha software. Verify receive and transmit audio, PTT release, scheduled identification and link behavior on an isolated test setup before putting the station on air.

## Command and file reference

| Page | Use |
| --- | --- |
| [rpt-advanced-cli(1)](../man/rpt-advanced-cli.1.md) | Inspect status and submit authorized changes |
| [rpt_advanced.service.json(5)](../man/rpt_advanced.service.json.5.md) | Check the service file and its credential names |
| [rpt-advanced(8)](../man/rpt-advanced.8.md) | Check providers and run the station |
| [rpt-advanced-store(8)](../man/rpt-advanced-store.8.md) | Inspect, back up and restore a store |
| [rpt-advanced-management(8)](../man/rpt-advanced-management.8.md) | Manage the appliance and offline recovery |

## Versions covered

The Standalone and CLI references cover `rpt-advanced 0.1.0~alpha39-1` and
`rpt-advanced-cli 0.1.0~alpha39-1`. The store and management references cover
`rpt-advanced-management 0.1.0~alpha5-1`. [Installation](install.md#packages-in-the-alpha39-reference-installation)
lists the companion package versions. [Appliance instructions](appliance.md)
identify the separate versions supplied on the image.

Open this manual at `/usr/share/doc/rpt-advanced-doc/index.html`. To read a reference in a terminal with the Debian manual reader installed, use `man 8 rpt-advanced` or `man 5 rpt_advanced.service.json`. After updating the documentation package, reopen the page. The station can keep running.
