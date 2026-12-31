# Install RPT Advanced Standalone

This chapter covers controller `0.1.0~alpha39-1` on Debian 13 (trixie).
Use a 64-bit Raspberry Pi (`arm64`) or an Intel or AMD machine (`amd64`).
For an appliance image, follow the [appliance guide](appliance.md) for
first boot or migration. An appliance may already have a working store,
client certificates and an active station. In that case, start with
the section **Check the running station** below.

The controller runs the station. A separate API service accepts local
HTTPS connections. The management package supplies the store utility
and a separately provisioned appliance service. Installing the packages
alone leaves a new station without a configuration.

## Before changing an existing station

Arrange local recovery access and a maintenance window. A station
restart disconnects live links. Configured permanent links retry.
Keep the radio off the air during setup and use a dummy load for
transmit checks.

1. Save the running package versions and the active configuration
   revision. Record the station's existing service document, systemd
   overrides and credential assignments.
2. Keep the previous boot medium offline. Secure a verified backup of
   the store and preserve the matching keys separately. Losing a required
   key can make a backup unusable. See
   [rpt-advanced-store(8)](../man/rpt-advanced-store.8.md).
3. Finish any certificate rotation already in progress. When upgrading
   an appliance, use its migration procedure to preserve the local
   certificate authority and transfer certificate renewal.
4. If the old controller handled HTTPS itself, review the credential
   assignments below before restarting. Upgrade the API and any
   installed watchdog together with the controller. Check that the
   station owns the protected control socket directory and that the
   API group can traverse it.

Keep the existing service document and store. Skip the new-store
procedure on every upgrade.

You can check a staged native backup before taking the station down.
Run `rpt-advanced-store verify-restore BACKUP UUID KEY_ID` with the store
credentials available. Use the backup directory and the trusted store
UUID and write key identifier. Check the captured desired revision,
required key IDs and any last known good revision. Resolve discrepancies
before proceeding. The check leaves the store unchanged.

## Check the signed package source

These commands assume the signed USBRadioPlus APT source for trixie
is configured. Check the keyring named by its `Signed-By` setting.
For the standard keyring path, run

```sh
dpkg --print-architecture
gpg --show-keys --with-fingerprint /etc/apt/keyrings/usbradioplus.gpg
```

The archive key fingerprint for this release is
`A0D5 A79E 0F5C 45E9 E636 7995 0951 502B AC79 5E55`.
Stop if the key differs or APT reports a signature error.

```sh
sudo apt-get update
apt-cache policy rpt-advanced rpt-advanced-api rpt-advanced-management rpt-advanced-watchdog
apt-get -s --no-remove install rpt-advanced=0.1.0~alpha39-1
```

Read the proposed changes. Check that the signed source offers the
requested version for the installed architecture. Stop if the transaction
would remove required packages, downgrade a newer station or leave a
dependency unsatisfied.

- The CLI, Product library and File, Speech, Standalone control, resolver
  and jitter adapters must match the controller version exactly.
- The API requires at least `0.1.0~alpha3-1`. The minimum management
  version is `0.1.0~alpha4-1`. The table below lists the reviewed packages.
- If the station uses `rpt-advanced-watchdog`, it must be at least
  `0.1.0~alpha4-1`. Include `rpt-advanced-watchdog` in both the simulation
  and the installation command when it needs upgrading.

### Packages in the alpha39 reference installation

If the upgrade fails, compare the packages APT selected with this list.
These versions identify the reference system. A compatible
newer support package can also satisfy the controller dependencies.

| Package and version | Purpose |
| --- | --- |
| `rpt-advanced 0.1.0~alpha39-1` | Station |
| `rpt-advanced-cli 0.1.0~alpha39-1` | Local commands |
| `rpt-advanced-api 0.1.0~alpha3-1` | Local HTTPS API |
| `rpt-advanced-management 0.1.0~alpha5-1` | Store operations and appliance management |
| `rpt-advanced-asl-gateway 0.1.0~alpha5-1` | AllStarLink |
| `rpt-advanced-echolink-gateway 0.1.0~alpha2-1` | EchoLink |
| `rpt-advanced-phone-gateway 0.1.0~alpha3-1` | Phone patch |
| `rpt-advanced-webrtc-gateway 0.1.0~alpha4-1` | Browser audio |
| `rpt-advanced-media 0.1.3` | Audio file and speech preparation |
| `librate-adjusting-pcm-ring3 3.0.0~alpha9-1` | Audio buffering |
| `rpt-advanced-lang-en-us 1.0.0-1` | Required US English messages |

### Before replacing a running alpha39 controller

On a system already running alpha39, replacing the controller package
requires a clean stop. Finish or disconnect calls, wait for the radio to
unkey and record which services are active. During the maintenance window,
stop the station and its two workers together:

```sh
systemctl is-active rpt-advanced.service rpt-advanced-speech.service rpt-advanced-media.service
sudo systemctl stop rpt-advanced.service rpt-advanced-speech.service rpt-advanced-media.service
```

Once the upgrade completes, restore the services that were active. Then
[check the running station](#check-the-running-station). If APT reported
an error, inspect the package state before restarting anything.

## Install and inspect the packages

Run the transaction you reviewed. For a new installation, use

```sh
sudo apt-get --no-remove install rpt-advanced=0.1.0~alpha39-1
sudo apt-get check
dpkg-query -S /usr/bin/rpt-advanced-store
rpt-advanced --check-providers
```

The `rpt-advanced-defaults` package supplies the factory settings used
at first setup and when choosing defaults. Updating those presets
leaves the settings already saved on a running station in place.

The store utility belongs to `rpt-advanced-management`. The provider
check should print `runtime providers valid`. If a library is missing,
resolve its package dependency with APT. Copying libraries between
releases can leave the station unable to start.

Only install optional site hardware support you use.
`librptadv-gpiod-adapter1` provides GPIO access.
`librptadv-hwmon-adapter1` provides hardware meters and supported PWM
fan outputs. IIO meters use kernel device files. Grant the service
account access only to the required devices. After configuring and
checking a new provider, restart the station during a maintenance
window to load it.

## Update built-in messages

APT installs the English catalog with the controller. To change the
wording separately, install a compatible v1 release of
`rpt-advanced-lang-en-us`. The station keeps using the messages it read
at startup, even after a configuration reload.

During a maintenance window, restart the station to activate the new files.
Check the journal and listen for the intended wording. To undo a change,
reinstall the previous compatible catalog and restart the station again.
Keep [local translations](configuration.md#built-in-messages) under
`/etc/rpt_advanced/messages/`.

## Provision a new station

Use this procedure only for an empty installation. If you have a
provisioned image, retain its station identity.

1. Create an empty directory owned by `rpt-advanced` with mode `0700`.
   The example uses `/var/lib/rpt-advanced/configuration`. Assign a
   unique store UUID and a write key identifier. Record both.
2. Prepare `/etc/rpt_advanced/rpt_advanced.service.json` from the
   example at `/usr/share/doc/rpt-advanced/examples/rpt_advanced.service.json`.
   Set the actual directory, UUID and key identifier. Select the
   loopback listener, accepted authority and credential names as
   described in [Configuration](configuration.md). Ensure both services
   can read the file and only its owner can write it.
3. Provision the credentials listed below. Ensure that the operator has
   an authorized client certificate and can verify the API certificate.
4. Initialize the store once with the station account's access and its
   systemd store credential available. Replace `ROOT`, `UUID` and
   `KEY_ID` with `store_path`, `store_uuid` and `write_key_id` from
   the service document.

```sh
rpt-advanced-store init ROOT UUID KEY_ID
rpt-advanced --check-config /etc/rpt_advanced/rpt_advanced.service.json
```

The initializer creates a site with zero ports and a pending first
revision. Run the configuration check in the station's credential
context. Changing the login user alone does not supply systemd
credentials. The check reads the selected configuration without
opening a radio. Look for `configuration valid` and review any warnings.
See [rpt-advanced(8)](../man/rpt-advanced.8.md).

## Assign credentials to the right service

Use separate systemd `LoadCredential=` entries for each service. The
TLS credential names in the service document acquire the prefix
`rpt-advanced.tls.` when delivered to a unit. Use DER files for these
certificates and private keys.

- **Station** — Supply its 32-byte store key as
  `rpt-advanced.aead.<write_key_id>`, the trusted client issuers and
  pinned client certificates. Keep the store key exclusive to the
  station's store operations.
- **API** — Supply the client trust material, the server certificate
  chain and the matching server private key. Remove any old server
  identity assignments from the station unit.
- **Operator** — Keep the operator's private key with the operator.
  The CLI uses PEM files. See [CLI access](configuration.md).

If you changed systemd unit overrides, run `sudo systemctl daemon-reload`
before starting the services. The appliance management service stays
disabled until provisioned. See
[rpt-advanced-management(8)](../man/rpt-advanced-management.8.md).

## Start the station and API

For a new station, enable and start both packaged units.

```sh
sudo systemctl enable --now rpt-advanced.service rpt-advanced-api.service
```

For an upgrade, ensure both services have started with the new packages
and credential assignments. Enabling an already running service leaves
its current process running. If a restart is needed, perform it in the
maintenance window.

## Check the running station

```sh
systemctl status rpt-advanced.service rpt-advanced-api.service --no-pager
sudo journalctl -u rpt-advanced.service -u rpt-advanced-api.service -n 50 --no-pager
rpt-advanced-cli discover
rpt-advanced-cli status
```

A missing service document causes systemd to skip the station unit.
If HTTPS fails, check both journals and the local client credentials.
Leave a working station running while investigating an API problem.

On a **new empty store**, activate the initial revision before adding
the first port. Run `rpt-advanced-cli apply` and retain the operation
receipt. On an existing station, inspect any pending changes before
authorizing them.

```sh
rpt-advanced-cli get /api/v1/health/
rpt-advanced-cli status snapshot
```

Require `status.ready` to be true and `status.active_revision` to match
the intended revision. A successful HTTP request alone only establishes
that the endpoint responded. Record the revision before continuing to
[configure the ports](configuration.md).

## Check the radio before going on air

Leave network links disconnected at first. On a dummy load, check that
the port is idle with no input, then send a short test transmission
using the configured CTCSS or DCS if required. Check receive audio and
observe the actual transmitter key and release, including the configured
hang time. On a repeater, listen for clear repeated audio. A half-duplex
station may have no local repeat path.

Try a mapped local command such as the time announcement. Verify the
courtesy tone and station identification. Finally, connect an authorized
test peer, check audio in both directions and disconnect. See
[radio operation](implementation-status.md),
[AllStarLink](allstarlink-status.md) and [EchoLink](echolink.md).

If a USB interface disappears, the station waits for the missing audio
endpoints to return at the same physical location and then restarts to
reopen them. Expect a brief interruption to links. Check the station
journal and device location before changing gain settings.

## If the upgrade fails

Keep the transmitter isolated. Save the package versions, journal and
last known active revision. Return to the previous boot medium or
restore the previous compatible set of packages, service configuration,
store and credentials together. Repeat the authenticated health and
radio checks. The HTTPS listener in this release runs in the API unit.
There is no setting to switch it back to the station.

[Manual contents](index.md)
