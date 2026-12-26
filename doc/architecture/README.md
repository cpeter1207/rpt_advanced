# Architecture

This directory is the maintained architecture source for rpt_advanced. Read it
before designing a feature or structural change. Update it, the applicable ADR,
and the affected configuration and test documentation in the same change.

## Supported controller host

Standalone is the only supported RPT Advanced host. Earlier decisions about
loading the experimental Asterisk module describe retired deployments.
[ADR 0026](decisions/0026-generational-real-time-runtime-lifecycle.md)
continues to govern safe station reloads and device handoff. AllStarLink and
EchoLink interoperability remain part of the gateway checks. USBRadioPlus
maintains its own Asterisk integration.

## Modular JSON/REST implementation

[ADR 0045](decisions/0045-modular-json-and-hal-management.md) records the approved
JSON-only controller store and mTLS loopback HAL API. Implementation follows the
[updated checklist](../../docs/superpowers/plans/2026-11-19-json-rest-implementation-checklist.md).
The initial resource-model slice is control-plane only. The pure internal
`rptadv-json` decoder is shared by configuration and existing wire consumers to
preserve JSON types; the deployed INI path
described below is removed at the coordinated store/provider cutover.
USBRadioPlus retains its own public INI loader. Unknown JSON keys and unusable
setting values warn and fall back through inheritance/defaults.

The core model now adds UUID-backed resource identities and explicit
scope/kind ownership to in-memory candidates. Typed metadata is resolved
separately from opaque unvalidated section bodies. Site defaults apply to all
ordinary sections; protocol presence is established only by port documents.
Protocol profile resolution now produces owned sparse public and typed effective
AllStarLink, EchoLink and phone-patch settings independently. Shared jitter
retains per-field source candidates for later provider-capability fallback.
Checked account projections carry stable configured identity only; encrypted
payload adoption and actual runtime preparation are subsequent boundaries.
The separate peer-audio binding does not require an AllStarLink instance.

Product supplies the [authoring library](https://github.com/cpeter1207/librptadvcontrollerapi)
with trusted route policy, a public prior where required and a separate
borrowed HTTP body. This library applies RFC 6901 pointers and RFC 6902 operations
to one disposable sparse authoring view. Exact decimal comparisons preserve
numeric test semantics. A shared borrowed JSON traversal rejects duplicates
without owning credential scalar values; neutral write-only slots and opaque
zeroizing explicit edits avoid exposing hidden-record presence. Route policy,
final resource validation and persistence remain coordinator responsibilities.

The host layer, `rptadv_peer_support::working_files`, captures an explicit
registered path selection under the preprovisioned `edit.lock`. Protected,
no-follow descriptor access and caller-supplied limits produce owned bytes plus
a content fingerprint for guarded rechecks. The product adapter maps UUID/kind
bindings to fixed paths and assembles the candidate from those exact bytes.
This is not discovery of new resources or a complete working-tree reload.
The host storage unit installs immutable public object/manifest bytes
under the same edit guard. Typed targets, exclusive private staging, file sync,
no-replace rename and parent sync protect existing artifacts. Equal retries
verify bytes and confirm durability; a post-rename sync failure remains an
explicit uncertain outcome. Protected parent directories are preprovisioned.
Installing an artifact does not accept a configuration. The full working catalog now has
a separate bounded discovery/import path. Product's accepted-state transaction
checks the complete inventory, installs verified objects and journal, and
compares and replaces the desired-state pointer. Reconciliation verifies each
working change and the final inventory. Late owner-bookkeeping failures retain
the observed outcome and inhibit further saves until a successful explicit
bookkeeping retry. Domain preparation and runtime adoption remain separate.

The public-manifest layer stores only IDs, exact key bindings and immutable
object references/hashes. The product loader takes an explicit trusted manifest
selection, reads through the guarded host boundary and owns its verified bytes.
It assembles the existing borrowed candidate on demand. Format/ownership/hash
validation is separate from complete domain profiles and state selection.

The host private-record layer uses XChaCha20-Poly1305 with explicit format,
purpose, store/record/version and key-ID authentication. Each seal creates an
independent object-version UUID and nonce. Opaque zeroizing owners protect key
and plaintext buffers. An env-only systemd loader reads exactly 32 raw bytes
through pinned no-follow descriptors and accepts the real credential ACL mask.
The typed private-artifact bridge prepares ciphertext once, then reuses
the shared no-replace/durability machinery under private UUID paths. Readback
verifies exact ciphertext bytes, decodes, loads the delivered key and authenticates
before returning zeroizing plaintext. Raw-byte callers cannot construct private
targets. This does not yet implement the account payload schema or private state
graph.

Local protected-store maintenance is owned by
`rust/product/src/configuration_transaction/maintenance.rs`, with the existing
private graph and sealed-record owners. The same edit guard protects consistent
read-only backups; destructive work also proves an exclusive same-directory
writer lifetime. A separate optional product descriptor serves the dynamically
linked executable client. The `rpt-advanced-management` package owns
`/usr/bin/rpt-advanced-store`, encrypted backups and offline restore jobs.
The controller continues to serve apply, reload and historical receipts.
See [ADR 0045](decisions/0045-modular-json-and-hal-management.md#appliance-management-clients).
An optional, separately authorized Unix channel lets the root worker
activate a pending selection through that same station writer and reconcile
the result by operation identity. See
[ADR 0048](decisions/0048-private-station-recovery.md).
The standalone unit invokes the matching CLI for synchronous reload.
It reaches the same station writer through a distinct service-UID socket,
independent of HTTP availability. See
[ADR 0049](decisions/0049-station-reload.md).
State retains explicit bounded recovery manifests at
its existing commit point, and normal transactions preserve those roots.
Maintenance never copies delivered key material or marks a runtime active.

## Controller status publication

The standalone service can delegate HTTPS, WebSocket connections and
public discovery to an independent API service. The station retains
status capture, authorization, accepted WebRTC media and operation
receipts. [ADR 0050](decisions/0050-standalone-api-listener.md) describes
the per-connection station channel, limits and rollback procedure.

The standalone station can answer a root worker's readiness check on a
private Unix stream independently of the HTTP request queue. Both probes
use the same live revision and readiness projection. The opt-in listener
owns no command, store, subscription or radio authority. See
[ADR 0047](decisions/0047-private-station-probe.md).

The [status-stream design](../../docs/superpowers/specs/2026-11-25-controller-status-stream-design.md)
extends the management surface in [ADR 0045](decisions/0045-modular-json-and-hal-management.md).
The shared [status library](https://github.com/cpeter1207/librptadvstatus)
parses snapshot and stream selectors, supplies canonical query strings and
meter rates, and describes both profiles. Product checks its v1 descriptor and
converts the result to typed resource IDs before matching records.
Product projects public observations into a shared capture for HAL GET and
WebSocket subscription. One publication boundary orders snapshot cuts, state
edges and graph retirement. Bounded callback handoffs deliver source events and
completed measurements. Capture preparation, serialization, authentication,
resource sampling and network I/O run outside radio callbacks.

REST retains bounded reader-bound pages from a single cut. WebSocket frames
prioritize state changes over replaceable meter updates and require a fresh
snapshot if state delivery is lost. Each subscriber owns bounded delivery
storage. Product can grow the subscriber list. The external listener also
applies the viewer limit in [ADR 0050](decisions/0050-standalone-api-listener.md).
Product rechecks delegated browser access throughout a subscription. Loss
of the account, its console grant or the account broker closes that stream.
The separate CLI follows HAL links to fetch a snapshot. Provider-owned stages without an observation interface remain
explicitly unavailable. See the
[implementation checklist](../../docs/superpowers/plans/2026-11-26-controller-status-stream-implementation.md)
for provider and qualification work.

## Shared connection admission

[ADR 0046](decisions/0046-connection-admission-and-webrtc.md) extends the
existing station link boundary. Providers own their transport, codec and
source timing. Product acknowledges a usable station endpoint, applies mix-minus
and the ordinary policy, and fences it with the current owner. WebRTC uses the
existing HTTPS ingress for signaling and its own protected media and data
channels. Status clients can correlate an egress measurement with a track
using the exact shared RTP and sample anchor.

## System boundary

[ADR 0044](decisions/0044-phone-peers-and-rf-presentation-pacing.md) records the
2026-11-09 approved phone-patch, source-private control/macro and RF presentation
pacing extension. Typed private call identities, sized metadata and bounded
call-private reply ownership, mailbox verification and timed audio consumption
form an unreleased foundation; provider-backed
phone control/media and RF pacing remain pending. The existing deployed ownership
described below is unchanged.

These are initial-version alpha releases. [ADR 0040](decisions/0040-initial-alpha-compatibility-policy.md)
supersedes backward-compatibility requirements for project-owned interfaces.
Do not retain compatibility-only code; preserve required current behavior and
external interoperability, and reject incompatible artifact combinations safely.

`rpt-advanced` is the standalone service; it owns controller configuration,
node workers, local radio policy, telemetry, and AllStarLink peer control. It
reads `rpt_advanced.conf` for per-node CM119 selection, wiring, audio graphs,
and radio signaling, then opens the shared hardware adapters without Asterisk
or ASL3. `app_rpt_advanced.so` is a separate deprecated Asterisk adapter; it
owns only Asterisk channel/frame exchange and requires its configured
USBRadioPlus channel. The standalone service and Asterisk adapter share the
versioned product library, but neither requires the other package.
The separately released `rate_adjusting_pcm_ring3` and samplerate
adapter DSOs provide playout buffering, clock-rate recovery, and edge conversion.
The native radio transmit callback returns PTT and CTCSS enable separately; its
activity policy remains in the controller, as specified by
[ADR 0042](decisions/0042-activity-scoped-ctcss-encode.md).
The shared radio playout owner measures the TX settle grace from applied
physical PTT at the native frame clock. Both controller hosts pass the
resolved policy through the sized radio session configuration.
Before either incoming or outgoing peer media starts, the product binds it to
its node's existing radio lease. The Asterisk host forwards this control-only
operation through the acknowledged `RadioPlusAdvanced` link-attachment option;
USBRadioPlus retains its upstream graph and reload lifetime. Standalone passes
`local`, `link`, and `voice_telemetry` sections from `rpt_advanced.conf` to the
same shared product's resolver and DSP factory. The existing FFmpeg-hosted AGC
meters the full-band program in LUFS with BS.1770 K-weighting and a -23 LUFS
default. Its default window is 400 ms (configurable 400–3000 ms), with 6 dB/s
gain reduction, 2 dB/s recovery, and the existing 500 ms increase hold. The
gain rider retains bounded correction and independent raw RMS activity
qualification. Each local, link, and voice/telemetry graph has a fixed Peak
Limiter tail followed by mandatory integrated-LUFS and true-peak meters; the
output integrated meter does not drive AGC. [ADR 0043](decisions/0043-shared-loudness-and-receive-vad.md)
records defaults, node overrides, idle timing, and validation limits. Controller
policy adds no second gain stage. The current host-services ABI-10 tail
prepares one F32 graph per peer audio generation after the inbound
ring and before mixing. Asterisk omits that tail to avoid processing twice.
See [ADR 0036](decisions/0036-asterisk-without-asl3-dependency.md).

The same host table forwards site binding, output requests, and snapshots to
that radio owner. Standalone borrows the native USBRadioPlus product handle;
Asterisk sends an acknowledged site option on its existing channel. Neither
path acquires a second CM119 or parallel-port owner. Provider timestamps,
generation fences, error status, and the distinction between requested,
serviced, and physically observed output remain intact. The shared product
owns bounded acquisition, calibration, alarms, fan/output policy and localized
reports. Per-device workers serialize physical access outside station control
and audio. The site-monitoring plan tracks remaining validation and physical
qualification, not a second implementation path.

Optional site providers isolate libgpiod digital-line access and libsensors
measurement access in separate ABI-1 shared objects. Kernel IIO acquisition
remains ordinary filesystem I/O in the product's non-audio owner. The sensor
adapter also provides supported kernel PWM writes; neither adapter implements
station policy or software PWM. See ADR 0022 for identity and lifetime rules.

Stable reusable functions are progressively extracted as narrow, independently
versioned shared libraries. The approved component boundaries and the rule that
policy remains in the controller are defined by [ADR 0011](decisions/0011-versioned-functional-components.md).
The nine existing-function components are released runtime dependencies. Direct
dynamic links are `librptadvradio.so.5` to `librptadvsquelch.so.2`,
`librptadvctcss.so.2`, `librptadvdcs.so.1`, and the released samplerate ABI 2;
`librptadv_gpio_adapter.so.1` to `librptadvsignaling.so.1`;
`librptadv_product.so.2` to `librptadvtone.so.1`, `librptadvmorse.so.1`,
`librptadvdtmf.so.1`, `librptadvtemplate.so.1`, and
`librptadvschedule.so.1`; and `librptadvmorse.so.1` to
`librptadvtone.so.1`. DTMF detection and PCM generation share
`librptadvdtmf.so.1`, which dynamically consumes `librptadvtone.so.1` for
generation. Hardware I/O and controller policy remain with their
existing owners. ADR 0011's further directions are tracked separately from
this extraction.

Local receive speech qualification uses Earshot 1.2.2 in the shared radio
owner immediately after squelch. The released samplerate ABI 2 supplies exact
256-sample 16 kHz analysis frames while programme PCM stays at 48 kHz. Off
preserves the existing receive path. Kerchunk requires fresh speech for each
RF-qualified carrier opening, then latches until RF qualification closes. On
requires speech or its configurable hang (1000 ms by default), together with
every enabled COS/CTCSS/DCS requirement; it supplies receive qualification when
those RF requirements are disabled. Disabled audio and existing duplex,
blanking and input-validity guards still apply.

VAD uses the existing delay storage with a minimum 160 ms reserve, preserving a
larger configured delay. Legacy AppRpt8k owns that delay inside the radio;
standalone and app_rpt_advanced use the controller's existing local PCM ring.
The controller retains continuous source-tagged PCM, writes zeros during raw
RF loss, and mutes the old accepted tail at a carrier closing. A normal rekey
preserves its first PCM without waiting for a consumer reset. Speech admission
must match the current raw RF token and current RX handoff after rendering;
PCM energy and real-sample counts never grant admission. A failed or short
write, source gap, invalid metadata or processing failure cancels admission.
Actual faults reset/re-prime the ring and require a fresh voice decision after
the discontinuity. Mode changes allocate replacement storage on control and
reuse the existing endpoint adoption acknowledgments.

Radio ABI/SONAME 5, USBRadioPlus direct-callback ABI 6 with sized RX metadata,
native request ABI 4, and controller host-services ABI 10 form a matched
cohort. Only the radio crate requires Rust >=1.87; USBRadioPlus and the
controller retain Rust 1.85. The matched released cohort is Radio alpha10,
USBRadioPlus alpha32, and controller alpha22. Hamlib control is released under
[ADR 0004](decisions/0004-hamlib-remote-base-boundary.md). Its audio/streaming/IQ
implementation pass is owner-deferred until Hamlib publishes non-experimental
streaming support (2026-11-09). Future sources must reuse the same local
processing path as CM119 and other PortAudio-supported devices. Physical-radio
acceptance remains separately deferred.

The USBRadioPlus hardware cutover uses one channel implementation backed by
the dynamic PortAudio/ALSA and GPIO adapters, with no `res_usbradio` imports or
module requirement. The Rust implementation provides
independently paced PortAudio input and output callback entry points; Asterisk
frame delivery and device-control I/O remain outside those callbacks. The
`app_rpt` 8 kHz and `RadioPlusAdvanced` 48 kHz protocols remain separate.
The audio, radio-control, and GPIO boundaries are defined by
[ADR 0028](decisions/0028-remove-res-usbradio-through-hardware-adapters.md).
The accepted 2026-09-13 amendment splits that tick into an input-driven local
receive worker and a DAC/adapter-output-clocked transmit worker. The callback
split is implemented in USBRadioPlus. The rpt_advanced Rust
product now implements generational `NodeHost` ownership, coherent paired
receive/transmit calls, local and per-peer inbound rings, telemetry streaming
through its ring, and the program-audio loopback dispatcher. The product owns
those controller rings and mixing; USBRadioPlus does not need a duplicate
controller-ring topology. The optional verified shared-clock adapter path
remains pending under ADR 0027.
Separately, [ADR 0039](decisions/0039-retire-usbradioplus-native-mode.md)
retires USBRadioPlus's driver-native software-repeat and native parrot modes.
They are removed from ASL3 support and are not rpt_advanced prerequisites.
Their removal preserves the native DSP engine, the receive/transmit worker
design, and the separate `RadioPlusAdvanced` transport.
Appliance emissions/immunity acceptance targets and its signed-update trust
roles are defined by [ADR 0030](decisions/0030-appliance-update-trust-and-compliance.md).
The fully populated appliance interface, power, and thermal ceilings are
defined by [ADR 0032](decisions/0032-four-port-appliance-interface-and-power-ceiling.md).
Its four-port limit belongs to that board, not the software. Software port state
is sized from configured endpoints and available resources without a fixed cap.
The additive radio/GPIO contracts implement independent DSP or external CTCSS
sources and per-context output admission, as described by
[ADR 0033](decisions/0033-appliance-radio-signaling-capability-profile.md) and
[ADR 0034](decisions/0034-appliance-hardware-output-interlock.md). Control owns
transport I/O, explicit arming, health checks and fault recovery; audio callbacks
publish epoch-tagged intent and read atomic snapshots. Seven-port dynamic-library
tests validate this software boundary. Device integration and physical interlock
qualification remain pending; no installed service selects the test transport.

The product implementation is Rust-owned. The only retained production C is the
minimal Asterisk metadata shim; it has no controller, media, radio, or control
policy. Each C-facing integration, whether C calls Rust or Rust calls C, is a
separate versioned Rust shared object with only its required
external ABI surface. Each adapter uses a stable C-compatible
descriptor/function-table contract and belongs to a complete selected-product
adapter manifest; Asterisk is the primary inbound case. ADRs
[0013](decisions/0013-rust-owned-implementation-and-asterisk-abi-shims.md) and
[0021](decisions/0021-versioned-rust-c-adapter-boundaries.md) define that
boundary; [ADR 0022](decisions/0022-versioned-external-c-dependency-adapters.md)
defines outbound external-dependency adapters.

### Current product artifacts

The loader selects these C-compatible descriptors. Cargo builds the C-facing
shared objects as `cdylib`; their stable contract is the versioned C table, not
Rust's private ABI.

| Artifact | Ownership |
| --- | --- |
| `librptadv_product.so.2` | Product lifecycle, configuration, controller policy, workers, and descriptor clients; embeds `rust/core` once |
| `rpt-advanced` | Standalone service executable; loads the product and standalone providers without loading Asterisk |
| `librptadv_control_standalone_adapter.so.1` | Lock-free standalone control-task executor |
| `librptadv_portaudio_alsa_adapter.so.2` | Native 48 kHz PortAudio audio callbacks over ALSA |
| `librptadv_gpio_adapter.so.1` | CM119 HID signaling and GPIO I/O |
| `librptadviax2.so.1` | Asterisk-independent IAX2 packet protocol used by the standalone network client |
| `librptadv_asterisk_adapter.so.2` | Public Asterisk application/CLI, channel, codec, directory I/O, and frame services |
| `librptadv_control_asterisk_adapter.so.1` | Replaceable serialized control executor backed by Asterisk's taskprocessor |
| `librptadv_file_adapter.so.2` | Offline FFmpeg decoding from local paths or borrowed read-only file descriptors |
| `librptadv_speech_adapter.so.2` | Resident Sherpa synthesis and optional speech engines |
| `librptadv_resolver_adapter.so.1` | Standalone system DNS/SRV resolution; no directory policy or Asterisk dependency |
| `librptadv_gpiod_adapter.so.1` | Optional site digital lines through libgpiod; serialized non-audio ownership, no software PWM |

The file and speech providers are independently replaceable. The speech
adapter keeps one resident Sherpa session and applies the engine's pronunciation
and speed settings. Compatible legacy Piper models migrate at load time. Amy
Low is the fallback for incompatible models. Optional speech engines still use
the speech descriptor.

The controller caches source-rate PCM by voice, speed and rendered fragment.
Startup and accepted saves queue static speech at idle priority. The scheduler
prepares the next minute's clock and known event speech and expires timed PCM at
the end of its validity. The station inserts pauses after trimming silence and
uses ring3 for native-rate conversion. A station ID whose speech is still
pending after two seconds of eligibility selects the complete Morse substitute.

Host callbacks coordinate child reaping. Adapter replacement requires
quiescence and controlled reload or restart.

## Layering

Runtime dependencies point inward: adapters call inward, node policy calls
reusable services, and real-time code only calls deterministic signal and radio
components. [ADR 0012](decisions/0012-layered-runtime-boundaries.md) defines
the layer responsibilities, allowed boundaries, and components intentionally
kept together as node policy.

Rust components are object-oriented: stateful objects encapsulate behavior and
collaborate through explicit interfaces and composition. [ADR 0014](decisions/0014-object-oriented-rust-design.md)
defines that rule and its real-time constraints.

Rust implementations use ownership, typed domain values, enums, `Result`, and
safe resource management rather than a mechanical C-style translation. Unsafe
code is confined to audited ABI and real-time-buffer boundaries as defined by
[ADR 0015](decisions/0015-idiomatic-high-level-rust.md).

REST, WebSocket, and code-derived OpenAPI/interactive documentation remain
planned under [ADR 0016](decisions/0016-code-derived-openapi-contract.md).
Current Asterisk CLI and configurable DTMF operations exist, but complete
interface parity is still pending under
[ADR 0023](decisions/0023-unified-control-and-dtmf-policy.md). The planned REST
interface will use the same controller operation catalog; WebSocket is
intentionally status-streaming only.

External and separately released project components are dynamic dependencies.
Deliberately separated private Rust components use `dylib`. Every C-facing
boundary is a separate versioned Rust `cdylib` adapter shared object with only
its required stable C-compatible descriptor/function-table interface. External
C dependencies are reachable only through their corresponding adapter; leaf
implementation crates that are not component boundaries may remain internal to
their owning artifact. An adapter changes only at controlled restart or reload,
never from a real-time tick. See
[ADR 0018](decisions/0018-dynamic-linking-for-external-components.md),
[ADR 0020](decisions/0020-rust-dylibs-and-external-c-shims.md), and
[ADR 0021](decisions/0021-versioned-rust-c-adapter-boundaries.md), and
[ADR 0022](decisions/0022-versioned-external-c-dependency-adapters.md).

Standalone's complete provider manifest includes the resolver adapter. Its
context and shared object outlive product callbacks. Reload revalidates retained
providers before publishing configuration, without loading replacement code.
Directory precedence and source authentication remain in the shared product;
the Asterisk composition keeps its own resolver backend.

Standalone AllStarLink interoperability uses the separately released
`librptadviax2` protocol engine. It owns IAX2 serialization, parsing, and
session behavior, but no socket operations. A separate network adapter owns
datagram I/O; codec adapters use released codec libraries wherever available.
These boundaries carry no controller routing policy or audio callback work,
as defined by ADRs 0005, 0011, and 0012.

Standalone asks systemd to start the AllStarLink listener, outbound dial and
registration sockets before the station. EchoLink, Phone and WebRTC each use
one socket. A connection starts the corresponding worker on demand. The
station uses weak dependencies so that a gateway failure leaves local radio
available. Check all six listening sockets without opening a worker connection.

The approved codec expansion uses protocol-neutral, replaceable shared adapters
under ADR 0022. Other protocol adapters can reuse them without an IAX2 dependency;
protocol-specific format IDs, negotiation and transport framing stay with each
protocol adapter. The implemented codec boundary does not itself add another
protocol.
The approved human-text codec converts supported messages to speech that mixes
with live peer audio, including audio from the text sender, only at the local
transmitter. This is incoming media, not polite controller telemetry, and never
enters peer audio egress. Forward eligible messages only as text when protocols
support forwarding; each peer chooses its own rendering. Protocol signaling
remains non-audible.
This applies to EchoLink and every other current or future text-capable protocol
adapter. Failed synthesis skips only the local spoken rendition and logs an
error, without Morse fallback, interruption of other audio, or suppression of
supported text forwarding. The shared text path and EchoLink provider are
implemented; each protocol still needs its own adapter and acceptance checks.

## Runtime structure

`RuntimeNode` is the per-station policy and lifecycle aggregate. It owns that
station's `NodeController`, link and schedule policy, adapter control, and
generation-scoped resources. `NodeController` is the bounded audio and
transmit-policy aggregate for duplex, hang time, identifiers, announcements,
courtesy tones, optional parrot capture/playback, timeout, and telemetry sequencing. `RadioCore` remains the
real-time aggregate; none of these ownership names permits control work in an
audio worker.

```text
Asterisk frames / link peers                 configuration reload
           |                                           |
           v                                           v
link media services ───────────────────────> station-control plane
           |                                           |
           |                                           +--> identifier, announcement, courtesy,
           |                                                speech, file, and Morse preparation
           v
radio-port audio engine <─ RadioPlusAdvanced exchange ─> USBRadioPlus / hardware
```

### Native media routing

```text
audio input → local receive worker
              squelch / RF decode / Earshot speech metadata / receive DSP
              local graph: LUFS AGC / fixed Peak Limiter / I + true-peak meters
                └─ tagged local PCM ring (squelch delay / VAD reserve) ─┐
link packet → jitter / decode → peer ring → per-peer link graph ───────┤
                                           (AGC / Peak / output meters)
file/speech/Morse/tone worker ──streaming PCM──> telemetry playout ring ──┤
link distributor → DTMF generator → local-only signaling PCM ring ──────┤
                                                                ▼
                      transmit worker ← DAC / adapter output demand
                      ├─ native-rate PCM mix / voice_telemetry graph
                      │  (AGC / fixed Peak Limiter / I + true-peak meters)
                      ├─ pre-access-tone peer-routable program-audio loopback ring
                      │  └─ link distributor → per-link egress queues
                      │     └─ serial codec encode / send outside audio workers
                      └─ selected CTCSS or DCS → adapter-owned output buffer
                                                 (PortAudio callback buffer)
```

Link media ingress serializes concurrent asynchronous callbacks for one peer
before it touches that peer's jitter buffer, decoder, or receive-program ring.
The Asterisk-hosted adapter may retain a narrow ingress mutex, never acquired
by the radio-port audio engine. The released standalone implementation uses
Tokio readiness, bounded per-connection mailboxes and one asynchronous owner
per peer on a shared worker pool. A peer-local async mutex is permitted only
where necessary, never on audio. The separate versioned jitter adapter alone
calls SpeexDSP; packet playout, decoding and PCM conversion remain distinct. See
[ADR 0037](decisions/0037-standalone-lock-free-peer-ingress.md). The
local receive, linked-peer inbound, and telemetry playout rings alone own
source-to-transmit conversion and drift recovery. The transmit worker runs
entirely at the native output rate, with no mix/output resampler. The
complete media ownership and ordering contract is
[ADR 0025](decisions/0025-native-media-routing-and-pcm-ring-ownership.md).
One serialized station-media worker per node generation renders all telemetry
sources, including file, speech, Morse, and tone, and streams bounded PCM chunks
into that ring. `Playback::Render` only consumes ready samples; the transmit
worker never synthesizes telemetry.

Clock-scheduled, release-tail and manually selected messages share compiled
recipes, one serialized producer and the telemetry ring. Scheduled occurrences
retain bounded polite-start deadlines and at most one latest unstarted successor.
Configured messages can select eligible link broadcast or suppress traffic
repeat without disabling input/DTMF processing. Their own playout does not trip
the traffic watchdog. A timeout caused by received traffic instead mutes that
traffic at local RF, suspends other local playback for the spoken timeout and
all-input-idle recovery notices, then restarts it without overlapping notices.
The notices use the existing producer and telemetry ring, remain local-only,
and retain physical site/hardware inhibition. Receive processing and peer
routing continue throughout; ADR 0008 defines the priority exception to
ordinary polite telemetry and the recovery sequence without a fixed lockout.
The remappable cancel operation stops only the current attempt with an atomic
audio-owner prompt; retirement stays off audio. ADRs 0008, 0009, 0017, 0023 and
0025 define the timing, routing and ownership rules. No additional scheduler,
renderer, PCM ring, or host ABI is introduced.

When enabled, the native-rate parrot captures the processed local and active
peer mix in fixed buffers, then hands completed audio to station control for
level measurement and speech preparation. Its tagged playback bus is routed to
the local transmitter and all connected peers without changing ordinary
telemetry routing. New receive interrupts replay; only the retained first 30
seconds are measured and played. Local recapture is suppressed; remote parrot
loops cannot be identified by the current peer protocol.

Controller-owned RF wording is stored in the packaged Fluent catalogs, with
separate text, TTS, and Morse forms. The configuration generation validates its
catalog before publication; built-in message formatting stays on the control
plane, and optional translation attributes fall back to English independently.
Standalone captures `/usr/share/rpt-advanced/messages/v1/en-US.ftl` from
`rpt-advanced-lang-en-us` at startup. A valid package baseline is required
before overlays from `/etc/asterisk/rpt_advanced/messages/` and
`/etc/rpt_advanced/messages/` are applied. A new package takes effect on
the next Standalone start.
Operator-authored event templates remain unchanged. Scheduled warnings are
localized by catalog ID, then queued through the same serialized telemetry path.
See [ADR 0041](decisions/0041-fluent-localized-controller-telemetry.md).

### Radio-port audio ownership and lifecycle

```text
                                     station-control plane
           scheduler / configurator / station-control event dispatcher / reclaimer
                                                  │
                         build and validate G+1  │  publish active generation
                                                  ▼
                               ┌────────────────────────────────────┐
                               │ station host (`NodeHost`)          │
                               │ active RuntimeGeneration           │
                               └─────────────────┬──────────────────┘
                                                  │ separate hazard slots
                                     ┌────────────┴────────────┐
                                     ▼                         ▼
                              local receive                transmit
                              input-paced                  output-paced
                              RX DSP / decoder             mix / PTT / signaling
                              RX edge publisher            TX edge publisher
                                     │                         │
                                     └──── separate SPSC ──────┘
                                           notifications
                                                  ▼
                                station-control event dispatcher

retired G ──> wait for hazard slots, callback detachment, and queued work ──> reclaim G
```

The **radio-port audio engine** contains two independently paced serial owners.
The **local receive worker** runs on audio input and owns DSP squelch,
CTCSS/DCS decode, deemphasis, receive processing, and the processed local
receive ring's producer. The **transmit worker** runs at the DAC clock or
adapter-supplied output cadence, owns all inbound-ring consumers, native
mixing/transmit DSP, oscillator phase, PTT, and the pre-access-tone loopback
producer, and fills the supplied output buffer directly. Input and output
frame counts are independently setup-bounded, not paired. For PortAudio the
two callbacks call their respective workers; an extra OS worker thread is not
required. Neither worker has an Asterisk or direct device-I/O dependency.

If the adapter knows ADC and DAC share a clock and supplies aligned input and
output frames, it may call receive then transmit **back-to-back**. The local
ring then uses unity-rate pass-through without adaptive drift correction or a
redundant resampler, with a target reserve equal only to the configured
squelch delay. A zero delay adds no local-ring delay. Required device/DSP
latency remains. Unknown clock relationships use asynchronous ring recovery;
network and telemetry sources retain their own independent timing. The paired
call holds one coherent generation across both workers under ADRs 0026/0027.

Each worker has an **RF-signaling edge publisher** for its private state and
its own SPSC notification queue. Receive qualification crosses to transmit
through a generation-tagged lock-free handoff, not shared mutable DSP. The
publishers apply only prepared immediate actions and publish snapshots; they
do not evaluate macros, schedule work, route links, or format telemetry.

CTCSS encode and decode independently select disabled, DSP, or external under
[ADR 0033](decisions/0033-appliance-radio-signaling-capability-profile.md).
GPIO comes from the selected USB, parallel-port, or appliance backend, which
reports only the inputs, outputs, and safety facilities it provides. External
encode produces an enable action instead of native CTCSS audio; DSP encode
uses the existing generator and TX audio routing.

For an appliance direct-codec port, the selected hardware adapter applies a
prepared PTT or CTCSS action through the physical output interlock and reports
its armed/fault state. The interlock, not the tick, decides whether actuator
power reaches the radio or DB-25 output. [ADR 0034](decisions/0034-appliance-hardware-output-interlock.md)
defines that boundary. That interlock covers its own endpoints; unrelated GPIO
devices need not implement the appliance's arm protocol or physical mutes.

The **station-control event dispatcher** consumes those notifications and owns
their high-level consequences: telemetry policy, courtesy and identifier
sequencing, macros, link control, status publication, and scheduling results.
Scheduler, configurator, and reclaimer are logical responsibilities of the
same serialized control owner; none runs in the radio-port audio engine. A fixed
worker pool may run link media ingress and egress work, but one peer never has
two ingress jobs or two egress jobs executing at once.

Those logical owners use adapter-neutral execution and lifecycle contracts.
The **control-path adapter** supplies serialized task execution, explicit
submission/ownership results, and safe stop/drain. Its current backend is the
Asterisk taskprocessor in the Asterisk composition; standalone selects its
released non-Asterisk backend with the same contract. Scheduling and controller
policy stay outside the adapter. See
[ADR 0038](decisions/0038-replaceable-control-path-adapter.md).
The Rust product submits through the neutral execution contract and its
validated control-descriptor client. Only the control provider owns Asterisk
taskprocessor handles. Product radio/peer workers and the periodic control
trigger use Rust-owned threads; ADR 0036 confines required Asterisk handling
to the integration adapters.

The station host persists across ordinary reloads. It atomically
publishes a prepared immutable `RuntimeGeneration`; the radio-port audio engine
workers each latch one generation for a complete call using separate hazard
slots. A reload is applied only when both have adopted it; generation-owned
rings prevent old receive output entering a new transmit mix. Hazard slots and
generation-tagged work prevent reclamation while any owner may still use a
retired generation. The control owner waits for safe quiescence and frees the
retired generation only after protected users, queued work, and old callbacks
are gone. [ADR 0026](decisions/0026-generational-real-time-runtime-lifecycle.md)
defines the full reload, hardware-handoff, and failure policy.

- `module/app_rpt_advanced_loader.c` supplies only Asterisk module metadata and
  passes selected descriptors to the versioned Rust Asterisk entry adapter.
- `rust/product/` owns product lifecycle, directory policy, node/radio/peer workers, runtime
  composition, and clients of the host, control, file, and speech descriptors.
  It embeds the controller core once and imports no Asterisk API.
- `rust/asterisk/` owns public-Asterisk registration and host services:
  applications, CLI, channels, frames, codec selection, directory I/O, and
  radio reservation. It does not embed the controller core.
- `rust/control-asterisk-adapter/` owns only control-executor backend resources.
  `rust/file-adapter/` and `rust/speech-adapter/` compile the private
  `rust/media-support/` source into separate capability providers.
- `rust/core/src/controller/`, `rust/core/src/policy/`, and
  `rust/core/src/audio/` implement node transmit ownership, duplex behavior,
  hang time, identification, and telemetry sequencing and rendering.
- One node owns one receiver and one transmitter. Multiple local radios use
  additional configured nodes joined through loopback or the local network;
  voter and simulcast timing is defined by
  [ADR 0024](decisions/0024-voting-receivers-and-simulcast-timing.md).
- `rust/core/src/schedule/`, `rust/core/src/schedule.rs`, and
  `rust/core/src/template.rs` parse civil-time triggers and replacement
  windows, constrain macro operations, and render scheduled messages. The
  control plane runs them; they never execute in a radio worker.
- `rust/core/src/runtime/` materializes configuration-owned permanent-link
  intent and local-time replacement windows. It snapshots lock-free local/link
  receive activity and returns ordinary attach or detach work to the serialized
  control plane; it never changes a peer from a radio worker. Ordered permanent
  and scheduled link groups connect and recover each member independently,
  select the highest-priority reachable peer for transceive, and keep other
  group members receive-only. A schedule replaces the whole named permanent
  group. Connected non-selected members are advertised as direct
  local-only (`L`) peers in topology and stats, with no routes claimed through
  them; disconnected retries remain `C`. This is reporting-only and does not
  change media routing. A winner change is atomically committed only while
  local and linked inputs are idle; transmitter PTT alone does not block it. Only initial
  selection and total group unavailability are announced automatically. A resumed
  member's pending dial does not establish an outage. Queued outage speech is
  cancelled when a member connects or the group is withdrawn. An operator
  pause announces each connected member it disconnects. Retries, standby
  changes, and subsequent winner handoffs are silent. Scheduled warnings use
  the expected start/end or inactivity deadline, skip active input, and remain
  serialized with other telemetry. The same peer may appear in multiple
  schedules only when their local-time windows do not overlap; overlapping
  duplicate peer routes are rejected during validation.
- `rust/core/src/link/`, `rust/product/src/link/`, and `rust/asterisk/src/link/` implement
  AllStarLink admission, peer media, topology, advisory keyed-source queries,
  and permitted DTMF control. A direct receive edge starts the canonical
  legacy-compatible `K?` exchange and repeats it once per active second. Peer
  readers strictly parse canonical `K?`/`K` text, while the hub queues replies
  and non-ingress relays for reader-owned IAX delivery. The hardware-paced path
  only advances lock-free query state and reads the lock-free advisory source
  snapshot. The first valid keyed downstream response to each sent query wins;
  the latest accepted response is used at unkey and the direct peer remains the
  fallback. The unkey edge cancels unsent locally originated queries and
  rejects late replies. This work never tags PCM frames or runs an IAX write in
  an audio callback.
  The EchoLink adapter supplies registration, direct/Proxy transport,
  callsign access control, and source media through the same controller audio
  boundary. The station owner reserves manual EchoLink calls while the dial
  worker waits for the remote answer. Management can cancel an unanswered
  call without delaying the station ticker. Only the current reservation
  can publish an answered peer. Standalone direct-mode
  receive and transmit audio are confirmed. Broader live-client/Proxy checks
  remain open under ADR 0007.
- `rust/core/src/config/` parses, validates, and inherits configuration.

## Core invariants

- Audio operations are lock-free. Control-plane work, configuration parsing,
  media preparation, and process execution never occur in an audio callback.
- Audio scheduling is best-effort: prefer FIFO priority 99, otherwise obtain
  the highest permitted priority, and continue with inherited scheduling if no
  increase is possible. Elevation denial alone is not an audio-start failure;
  the audio adapter reports the inherited policy, priority, and limitation for
  each callback worker. See
  [ADR 0028](decisions/0028-remove-res-usbradio-through-hardware-adapters.md).
- Standalone code uses thread-safe ownership, messages and atomics. Under ADR
  0037, concurrent packet callbacks use bounded admission to a connection's
  serial async owner; no peer can hold another peer's serialization. Tokio
  internals are not claimed to be lock-free. Audio and PCM consumers never
  enter Tokio or wait on ingress. The Asterisk module remains unchanged.
- Each radio audio worker holds one immutable runtime generation for a complete
  call. Reload publishes a fully prepared replacement atomically and does
  not free a retired generation until its safe-quiescence grace period ends.
  See [ADR 0026](decisions/0026-generational-real-time-runtime-lifecycle.md).
- Internal controller processing uses canonical normalized `f32` PCM at
  48,000 Hz. RNNoise and voice-processing graphs run directly at that rate;
  higher native rates are unsupported. Inbound rings alone own conversion to
  native transmit rate; outbound codecs and private detector decimation remain
  distinct boundaries. See
  [ADR 0029](decisions/0029-canonical-f32-internal-pcm.md) and
  [ADR 0035](decisions/0035-fixed-48khz-native-audio.md).
- Local receive, per-peer inbound, and telemetry playout PCM rings own source-rate
  conversion and elastic clock recovery for native playout; their statistics
  remain observable for diagnosis. See
  [ADR 0025](decisions/0025-native-media-routing-and-pcm-ring-ownership.md).
- Native rate is fixed at 48 kHz for an open stream. Receive follows input
  availability; transmit follows DAC/adapter output demand at that native rate.
  A verified shared-clock adapter may call receive then transmit in one turn
  without adaptive local drift recovery, with a local-ring target reserve equal
  only to configured squelch delay; equal nominal rates alone are insufficient.
  The workers support independent bounded frame counts and elapsed-sample
  timing. Source drift is corrected after receive DSP in its inbound ring, not
  by the transmit mixer or a second output queue. Asterisk representation and
  egress conversion plus partial device I/O remain adapter responsibilities.
  Edge events publish after their detecting worker call; meter/FIFO snapshots
  use `status_snapshot_interval_ms` with per-node override, `[general]`
  fallback, and a 50 ms default. RX/TX cadence is independently rounded up to
  each worker's first callback ending at or after its sample deadline. See
  [ADR 0027](decisions/0027-variable-frame-native-tick-and-adapter-io.md).
- A valid configuration reload replaces workers without restarting Asterisk;
  invalid configuration leaves the running configuration intact.
- Unknown configuration sections and parameters are warnings and are ignored.
  Unknown, malformed, or unsupported values are warnings resolved through
  inheritance and a sensible default; only an irrecoverable inability to build
  a safe deterministic configuration rejects reload. See
  [ADR 0019](decisions/0019-tolerant-configuration-resolution.md).
- USBRadioPlus preserves the 8 kHz `app_rpt` interface through one ASL3
  compatibility adapter after the ADR 0028 hardware cutover. The separate thin
  rpt_advanced interface exchanges native 48 kHz PCM; resource-module API
  differences must not create duplicate channel implementations.
- Keep the Standalone build, packages, services and radio hardware control
  independent of Asterisk and ASL3. The controller uses the Standalone control
  adapter. [ADR 0036](decisions/0036-asterisk-without-asl3-dependency.md)
  records the original dependency boundary.
- Telemetry is serialized. Speech is preferred and falls back to Morse when
  speech cannot be prepared.
- A received-traffic timeout mutes receive and regenerated traffic only at
  local RF. Its local-only priority notice completes before PTT drops; recovery
  waits for every local and linked input to become inactive and completes the
  cleared notice before restoring traffic. Other local playback resumes after
  these notices. Physical site/hardware inhibition, all detectors, DTMF, ring
  consumption and between-peer routing continue under ADR 0008.
- Status and connection messages wait without a maximum until all local and
  linked receive activity ends. Before first PCM, new activity releases the
  producer for readmission after unkey. Once audible, new activity selects
  the complete Morse form; identifier deadlines remain independent.
  Reconnection cancels any queued or playing disconnect notice for that same
  link pair, without canceling the new connect notice or unrelated links.
- Configured identifiers are sent only to the local transmitter. Telemetry in
  response to a command is source-scoped: a local-receiver command is sent to
  the local transmitter, a linked-peer command is sent only to that peer, and
  CLI/REST replies remain on the requesting control interface.
- DTMF muting lasts until unkey, a command terminator, or command timeout.
  ADR 0023 regeneration sends eligible link digits only to
  the local transmitter, never as regenerated peer PCM. `*4` collects its
  destination locally, then sends addressed ASL `D` text directly or through
  relays; actual `#` exits selection, not RF unkey. Per-origin collectors retain
  their authenticated ingress connection and independent administrative state.
- The local receive inbound ring is also the configured squelch-delay line.
  Its sample-associated COS/CTCSS gate mutes the delayed unqualified tail
  before local or peer routing; phase, no-tone, and 55 Hz CTCSS tails end
  required CTCSS qualification immediately. In CTCSS-notch mode, a received
  tail tone retunes the notch to that tail frequency for its tail interval.
- Each inbound peer PCM ring uses that same configured delay for DTMF muting.
  Detected DTMF immediately gates its delayed output; insufficient delay can
  leave only the initial few milliseconds audible.
- Optional per-node transmit CTCSS restriction is independent of PTT. When
  enabled, live local/peer traffic, its separate CTCSS hang, and pending
  command-response telemetry qualify it; transmitter hang alone, IDs, and
  courtesy tones do not. The response window begins at command receipt and
  remains active through playout.
- WebSocket streaming is status-only. CLI, REST, and DTMF use the shared
  controller operation catalog under ADR 0023.
- Scheduled work is wall-clock control-plane work. A due event queues its
  optional message before its validated controller operation. It settles the
  dispatch before releasing the runtime lock and preserves same-time
  configuration order. The ticker repeats the control pump with a 10 ms sleep
  and checks calendar scheduling once per captured wall second, while runtime
  calendar-minute de-duplicates event occurrences. This lets a
  configured post-window quiet-time deadline expire promptly without entering a
  radio or audio callback. The detailed civil-time, reload, and no-catch-up
  policy is defined by [ADR 0017](decisions/0017-scheduler-route-lifecycle-and-civil-time.md).
  Existing link-status output includes shared-executor submission/cycle failures
  and queue-delay last/max/count. Host-services ABI 7 forwards rate-limited
  control warnings to the native host logger; the control-executor ABI stays 1.
  Historical cold-start grace and its warnings share one monotonic deadline.
- Control-path execution is a replaceable adapter capability, not scheduling
  policy or a media queue. Its Asterisk taskprocessor backend preserves current
  FIFO execution and failure/reload behavior. Standalone async media under
  ADR 0037 remains separate from that control executor.
- A configured replacement window withdraws its named permanent group before
  attaching the scheduled group, and withdraws the scheduled group before
  restoring the permanent group. Post-window quiet-time decisions use only local or linked
  receive activity. Matching replacement windows intentionally form a union;
  topology admission is their only conflict gate. ADR 0017 defines the required
  continuous route-ownership, retry-gating, and activity-presence semantics for
  scheduler and hub changes.

## Change procedure

1. Read this map and the relevant ADRs before choosing a design.
2. Preserve the core invariants or add an ADR explaining the approved change.
3. Update this map when ownership, boundaries, data flow, or invariants change.
4. Add or supersede an ADR for a material architectural decision.
5. Update tests, configuration documentation, examples, and manuals with the
   same interface change.
6. When a change affects the appliance, synchronize the appliance PRD and
   hardware architecture with this map, applicable ADRs, and the wishlist in
   their owner-controlled repositories. If a requested change conflicts with
   an accepted decision or documented requirement, identify that conflict and
   obtain the product owner's explicit confirmation before resolving it.
7. After every architecture change, run a fresh traceability review across the
   software architecture, ADRs, wishlist, appliance PRD, and hardware
   architecture. Record and resolve any inconsistency before considering the
   architecture change complete.

## Shared-product build prerequisites

The shared-radio extraction adds `libusbradioplus-product-dev` to the controller
build dependencies and `libusbradioplus-product1` to the standalone runtime.
Neither the portable controller package nor its Asterisk adapter depends on the
USBRadioPlus integration package. Local candidate packages are verification
artifacts, not published releases.

The 2026-10-09 extraction used this ordered handoff, now completed:

1. Merge the companion workflow changes: USBRadioPlus quality installs all three
   package outputs, and its package workflow publishes the product outputs and
   verifies lower-provider dependencies on the product runtime package.
2. Complete USBRadioPlus's required pull-request gate and publish its matching
   native Debian 13 amd64/arm64 product runtime/development packages through the
   approved release process. Record the actual package version; do not invent a
   future minimum or reuse an earlier ABI-incompatible artifact.
3. Use the controller workflow's
   `.github/actions/install-shared-dependencies/action.yml` signed-APT download
   step to obtain the product packages and their RNNoise runtime dependencies.
   It verifies the existing signing-key fingerprint and uses isolated APT
   sources/lists; no second GitHub-release-asset distribution path is added.
4. Refresh `rpt_advanced-workflows/.github/workflows/images.yml` using the
   controller's intended dependency inputs on both native architectures. Verify
   `/usr/include/usbradioplus_product.h`, pkg-config `usbradioplus_product` with
   `abi_version=1`, and `libusbradioplus_product.so.1` in addition to the existing
   provider checks before publishing the prepared image manifest. Then run the
   controller's hosted checks. Its release package job also relies on this
   prepared image.

The existing immutable candidate builder's repository allowlist does not include
USBRadioPlus. This extraction therefore uses the signed-APT release path above,
not a candidate manifest entry or release-version placeholder. Enabling the
candidate alternative requires a separately verified source/package input;
source vendoring is not a substitute.

Native Debian 13 amd64 candidate installation has verified standalone without
Asterisk, USBRadioPlus without controller packages, the controller's Asterisk
adapter alone, and both Asterisk adapters together. Installed descriptors and
shared-library resolution pass. These hardware-free checks do not replace the
hosted platform gate or live callback/reload acceptance on an approved test node.
The released shared product is now an input to the maintained quality images.
The [alpha11 PR gate](https://github.com/cpeter1207/rpt_advanced/actions/runs/38956936401)
passed both native platform jobs and full production coverage; its
[release](https://github.com/cpeter1207/rpt_advanced/releases/tag/v0.1.0-alpha11)
published both package sets and verified installation images. Shared-product
dependency publication is no longer an outstanding release prerequisite.

## Decisions

Radio configuration and physical maintenance belong to the dynamically linked
USBRadioPlus product SDK. Both controller hosts consume its resolved requests;
the controller does not carry a second radio schema. Standalone's private Unix
socket adapts the existing tuner to serialized physical maintenance without
opening another device owner. Compatible changes use the shared prepared update
and callback acknowledgments. Physical and processing diagnostics read the
shared owner's existing snapshots and counters. See
[native radio maintenance](native-radio-maintenance.md) and ADRs 0026, 0028 and
0036 for ownership and admission requirements.

Peer transmit fan-out has a node-lifetime media thread independent of station
control. The output callback publishes into a fixed two-block pool; bounded
64-destination batches feed each peer's sole native-PCM consumer. That peer's
existing Tokio owner performs conversion, codec preparation, protocol sequencing
and nonblocking socket submission. Source-span identity and immutable age survive
queueing and retries. Full peers cannot stall healthy peers. Admission is bounded
by resources and protocol call numbers rather than an arbitrary peer count.
See ADRs 0025, 0026 and 0037 for ownership, expiry, readiness and retirement rules.

The opt-in `tests/peer_egress_load.py` experiment runs real product dispatch,
conversion, encoding and dynamic IAX against loopback-only peers. It bulk-admits
sessions before measuring; it does not benchmark connection storms or physical
radio I/O. Reports separate provider acceptance, UDP datagrams (including empty
idle markers), received samples, intentional congestion and host overload.
Timing measurements are host-specific observations, not CI timing thresholds.

See [the ADR index](decisions/README.md).
