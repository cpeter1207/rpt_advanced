# ADR 0025: Native media routing assigns conversion to PCM rings

Status: Implemented (telemetry streaming and local DTMF PCM routing; optional shared-clock work pending)

Accepted amendment — 2026-11-09: [ADR 0044](0044-phone-peers-and-rf-presentation-pacing.md)
adds planned RF-only programme presentation pacing on the existing TX owner.
Fresh network fanout, final PCM/telemetry/signaling and inbound ring ownership
remain distinct. This amendment records approval, not implementation.

Amended 2026-10-01: every telemetry source, including Morse and tone sequences,
is produced outside the transmit worker and streamed through the telemetry PCM
ring. Speech, files, Morse, and tone sequences use this implemented producer
path; transmit consumes PCM without rendering telemetry. This status covers
telemetry streaming, not completion of every control interface in ADR 0023 or
the shared-clock adapter work in ADR 0027.

Proposed amendment — 2026-12-29: **Finite telemetry reads on the transmit callback.**
The sample clock still decides admission, interruption, mixing and unkeying.
An admitted ID or courtesy tone can request the remainder of this callback,
up to 960 samples (20 ms at 48 kHz). A positive short read supplies only its
actual prefix. Request the unfilled suffix when that prefix runs out. A pending
producer cannot cause an unbounded retry. Keep the last sample and the completion
event together, and discard unplayed PCM when switching to Morse or restarting.

The existing native block renderer always advances the whole slice. Its count
cannot distinguish a contiguous prefix from PCM separated by silence when the
writer supplies more data during a shortfall. A scalar read distinguishes those
cases but costs one ABI crossing per sample. Use the optional ABI 3 descriptor
tail `ring_consumer_render_prefix` for finite files, IDs and tones. Read only
within the declared descriptor size. This preserves rate conversion and the
station's existing scalar gain law. The mixer continues to pass link audio to
the installed audio crosspoint. Network loss concealment uses its existing
continuous read.

The shared object retains SONAME 3. Older consumers can use the new library.
Publish signed PCM runtime and development packages at 3.0.0~alpha9-1 before
building the consuming station package. Upgrade the runtime first. Rolling
the station back to alpha38 can retain the newer library. Rolling the library
back to alpha8 requires reverting its new consumer first.

## Context

Native-rate radio-port output receives program audio from asynchronous linked
peer networking, telemetry synthesis and decoding, and local radio paths. Those
producers have independent scheduling
and may use different sample rates. The design needs one explicit owner for
rate conversion and clock-drift recovery without putting codec, network, file,
or speech work in either radio audio worker.

## Decision

The shared rate-adjusting PCM ring is the sole owner of inbound sample-rate
conversion and clock-drift correction between asynchronously scheduled PCM
program producers and the transmit worker. The input-driven local receive
worker performs DSP squelch, CTCSS/DCS decode, deemphasis, and local receive
processing, then writes its processed audio to a dedicated local receive
inbound PCM ring. Each linked peer has a separate inbound ring, and station
telemetry from files, speech, Morse, and tones uses a telemetry playout ring
(also called the telemetry-program ring). Even nominally equal capture
and playback rates use that local ring for independent-clock recovery, not a
second raw-capture converter. Internal PCM is canonical normalized `f32`;
codec/Asterisk representation conversion remains at the boundary under ADR
0029. Outbound codec-rate conversion is distinct from inbound conversion.

The local receive inbound ring is also the sole squelch-delay line. In
independent-clock mode, its normal reserve accounts for unavoidable
receive-to-transmit delay; the configured squelch-delay value adds reserve to
that same ring rather than creating another buffer. The receive worker
publishes processed PCM with sample-associated effective COS/CTCSS
qualification. When the transmit worker reads delayed local PCM, it mutes
samples until the configured COS and/or CTCSS requirements are asserted for
those samples. Once qualification falls, the delayed tail is therefore muted
before it reaches either the local transmitter or the program-audio loopback
for connected peers. This removes the available portion of the receiver's
squelch crash; additional configured delay permits removal of the remaining
crash without a separate output-stage gate.

Each linked-peer inbound PCM ring is also a DTMF-muting delay line. It uses the
same configured delay as the local squelch-delay line, not a separate queue or
timer. When DTMF is detected for that peer, its ring output is muted
immediately under ADR 0023's existing command-lifetime policy. The delay gives
the detector time to gate the buffered leading samples before they reach local
or peer routing. A delay that is too short may still permit an initial few
milliseconds of DTMF before the gate takes effect.

An adapter-proven shared ADC/DAC clock permits ADR 0027's back-to-back
receive/transmit fast path and removes the need for adaptive local drift
correction. It does not bypass the local ring: its target reserve is exactly
the configured squelch delay with VAD Off, so zero adds no local-ring delay.
Active VAD preserves `max(squelch_delay_ms, 160 ms)` in that ring even for the
future shared-clock path. [ADR 0043](0043-shared-loudness-and-receive-vad.md)
adds raw-RF/source/burst qualification without a second buffer or mixer.
The local, per-peer link, and final voice/telemetry graphs retain their shared
LUFS AGC, fixed Peak Limiter tail, and mandatory output meters. This retains the
same routing/ownership graph; independent link and telemetry rings still
perform their necessary conversion and recovery.

The radio-port transmit worker writes one native-rate peer-audio PCM block to
the **program-audio loopback ring** before local CTCSS or DCS generation. The
**link-audio dispatcher** is the sole consumer of that ring. It fans each block
into a transmit-program queue for every connected peer. A **linked-peer
transmit worker** serially owns that peer's codec encoding and packet send.
Encoding and network transmission never occur in either radio audio worker.
One off-audio media thread per node owns distribution independently of station
control. It visits at most 64 destinations per batch and retains a partially
distributed block. Exactly two preallocated program blocks circulate between
the radio worker and distributor. Each peer queue retains bounded native PCM
and source-span descriptors; a full queue rejects newest samples only for that
peer. The radio worker does not wait, allocate, read a system clock, or wake
Tokio while publishing a block.

Source spans carry generation, burst, physical-stream identity, native sample
position, and immutable mapped source time. The off-audio distributor observes
the stream clock. Unmapped startup media is discarded rather than assigned a
fresh age after a stall. Conversion uses actual generated sample counts;
timestamp gaps remain gaps. Uncommitted media expires after 200 ms, including
time retained inside the converter or a blocked prepared packet. Each peer
owner retains at most one prepared packet and does not re-encode retries.
Reliable frames already accepted by the IAX provider instead obey its bounded
window and original failure deadline.

The split preserves existing duplex, source qualification, mix-minus, and
per-link routing; it must not reflect a peer's own audio back to that peer or
send locally generated CTCSS/DCS onto network links.
Telemetry routing follows ADR 0023. Identifiers default to local RF and may
explicitly select the configured-message audience. Courtesy tones stay local.
Only one courtesy may wait for receive inactivity:
each eligible source unkey replaces the pending choice and starts its delay,
so overlapping local and peer activity produces only the last source's tone.
If that source has no configured courtesy, no earlier tone is substituted.
Rekey cancellation remains source-specific; ADR 0008's kerchunk suppression
is unchanged. Sources falling in one callback use the existing deterministic
edge-processing order. A command response goes only to its command source:
local receive replies use the local transmitter, linked-peer replies use only
that peer's egress, and CLI/REST replies stay on the requesting interface.
Response routing is carried explicitly with the prepared telemetry; it is not
inferred from whichever peer happens to be active when playout begins.

Status and link-event messages are polite: they wait until local and all
connected-peer receive activity ends, including non-selected group members.
There is no maximum wait. Before the first PCM sample, new receive activity
holds an admitted status attempt for readmission after unkey. Holding releases
the serialized producer and playback slot so an identifier can still meet its
existing deadline. Once audible, receive interruption selects the complete
Morse form and latches it through completion. Temporary holding retains the
producer recipe; terminal completion or cancellation still reclaims it.
Identifier deadlines and courtesy cancellation are unchanged.

Reconnection supersedes any queued or playing disconnect notice for that same
unordered pair of node identities. Control cancels the old notice before
preparing its connect notice. The callback stops obsolete playback and returns
its ownership through the existing completed-media queue; reclamation remains
off audio. All recipients of a link event share its cancellation state, while
unrelated link pairs and command replies remain independent. The existing
bounded status-admission limit is unchanged.

Implemented ownership — 2026-10-16: ADR 0023's ASL-style
DTMF regeneration is prompt local radio-control signaling, not deferred
telemetry. Its bounded digit queue is produced by station control and consumed
by the existing off-audio node media distributor. That owner incrementally
renders through the shared DTMF/tone components into a dedicated local-only
PCM ring, without delaying peer distribution or waiting for ring space.
The transmit worker only consumes the PCM and selects it for the local RF
voice-band output during its tone/gap span. This source does not enter peer
program audio or parrot capture, and does not wait for receive to end or for
the serialized speech/file producer. No generator runs in an audio callback.
Generation retirement and bounded ownership follow ADR 0026. Ordinary
telemetry serialization and raw receive muting are unchanged.
The finite producer flushes the ring's declared filter delay after the final
digit. A real zero sample retains tone-gap ownership; an empty ring releases
that ownership. A full digit queue drops the newest digit and reports the
drop count through the existing status path.

The local DTMF regeneration path shipped in controller v0.1.0-alpha11 with
DTMF provider v0.1.0-alpha.2 after the native PR gate and release validation.
Package installation on node 524950 is complete; manual RF confirmation of
the new DTMF behavior remains pending. This does not complete ADR 0027's
optional shared-clock adapter path.

The optional rpt_advanced parrot is a separate, explicitly tagged exception to
ordinary telemetry routing. When enabled for a node, the radio worker captures
one mixed burst from processed local receive and every active linked-peer
input, retains at most the first 30 seconds at 48 kHz, and publishes the
preallocated clip to the control owner only after all inputs unkey. Control
measures the retained samples and queues a localized spoken peak/RMS report
followed by the recording through the station-media producer and telemetry
playout ring. Missing speech skips the report, not the recording. A new
receive discards a queued response or interrupts an active one; its remainder
is not replayed. The tagged parrot bus reaches the local transmitter and every
still-connected outbound peer, including the originating peer and monitor or
fallback destinations. It is kept separate from ordinary telemetry, so ADR
0023's source-scoped command/status routing is unchanged. Parrot output is
excluded from receive capture, preventing local recapture. A remote parrot-
enabled node cannot identify this audio as a parrot transmission, so remote
parrot replay loops remain possible.

`parrot_enabled` controls startup/reload state. The DTMF enable and disable
commands change that state live without rebuilding the node generation. Capture
storage is allocated by the station-control owner only when enabled and is
transferred to the radio worker through a bounded SPSC lifecycle queue. On
disable, capture and queued/active parrot playback stop at the next callback
boundary. The worker returns the two bounded capture buffers through a second
SPSC queue; control frees them only after receiving that acknowledgement.
Playback media interrupted this way follows the existing completed-media
handoff and is reclaimed off the callback. Thus the callback neither allocates
nor frees parrot storage.

Implementation status — 2026-10-05: live DTMF parrot controls and the bounded
control/audio-owner buffer lifecycle are implemented. Remote parrot replay
loops remain the documented limitation above.

The dispatcher queues a destination block for local receive, another active
forwarding peer, or a command response explicitly addressed to that destination.
Local transmitter hang is excluded from peer program audio. A destination's
own input alone does not qualify its mix-minus output.

The former all-local telemetry restriction was an intermediate implementation,
not a replacement for ADR 0023. The owner reaffirmed ADR 0023 on 2026-09-17.
Logical linked-peer workers may run on a common worker pool, but no two receive
or transmit jobs for the same peer run at once.

Network I/O is asynchronous. In the Asterisk-hosted compatibility adapter,
for each received peer packet, that peer's
**linked-peer receive worker** serializes concurrent callback entry with an
ingress mutex, inserts the packet into the peer jitter buffer, and, when
playout is available, decodes it and writes the decoded samples to that peer's
receive-program rate-adjusting PCM ring. The mutex exists only to maintain the
ring's conceptual single producer. Neither radio audio worker takes it.

For standalone operation, ADR 0037 uses readiness-driven Tokio tasks and
bounded per-connection mailboxes. One asynchronous owner mutates each peer's
jitter-adapter context, decoder and PCM writer. A peer-local async mutex is
permitted where necessary; it is never acquired by audio or held for another
peer. SpeexDSP is private to the versioned jitter adapter. Explicit missing
spans preserve sample order through the shared ring's existing PLC; no second
concealment or conversion path is introduced. No OS thread per peer is required.

The DAC/adapter-output-clocked transmit worker calls a bounded radio-program
mixer that consumes the requested native frame count from the local receive
inbound ring, each linked-peer inbound ring, and the telemetry playout ring.
All of those rings render at the same native output rate, owning their own
source conversion and drift correction. The transmit worker does not synthesize
any telemetry; Morse, tone, speech, and decoded file audio arrive only as PCM
from the telemetry playout ring. It adds generated CTCSS or DCS only
when the selected radio capability profile requires an analog generated signal,
then writes directly to the supplied adapter output buffer (PortAudio's output
buffer for that adapter). There is no transmit-mix resampler or additional
output clock-recovery ring. The adapter converts only at its physical hardware
boundary. ADR 0027 assigns hardware submission and any backend-specific
partial-I/O staging to that adapter. ADR 0033 defines the
appliance direct-codec profile and independent CTCSS encode/decode source
selection. DSP encode mixes the native tone into TX audio; external encode
publishes encoder-enable intent without injecting a native CTCSS tone.

A per-node active-traffic CTCSS encode policy is implemented under ADR 0042.
Live local-receiver or connected-peer transmission qualifies encoding and its
configured CTCSS hang interval; transmitter hangtime alone does not. Identifiers
and courtesy tones never qualify it. Command-response telemetry qualifies it
from command receipt through response playout, including any deferred interval
before that playout. Activity-scoped CTCSS decode is not planned.
This is source-aware signaling policy, not an inference from physical PTT
alone, and it applies equally to native generated CTCSS and profile-selected
external CTCSS enable.

One station-telemetry audio worker per node generation owns every telemetry
source, because only one announcement source may play at a time. The worker
starts with the node generation, renders Morse and tone sequences, and
owns speech synthesis and sound-file decoding. It opens and reads one source at
a time, pushing bounded canonical-`f32` chunks to the telemetry-program ring as
generation proceeds. Source selection and fallback (file, speech, tone, then
Morse as configured) stay on this worker; receive interruption switches to the
producer-rendered Morse source. The ring performs source-rate conversion and
produces native-rate samples. A bounded, generation-tagged handoff publishes
its consumer to playback; `Playback::Render` reads only available samples and
never waits for or synthesizes for the producer. Producer streams are canceled
and retired away from the audio callback. A failed source falls through to the
next configured source before producing audio; a failure after audio begins
ends that source without restarting its fallback.

Ordered composition contract — 2026-10-18: a program retains one playback
generation, route, Morse latch and completion across all segments. The same
producer opens each segment in order. A playing consumer and at most one
prepared successor use the existing bounded ready/retired handoff. Waiting for
the next segment is pending playback, never successful EOF or a PTT release.
Each segment has an accepted-source-duration budget at the native sample rate;
filter-delay padding is drained but not presented as message content. Empty
FIFO occupancy alone is not EOF because the converter can retain samples.
All endpoint and provider reclamation stays on the producer. Receive replaces
the complete primary sequence with its complete Morse sequence, dropping
decorative tones and files while retaining configured Morse substitutes.

Per-attempt values use a bounded control handoff. A preallocated reader publishes
only a controller-generation/sequence pair and immutable recipe index. Control
captures civil time, identities, link status and quality-tagged site observations,
then returns a producer-backed stream for that exact attempt. Each reader has one
request, ready and retirement credit; command-reader ports are reclaimed with
their existing completed-status ownership. Failure also completes the request.
Late or stale results are returned or destroyed only on control. A receive-driven
Morse latch survives pending preparation. A deferral before any PCM invalidates
the old values; readmission captures a fresh snapshot. Device-only replacement
retains the controller, recipes and media session together. These internal Rust
interfaces do not change the public C ABI.

Release-tail ownership — 2026-10-18: the shared controller preallocates ordered
tail states. Qualified traffic release fixes the hang deadline independently
of telemetry. Positive delays begin at actual controller unkey and do not
restart when an ID intervenes. Expired polite-ID deadlines preempt a tail;
its existing producer restarts the same captured attempt from the beginning,
preserving Morse selection. Before first PCM, new receive cancels the opportunity;
afterward it selects complete Morse. Tail playout alone does not trip the
traffic watchdog. When received traffic trips it, ADR 0008's local-only timeout
and cleared notices suspend other local playback and restart it after recovery
through this same producer and telemetry ring, without overlapping messages.
Half-duplex and safety deferral cannot consume inaudible PCM or falsely
advance cooldown. Only successful playback
advances cooldown, and generated transmitter releases never arm another tail.

Receive-interruption contract — amended 2026-10-22: qualified local receive or
any connected peer's receive activity selects the complete Morse form of an
admitted identifier, announcement, or release tail. Status and command replies
wait before first PCM, then use this same Morse-interruption contract once audible.
This includes peers not selected for local RF. Source-unkey admission,
half-duplex and safety rules still apply; interruption never changes the
destination. Courtesy-only cancellation and local DTMF regeneration are separate.

Tail and scheduled compositions may omit Morse. If any spoken/file content
lacks a configured substitute, the whole attempt stops on receive rather than
playing a partial Morse version. IDs retain their required complete fallback.
Configured message routing/repeat policy and original polite deadlines remain
on the queued envelope through preparation and Morse replacement. Suppressing
repeat gates only output contributions after capture, decode and ring drain.
Cancellation ends the whole current attempt and uses the existing completed
handoff; no late prepared stream may revive it. Successful manual ID/tail
completion shares the existing automatic timing policy through recipe identity.

The callback gates the primary stream before reading another sample. Its
generation is cancelled, including buffered samples and converter history;
late primary writes cannot enter the replacement stream. Retirement
backpressure means pending Morse selection, not missing Morse. Selection is
latched until the attempt ends, including across unkey/rekey and preparation
delays. Starting a reused stream cannot clear that selection. The producer
continues to own all rendering and reclamation.

A Morse replacement publishes its generation before returning the old ring.
The producer waits for the old consumer endpoint to be retired before opening
the replacement. Producer EOF alone cannot remove a one-shot job: the reader
must acknowledge completion or cancellation and return the endpoint. This keeps
late primary publication and replacement requests from racing with job removal.

Playback distinguishes active, successful, failed and cancelled attempts.
Only successful completion satisfies an identifier or an announcement interval;
partial output followed by failure is not success. A failed recurring item
waits its existing configured interval before another attempt, without changing
its last successful completion or satisfying lower-priority IDs. A zero-interval
announcement waits for the next traffic release. This prevents a failed source
from being resubmitted on every audio sample or holding silent PTT.

Initial-ID selection — 2026-10-20: a qualifying transmitter rising edge arms
one eligible `first_key_only` set per node. Selection rotates through the
configured ID order, skipping sets whose idle interval has not elapsed and
all periodic sets. It wraps after the last set. Unselected initial sets do
not queue behind the selected one. Only that selected set starts a polite-wait
deadline. A pending initial retains its choice, polite deadline and retry
across rekey. A rising edge with no eligible set retains the rotation
position. A pending higher-priority polite initial keeps its own deadline;
an expired lower-priority periodic ID cannot bypass it. Successful initial
playback satisfies that periodic ID through the normal priority rule, without
queuing a separate identification for the same key-up. Periodic-to-periodic
deadline arbitration, successful-completion satisfaction,
receive-driven Morse fallback, and failed-attempt retry remain unchanged.
The cursor belongs to the existing controller and survives device-only handoff;
a replacement controller starts a new rotation.

Amended 2026-10-26: successful initial identification consumes the current
receive-idle opportunity. Later telemetry-only transmitter key-ups cannot arm
another initial during that same idle period. Fresh local or linked receive
activity permits a new opportunity only when the existing receive-idle rule
and the configured interval since the last successful initial identification
are both met. A recent receive edge cannot reuse pre-receive silence to bypass
that minimum successful-completion spacing.
Completing a higher-priority ID that satisfies a pending initial consumes that
opportunity too. Activity while an initial is pending does not undo its later
successful completion. Failed attempts retain the existing pending selection
and retry policy; unrelated periodic IDs retain their normal timing.

Each audio worker has an **RF-signaling edge publisher** for its owned state:
receive qualification/decoder status in local receive, and physical PTT and
transmit signaling in transmit. Publishers perform only immediate prepared
RF actions, atomic snapshots, and fixed-size prompts to their own bounded SPSC
event queues; they never share a producer handle. The **station-control event dispatcher** is
part of the station-control thread and consumes those prompts. It owns
telemetry decisions, scheduling consequences, macros, topology, logging, and
link-control operations. It never runs in either radio audio worker.

Queue ownership is fixed:

| Queue or ring | Producer | Consumer |
| --- | --- | --- |
| Local receive inbound PCM ring | Local receive worker | Radio-port transmit worker |
| Linked-peer inbound / receive-program ring | That peer's receive worker | Radio-port transmit worker |
| Telemetry playout / telemetry-program ring | Station-telemetry audio worker | Radio-port transmit worker |
| Local DTMF regeneration PCM ring | Link-audio dispatcher | Radio-port transmit worker, local RF only |
| Program-audio loopback ring | Radio-port transmit worker | Link-audio dispatcher |
| Linked-peer transmit-program queue | Link-audio dispatcher | That peer's transmit worker |
| Receive RF-signaling event queue | Receive edge publisher | Station-control event dispatcher |
| Transmit RF-signaling event queue | Transmit edge publisher | Station-control event dispatcher |
| Parrot capture completion/recycle queues | Radio-port transmit worker / station-control thread | Station-control thread / radio-port transmit worker |
| Prepared parrot playback queue | Station-control thread | Radio-port transmit worker |

## Consequences

Jitter buffering, decoding, rate recovery, mixing, codec encoding, RF
signaling, station-control events, and hardware signaling have distinct
owners. The Asterisk compatibility ingress mutex cannot delay either radio
audio worker; standalone ingress uses ADR 0037's independently serialized tasks.
All PCM rings remain
observable for occupancy, shortfall, and rate-adjustment diagnosis. This record
supplements the lock-free audio rule in ADR 0002 and the shared-ring rule in ADR
0003.
