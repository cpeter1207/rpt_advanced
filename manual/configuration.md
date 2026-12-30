# Configure a Standalone station

Start with a [provisioned station](install.md), an authorized client
certificate and a working connection to the local API. On a new site,
confirm the first revision with zero ports before you add a radio.

The **service document** tells the station which store and credentials
to use. The **configuration store** contains the site, ports and their
settings. Use the console or authenticated CLI to change a station name,
select a radio or set up a link. Those changes belong in the store.

## Service document

The installed services read
`/etc/rpt_advanced/rpt_advanced.service.json`. Keep it as a regular UTF-8
file of at most 64 KiB. Root or the service user must own it. Only the
owner may write it. The example bundled with the controller is in
`/usr/share/doc/rpt-advanced/examples/rpt_advanced.service.json`.

For example, these fields describe a listener on the local machine,
one authorized operator and the names of the TLS credentials. This
fragment omits the three station-specific store fields.

```json
{
  "listen": "127.0.0.1:8443",
  "authorities": ["localhost:8443"],
  "server_chain": ["server-leaf"],
  "server_key": "server-key",
  "client_issuers": ["client-ca"],
  "clients": [
    {
      "identity": "operator-cli",
      "leaf_certificate": "operator-leaf"
    }
  ]
}
```

Use the complete packaged example when provisioning a new installation.
Set `store_path` to the absolute path of the service-owned directory,
`store_uuid` to the UUID assigned to this store and `write_key_id` to
the identifier of its write key. For example, `service-key-1` selects
the credential `rpt-advanced.aead.service-key-1`. Keep key material out
of the document. The UUID in the shipped example is illustrative.

The address in `listen` determines where the API accepts connections.
The authority is the host and port the client sends. The server
certificate must cover the name the client uses. A trusted issuer
and the client's pinned leaf certificate identify an allowed client.
Give each client its own identity and key.

See [rpt_advanced.service.json(5)](../man/rpt_advanced.service.json.5.md)
for optional settings and [credential assignments](install.md)
for the files delivered to each unit.

## Connect with the CLI

Run the CLI locally as an operator with access to the client private key.
By default it connects to `localhost` on port `8443` and uses these PEM
files under `/etc/rpt_advanced/cli/`.

- `server-ca.pem` verifies the API certificate.
- `client.pem` contains the operator's client certificate chain.
- `client.key` holds the corresponding private key.

To use other files, put `--ca`, `--cert` and `--key` before the command.
Keep the listener on loopback and the private key readable only by its
intended user.

```sh
rpt-advanced-cli discover
rpt-advanced-cli get /api/v1/health/
rpt-advanced-cli status
rpt-advanced-cli get /api/v1/configuration/site/
rpt-advanced-cli get /api/v1/configuration/ports/
```

Follow the links in `_links`. The CLI accepts a relation advertised by
the API root or a path from a returned `href`. Preserve trailing slashes.
The ports collection identifies the configured ports. Save each port's
`id` and link path. The ID identifies a local resource even if you
rename it or change its network registration.

## Decide where to make a change

Set common values once at the site. Override a value on a port only
where it needs to differ. Read the port's effective settings to see
the result of applying built-in defaults, site settings and port
overrides. A change to a shared value can affect several ports.

- An omitted setting can inherit a value. A local scalar or array replaces
  the inherited value. Named maps merge by key, so changing one entry
  can leave the others inherited.
- The `configuration` object contains the settings you can edit.
  The effective view shows the resolved values. Use the resource's
  advertised schema and edit links to identify writable fields.
- Some unsupported values produce a warning and an inherited or default
  value. Inspect the effective settings and the journal even if the
  edit succeeded. Malformed JSON or an invalid relationship can reject
  the change.
- Enter credentials through the field provided for that purpose.
  Readback omits private values. Do not treat an omitted password as
  evidence that the account has no credential.

## Add the first port

In the console, select **Set Up Port**. Give the port a meaningful
local name. Choose a profile for the actual equipment and leave the
port disabled until you have reviewed its settings.

A new site defaults to single-port mode. Once it has a port, that
mode prevents adding a second one or deleting the only one. To manage
several ports, enable `multiport` on the site, verify the change and
then use **Add Port**. Return to single-port mode only after reducing
the site to at most one port.

### Radio port

1. Choose simplex or repeater operation to match the hardware. For a
   USB interface, confirm the selected receive and transmit devices
   belong to the intended radio. Record their physical connection.
2. Check the carrier or squelch input, CTCSS or DCS requirements,
   PTT polarity, transmitter settling time and hang time. Check each
   port separately before allowing more than one to transmit.
3. Set the station identification, announcement and courtesy tone
   behavior. Review both the audio source and the conditions that
   trigger transmission.
4. With the transmitter on a dummy load and links disconnected, enable
   the port and check the active revision. Take a snapshot using the
   port's resource ID in place of `PORT_ID`.

```sh
rpt-advanced-cli status snapshot --site --port PORT_ID --topics radio,meters
```

Compare the idle and active readings. Repeat `--port ID` to inspect
several ports in the same capture. If a capture expires, request a new
one. Check the receive signal first, then adjust local receive audio,
incoming link audio and the mixed transmitter audio separately. Follow
the [radio checks](install.md)
before connecting a live network.

### Network Hub

For a port that connects network peers without a local radio, select
**Network Hub**. Configure link services and access policies just as
you would for a radio port. The hub supplies silent receive audio with
carrier and CTCSS off and discards local transmit audio and signaling.

For an API client, the following is an example creation body for the
ports collection. Use a fresh collection ETag and choose a unique key.
Create this port only if the site needs a hub.

```json
{
  "key": "hub",
  "configuration": {
    "name": "Network hub",
    "inherit_from": "site",
    "enabled": false,
    "factory_profile": "network-hub"
  }
}
```

Save the body as `hub.json`. Read the collection and substitute the
returned quoted tag for the example value.

```sh
ports=/api/v1/configuration/ports/
rpt-advanced-cli get "$ports"
tag='"REPLACE_WITH_COLLECTION_TAG"'
rpt-advanced-cli post "$ports" --if-match "$tag" hub.json
```

Read the new port's Interface resource. The saved `audio.backend`
should be `network_hub`. The `factory_profile` choice supplies initial
settings at creation and does not remain on the port.

## Edit an existing resource safely

To rename the site, fetch its current name and strong entity tag
(ETag). The CLI prints JSON on standard output and the tag on standard
error. Use the tag from the exact resource you intend to edit.

```sh
site=/api/v1/configuration/site/
rpt-advanced-cli get "$site"
```

Replace the illustrative tag with the returned value, keeping one pair
of double quotes around the tag inside the shell's single quotes.
Change the example name to your own.

```sh
tag='"REPLACE_WITH_SITE_TAG"'
rpt-advanced-cli patch "$site" --if-match "$tag" - <<'PATCH'
[
  {"op":"replace","path":"/configuration/name","value":"North Hill"}
]
PATCH
```

If the API returns `412`, read the resource again and review the intervening
change. A new tag authorizes an edit against a different version. Check
the saved and running state before deciding whether to retry.

```sh
rpt-advanced-cli get "$site"
rpt-advanced-cli status
rpt-advanced-cli get /api/v1/health/
```

## Confirm activation or recover a pending change

The **desired revision** is the configuration selected in the store.
The **active revision** is the one currently running. An accepted edit
can still be waiting for activation. Let any outstanding operation
finish and compare both revisions. Check readiness and the effective
values on affected ports.

- To activate a reviewed, pending desired revision, use
  `rpt-advanced-cli apply`.
- After deliberately editing the working JSON files, use
  `rpt-advanced-cli reload`. It checks the desired revision's ETag and
  the working files' fingerprint. Avoid simultaneous console edits.
- If the API is unavailable and the station is running, the packaged
  unit can request a checked reload over its private socket.

```sh
sudo systemctl reload rpt-advanced.service
sudo journalctl -u rpt-advanced.service -n 50 --no-pager
```

Use only the operation that matches the change. A working-file reload
does not reprovision systemd credentials. If an operation times out,
keep its receipt path and check it before submitting another request.
Replace `RECEIPT_PATH` with the path printed by the CLI.

```sh
rpt-advanced-cli operation show RECEIPT_PATH
rpt-advanced-cli operation wait RECEIPT_PATH
```

For a systemd reload, save the boot ID and request ID from the journal
and check the original receipt when the API returns. If activation
failed, inspect the error, the active revision and the saved settings.
Correct the cause before trying again. See
[rpt-advanced-cli(1)](../man/rpt-advanced-cli.1.md) for command details.

## Links, announcements and schedules

Configure accounts and access rules for each required link service.
A port name or shared protocol default does not establish a network
identity. Check registration and call or link permissions separately.
See [AllStarLink](allstarlink-status.md) and [EchoLink](echolink.md).

A temporary link ends when the station stops. A configured permanent
link retries while its policy allows it. A manual disconnect may be
short-lived if the configured policy still calls for a connection.
Review any replacement schedule before taking a peer out of service.

Confirm the station's local time zone and clock before enabling a
scheduled announcement or macro. Verify the event on the intended
port, including its message, destination and time. Missed events on
a disabled port are not queued for playback when it returns.

For release tails, a zero delay continues the current transmission
after hang time. With a positive delay the station unkeys, waits and
keys again for the tail. The minimum interval limits how often a tail
can play. Expiry alone does not start a transmission.

Check the local keypad mappings before using any command. If the pad
test is mapped to `*82`, key the radio, enter `*82` and send the digits
to check. All following keys, including `#`, are test input until you
release PTT. Listen for the readback. If `*722` is mapped to the time
announcement, test it in a separate transmission.

### Built-in messages

The site `language` setting selects the default locale. A port can choose
a different locale. The required `rpt-advanced-lang-en-us` package provides
`/usr/share/rpt-advanced/messages/v1/en-US.ftl`. Keep local overrides at
`/etc/rpt_advanced/messages/<locale>.ftl`. Back up each file before editing.

An optional translation can supply just one form. Text, speech and Morse
fall back independently. Here is a message with all three forms:

```ftl
site-battery =
    .text = Battery
    .tts = Battery voltage
    .morse = BATTERY
```

Select the message ID on the resource that uses it. To activate a new
catalog, [restart the station](install.md#update-built-in-messages). Check
the journal and verify the display, spoken wording and Morse playback.
A configuration reload alone keeps the existing catalog.

Local files cannot replace a missing or invalid packaged English catalog.
If the station rejects the configuration, check the logged package name,
restore a compatible English package and start the station again.

## Browser and management access

Only grant `browser_principal_proxy` to the specific pinned client that
authenticates and authorizes browser users. Leave it false for ordinary
clients. Configure the allowed browser `origins` and verify the proxy's
connection to the API. The proxy must replace the issuer and subject
headers (`X-Rpt-Advanced-Oidc-Issuer` and `X-Rpt-Advanced-Oidc-Subject`)
with the verified `iss` and `sub` values. Strip both headers when no
assertion is needed. Keep browser credentials and sessions at the proxy.

For a management health probe, use the dedicated
`appliance-management-probe` identity with its own pinned certificate.
Keep its key with the management service. Use the provisioned
[appliance](appliance.md) for backup and restore operations. Check the
operation receipt and new active revision after reconnecting.

[Manual contents](index.md)
