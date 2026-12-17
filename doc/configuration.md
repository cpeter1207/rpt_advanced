# Configure rpt_advanced

rpt_advanced runs a radio node, links it to other nodes, and plays IDs,
announcements, and courtesy tones over the local transmitter. It can use the
standalone radio service or the Asterisk adapter. This guide lists the settings
for both. Use only the sections that apply to your station.

For EchoLink accounts, ports, passwords, and dialing, see
[EchoLink links](echolink.md).

For Hamlib radio control, limits, memories, scan lists, and remote-base DTMF,
see the [remote-base operating guide](https://github.com/cpeter1207/USBRadioPlus/blob/main/doc/remote-base.md).
It is also installed under `/usr/share/doc/libusbradioplus-product1/`.
Put its `[remote_base]`, `[remote_memory]`, and `[remote_scan]` sections in this
node's `rpt_advanced.conf`.

The installed example is `share/doc/rpt-advanced/examples/rpt_advanced.conf`
under the installation prefix. Its example node is disabled and its ID text is
empty. Installation does not replace an active configuration or activate a node.

Put each `name = value` line under a section heading. Start comments with `;`.
Blank lines and spaces around names and values are allowed. Check the file with
`rpt-advanced --check-config /etc/rpt_advanced/rpt_advanced.conf` before
restarting the standalone service. A bad line or unreadable file stops loading.
Unknown settings and invalid values give warnings; invalid values use the
inherited default when a safe configuration is possible.

`[general]` sets defaults for all nodes. `[524950]` changes one node.
`[identifier]`, `[announcement]`, `[courtesy]`, `[speech]`, and `[morse]` set
media defaults for all nodes. Add the node name, such as `[speech 524950]`, to
change one node. Add a set name, such as `[identifier 524950 welcome]`, to set
one ID. A set's values take priority over defaults, regardless of file order.
`[tail]` and `[tail node]` set release-tail defaults; `[tail node name]`
defines a tail. A named `[message name]` defines a reusable message. Use
`[message node name]` to change that message for one node.
An empty media path or text clears an inherited value. Courtesy uses one
`level_db` for all media; other media sections can use `speech_*` and
`morse_*` settings.

Named templates and macros use `[template label]` and `[macro label]` for all
nodes. Add a node name before the label to change one node's copy. Events,
permanent links, and replacement schedules always name a node:
`[event node label]`, `[permanent node label]`, or `[schedule node label]`.
Template, macro, event, permanent-link, and schedule labels are case-sensitive
single tokens and cannot contain whitespace or square brackets.
The same name rules apply to messages, tails, and site items. Repeating one
named definition is an error. A node-specific message may override a shared
message of the same name.

Node names are case-sensitive, limited to 63 bytes, and cannot contain spaces or square
brackets. Media-set names are case-sensitive and cannot contain spaces or square brackets.
Remote node numbers are decimal and limited to 63 digits. Scoped headers use
one space between components. `general`,
`identifier`, `announcement`, `courtesy`, `speech`, `morse`, `time`, `template`,
`macro`, `dtmf_macro`, `event`, `permanent`, `schedule`, `message`, `tail`, `sensor`, `input`,
`output`, `alarm`, `fan`, `echolink`, and `mailbox` are reserved section names. Scoped identifier,
announcement, courtesy, speech, Morse, time, template, macro, event, permanent, and schedule
headers must name an existing node where their syntax includes a node name, which may be
declared later in the file.
Repeated ordinary section headings combine their settings. Repeating a named
template, macro, event, permanent link, or schedule heading is an error. In the
same section, the last value for a setting wins. An empty media path or text
clears an inherited value.

## Network Hub ports

Choose **Network Hub** in the web console’s **Set Up Port** or **Add Port**
dialog. Name the port, then configure its link services and access policies as
you would for a radio port. Use the port to connect other ports through their
configured links or to bridge network peers.

For HAL port creation, set `configuration.factory_profile` to `network-hub`.
The port’s Interface resource stores the choice as `audio.backend` with value
`network_hub`. The software adapter supplies silent receive audio with COS and
CTCSS off and discards local transmit audio and signaling requests.

## Phone mailbox records

The phone foundation recognizes global `[mailbox number]` records. Numbers
contain 1–32 decimal digits; leading zeros are significant. Each record requires
`first_name` (1–64 bytes), `callsign` (1–16 ASCII letters, digits, `/` or `-`), and
`pin_hash`. Store a salted Argon2id PHC string in `pin_hash`, with version 19,
a salt of at least 16 bytes and a 32-byte digest. Supported parameters are
`m=19456` through `65536` KiB, `t=2` through `5`, and `p=1` through `4`.
The PIN itself must contain 4–32 decimal digits. There is no plaintext PIN
setting. An incomplete or invalid record produces a warning and remains
unavailable; it never falls back to an empty password.

Mailbox verification does not unlock node commands. The call owner limits login
to three failed attempts and an absolute 60-second admission deadline. These
records prepare authentication only: provider-backed login, phone audio
attachments and RF receive windows remain under implementation in
[ADR 0044](architecture/decisions/0044-phone-peers-and-rf-presentation-pacing.md).

## Node settings

| Option | Default | Meaning |
| --- | --- | --- |
| `node_enabled` | yes | Start the configured node. |
| `language` | `en-US` | Language for built-in RF messages. Set it here for all nodes or in one node section. |
| `full_duplex` | yes | Allow simultaneous reception and transmission. |
| `dtmf_muting` | yes | Mute local DTMF command tones on repeated audio. The start of a tone may still be heard. Commands still work when this is `no`. |
| `dtmf_regeneration_enabled` | no | Play eligible DTMF digits received from links on the local transmitter. See [DTMF regeneration](#dtmf-regeneration). |
| `dtmf_regeneration_duration_ms` | 200 | Length of each regenerated tone, in whole milliseconds; 1–1000. |
| `dtmf_regeneration_gap_ms` | 50 | Silence after each regenerated tone, in whole milliseconds; 1–1000. |
| `dtmf_regeneration_level_dbfs` | -12 | Combined peak level of the two DTMF tones before transmitter processing; whole dBFS from -60 to 0. |
| `parrot_enabled` | no | Record a received burst and play it back after unkey. Live `*804` and `*805` changes last until reload. |
| `dtmf_admin_unlock_hash` | empty | Argon2id hash of the code used after `*800` to unlock admin DTMF commands. Both admin hashes must be set to enable them. |
| `dtmf_admin_lock_hash` | empty | Argon2id hash of the code used after `*801` to lock admin DTMF commands. Do not put a plain code here. |
| `dtmf_admin_timeout_ms` | 300000 | Lock admin DTMF after this many milliseconds without a successful admin command; must be positive. |
| `dtmf_macro_pause_ms` | 2000 | Duration of each comma in a DTMF macro, in whole milliseconds; 1–120000. |
| `dtmf_macro_max_symbols` | 4096 | Maximum non-whitespace macro stream length, including stars, terminators, and commas; 1–4096. |
| `dtmf_macro_max_duration_ms` | 120000 | Maximum total pause time and actual elapsed macro duration, in whole milliseconds; 1–120000. |
| `squelch_delay_ms` | 0 | Delay local receive audio by this many milliseconds. Active VAD raises the effective reserve to at least 160 ms; a larger configured value is preserved. Raw RF unkey drops the buffered tail. With VAD Off, zero adds no delay. |
| `status_snapshot_interval_ms` | 50 | Update RX/TX meters and receive-buffer statistics this often, in milliseconds; must be positive. |
| `transmit_hang_ms` | 0 | Hold PTT this many milliseconds after ordinary program audio or telemetry ends. Identifiers and announcements use a fixed 50 ms natural release tail instead. |
| `ctcss_encode_on_input` | no | Send transmit CTCSS only during local or linked receive activity and command replies, plus `ctcss_hang_ms`. Other IDs and telemetry do not turn it on. |
| `ctcss_hang_ms` | 0 | Keep transmit CTCSS on this many milliseconds after qualifying activity ends. It cannot exceed `transmit_hang_ms`. |
| `transmit_timeout_ms` | 180000 | Maximum repeated local or linked activity in milliseconds. On timeout, receive audio is muted, the timeout notice plays, and PTT releases. When all sources unkey, the cleared notice plays before repeating resumes. Zero disables the limit. |
| `kerchunk_max_ms` | 500 | Maximum local-receiver or individual-link transmission duration treated as a kerchunk. A kerchunk has no hang time, courtesy tone, or every-release announcement. If it is the last input to unkey, any waiting courtesy tone is cancelled. Other active audio, playing telemetry, and due IDs may still keep PTT keyed. Zero disables kerchunk control. |
| `telemetry_duck_db` | -20 | Lower ID, announcement, courtesy, and RF message audio during local or linked receive; -60 to 0 dB. Zero leaves the level unchanged. |
| `courtesy_level_db` | -24 | Default courtesy tone level in telemetry general settings. Named tones inherit this level unless they specify their own. |
| `courtesy_tone.sequence` | Yellow Jacket | Default courtesy tone sequence in telemetry general settings. An empty sequence disables the default. |
| `courtesy_delay_ms` | 640 | Wait this many milliseconds after unkey before a courtesy tone. A source that rekeys during its wait cancels its tone. PTT stays keyed until the tone ends. |
| `radio_channel` | node section name | USBRadioPlus channel identifier without `RadioPlus/`. |
| `callsign` | empty | Optional local station callsign, up to 63 bytes. `${callsign}` in a scheduled message renders this exact value; an empty value renders nothing. |
| `link_allow_nodes` | empty | Incoming node allowlist; comma-separated decimal node numbers. Empty places no allowlist restriction on verified nodes or their IAX DTMF control events. |
| `link_deny_nodes` | empty | Incoming node denylist. Explicit denial overrides allowlist membership and blocks that peer's IAX DTMF control events. |
| `link_static_directory_file` | empty | Optional local-priority Asterisk-format node directory. `[extnodes]` records use `number=radio@host:port/number,numeric-address`; both `number` fields must be the requested node. A present static record is authoritative. |
| `link_directory_file` | empty | Optional ASL external `[extnodes]` directory used by `link_lookup_method`. Its records use the same syntax and identity check as the static directory. |
| `link_lookup_method` | `both` | Selects sources after the static directory: `dns`, `file`, or `both`. `both` checks ASL DNS, then the external directory. |
| `statpost_url` | empty | HTTP or HTTPS URL for node status posts. Empty turns status posting off. Do not put a username or password in the URL. |
| `statpost_time` | 60 | Seconds between status posts; 30–600. |
| `iax_registration_url` | `https://register.allstarlink.org/` | HTTPS registration URL for ASL3. Empty turns registration off. Do not put a username or password in the URL. |
| `iax_registration_interval_s` | 60 | Seconds between IAX registration requests; 30–600. |
| `iax_local_port` | 4569 | Local IAX UDP port; 1–65535. |

Identifiers and configured messages play on local RF unless their
`playback_destination` also selects links. Courtesy tones stay local. A status
reply goes to the station that sent the command: local RF for a local command,
or the linked peer for a peer command. Linked peers also receive eligible
program audio. Transmit hang time sends no extra peer audio.

Link access and directory settings are validated and inherit from `[general]` to each node. They
apply to incoming calls and to selecting a destination for remote-command mode; explicit denial
always wins. There are no access exemptions. These are rpt_advanced configuration lists, not ASL
AstDB lists, so a successful module reload applies an edit. An explicit empty node value clears
its inherited list. Spaces around entries are allowed; empty entries and wildcard patterns are
not. Entries match complete
node identities, not prefixes. Identity verification is separate: listing a
node never authenticates it. A local static record is checked first. If it is
absent, `link_lookup_method` selects DNS, the external file, or DNS followed by
the external file. A present malformed record or a resolved source-address
mismatch rejects the request without trying a later source. With the Asterisk
adapter, incoming links use the `RptAdvanced(node)` dialplan application.
Configure its IAX registration and dialplan in Asterisk.

The local radio uses 48 kHz audio. Standalone links prefer ULAW and can use the
[supported link formats](allstarlink-status.md#link-audio-and-text).
The Asterisk adapter uses the formats available in its Asterisk installation,
at rates up to 48 kHz, within a 20-second dialing limit.

## Standalone IAX passwords

For IAX registration, put passwords in
`/etc/rpt_advanced/iax-secrets.conf`, separate from the main configuration.
In `[general]`, `iax_secret` sets a shared password; a section such as
`[524950]` sets that node's password. Use the password assigned to the node.
For example, replace the placeholder before saving:

```ini
[524950]
iax_secret = <your node password>
```

Create or edit this file with `sudoedit`, then give ownership to the
`rpt-advanced` service user and set mode `0600`:

```sh
sudoedit /etc/rpt_advanced/iax-secrets.conf
sudo chown rpt-advanced:rpt-advanced /etc/rpt_advanced/iax-secrets.conf
sudo chmod 0600 /etc/rpt_advanced/iax-secrets.conf
stat -c '%U %a %n' /etc/rpt_advanced/iax-secrets.conf
sudo -u rpt-advanced rpt-advanced --check-secrets-file /etc/rpt_advanced/iax-secrets.conf
```

It must be a regular file; links to another file are rejected. The service
reads it at start and again for registration after a configuration reload. The
default file may be absent when no IAX password is needed.

## Standalone radio settings

The standalone service owns local audio-device selection and CM119 signaling.
Flat `[radio]` values are shared defaults; `[radio <node>]` overrides them for
one node. These settings are independent of `radio_channel`, which is used only
by the optional Asterisk adapter. The audio rate is 48 kHz. Processing
graphs are mono FFmpeg audio-filter chains; `anull` leaves audio unchanged.

| Option | Default | Meaning |
| --- | --- | --- |
| `device_selection` | `exact` | Select `exact` for an identified device, or `automatic_lowest_alsa_card` to choose the lowest ALSA card. Automatic selection is intended for a host with one radio. |
| `device_identifier` | empty | PortAudio device name or stable USB/ALSA identifier, up to 255 bytes. Used with `usb_serial` when selecting an exact device. |
| `usb_serial` | empty | Optional exact CM119 USB serial number, up to 255 bytes. |
| `input_device_channels` | `1` | Physical capture channel count; accepted values are 1 or 2. |
| `output_device_channels` | `1` | Physical playback channel count; accepted values are 1 or 2. |
| `input_extra_buffer_ms` | `0` | Additional capture buffering requested beyond PortAudio's low-latency default; 0–500 ms. |
| `output_extra_buffer_ms` | `0` | Additional playback buffering requested beyond PortAudio's low-latency default; 0–500 ms. |
| `hardware_input_gain_db` | unchanged | CM119 capture level applied when radio audio starts; -30 to +30 dB. |
| `hardware_output_a_gain_db` | unchanged | CM119 output A level applied when radio audio starts; -30 to +30 dB. |
| `hardware_output_b_gain_db` | unchanged | CM119 output B level applied when radio audio starts; -30 to +30 dB. |
| `receive_input_gain_db` | `0` | Receiver input gain, from -30 to +30 dB. |
| `receive_output_gain_db` | `0` | Receiver output gain in whole dB, from -30 to +30. |
| `receive_graph` | `anull` | FFmpeg chain applied to mono 48 kHz receiver audio; 1–4096 bytes. |
| `transmit_graph` | `anull` | FFmpeg chain applied to mono 48 kHz transmitter audio; 1–4096 bytes. |
| `receive_deemphasis_corner_hz` | `300` | De-emphasis corner for flat receive audio; above 0 through 500 Hz. |
| `transmit_preemphasis_enabled` | `no` | Apply pre-emphasis when a voice/telemetry processing section is configured. |
| `transmit_preemphasis_corner_hz` | `300` | Pre-emphasis corner; above 0 through 500 Hz. |
| `cm119_profile` | `dudeusb` | CM119 wiring profile: `dudeusb`, `sphusb`, `nhrc`, or `custom`. |
| `cm119_ptt_inverted` | `no` | Invert the CM119 PTT output polarity. |
| `cm119_gpio_1_mode` … `cm119_gpio_8_mode` | `in` | Set each general GPIO pin to input (`in`), output low (`out0`), or output high (`out1`) at open. |
| `cm119_clip_led_gpio` | `0` | GPIO number for the clipping indicator; 0 disables it, 1–8 selects a pin. |
| `hardware_eeprom_enabled` | `no` | Load valid hardware tuning from EEPROM. Leave disabled to use file tuning. Startup does not write EEPROM. |

Hardware gains accept decimal values. Zero selects the hardware control's
midpoint; it does not mean silence. Leave an option out to keep that control's
current level. These controls set the hardware mixer, not the processing gain.

Receive and transmit CPU-saver settings are retired. Their old keys produce
normal unknown-option warnings and are ignored, so mandatory output analysis
continues during idle intervals.

With EEPROM enabled, valid stored tuning takes priority over file settings for
capture, outputs A and B, CTCSS level, and squelch. An invalid or unreadable image
leaves file tuning in use. Use the tuner's EEPROM action to save live tuning.

For parallel-port signaling, set `parallel_port_device` and
`parallel_port_base_address`. Assign output pins with
`parallel_pin_2_assignment` through `parallel_pin_9_assignment`; assign inputs
with `parallel_pin_10_assignment`, `parallel_pin_12_assignment`,
`parallel_pin_13_assignment`, and `parallel_pin_15_assignment`. Use the supported
USBRadioPlus pin assignments. Leave pins unassigned when not used.

Receive signaling options:

| Option | Default | Meaning |
| --- | --- | --- |
| `receive_audio` | `flat` | Receiver audio source: `disabled`, speaker audio (`speaker`), or flat discriminator audio with deemphasis (`flat`). |
| `receive_signaling` | `carrier` | Receive qualification: carrier only (`carrier`), CTCSS (`ctcss`), or DCS (`dcs`). |
| `carrier_source` | `dsp` | Carrier indication from `disabled`, DSP noise squelch (`dsp`), VOX (`vox`), CM119 GPIO (`cm119`/`cm119_inverted`), or parallel input (`parallel`/`parallel_inverted`). |
| `ctcss_source` | `dsp` | CTCSS/DCS indication source: `disabled`, `dsp`, CM119 GPIO, or parallel input; GPIO and parallel sources accept normal or inverted polarity. |
| `receive_ctcss_tones_hz` | `100.0` | Comma-separated allowed CTCSS tones from the supported decoder table. |
| `ctcss_decoder_gain_db` | `0` | Gain applied before native CTCSS decoding; −60 to +24 dB. |
| `ctcss_relaxed` | `yes` | Enable relaxed CTCSS decode tolerance. |
| `ctcss_override` | `no` | Permit carrier qualification without a decoded CTCSS tone when override behavior is requested. |
| `dcs_receive_code` | `023N` | Three-digit octal DCS code and polarity (`N` normal or `I` inverted). |
| `squelch_level` | `500` | Native DSP noise-squelch threshold on the 0–999 scale. |
| `squelch_hysteresis` | `3000` | DSP noise-squelch closing hysteresis in PCM codes (0–32767). |
| `noise_filter` | `standard` | Native discriminator-noise detector response: `standard` or `alternate`. |
| `vox_threshold` | `0` | VOX detector threshold in PCM codes (0–32767). |
| `vox_hang_ms` | `2000` | VOX hold time after received audio ends (0–32767 ms). |
| `vad_mode` | `off` | Earshot speech qualification: `off`, `kerchunk` (first speech admits the RF burst), or `on` (speech plus hang). Retains all enabled carrier/tone requirements and receive guards. Kerchunk without a closing RF requirement warns and uses On. |
| `vad_hang_ms` | `1000` | Speech release hold, 0-32767 ms, independent of the VOX hold. Active VAD uses the existing local receive ring with at least 160 ms reserve; no additional delay line is added. |
| `receive_on_delay_ms` | `0` | Ignore receiver keying for this interval after transmitter release (0–65535 ms). |
| `radio_duplex_mode` | `half` | Physical radio capability: `half` or `full` duplex. |

Transmit signaling options:

| Option | Default | Meaning |
| --- | --- | --- |
| `transmit_output_a_assignment` | `voice` | Audio sent to radio output A: `disabled`, `voice`, `tone`, `composite`, or `auxiliary_voice`. |
| `transmit_output_b_assignment` | `tone` | Audio sent to radio output B; same choices as output A. |
| `transmit_signaling` | `carrier` | Transmit carrier only (`carrier`), CTCSS (`ctcss`), or DCS (`dcs`). |
| `transmit_ctcss_tones_hz` | `100.0` | Comma-separated CTCSS tones permitted for transmission. |
| `transmit_ctcss_default_hz` | `100.0` | CTCSS tone used when no selected mapping overrides it. |
| `transmit_ctcss_level_dbfs` | `-24` | CTCSS peak level (−90 to 0 dBFS). |
| `transmit_ctcss_turnoff_mode` | `phase_shift` | CTCSS turnoff: `none`, `phase_shift`, `tone_remove`, or `tail_tone`. |
| `transmit_ctcss_phase_shift_degrees` | `120` | Phase shift for reverse-burst turnoff (0–360 degrees). |
| `transmit_ctcss_turnoff_duration_ms` | `180` | CTCSS turnoff duration (0–1000 ms). |
| `transmit_ctcss_tail_tone_hz` | `55` | Replacement low-frequency tail tone for `tail_tone` mode (0–300 Hz). |
| `transmit_dcs_code` | `023N` | Transmitted three-digit octal DCS code and polarity. |
| `transmit_dcs_level_dbfs` | `-24` | DCS peak level (−90 to 0 dBFS). |
| `transmit_dcs_turnoff_enabled` | `yes` | Send DCS turnoff signaling when transmission ends. |
| `transmit_dcs_turnoff_duration_ms` | `180` | DCS turnoff interval (150–200 ms). |
| `transmit_settle_ms` | `500` | Delay after PTT assertion before program audio starts (0–32767 ms). |
| `transmit_receive_blanking_ms` | `0` | Blank receive qualification while transmitting (0–32767 ms). |
| `transmit_off_delay_ms` | `0` | Ignore receiver activity for this interval after transmit release (0–32767 ms). |

In the web console, use **Radio & Audio → TX signaling → Push-to-talk →
Settle grace period (ms)**. The controller JSON setting is
`signaling.ptt.timing.settle_grace_ms`, and radio-port values inherit from
site defaults. The default is `10000` ms. Program audio skips TX settle
when physical PTT reasserts after an unkey interval shorter than the grace
period. The first key-up and intervals at or beyond the grace period use the
full delay. Set the grace period to `0` to apply the delay on every key-up.

For different receive and transmit CTCSS tones, enter the two lists in matching
order. The first receive tone selects the first transmit tone, and so on.

The complete commented example is installed at
`share/doc/rpt-advanced/examples/rpt_advanced.conf`. Run
`rpt-advanced --check-config /etc/rpt_advanced/rpt_advanced.conf` before
restarting the standalone service. Inherited or invalid radio values use the
documented defaults with a warning; unsafe configurations are rejected.

## Audio processing

Set up the standalone audio chains in `rpt_advanced.conf`:

| Section | Audio |
| --- | --- |
| `[local]` | Local receiver audio |
| `[link]` | Each incoming link |
| `[voice_telemetry]` | Mixed voice and telemetry sent to the transmitter |

These sections set shared defaults. Add the node number, such as
`[link 524950]`, to change one node. Use the same source-chain options as in
the [USBRadioPlus configuration reference](https://github.com/cpeter1207/USBRadioPlus/blob/main/man/usbradioplus.conf.5).
These processing profiles require USBRadioPlus alpha32 or newer.
They include gains, EQ, AGC, an expander, a de-esser, a compressor, and a
multiband limiter. The local chain also supports RNNoise and receive filters.
Every chain supports the fixed Peak Limiter after dynamics, software gain,
and source-specific filtering. It is separate from the reorderable Multiband
Limiter and does not belong in `stage_order`. Only voice/telemetry supports
the transmitter band-pass filter, which precedes Peak Limiter.

USBRadioPlus uses a causal LUFS gain rider inside the shared FFmpeg graph.
The default
`agc_target_lufs` is **-23 LUFS**.

`agc_loudness_window_ms` selects a 400-3000 ms measurement window; its default
is 400 ms for local, link, and voice/telemetry processing.
`agc_gain_decrease_db_per_second` defaults to 6 dB/s for attack, while
`agc_gain_increase_db_per_second` defaults to 2 dB/s for release/recovery.
These are gain-change rates, separate from the loudness measurement window.
They fall within the typical 1-10 dB/s AGC range described by
[Jeff DePolo](https://www.repeater-builder.com/tech-info/audio-processing.html),
who does not prescribe an exact attack/release pair.
The rolling analysis advances with each delivered sample, using zero during
inactivity. Renewed activity preserves the measurement history. Activation,
a new instance, or a window change requires a complete initial window.
This causal, bounded rider cannot guarantee exact integrated loudness for a
short transmission or a target beyond its configured gain limits.

Each chain has a separate, always-active integrated loudness and true-peak
meter after Peak Limiter. These example profiles enable Peak Limiter with
a -2 dBFS ceiling; its common defaults remain disabled and -3 dBFS:

```ini
[local]
lookahead_limiter_enabled = yes
lookahead_limiter_ceiling_dbfs = -2

[link]
lookahead_limiter_enabled = yes
lookahead_limiter_ceiling_dbfs = -2

[voice_telemetry]
lookahead_limiter_enabled = yes
lookahead_limiter_ceiling_dbfs = -2
```

The default 4x oversampling runs at four times the source rate and returns
audio to that rate (192 kHz then 48 kHz on the native path). An internal
-2 dBFS ceiling leaves reconstruction headroom; check measured output against
the -1 dBTP reference. Metering observes final audible chain output without
driving AGC. Processing statistics report separate `receive_*` and `transmit_*`
fields, and per-link `loudness_epoch`, `loudness_sample_count`, `loudness_valid`,
`true_peak_valid`, `integrated_lufs`, and `true_peak_dbtp`. The existing tuner
**Show processing measurement snapshot** entry displays these measurements.
Pauses retain history; an unchanged complete path retains its epoch on reload.
A changed path begins a new epoch. Setup warmup is excluded, and values remain
unmeasured until at least 400 ms of output have been observed. Transmit
calibration signals, access tones, and hardware mixer scaling follow this
digital-program reference. Remove `loudness_meter_enabled`; this retired key
now produces an unknown-option warning and is ignored.

To reuse a named profile, put its name after the section type, such as
`[local repeater]`. Select it with `local_profile = repeater` in the node's
`[524950]` section. The same form works for `link_profile` and
`voice_telemetry_profile`. Named hardware and signaling profiles use the same
USBRadioPlus selectors. Check warnings for a missing profile or invalid value.

For a three-band link limiter with each threshold at −10 dBFS:

```ini
[link 524950]
enabled = yes
input_gain_db = 0
output_gain_db = 0
limiter_enabled = yes
limiter_bands = 3
limiter_threshold_dbfs = -10
limiter_low_threshold_dbfs = -10
limiter_mid_threshold_dbfs = -10
limiter_high_threshold_dbfs = -10
```

A local processing section replaces `receive_graph`, `receive_input_gain_db`,
and `receive_output_gain_db`. Set its gains with `input_gain_db` and
`output_gain_db`. Flat receive audio still uses de-emphasis. A voice/telemetry
section replaces `transmit_graph`; set pre-emphasis with the radio options
above. Without one of these sections, that source keeps its radio graph and
gain settings. Link processing changes neither local receive nor telemetry.

Check the file with `rpt-advanced --check-config`. To load a saved change, send
SIGHUP to the running service:

```sh
sudo systemctl kill --kill-whom=main --signal=HUP rpt-advanced
```

Wait for `rpt-advanced configuration reloaded` in the service log. A rejected
reload leaves the running configuration in place.

## Courtesy tones

Courtesy tones are named media sets. `[courtesy]` supplies global media
defaults, `[courtesy node]` overrides those defaults for one node, and
`[courtesy node label]` defines one assigned tone. The label is an arbitrary
set name. Default sections provide inherited media settings only; every named
tone must set `input` to assign itself. For a named tone, `[speech]` and
`[speech node]`, then `[morse]` and `[morse node]`, supply their matching
media defaults after the courtesy defaults; the named tone overrides all of
them.

```ini
[courtesy]
level_db = -20

[courtesy 524950 receiver]
input = receiver
morse_text = R
tone_sequence = 500Hz / 80ms

[courtesy 524950 link]
input = link
morse_text = L
tone_sequence = 1000Hz / 80ms

[courtesy 524950 north]
input = link
remote_node = 12345
morse_text = N
tone_sequence = 800Hz / 80ms
```

Use one `input = receiver` tone and one generic `input = link` tone per node.
The generic link tone has no `remote_node`. For a peer's own tone, add another
link tone with that peer's decimal number in `remote_node`. A linked network may
also report which downstream node is keyed. The first valid report for each
query selects that node's tone; a later valid result can replace it until the
direct peer unkeys. If no downstream tone matches, the direct peer tone plays;
if that assignment is absent, the generic link assignment applies.
A matching silent assignment ends the lookup. Only link assignments can
specify a `remote_node`.

When a source rekeys before its courtesy delay expires, only that source's
pending courtesy tone is cancelled: a local-receiver rekey does not cancel a
link tone, and a rekey from one peer does not cancel a pending tone from
another peer. When sources overlap, only the last source to unkey selects the
waiting tone. The delay starts at that unkey. Receiver, link, and phone
releases use the default courtesy sequence when no named assignment matches.
A final kerchunk cancels any waiting tone.
A tone that has already begun uses the normal receive-active telemetry
ducking behavior.

| Option | Applies to | Default | Meaning |
| --- | --- | --- | --- |
| `input` | Named tone | required | Source assignment: `receiver`, `link`, `phone`, or `webrtc`. |
| `remote_node` | Named link tone | empty | Decimal node number for a peer-specific courtesy tone. This can match a direct peer or a reported keyed downstream node. Omit it for the generic link tone. |
| `sound_file` | Defaults and named tone | empty | Courtesy sound-file path. An absent or unusable file falls through to speech. |
| `speech_text` | Defaults and named tone | empty | Courtesy speech text. Empty or unavailable speech falls through to the tone sequence. |
| `tone_sequence` | Defaults and named tone | empty | Generated-tone sequence used after file and speech fail or are absent. An absent sequence falls through to Morse. |
| `morse_text` | Defaults and named tone | empty | Terminal Morse fallback. Empty leaves that assignment silent when no earlier source is playable. |
| `level_db` | Named tone | Inherited courtesy level | Courtesy output control from -60 through 0 dB. It applies that relative gain to file and speech PCM, sets the Morse peak, and supplies the generated-tone peak when a segment omits its own level. |
| `speech_model`, `speech_speed_percent` | Defaults and named tone | inherited | Piper model and speed used by courtesy speech. |
| `morse_frequency_hz`, `morse_speed_wpm` | Defaults and named tone | inherited | Frequency and speed used by the terminal Morse fallback. |

Courtesy media plays in this order: sound file, speech, `tone_sequence`, then
Morse. If one source is missing or cannot play, the next is tried. The tone
sequence is checked when an enabled node reloads.

`tone_sequence` is a comma-separated list of segments:

```text
frequency1Hz[+frequency2Hz] / duration_ms [ / level_dB ], ...
```

Each frequency may be a decimal value; one or two frequencies generate one or
two simultaneous sine waves. Use `silence / duration_ms` or `0 / duration_ms`
for a silent segment. The `Hz`, `ms`, and `dB` or `dBFS` suffixes are optional,
whitespace is ignored, and each duration is from 1 through 60,000 ms. A segment's
optional tone peak is from -60 through 0 dBFS and overrides the inherited `level_db`;
otherwise the inherited level is used. The compact equivalent
`frequency@level / duration` is also accepted, but the three-field form is
clearer in configuration files. For example:

```ini
tone_sequence = 500Hz / 80ms, silence / 40ms, 1000Hz+1500Hz / 120ms / -20dB
```

Each non-silent frequency must be below half the playback rate. A sequence may
have up to 256 segments and 120 seconds of audio at 48 kHz.

Use one segment for a beep, two frequencies for a dual tone, and `silence` for a
pause. A leading silence adds delay after `courtesy_delay_ms`.

Courtesy tones play in unkey order. Up to 16 near-simultaneous unkeys can wait;
any more are skipped.

## Link command mappings

Each `link_command_*` value is the DTMF prefix after the initiating `*`. Empty
values disable that operation. Prefixes cannot overlap. The defaults use the
standard app_rpt link-function assignments, including the `806` and `816`
forms used by its reference configuration; an operator may instead map
disconnect-all and reconnect-all to `71` and `74`. A node-free command executes
when its complete prefix is received unless it prefixes a longer node-free
command; in that case the longer command has priority, while `#`, receiver
unkey, or the three-second timeout selects the shorter command. A
destination-taking command ends with `#`, receiver unkey, or after a
three-second interdigit timeout. Remote-command mode is different: it selects
the destination as soon as the entered node number is valid. Prefixes contain
up to 63 DTMF digits from `0` through `9` and uppercase `A` through `D`.

| Option | Default | Operation |
| --- | --- | --- |
| `link_command_disconnect` | `1` | Disconnect the selected nonpermanent link. |
| `link_command_monitor` | `2` | Connect in monitor mode: receive from the peer without sending program audio. |
| `link_command_transceive` | `3` | Connect in transceive mode. |
| `link_command_remote` | `4` | Select a destination for remote commands. `#` exits this mode locally. |
| `link_command_echo_telemetry` | empty | Set EchoLink telemetry mode: append `0` for off, `1` for on, `2` for follow, or `3` for demand. Requires admin unlock and `telemetry_dynamic = yes`. |
| `link_command_status` | `70` | Report direct-link status. |
| `link_command_disconnect_all` | `806` | Disconnect and pause permanent links, including configured links. Temporary links stay connected. New manual links remain allowed. |
| `link_command_last_keyed` | `72` | Report the most recently active direct linked node. |
| `link_command_local_monitor` | `75` | Connect in local-monitor mode: receive locally without forwarding the peer to other links. |
| `link_command_site_status` | `76` | Read the meter or input selected by its `dtmf_id`. |
| `link_command_message` | `77` | Play the message selected by its `dtmf_id`. |
| `link_command_cancel_message` | `78` | Cancel the current message and restore normal repeat audio. No local admin unlock is needed. |
| `link_command_disconnect_permanent` | `811` | Disconnect a manually created permanent link and stop its retries. Configured links follow their schedule; use `*806` to pause them. |
| `link_command_permanent_monitor` | `812` | Make a permanent monitor link. |
| `link_command_permanent_transceive` | `813` | Make a permanent transceive link. |
| `link_command_full_status` | `73` | Reply with link status and log the known network routes. The route list may be incomplete. |
| `link_command_reconnect_all` | `816` | Resume paused permanent links under the current schedule. Temporary links are unchanged. |
| `link_command_permanent_local_monitor` | `818` | Make a permanent local-monitor link. |
| `link_command_admin_unlock` | `800` | Enter the configured admin unlock code, then `#`. Requires both admin code hashes. |
| `link_command_admin_lock` | `801` | Enter the configured admin lock code, then `#`. Locks admin commands at once. |
| `link_command_parrot_enable` | `804` | Turn parrot playback on until reload. Requires admin unlock. |
| `link_command_parrot_disable` | `805` | Turn parrot playback off until reload. Requires admin unlock. |
| `link_command_pad_test` | `82` | Start a local RF keypad test. No admin unlock is needed. Unkey to hear the captured digits. |

Destination-taking operations accept node number `0` as the last node used by a
previous linking operation.

With `dtmf_muting = yes`, local DTMF command audio is muted on repeat and link
audio. IAX DTMF control events have no audio to mute. Local receiver unkey ends
ordinary commands like `#`; pad test and selected remote-command mode use the
rules below.

`*722` announces the local system time. It uses speech with the selected node's
`[speech]` defaults and falls back to Morse with its `[morse]` defaults if speech
cannot be prepared. Speech says the appropriate greeting followed by the time;
Morse sends only the time.

`*10` disconnects every currently connected nonpermanent direct peer. It does
not disconnect permanent peers or create reconnect-all state.

### Remote commands

Send `*4` followed by the destination node number. The controller selects it
as soon as the directory recognizes a valid node and a connected link can carry
the command. The destination must pass this node's allow and deny lists. The
`*4` prefix and destination digits stay local. Do not add `#` to select the node:
once selected, `#` exits the mode.

Your next digits go to the selected destination. A direct link is used first;
otherwise connected links relay the addressed digits. Only the destination
handles them as commands or eligible tones. Relay nodes do not run the commands
or play the tones. The destination policy is checked before each digit is sent.

You can unkey and key again or pause between transmissions without leaving the
selected mode. Send an actual `#` to leave it. That `#` stays local and is not
sent to the destination.

Incoming digits must pass the current incoming-link access rules. A linked
peer's claimed source name does not prove its identity. Command collection and
admin unlocks stay separate for each source and connection; one source cannot
use another's unlock. An outbound audio link may remain connected after an
access-list change even when its incoming DTMF is blocked. DTMF start events and
malformed end events are ignored.

### Check a radio keypad

1. Key your radio into the local receiver and send `*82`.
2. Keep the radio keyed and press the keys you want to test. All 16 symbols are
   accepted: `0` through `9`, `*`, `#`, and `A` through `D`.
3. Release PTT to end the test. Listen for the digits on the local transmitter.

The test needs no admin unlock and cannot be started by a linked peer. Change
`link_command_pad_test` in `[general]` or a node section to use a different code;
leave it empty to disable the test.

After `*82`, every key is part of the test. Even `#` is read back as a symbol;
it does not end the test. A pause or command timeout does not end it either.
Captured keys cannot run other commands. Only the local receiver's actual
unkey ends capture.

The reply uses the node's speech settings, with Morse as a fallback. It reads
each symbol in order, saying "star" for `*` and "pound" for `#`. An empty test
says "no digits". The test keeps the first 127 symbols. If you send more, the
reply reports overflow before reading the saved symbols. Reload, loss of the
receive source, or lost digit events cancels an unfinished test without a reply.

### DTMF regeneration

Set `dtmf_regeneration_enabled = yes` to play eligible link digits addressed to
this node on its local transmitter. It defaults to `no`. These settings inherit
from `[general]` and may be changed in each node section. Invalid values give a
warning and use the inherited valid default.

Only digits outside a collected command are eligible. The command-start `*`
and the rest of that command are not played as tones. Digits passing through
to another node and ordinary local RF digits are not regenerated.

An idle tone queue waits 500 ms before its first tone. Each tone then uses
`dtmf_regeneration_duration_ms`, followed by `dtmf_regeneration_gap_ms` of
silence. Tone length does not follow how long the sender held the key. Playback
does not wait for the sending station to unkey, but half-duplex limits,
transmitter timeout, and other transmitter safety limits still apply.

The tone and its gap replace local voice and announcement audio for that time.
The interrupted audio continues to advance and is not played back later. The
generated tones are not sent to linked peers or recorded by parrot.
`dtmf_regeneration_level_dbfs` sets the combined peak of the two equal-level
tones. Transmitter processing and hardware gain still affect the final level;
speech gain and telemetry ducking do not control these tones.

### DTMF command macros

Define a direct DTMF shortcut with `[dtmf_macro label]`. A
`[dtmf_macro node label]` section overrides that definition for one node;
omitted or invalid values inherit the valid shared setting. These definitions
are separate from the scheduled single-action `[macro]` sections below.

```ini
[dtmf_macro status_time]
trigger = *95
protected = no
commands = *70#,*722#
```

Enter `*95` to request link status, wait two seconds, and request the time.
`trigger` includes its leading star. It must be distinct from other macro
triggers and configured command prefixes. `protected` defaults to `yes` and
requires the invoking source's existing administrative unlock. Setting it to
`no` allows invocation without an unlock; each expanded command still uses
the normal permissions of that same source.

Every expanded command must start with `*` and end with an explicit `#`.
Commas add pauses only between complete commands; consecutive commas add
their durations. The human command timeout does not finish a partial macro
command. Leading or trailing commas are invalid. Nested macros,
administrative login/unlock credentials, and keypad
test capture are unavailable in expansions. Obtain grants interactively.
The bare configured lock command may revoke only the invoking source's grant;
later protected steps then stop. Diagnostics omit the command stream.

This implementation accepts commands for the current node from local RF or
an admitted IAX command source. An expansion may explicitly select that same
node with `*4<node>#`; remote and other hosted destinations remain unavailable
until their command namespace and private source capability are verified.
Ordinary interactive `*4` forwarding continues to work as described above.

The serialized control owner advances pauses without blocking audio. Each
step rechecks its source, configuration generation, and permissions. Live
digits, lost digit events, source retirement, and configuration reload cancel
pending steps. Local RF unkey alone does not cancel an expansion. A connection
attempt remains cancelable until it is attached; an already completed command
is not undone when a later step is canceled. Set the three `dtmf_macro_*`
limits in `[general]` or a node section to reduce the default bounds.

## Time settings

`[time]` supplies clock-announcement defaults and `[time node-name]` overrides them
for one node.

| Option | Default | Meaning |
| --- | --- | --- |
| `format` | `12` | Clock format for `*722`: `12` sends an AM/PM time; `24` sends a 24-hour time. The local system timezone is used. |

## Scheduled messages and macros

Named templates avoid repeating message text. A global `[template label]`
applies to every node. `[template node label]` overrides the global template of
the same label for that node. A resolved template requires one nonempty `text`
value; a node-specific template without `text` retains the global value.

```ini
[template net_start]
text = ${greeting}. The ${callsign} net starts at ${time}.

[template 524950 net_start]
text = ${greeting}. The KG0BP net starts at ${time}.
```

Use only the substitutions below. Unknown or broken substitutions stop a reload.
The longest possible rendered message must fit 127 bytes; a longer one is
rejected rather than cut short.

| Substitution | Rendered value |
| --- | --- |
| `${day_of_week}` | Full local weekday name. |
| `${date}` | Local date as `YYYY-MM-DD`. |
| `${time}` | Local clock using the event node's `[time]` `format`. |
| `${greeting}` | `Good Morning` before noon, `Good Afternoon` before 5 PM, or `Good Evening` afterward. |
| `${link_status}` | Current bounded direct-peer status, such as `NO LINKS`. |
| `${node}` | Event-owning node name. |
| `${callsign}` | Event node's configured `callsign`, or empty when it is unset. |

If rendered text contains no Morse-representable non-whitespace character, it
is treated as no message. This prevents a silent transmission when speech is
unavailable; an associated macro still runs.

Named macros select exactly one validated controller operation. A global
`[macro label]` may be overridden for one node by `[macro node label]`; omitted
node-specific settings retain global values. The only initial operations are
`connect`, `disconnect`, `disconnect_all`, and `reconnect_all`. `connect` and
`disconnect` require a decimal `target_node` of at most 63 digits.
`disconnect_all` and `reconnect_all` reject `target_node`. `connect` creates a
nonpermanent transceive direct link. `disconnect` detaches the active direct
peer named by `target_node`. `disconnect_all` detaches every current temporary
and permanent direct peer and pauses their retained retry records;
`reconnect_all` resumes every retained retry.
Macros run only these link actions; they do not run shell commands.

```ini
[macro connect_news]
action = connect
target_node = 123456

[macro 524950 clear_links]
action = disconnect_all
```

Scheduled events use `[event node label]`; there is no global event section.
Each event needs a local-time `at` trigger and message content, an action
`macro`, or both. For message content, choose a direct `message`, a named
`template`, or the [composed-message settings](#composed-messages). Do not
combine these forms in one event. Direct `message` text uses the template
substitutions above. The named template or macro uses its node-specific
definition when one exists, otherwise its shared definition.
Events for a disabled node are skipped while that node is disabled. Missed
occurrences are not retained or played later when the node is re-enabled.

```ini
[event 524950 morning_net]
at = weekly Tuesday 19:00
template = net_start
macro = connect_news

[event 524950 evening_id]
at = daily 21:30
message = ${greeting}. This is ${callsign}.

[event 524950 special]
at = once 2026-12-31 23:55
macro = clear_links

[event 524950 hourly_time]
at = every 1 hour
content = {message_macro_clock}
polite_maximum_wait_ms = 60000
polite_expiry = skip

[event 524950 weekday_weather]
at = daily 08:00
days = Monday-Friday
sound_file = /var/lib/rpt-advanced/messages/weather.wav
speech_text = The weather report is unavailable.
polite_maximum_wait_ms = 120000
polite_expiry = skip
```

Define the `clock` message as shown in [composed messages](#composed-messages).
Supply the weather file before using that event. It has no Morse substitute;
new receive activity stops it.

`at` accepts exactly these local-time forms:

| Form | Meaning |
| --- | --- |
| `daily HH:MM` | Run once each local day at a 24-hour hour and minute. |
| `weekly weekday HH:MM` | Run on the named full weekday (`Sunday` through `Saturday`) at that local time. Weekday spelling is case-insensitive. |
| `once YYYY-MM-DD HH:MM` | Run once on one valid local Gregorian calendar date and time. |
| `every N minutes` | Run at minute 0, N, 2N, and so on within each hour; N is 1–60. |
| `every N hours` | Run at hour 0, N, 2N, and so on within each day, at minute zero; N is 1–24. |

Singular `minute` and `hour` are also accepted. Add `days` to limit an event to
named weekdays, lists, or ranges such as `Monday,Wednesday` or `Monday-Friday`.
Steps use the clock, not the time since startup: `every 15 minutes` selects
`:00`, `:15`, `:30`, and `:45`. `every 60 minutes` selects each hour at `:00`.

Use the host's local time. Seconds, time zones, and raw cron expressions are
not accepted in `at`. A repeated minute at a daylight-saving change runs
once; a skipped minute does not run. Missed events are not replayed. A `once`
event can run again if the controller restarts during its scheduled minute.

Scheduled messages wait until local and linked inputs are quiet. Only one
message plays at a time. Set these options on each event:

| Option | Default | Meaning |
| --- | --- | --- |
| `polite_maximum_wait_ms` | `60000` | Time allowed to start, measured from the scheduled time. Zero allows an immediate start only. It does not limit the length of a message already playing. |
| `polite_expiry` | `skip` | At the start deadline, skip the message or select its complete Morse form with `morse`. Without a complete Morse form, skip it. |
| `polite_expiry_busy` | `skip` | If Morse is selected at expiry but another message is playing, `skip` discards it; `wait` holds the Morse form until playback is free. |

Safety inhibits and half-duplex restrictions still apply. A newer occurrence
replaces an older one that has not started; missed reports do not pile up.
Substitutions use values read for the playback attempt, not the old scheduled
time. New receive during playback selects the complete Morse form, or stops
the message when none is configured. The traffic time-out timer does not cut
off scheduled messages or release tails; it still blocks timed-out traffic.

When an event has both a message and a macro, it queues the message first, then
runs the macro without waiting for playback. Reload may cancel a queued or
playing scheduled message. An event with the same node, label, and timing
keeps its completed state across reload; renaming it makes a new event.

## Configuration-owned permanent links and replacement windows

`[permanent node label]` declares one configuration-owned transceive direct
peer. It has no global form and does not inherit options. The configured intent
is rebuilt at module start and after a successful configuration reload, so it
is distinct from a link created by DTMF, CLI, or a macro. The peer continues to
use the normal permanent-link recovery policy while its configuration remains
active.

| Option | Required | Meaning |
| --- | --- | --- |
| `remote_node` | yes | One decimal node identity, or a comma-separated priority list of permanent group members. Each must differ from the local node and every other configured permanent or schedule route for that node. The first reachable member has highest priority. |
| `group_name` | empty | Optional display name for a priority group, used in its selection/unavailable telemetry. |

When `remote_node` has multiple members, rpt_advanced keeps each member
connected independently. Only the highest-priority reachable member is
transceive; all other group members are receive-only and their audio is not
forwarded. A recovered higher-priority member takes over once local and linked
inputs are idle; the former winner then becomes receive-only. Retries continue
silently. The first active member is announced as connected. If all members
become unavailable, one notice plays for that outage. Retries do not repeat it.
Once a member is reachable again, a later outage can produce a new notice.
Only the current scheduled route produces these messages; inactive schedules
for the same node stay silent. Standby connections and later winner changes
are silent. A one-member list is valid and behaves as an ordinary permanent link.

`[schedule node label]` temporarily replaces one same-node configured
permanent peer with another direct peer during a bounded local-time window. It
also has no global form or inherited options. `replace_permanent` is the exact
label from a `[permanent node label]` section for the same local node. The
replacement `remote_node` must differ from both the local node and the
permanent peer being replaced.

Declarations whose node is disabled have no running routing effect. They remain
validated configuration and become active only when that node is enabled on a
later reload.

| Option | Default | Meaning |
| --- | --- | --- |
| `remote_node` | required | Decimal identity of the replacement direct peer. It must differ from the local node, the replaced permanent peer, and every other configured permanent or schedule route for that node. |
| `group_name` | empty | Optional display name for this replacement route, up to 63 bytes. |
| `replace_permanent` | required | Label of the same-node configured permanent link to suspend while this window is requested. |
| `days` | empty | Comma-separated full weekday names or inclusive ranges, such as `Monday-Friday` or `Tuesday,Thursday`. Matching is case-insensitive. Empty selects every calendar day unless `dates` is set. |
| `dates` | empty | Up to 64 comma-separated local Gregorian dates in exact `YYYY-MM-DD` form. It cannot be combined with `days`. |
| `start_time` | required | Exact 24-hour local `HH:MM` inclusive window start. |
| `end_time` | required | Exact 24-hour local `HH:MM` exclusive window end, later than `start_time` on the same date. `24:00` is accepted only here to mean the end of the selected date. Overnight windows are invalid. |
| `end_inactivity_ms` | `0` | Post-window quiet interval in milliseconds. Zero restores the replaced permanent peer when the window ends. A nonzero value keeps the replacement after observed local-receiver or linked-peer activity until that activity has been quiet for this interval. |
| `warning_before_start_ms` | absent | Optional comma-separated positive millisecond lead times for warnings before each start. The configured order is retained. |
| `warning_before_end_ms` | absent | Optional comma-separated positive millisecond lead times before the expected disconnect. For inactivity-based disconnects, each warning is based on the current expected inactivity deadline. |
| `warning_message_id` | absent | Fluent catalog message ID for warnings. Required with any valid warning lead; currently `scheduled-link-change`. Warnings remain disabled when omitted. |

Warnings use the selected `warning_message_id` and include time remaining.
Active local or linked receive skips a due warning. Warnings do not interrupt
active audio. Each warning lead plays once for that event. New receive activity
starts a new quiet period and allows its disconnect warnings to play again.
Warnings at or past the deadline are skipped.

The English message names the link or group: "Connecting to Handiham in
1 hour, and 30 minutes" or "Disconnecting from Handiham in 5 minutes."
Time remaining uses months, weeks, days, hours, minutes, and seconds as needed.
Months use the current local month's length. Morse uses M, W, D, H, M, and S.
Translate `scheduled-link-change`, `duration-unit`, and `duration-join` in your
message bundle to change the wording and units.

When a window becomes active, rpt_advanced detaches its named permanent peer
before attaching the replacement. When the window ends, it detaches the
replacement before restoring the named permanent peer. With nonzero
`end_inactivity_ms`, the schedule no longer requires the replacement at
`end_time`, but it remains connected until the quiet interval expires.
Local or linked receive activity can defer that handoff; IDs and other transmit
audio cannot. On startup after a selected window, the controller keeps only the
remaining quiet time. This also applies when that time crosses midnight or a
day that is not selected. For example, a window ending at 11:59 PM with five
minutes of quiet time has three minutes left at 12:01 AM.

Startup and reload check the host's local time to choose active windows. Reload
does not redial an unchanged link. `*806` pauses configured link attachment and
retry across reload; `*816` resumes links under the current schedule.

Multiple replacement windows are accepted, including windows that overlap.
They form a union: every matching or deferred replacement is requested and its
named primary is suppressed. Normal direct-link topology admission is the only
conflict gate, so do not rely on an overlap to select one replacement route.

```ini
[permanent 524950 primary]
remote_node = 506315
group_name = The Blind Hams Network

[schedule 524950 weekday_net]
remote_node = 2627
replace_permanent = primary
days = Monday-Friday
start_time = 11:00
end_time = 12:00
end_inactivity_ms = 300000
warning_before_start_ms = 3600000,1800000,900000,600000,300000,60000
warning_before_end_ms = 600000,300000,60000
warning_message_id = scheduled-link-change
```

For a single permanent peer, use a one-entry `remote_node` value; `group_name`
is optional. For example:

```ini
[permanent 524950 primary]
remote_node = 506315
```

## Localized built-in messages

The site's `language` setting supplies the default for controller messages.
An individual port can override it. Both Debian controller packages install the
English catalog as a dependency. Install additional languages from the signed
project archive, for example with `apt install rpt-advanced-lang-es` for Spanish.
Packages install their catalogs in `/usr/share/rpt-advanced/messages/v1/`.

Language packages do not restart the controller or change saved settings. After
installing or removing a pack, restart the standalone service or restart
Asterisk when the controller is running as a module, at a convenient time.
The web console lists the installed languages reported by the controller, not
the browser's preferred languages.

Keep local message files under `/etc/rpt_advanced/messages/` (standalone) or
`/etc/asterisk/rpt_advanced/messages/` (Asterisk). Use one `<locale>.ftl` file per
locale. Missing or invalid translated entries fall back to English independently
for text, speech and Morse. Removing a pack does not erase a saved language
selection. Invalid required English content rejects a candidate reload and
preserves the active configuration and catalog.

You may also add your own catalog entries. For example, add this entry to your
local language file:

```ftl
site-battery =
    .text = Battery
    .tts = Battery voltage
    .morse = BATTERY
```

Use `label_message_id = site-battery` in a sensor, or select a catalog entry
with a message section's `message_id`. Keep separate `.text`, `.tts`, and
`.morse` forms. Use `{ $argument }` in a form to insert its `arg_argument`
binding. Morse text must use characters the Morse player supports.

## Link lifetime, recovery, and duplex

Direct links created by DTMF, a CLI command, or a macro last only while the
service or Asterisk module runs. A `[permanent node label]` entry restores its
link at startup and after reload. If a permanent link fails, it retries at
once, then after one second, with longer waits up to five minutes.
`link_command_disconnect_permanent` cancels the retained retry of a manually
created permanent link. Configuration-owned routes remain controlled by their
current policy and are restored on the next scheduler reconciliation; use
`link_command_disconnect_all` and `link_command_reconnect_all` to hold and
resume those routes together.
DTMF `*806` disconnects and pauses permanent links only. DTMF `*816` resumes
their retries under the current schedule. Temporary links stay connected.
By contrast, a scheduled macro with `action = disconnect_all` disconnects all
links and saves them for `action = reconnect_all`.

With `full_duplex = yes`, local receive and transmit may operate at the same
time. With `full_duplex = no`, local receive is not repeated and transmission
is held off while the local receiver is active. Received link audio remains
eligible for transmission when half duplex permits it. IDs and RF status replies
that become due during local reception wait until reception ends.

## Link status

Status, last-keyed, and full-status replies use the node's speech settings and
Morse fallback. A local command replies on local RF. A command from a linked
peer replies only to that peer. Replies wait until all local and linked
receive activity ends. Local RF replies also wait at least 250 ms after local
receiver unkey.
There is no maximum wait for status or link messages. If a new transmission
starts after a spoken or file message begins, the message switches to Morse.
Timed IDs keep their own wait rules.

Link lifecycle telemetry names only the remote endpoint when this node is a
link endpoint, such as `123 CONNECTED`. For an event between two other nodes,
it says `node 1 CONNECTED TO node 2` or `node 1 DISCONNECTED FROM node 2`.
If a peer reconnects before its disconnect message starts, that message is
skipped and the connect message remains. A reconnect also stops a disconnect
message already playing.

When its status reply is queued, full status writes a best-effort
app_rpt-style route list to the Asterisk operator log. The administrative
commands `rpt_advanced link status <node>`
and `rpt link status <node>` print every directly attached or retained peer with
its transceive, monitor, or local-monitor mode and permanent state. Retained
records are marked `retrying` or `paused`, followed by the current validated
topology cache advertised by connected peers. This is not an authoritative
network view: a peer may not advertise a list yet, and its cached list can be
stale. An empty topology is reported as `none`; local-monitor peers do not
appear in the route list.

The `scheduler` line shows shared control health. `submission_failures` counts
tasks the host could not accept. `cycle_failures` counts failed control cycles.
`queue_delay_last_us` and `queue_delay_max_us` show the latest and longest waits
before work started, in microseconds. `delayed_tasks` counts waits of at least
one second. These totals reset when the controller starts, not when it reloads.
Check the host log if the failure or delay counts keep rising.

`rpt_advanced command <node> <DTMF>` injects an administrative DTMF sequence
through the selected node's normal command collector. It uses the configured
mapping and authorization rules and treats a missing trailing `#` as receiver
unkey, so `rpt_advanced command 524950 *722` requests the configured time
announcement.

The node rejects self-links, duplicate direct links, and routes that would make
a known loop. An incoming peer that advertises such a loop is disconnected.
For a local rejected request, RF status says `LINK REJECTED TOPOLOGY LOOP`.

## Identifier settings

With several `first_key_only = yes` sets, each qualifying key-up selects one.
The controller takes turns through the sets and wraps after the last one.
It skips a set whose idle interval has not elapsed. A pending initial ID keeps
its turn while waiting to play, unless a higher-priority ID satisfies it.
Periodic IDs still use their configured priority.
A lower-priority periodic ID waits for a pending polite initial ID. Playing
the initial ID also satisfies the lower-priority ID sets.
Only one initial ID plays during a period without receiver or link activity.
Other announcements do not start another initial ID. Another initial ID needs
new receiver or link activity and must meet the configured inactivity rule.
Initial IDs are also at least one configured interval apart.

| Option | Default | Meaning |
| --- | --- | --- |
| `interval_ms` | 600000 | Positive ID interval in milliseconds. |
| `priority` | 0 | Nonnegative priority through 2147483647; higher wins. |
| `first_key_only` | no | Identify only on first key after at least one interval of inactivity. |
| `regardless_of_activity` | no | Continue periodic IDs during inactivity; not used by first-key-only sets. |
| `polite` | no | Hold a due ID while local or linked receive is active and until queued RF telemetry has played. |
| `polite_maximum_wait_ms` | 60000 | Maximum polite hold after the ID becomes due. After this interval the ID becomes eligible even if reception continues; half-duplex operation still cannot transmit during local receive. A status or courtesy announcement that has already started finishes first. |
| `sound_file` | empty | File path; missing or unusable files fall back to speech. |
| `speech_text` | empty | Speech text; empty disables speech. |
| `morse_text` | empty | Morse text; empty disables the terminal fallback. |

IDs also accept the message `content`, `message_id`, `arg_*`, `dtmf_id`,
`repeat_during_playback`, and `playback_destination` settings below. Each ID
needs a complete Morse fallback. Selecting an ID by DTMF does not bypass the
message's polite wait or radio safety rules.

## Composed messages

Use `[message name]` to define a reusable message and `[message node name]`
to override it for one node. A message can contain words, a recording, tones,
and other messages in any order. IDs, release tails, and scheduled events can
use the same content.

| Option | Default | Meaning |
| --- | --- | --- |
| `content` | `{message}` | Ordered text and references. IDs and tails default to `{media}`. |
| `message_id` | empty | Message name from the selected Fluent language file. |
| `arg_name` | absent | Source for the Fluent argument called `name`. |
| `dtmf_id` | absent | Positive decimal selector, with no leading zero. Named messages, IDs, tails, and events share one selector list per node; duplicates are rejected. |
| `repeat_during_playback` | `yes` | With `no`, suppress local and linked receive audio during playback. Receivers, input buffers, and DTMF commands keep working. New receive still selects Morse or stops the message. |
| `playback_destination` | `local` | Play on local RF only, or use `local_and_links` to also send to eligible transceive links. Monitor and inactive fallback links do not receive it. |
| `polite_maximum_wait_ms` | `60000` | For a manual selection, maximum time allowed to start after the request. Zero allows an immediate start only; IDs require a positive value. IDs also use this setting for their configured polite-ID wait. |
| `polite_expiry` | `skip` | For a manual selection, skip at the start deadline or select complete Morse with `morse`. |
| `polite_expiry_busy` | `skip` | With Morse selected at expiry, skip if another message is playing, or set `wait` to hold it until playback is free. |

Content accepts these references:

| Reference | Plays |
| --- | --- |
| `{message}` | The selected `message_id`, with its `arg_*` values. |
| `{media}` | This section's sound file, speech, and Morse fallback. |
| `{tone_sequence}` | This section's `tone_sequence`; use the courtesy-tone segment syntax. |
| `{message_macro_name}` | The named message `name`. |

Write `{{` or `}}` for a literal brace. Messages may refer to other messages,
but cannot refer back to themselves in a loop. Keep each text, speech, or Morse
part within 127 bytes. A composition may contain several such parts.

Each message uses the normal `sound_file`, `speech_*`, and `morse_*` settings.
Within one `{media}` part, an unusable file falls back to speech, then Morse.
Use separate ordered parts to play several sources in sequence. IDs and named
messages need complete Morse fallbacks. Tails and scheduled events may omit
Morse. During local or linked receive, playback changes to the complete Morse
version; if any spoken or recorded part lacks a substitute, the whole message
stops. Attention tones may appear before, between, or after words. Separate
media settings in a referenced message apply to that message's part.

An `arg_*` value may be `callsign`, `node`, `date`, `time`, `day_of_week`,
`greeting`, `link_status`, `sensor:name`, or `input:name`. Do not use
`time_remaining` in IDs, tails, or ordinary message commands; it needs a
deadline, such as the one supplied to a scheduled warning. Node numbers are spoken as digits;
meter readings are spoken as numbers. Values are read when playback is admitted.
A missing or stale site reading is reported as unavailable.

For example:

```ini
[message clock]
message_id = site-time
arg_time = time
dtmf_id = 1

[message temperature]
message_id = site-temperature
arg_temperature = sensor:outdoor

[identifier 524950 regular]
content = This is the KG0BP repeater. {message_macro_clock} {message_macro_temperature}
```

Send `*771#`, then unkey, to hear message 1 with the default command map.
Message and site selectors do not recall a linked node when `0` is entered.
These read-only commands need no administrative unlock. Configured messages
use their `playback_destination`; meter replies return only to the requester.
Manual selection of an event plays its content, not its action macro, and
leaves its next scheduled occurrence unchanged. A completed manual ID
satisfies the normal ID priority rules. A completed manual tail starts its
normal interval timer; a cancelled or failed play does neither.

Send `*78` to cancel the current message, including its remaining parts or
Morse substitute. Normal repeat audio returns promptly;
audio already sent to the device may finish first. This command needs no local
admin unlock. It does not cancel other waiting messages or future schedules.
Set `link_command_cancel_message` to change the command.

## Release tails

Define each tail with `[tail node name]`. `[tail]` supplies shared defaults;
`[tail node]` changes the defaults for one node. Use the ID media settings or
message content above for what to play.

| Option | Default | Meaning |
| --- | --- | --- |
| `interval_ms` | `0` | Minimum time between successful plays. Zero plays after each qualified transmission. |
| `delay_ms` | `0` | Delay after the transmitter unkeys. Zero continues the current transmission after hang time. |
| `content` | `{media}` | Tail message content. |

With zero delay, the tail starts when hang time ends and keeps the transmitter
keyed. With a positive delay, the transmitter unkeys after hang time, waits,
then keys to play the tail. A tail with an interval waits for a later traffic
release; it does not key the transmitter just because its interval elapsed.

Tails play in configured order. A pending polite ID follows the tails unless
its maximum wait has expired, in which case the ID plays first. New receive
before a tail starts cancels that release opportunity. New receive during
playback changes it to complete Morse, or stops it if that form is unavailable.
Failed or cancelled playback does not start the interval timer. IDs and other
telemetry do not trigger another tail. Tails also accept the shared playback
and DTMF selector settings above. Traffic time-out does not cut off their
playback.

## Site meters, inputs, outputs, alarms, and fans

Define each item as `[sensor node name]`, `[input node name]`,
`[output node name]`, `[alarm node name]`, or `[fan node name]`.
Use the family alone, such as `[sensor]`, for shared defaults. Add a node,
such as `[sensor 524950]`, for that node's defaults. Only a named section
creates an item. Each family defaults to `enabled = no`.

Set `backend`, `device`, and `channel` or `line` in each hardware item's named
section. These fields and `dtmf_id` do not inherit. Sensor and input names and
their DTMF selectors must be unique within a node. Each selector is a positive
decimal number with no leading zero. Choose the exact device;
the controller will not substitute another device if it is absent.

| Backend | Use | Device and channel |
| --- | --- | --- |
| `hwmon` | Meters and supported PWM outputs | Exact kernel hwmon device directory. A sensor uses a channel such as `temp1_input`; an output uses a line such as `pwm1`. |
| `iio` | Analog meters | Exact IIO device directory and channel stem, such as `in_voltage0`. |
| `gpiod` | Digital inputs and outputs | GPIO chip path and numeric line offset. |
| `cm119` | Spare radio GPIO | `device` is the node that owns the radio; `line` is GPIO 1–8, subject to availability. |
| `parallel` | Spare radio parallel-port pins | `device` is the owning node; output pins are 2–9 and input pins are 10, 12, 13, 15. |

Radio PTT, tone-control, interlock, and clipping-indicator pins cannot also be
site outputs. A GPIO output is on/off only. PWM needs a device that provides
PWM and is already in manual mode.

### Meters

| Option | Default | Meaning |
| --- | --- | --- |
| `label_message_id` | empty | Localized meter label; empty uses its name. |
| `unit` | empty | Reported unit, such as `volts`, `amps`, `celsius`, `watts`, `joules`, `rpm`, or `percent`. |
| `precision` | `1` | Decimal places in reports, from 0 through 15. |
| `poll_interval_ms` | `1000` | Time between reads; greater than zero. |
| `stale_after_ms` | `5000` | Reading age limit; greater than the polling interval. |
| `smoothing_ms` | `0` | Smoothing time; zero disables smoothing. |
| `calibration` | `none` | Use `none` or `two_point`. |
| `input_low`, `input_high` | absent | Two distinct readings in the device's source units. |
| `value_low`, `value_high` | absent | Engineering values for those two readings. |
| `dtmf_id` | absent | Positive decimal selector for `*76`. |

Calibration is applied once. For hwmon, use the units reported by Linux, such
as volts or degrees Celsius. Report precision does not round alarm thresholds
or stored readings. Status includes current, smoothed, minimum, and maximum
values. A failed read does not become a zero reading.

### Digital inputs and outputs

| Option | Applies to | Default | Meaning |
| --- | --- | --- | --- |
| `active_level` | Both | `high` | Physical active level: `high` or `low`. |
| `debounce_ms` | Input | `50` | Time a new state must remain stable. |
| `dtmf_id` | Input | absent | Positive decimal selector for `*76`. |
| `on_active`, `on_inactive` | Input | empty | Actions when the input changes state. |
| `startup_state` | Output | `off` | Initial logical state on first device acquisition. |
| `safe_state` | Output | `off` | Logical state on fault or shutdown. |
| `pulse_ms` | Output | `500` | Pulse duration; greater than zero. A pulse returns to the prior state. |

### Alarms

| Option | Default | Meaning |
| --- | --- | --- |
| `source` | empty | Named sensor or input. |
| `condition` | `unavailable` | `above`, `below`, `active`, `inactive`, or `unavailable`. |
| `trip_value`, `clear_value` | absent | Sensor trip and recovery levels. For `above`, clear must be no higher than trip; for `below`, clear must be no lower. |
| `reading` | `current` | Use the `current` or `smoothed` sensor value. |
| `trip_delay_ms`, `clear_delay_ms` | `0` | Time the trip or recovery condition must hold. |
| `latched` | `no` | Keep the alarm active until it has recovered and is reset. |
| `trip_message`, `clear_message`, `repeat_message` | empty | Named messages to play on trip, recovery, or repeat. |
| `repeat_interval_ms` | `0` | Time between repeat notices; zero disables repeats. |
| `on_trip`, `on_clear` | empty | Ordered action lists. |

Acknowledging an alarm silences its repeats. It does not clear an unsafe
condition. Reset succeeds only after the source has recovered. Alarm actions
run even when the telemetry queue is full. A lost reading stays unknown and
cannot prove that the alarm has recovered.

### Fans

| Option | Default | Meaning |
| --- | --- | --- |
| `output` | empty | Named output controlled by this fan. |
| `mode` | `ptt` | `ptt`, `temperature`, or `combined`. Combined uses the greater demand. |
| `ptt_nodes` | Owning node | Comma-separated nodes whose PTT runs the fan. |
| `run_on_ms` | `120000` | Fan run-on after PTT drops. |
| `temperature_sensor` | empty | Named temperature sensor. |
| `on_temperature`, `off_temperature` | absent | On and off levels for temperature control. Off must be no higher than on. |
| `temperature_curve` | empty | Ordered `temperature:duty` points, such as `30:0.2,50:1`. Duty is 0–1 and needs PWM. |
| `rpm_sensor` | empty | Optional speed sensor. |
| `minimum_rpm` | absent | Required positive speed when feedback is used. |
| `spinup_ms` | `1000` | Time allowed for the fan to reach speed. |

A fan owns its output. Do not also command that output directly. Missing
required temperature requests full cooling. Manual fan demand cannot reduce
protective cooling. An unavailable output or insufficient fan speed is a fault.

### Site actions and commands

Write comma-separated actions in `on_active`, `on_inactive`, `on_trip`, or
`on_clear`:

| Action | Meaning |
| --- | --- |
| `output:name:on`, `output:name:off`, `output:name:pulse` | Change a named output. |
| `fan:name:auto`, `fan:name:0.75` | Restore automatic demand or set a duty from 0 to 1. |
| `inhibit:on`, `inhibit:off` | Set or clear this source's transmit inhibit. |
| `macro:name` | Run a configured action macro. |

Send `*76<dtmf_id>#`, then unkey, to hear a meter or input. The reply goes to
the requesting RF source. DTMF can read site status but cannot configure meters
or operate outputs.

The Asterisk CLI provides these site controls:

```text
rpt_advanced link status <node>
rpt_advanced site output <node> <name> {on|off|pulse}
rpt_advanced site alarm <node> <name> {acknowledge|reset}
rpt_advanced site sensor <node> <name> reset-extrema
rpt_advanced site fan <node> <name> {automatic|duty-from-0-to-1}
rpt_advanced site inhibit <node> {on|off}
```

An accepted request is not proof of the electrical output level. Link status
shows requested and submitted values, reading age, and faults. Output readback
is shown as unavailable. Use a separate input or meter to check the circuit.
Clearing manual transmit inhibit does not clear an alarm's inhibit.

## Announcement settings

`[announcement]` supplies global defaults, `[announcement node]` overrides them
for one node, and `[announcement node set]` defines a named playable
announcement. A flat or node-default section alone does not schedule playback.
Announcements use the same sound-file, speech, and Morse fallback sequence as
identifiers: sound file, then speech, then Morse.

| Option | Default | Meaning |
| --- | --- | --- |
| `interval_ms` | 0 | Zero plays after every completed transmission. A positive value limits the set to one successful playback per interval, measured from the prior successful playback. |
| `sound_file` | empty | File path; missing or unusable files fall back to speech. |
| `speech_text` | empty | Speech text; empty disables speech. |
| `morse_text` | empty | Morse text; empty disables the terminal fallback. |

Due announcements play one at a time in configuration-section order, after the
ordinary transmit hang and any due identifier, but before PTT is released. If a
positive interval elapses while the transmitter is idle, the controller keys
PTT, plays any due identifier first, then the announcement, and releases PTT
with the short natural tail. An announcement that becomes due during a
transmission waits for that transmission to finish. No announcement is
configured by default.

## Speech defaults

General telemetry settings supply the speech defaults for the site or port.
Message Parts and named telemetry can override the inherited default using their
`speech` object with `model`, `timing.speed`, or `level_db`.

| Setting | Default | Meaning |
| --- | --- | --- |
| `speech.voice` | Amy Low | Voice selected for the port. Sherpa loads compatible Piper voices and uses Amy Low for incompatible voices. |
| `speech.timing.speed` | `medium` | One of `slow`, `medium`, or `fast`. Legacy numeric `speed_percent` is read as its nearest preset. |
| `speech.level_db` | 0 | Speech gain from -60 through 0 dB. Sound-file and Morse levels have their own settings. |

## Morse defaults

`[morse]` supplies defaults for every node. `[morse node]` overrides it for
that node. The `morse_frequency_hz`, `morse_speed_wpm`, and `morse_level_db`
names are valid in identifier and announcement default and set sections. A
matching `[morse]` or `[morse node]` value overrides a media-default value; a
named-set value overrides every default.

| Option | Default | Meaning |
| --- | --- | --- |
| `frequency_hz` | 800 | Morse tone frequency in Hz, greater than zero and below half the playback rate (24,000 Hz for 48 kHz audio). |
| `speed_wpm` | 20 | PARIS words per minute, from 1 through 100. |
| `level_db` | -6 | Morse-tone level from -60 through 0 dBFS. |

Named identifier and announcement sets override these with `morse_frequency_hz`,
`morse_speed_wpm`, and `morse_level_db`.

Switches accept `yes` or `no`, ignoring case. Unsigned numbers use decimal
digits without signs or units. Audio levels use signed whole numbers in the
listed range.

No ID or announcement media is configured by default. Set `voice` to a local
Piper model path when using speech.

Morse accepts letters, digits, and `/ . , ? - = + @ ( ) ' ! " : ; _ $ &`.
Spaces, tabs, and line breaks separate words. Other characters are rejected.

If a sound file or speech cannot play, the next configured source is used. A
set with no playable audio and no Morse text is not scheduled.
