# EchoLink operation

Use one validated EchoLink account per radio port. The account's callsign
and EchoLink number identify your station on EchoLink. When making a call,
dial the **other station's** EchoLink number in the form shown below.

## Prepare the account

Check local receive audio, PTT and playback before connecting a network
peer. Then use the authenticated operator interface described in
[configuration](configuration.md).

1. Select the radio port. Site protocol defaults can supply common
   settings. They do not open an account on a port.
2. Find the port's EchoLink collection under `protocols/echolink/`. If it
   already has an account, edit that account. Otherwise create one with
   `enabled` set to `false`. Supply your validated callsign, full positive
   EchoLink number and directory password.
3. Select direct or Proxy transport. Review who may call and what station
   details will be public. Check the effective values before enabling.
4. Enable the account on the intended port and apply the change. The port
   must also be enabled. Check that the desired revision became active.
   In the account's status, look for registration state `online` and
   `registered` set to `true`.
5. Arrange a test call with another operator. Check incoming and outgoing
   calls separately. A directory login alone cannot establish that an
   incoming call can reach the station.

This example shows the shape of a request to create a disabled account.
Replace the example identity and the placeholder through the protected
operator interface. The example leaves public location reporting off.

```json
{
  "configuration": {
    "enabled": false,
    "callsign": "N0CALL-L",
    "node_number": 100001,
    "transport": "direct",
    "aprs_server": "",
    "credentials": {
      "password": "REPLACE-WITH-DIRECTORY-PASSWORD"
    }
  }
}
```

The password field is write-only. Reading the account back omits the
password. Keep real values out of shell history, shared examples and logs.
When editing the account, use the current resource version as described
in the configuration guide. Review the credential if the account identity
or the ordered directory list changes.

## Choose the network path

**Direct** uses IPv4. Allow outbound directory TCP port `5200`. Route
inbound UDP audio and text on `5198` and control on `5199` to the station.
If you change `audio_port`, change the routing for that port and the next
higher port together. The default bind address `0.0.0.0` listens on all
local IPv4 interfaces. Direct accounts on the same interface need
non-overlapping port pairs.

**Proxy** uses a standard EchoLink Proxy you provide. Select `proxy` on
the account. Set the host, TCP port and separate Proxy password on the
account's Proxy resource. The following example shows that resource's
request body.

```json
{
  "configuration": {
    "host": "proxy.example.invalid",
    "port": 8100,
    "credentials": {
      "password": "REPLACE-WITH-PROXY-PASSWORD"
    }
  }
}
```

A standard EchoLink Proxy carries directory, voice, control and text
traffic over TCP. An HTTP proxy cannot handle that traffic. Each standard
Proxy serves one client. Give each account a distinct reachable public
endpoint. Different local port numbers alone cannot guarantee that
several accounts are reachable behind one public IPv4 address.

If the Proxy connection fails, the station retries it in the background.
It stays in Proxy mode. After reconnection, the account renews its login
and obtains a fresh directory. Reconnect temporary calls yourself.
Permanent and scheduled links follow their retry rules.

## Dial by radio

Pad the destination number on the left with zeros to at least six digits.
Keep every digit of a longer number. Put `3` in front to form its dial
alias. For a transceive call, put `*3` before that alias. Finish with `#`
or unkey. Two consecutive threes are normal.

| EchoLink number | Dial alias | Transceive | Disconnect temporary call |
| --- | --- | --- | --- |
| `1234` | `3001234` | `*33001234#` | `*13001234#` |
| `123456` | `3123456` | `*33123456#` | `*13123456#` |
| `1002775` | `31002775` | `*331002775#` | `*131002775#` |

The same alias works for monitor, local monitor, permanent and scheduled
links. Use `*70` and unkey to hear direct-link status. The factory
command `*10` ends **all** temporary links, including those on other
supported networks. Use `*806` to pause permanent links and `*816` to
resume them. See [link commands](allstarlink-status.md) for individual
modes. EchoLink has no callsign dialing or `*4` remote-command forwarding.

Voice uses GSM at 8 kHz, with narrowband Speex available when both ends
support it. The first active talker on an account holds the turn until
that audio finishes playing and the silence interval ends. Take turns
and leave space for the other station to answer.

Incoming chat can be spoken over the local transmitter with the sender's
name and can mix with link audio. Text may pass to eligible peers, but a
directed message stays directed. Station information and control messages
are silent. There is no outgoing chat entry or command-by-chat facility.

## Control access and announcements

- `allow` and `deny` are arrays of callsign patterns. Use `*` for a
  sequence of characters and `?` for one character. A deny match wins.
  An empty allow list admits any otherwise eligible directory-verified
  station. An allow match still requires identity and address checks.
- `announcement` chooses `off`, `node`, `callsign` or `both` for connection
  notices. The default is `node`.
- `telemetry` controls spoken status and notices sent to EchoLink peers.
  The default `demand` gives a two-minute window after a command requiring
  a reply. Talking alone does not open that window. Replies stay addressed
  to the requester. IDs, courtesy tones and spoken chat stay local.
- With administrator access and `telemetry_dynamic` enabled, the factory
  mapping selects `off` with `*790`, `on` with `*791`, `follow` with
  `*792` or `demand` with `*793`. The `follow` choice follows local
  telemetry. Existing station mappings can take precedence. Setting
  `telemetry_dynamic` to `false` prevents live command changes.

## Check levels, capacity and timing

Check the effective account before assuming factory values. Set receive
and send gain independently with `rx.gain_db` and `tx.gain_db`. Both
start at 0 dB and accept values from −60 to +60 dB. Change one direction
at a time and listen for clipping at both ends.

The default limits are 20 connected stations (`max_stations`) and 20
pending handshakes (`max_pending_handshakes`). The `directory_servers`
array holds hostnames in retry order. The built-in order is
`nasouth.echolink.org`, `naeast.echolink.org`, `servers.echolink.org` and
`backup.echolink.org`.

All values in the account's `timing` object are positive whole milliseconds.

| Setting | Default | Meaning |
| --- | ---: | --- |
| `heartbeat_interval_ms` | 10000 | Time between connection checks |
| `heartbeat_timeout_ms` | 100000 | Time without valid traffic before disconnect |
| `connect_timeout_ms` | 30000 | Time allowed for a new call |
| `directory_timeout_ms` | 10000 | Limit for one directory operation |
| `registration_refresh_ms` | 300000 | Time between login renewals |
| `directory_refresh_ms` | 240000 | Time between station-list updates |
| `directory_retry_ms` | 20000 | Wait before trying another server |
| `directory_freshness_ms` | 900000 | Maximum station-list age for a new call |

## Review public station information

Check `name`, `location`, `email` and `status_message` before going online.
Use decimal degrees for `latitude` and `longitude`, negative for south
and west. Fields `frequency_mhz`, `tone_hz`, `power_w`, `antenna_height_m`,
`antenna_gain_db` and `antenna_direction_deg` advertise the station.
They do not retune the radio. Direction `0` means north and `-1` means
omnidirectional. Other stations may display rounded values.

The default `aprs_server` is `aprs.echolink.org:5199`. Set it to an empty
string to disable public RF and location reports. When enabled, reports
start about ten seconds after account startup and repeat every ten minutes.
Direct mode allows a custom UDP destination port. Proxy mode requires
`5199`. A failed report does not end a call.

## Troubleshoot a call

If the account stays offline, check port enablement, account identity,
credentials and directory reachability. If outgoing calls work but incoming
ones fail, check both UDP ports in direct mode or the dedicated Proxy
connection in Proxy mode. For intermittent problems, compare directory age
with `directory_freshness_ms` and inspect recent station messages.

```sh
rpt-advanced-cli status
journalctl -u rpt-advanced -b -n 100
```

Identity, credentials and transport changes may interrupt service. Recheck
registration and place a fresh call after applying them. EchoLink does
not publish AllStarLink topology. Avoid connecting two routes that return
audio to the same network. Older UDP traffic can resemble traffic from a
new call at the same address.

[Operator manual](index.md)
