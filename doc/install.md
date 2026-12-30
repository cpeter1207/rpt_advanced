# Install and run rpt_advanced

Use Debian 13 on a 64-bit Raspberry Pi (`arm64`) or Intel/AMD PC (`amd64`).
Keep a copy of your working configuration before an upgrade. Test on a dummy
load before placing the repeater in service.

Install `rpt-advanced` to run the Standalone Linux service. The experimental
Asterisk module is retired. USBRadioPlus for Asterisk remains independent.

## Install packages

Set up the signed [project package repository](https://cpeter1207.github.io/USBRadioPlus/).
Skip this setup if it is already listed in your APT sources.

```sh
sudo apt-get install ca-certificates curl gnupg
curl -fsSLO https://cpeter1207.github.io/USBRadioPlus/usbradioplus-archive-keyring.gpg
gpg --show-keys --with-fingerprint usbradioplus-archive-keyring.gpg
```

Check that the displayed key fingerprint is
`A0D5 A79E 0F5C 45E9 E636 7995 0951 502B AC79 5E55`.
Do not use a key whose fingerprint differs.

```sh
sudo install -d -m 0755 /etc/apt/keyrings
sudo install -m 0644 usbradioplus-archive-keyring.gpg /etc/apt/keyrings/usbradioplus.gpg
printf '%s\n' 'deb [signed-by=/etc/apt/keyrings/usbradioplus.gpg] https://cpeter1207.github.io/USBRadioPlus trixie main' | sudo tee /etc/apt/sources.list.d/usbradioplus.list
```

Install standalone:

```sh
sudo apt-get update
sudo apt-get install rpt-advanced
```

APT installs the required shared libraries. Do not copy library files from a
different release over the installed files.

EchoLink uses `librptadvecholink1` with its GSM, Speex, and jitter providers.
The standalone package installs them. Set up a validated account and private
password file before enabling it; see [EchoLink links](echolink.md).

For optional site hardware, install the matching provider package:

```sh
sudo apt-get install librptadv-gpiod-adapter1 librptadv-hwmon-adapter1
```

`gpiod` supplies Linux GPIO lines. `hwmon` supplies hardware meters and supported
PWM fan outputs. IIO meters use the kernel's device files. Give the service
account access only to the devices it needs. To add a provider that is not
loaded, first set up and check the configuration with the required site items
enabled. Then restart the standalone service to activate that provider.

You may also download Debian packages for your architecture from a
[release](https://github.com/cpeter1207/rpt_advanced/releases).
Put the runtime packages from that release in an empty directory, then run:

```sh
sudo apt-get install ./*.deb
```

For standalone, include `rpt-advanced`, `librptadv-product3`, the file and speech
adapter packages, and the standalone control, resolver, and jitter adapter
packages. Include `librptadv-iax2-client2` and the codec-provider runtime
packages required by that release. Packages ending in `-dev` are not needed to run the node.
Keep the signed repository enabled for other dependencies. Standalone uses
`librptadvstatus1` (at least `0.1.0~alpha1-1`) for status queries. Source
builds require `librptadvstatus-dev` at the same minimum version.
Standalone uses `librptadvcontrollerapi1` for resource editing and OpenAPI
discovery. Use `0.1.0~alpha2-1` or later. Source builds need the matching
`librptadvcontrollerapi-dev` package. Keep both libraries installed when
rolling back the controller until the package manager reports that no
installed host needs them.

## Update built-in messages

APT installs the US English catalog in `rpt-advanced-lang-en-us`.
Upgrade that package to change the wording without rebuilding the controller.
The running station keeps its messages until its next start. To roll back,
install the previous compatible v1 language package and restart the station.
Keep [local overrides](configuration.md#localized-built-in-messages) outside
`/usr/share/rpt-advanced/messages/v1/`.

## Set up standalone

1. Stop any existing controller that owns this store or radio.

2. For a new store, create an empty service-owned directory with mode 0700
   and record the chosen store UUID. Copy the packaged example from
   `/usr/share/doc/rpt-advanced/examples/rpt_advanced.service.json` to
   `/etc/rpt_advanced/rpt_advanced.service.json`. Set the absolute store path,
   its actual UUID, the write key ID, loopback listening address, accepted HTTP
   authorities, server certificate chain and authorized client identities.
   Keep the document root- or service-owned and writable only by its owner.

3. Provision the credential names listed in that document. Each service
   receives its own systemd `LoadCredential=` entries with the
   `rpt-advanced.tls.` prefix. Give the station the configured client CA and
   pinned client leaves, not the HTTPS server certificate chain or private key.
   Give the API the client trust, server certificate chain and private key, not
   the store key. Certificates and key files are DER. The station's store key
   is `rpt-advanced.aead.<write_key_id>` and remains in the station-only
   credential namespace.
   For a new store, run `rpt-advanced-store init ROOT UUID KEY_ID` as the
   service account, with the delivered 32-byte store key in the same credential
   namespace. Use the root, UUID and key ID from the service JSON. This creates
   the selected zero-port site with activation pending.

4. Start the service and check its log.

   ```sh
   sudo systemctl enable --now rpt-advanced rpt-advanced-api
   systemctl status rpt-advanced rpt-advanced-api
   sudo journalctl -u rpt-advanced -u rpt-advanced-api -n 50 --no-pager
   ```

   The authenticated management service starts with zero radio ports. Configure
   the new site by first applying its pending desired revision through authenticated
   management. After confirmation, register each port and select its radio device
   before enabling it.
   A standalone preflight accepts `rpt-advanced --check-config <service-json>`
   in a process with the service account's access to the store and the same
   systemd credentials. It checks the selected generation without opening radio
   hardware.

The service runs as the `rpt-advanced` user. Do not run it as root.
Speech needs Piper and a local voice model. Put the model where that user can
read it, outside a home directory, and set its path in the configuration.

## Forward authenticated browser identity

For a reverse proxy that authenticates browser users with OIDC, set
`"browser_principal_proxy": true` in the standalone service JSON entry for
that proxy's exact pinned client certificate. The setting defaults to false.
Continue to configure the proxy's verified backend TLS and accepted browser
origins.

For each request that needs the browser's identity, the proxy replaces
`X-Rpt-Advanced-Oidc-Issuer` and `X-Rpt-Advanced-Oidc-Subject` with the
verified `iss` and `sub` pair after applying frontend authentication and
authorization. Use the issuer's HTTPS URL and the original subject. Strip
both headers on routes that do not require the assertion. Keep OIDC
credentials and sessions at the proxy. The controller retains the pair only
as internal request identity. Ordinary management requests omit both headers.

## Upgrade to appliance management

Starting with standalone controller `0.1.0~alpha30-1`, APT installs
`rpt-advanced-management` as a dependency. The management service stays
disabled until provisioned. The new package owns `/usr/bin/rpt-advanced-store`
and keeps the existing subcommands, including `init ROOT UUID KEY_ID`.
Use `init` only when provisioning an empty store. Current Standalone releases
require management alpha4 or later for recovery while the API is down.

Keep a verified copy of the previous boot medium, store and credentials.
Use the SD image migration procedure on existing appliances to preserve the
local CA, enroll the service credentials and switch the renewal timer.
For the first standalone package transfer, update the signed indexes and
simulate the exact pair. Check that the matching CLI, Product and adapters
are selected and that no required package is held, removed or missing.

```sh
sudo apt-get update
apt-get -s --no-remove install rpt-advanced=0.1.0~alpha30-1 rpt-advanced-management=0.1.0~alpha2-1
```

After checking the proposed transaction, install the same pair.

```sh
sudo apt-get --no-remove install rpt-advanced=0.1.0~alpha30-1 rpt-advanced-management=0.1.0~alpha2-1
dpkg-query -S /usr/bin/rpt-advanced-store
sudo apt-get check
```

Expect one owner, `rpt-advanced-management`. Stop on an unexpected result.
To roll back the first transfer, shut down locally and boot the preserved
medium with its matching packages, configuration and credentials. Verify
the previous owner `rpt-advanced`, active revision and service health.

Controller REST clients can still read retained operation receipts and
submit apply and reload. New `restore_configuration` requests and
`rpt-advanced-cli restore desired` or `restore last_known_good` are retired.
Use System Management on the provisioned appliance. Discover
`/api/v1/management/` independently, select a completed backup on the
active destination and confirm `restore_backup` with both `backup_id` and
`destination_id`. This stops the controller after preflight. Check the
same receipt after reconnect and verify readiness at its new revision.
To import a corrected manual edit, use the existing conditional reload.

### Service configuration

* For read-only health checks, add a client to the service JSON with
  `"identity": "appliance-management-probe"` and its own pinned
  `leaf_certificate`. Leave `browser_principal_proxy` false. Use a distinct
  client certificate and keep its private key with the worker. A verified
  HTTPS GET to `/api/v1/health/` returns HAL links, `status.ready` and
  `status.active_revision`. Check both values before declaring a restart
  or restore successful. An HTTP 200 alone is insufficient.
* Once the dedicated `rpt-advanced-management` service account exists,
  set `RPT_ADVANCED_MANAGEMENT_ISSUER` in `/etc/rpt_advanced/accounts.env`
  to the exact HTTPS issuer of the appliance Dex service. Restart
  `rpt-advanced-accounts.service` to enable its read-only
  `/run/rpt-advanced-accounts/management.sock`. The service accepts only
  the dedicated UID. A browser user needs both the global `web_console`
  and `system_administration` grants. Other accounts and the controller's
  administrative socket retain their existing permissions.
* Before stopping the controller for a restore, run
  `rpt-advanced-store verify-restore BACKUP UUID KEY_ID` with the store
  credentials available. Use the locally staged native backup directory,
  the appliance's trusted UUID and the configured write key ID. A successful
  check reports the captured `desired_revision`, `last_known_good_revision`
  (possibly null), state digest, artifact count and required key IDs.
  `inspect` and `backup` return the same summary. Resolve missing keys,
  a wrong store or invalid data before downtime. The check leaves the
  store unchanged and the normal offline restore checks still apply.

## Check the radio

1. Leave links disconnected during the local test.
2. Transmit a short voice call into the receiver with the required CTCSS or DCS.
3. Check that receive audio is clear and PTT releases after the hang time.
4. Send `*722` and unkey. Listen for the time announcement.
5. Check any configured courtesy tone and station ID.
6. Connect a permitted test node. Check audio in both directions, then disconnect.

If a test fails, check the log and radio settings before changing audio gains.
See [radio operation](implementation-status.md) and
[link operation](allstarlink-status.md).

If a USB radio interface drops off the bus, the standalone service waits for
the missing PCM endpoints to return at the same physical location, then
restarts to reopen them. This briefly interrupts network links. The journal
records the recovery under `rpt-advanced.service`.

## Read controller status

Use the authenticated operator CLI to read a point-in-time snapshot.

```sh
rpt-advanced-cli status snapshot
rpt-advanced-cli status snapshot --site --port PORT_ID --topics radio,meters
```

With no selectors, the command reads the site summary. Discover port resource IDs
through the HAL status links. Repeat `--port` to select multiple ports. The
command assembles all pages from one capture and writes one JSON document to
stdout. If a capture expires, run the command again to take a fresh snapshot.

## Apply settings and upgrades

You can begin an APT controller upgrade while the station is running.
The installer stops the controller and its running media and speech workers
while it replaces them. This interrupts active links. Once configured, the
installer starts the services it stopped, along with their configured systemd
dependencies. Check the station status before reconnecting temporary links.

To tune a standalone radio, install the tuner and select your node:

```sh
sudo apt-get install usbradioplus-tune
sudo usbradioplus-tune --backend standalone --node 524950
```

Replace `524950` with your node number. Keep the standalone service running.
The tuner uses that service's configuration file. Its menus provide receive
and transmit calibration, hardware levels, meters, processing status, and EEPROM
tuning. Use a dummy load for transmit tests. Close the tuner when done; it
releases its test tone and temporary PTT request.

After editing the working JSON files, request a checked reload.

```sh
sudo systemctl reload rpt-advanced
sudo journalctl -u rpt-advanced -n 50 --no-pager
```

The service checks the working files and waits for the running station to
confirm the reload over a private socket. This works while HTTPS is down.
The journal records the station boot ID and request ID. If confirmation
times out, use those IDs to check the original receipt and the active
revision through the authenticated API before submitting another reload.
Rotating the HTTPS server identity restarts only the API unit; the station and
its active sessions remain running.

### Upgrading a station with the former in-process listener

Deploy the compatible controller, API and watchdog packages together in a
maintenance window. Complete any certificate rotation already started under
the old packages before upgrading. Review local systemd drop-ins: deliver the
client trust and store key to the station, remove old station server TLS
credentials, and deliver the server identity only to the API. Confirm the
selected station owns the protected socket directory and the API group can
traverse it. Start the two services and verify the existing authenticated
URL and active revision. A station restart drops live links; configured
permanent links retry. To roll back, reinstall the previous compatible
package cohort; there is no listener mode setting.
