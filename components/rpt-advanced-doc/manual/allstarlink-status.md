# AllStarLink operation

The Standalone controller links a radio port to other AllStarLink nodes over
IAX2. Start by checking [local radio audio](implementation-status.md) with
links disconnected. For a first call, choose a station that has agreed to
a test and confirm its node number.

## Make a temporary link

1. Key the local receiver and send the monitor command. For example, for
   node `2001` send `*22001#`. Release PTT and listen for the reply.
2. Send `*70` and unkey to hear direct-link status. Monitor mode lets you
   hear the other station without sending it program audio.
3. Disconnect with `*12001#`. To exchange audio, reconnect with `*32001#`.
   Take turns speaking and check both directions. On a half-duplex radio,
   release PTT before expecting a reply.
4. Send `*12001#` and unkey. Check `*70` again.

These examples use the factory command map. Check the effective port
mappings if your station uses different codes, a different terminator, or
administrator protection. Replace `<node>` and `<selector>` below with
digits. Ordinary entries end with `#`, receiver unkey, or the configured
inactivity interval, normally three seconds.

## Control links by radio

| Action | Temporary link | Permanent link |
| --- | --- | --- |
| Transceive in both directions | `*3<node>#` | `*813<node>#` |
| Monitor the peer | `*2<node>#` | `*812<node>#` |
| Local monitor, keeping the peer's audio off other links | `*75<node>#` | `*818<node>#` |
| Disconnect a link made by the operator | `*1<node>#` | `*811<node>#` |

Temporary links stay down after a failed call or disconnect. Permanent
links retry after failure. A permanent link created by keypad lasts only
for the current controller session. Use a configured permanent link to
bring it back at startup. Scheduled routes can change which links are
active during a replacement window.

| Command | What it does |
| --- | --- |
| `*10` | Disconnect all temporary links. |
| `*806` | Disconnect and pause permanent links, including configured routes. Leave temporary links up. |
| `*816` | Resume paused permanent links and configured routes. |
| `*70` | Hear direct-link status. |
| `*72` | Hear which direct link keyed last. |
| `*73` | Request more detailed network status. |
| `*722` | Hear local time. |
| `*76<selector>#` | Read a configured site meter or input. |
| `*77<selector>#` | Play a message, ID, tail or event selected by `dtmf_id`. |
| `*78` | Cancel the current message. Other waiting messages and future schedules remain. |

For commands that accept a previous destination, node `0` recalls the last
destination. The complete factory command `*10` has the separate meaning
shown above. For an [EchoLink call](echolink.md), use the full dial alias
beginning with `3` and finish with `#` or unkey.

### Direct a command to another AllStarLink node

Send `*4` followed by the destination node number and unkey. Once selected,
your next digits travel to that node, directly or through relays. The
selection digits stay local. A pause or unkey leaves the destination
selected. **Send `#` to exit** before issuing local commands. The exit key
stays local. The receiving node applies its own access and administration
rules. EchoLink destinations cannot be selected this way.

Optional DTMF regeneration plays eligible incoming digits addressed to the
local node on its transmitter. It is off by default. Tones can start while
the sender is keyed and stay off peer links.

### Check a keypad

Hold PTT and send `*82` followed immediately by the keys to test. For example,
send `*821AD*` and release PTT to hear 1, A, D, and star. A `#` after `*82`
counts as a test key. During capture,
all 16 keys count, including `*`, `#` and `A` through `D`. They do not run
commands. The spoken reply pauses between keys and reads back the first 127
symbols. It warns about extra keys. Use test digits only because the
reply goes over the air.

## Configure who can connect

Use the port's AllStarLink settings in the [configuration guide](configuration.md).
Incoming links require a verified node identity. A deny entry takes priority
over an allow entry. Here is a fragment of an account's `configuration`
object for a station that wants to admit only two nodes.

```json
{
  "allow_nodes": ["2001", "2002"],
  "deny_nodes": ["2999"],
  "lookup_method": "both"
}
```

The controller checks `static_nodes` first. The default `both` then tries
DNS followed by the directory file. Choose `dns` or `file` to limit that
second step. If a known node cannot connect, check the directory entry,
the source address and the effective lists before changing access rules.

The default local IAX port is UDP `4569`. Account registration and periodic
status reporting are separate. Check `iax.registration_url` and
`status_post.url` in the effective configuration. An empty URL disables the
corresponding activity. Both intervals default to 60 seconds. A current
registration or status report alone cannot confirm two-way audio.

## What you should hear

Local status and time replies play on the local transmitter after unkey. A
linked station's request returns to that station alone. Status and link
announcements can wait indefinitely for local and linked inputs to go
quiet. A new transmission can switch spoken telemetry to Morse. A reconnect
cancels an obsolete disconnect announcement. A manually selected message
uses its own local or local-plus-links destination.

The radio runs at 48 kHz. The default site codec preference, in order, is
`opus`, `slin16`, `g722`, `speex16`, `slin`, `ulaw`, `alaw`, `g726aal2`,
`adpcm`, `g726`, `ilbc`, `gsm`, `g729`, `speex`, `g723` and `lpc10`.
Check the site's `iax.codecs` and the peer's capabilities if a call
connects with unexpected audio quality. IAX iLBC uses 30 ms frames. Opus
sends mono 20 ms packets. G.723.1 sends at 6.3 kb/s and accepts 5.3 or
6.3 kb/s.

Human text sent to this node or to all nodes can be spoken with the
sender's name over local RF. It can mix with received audio. Eligible links
can receive the text itself. They do not receive the spoken copy. Protocol
commands and unrecognized text forms are silent. The controller treats
message content as text, without running commands or expanding templates.

Local text speech allows 4,096 UTF-8 bytes per message, four pending
messages per source connection and 64 per node. If the queue fills or
speech fails, local speech can be skipped while audio and text forwarding
continue.

## When a link fails

The controller rejects self-links, duplicate direct connections and loops
visible in known routes. Remote topology can be incomplete or stale.
Confirm the direct connection at both ends before adding another route.

With the operator credentials set up as described in
[installation](install.md), inspect the station and its recent log.

```sh
rpt-advanced-cli status
systemctl status rpt-advanced
journalctl -u rpt-advanced -b -n 100
```

If no link reply is audible, unkey and allow other traffic to finish. If
the link keeps returning, check permanent and scheduled routes. If a
temporary call drops, establish a new call after resolving the fault.

[Operator manual](index.md)
