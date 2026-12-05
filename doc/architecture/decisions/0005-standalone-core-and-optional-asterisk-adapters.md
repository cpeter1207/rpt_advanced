# ADR 0005: Standalone core and optional Asterisk adapters

Status: Implemented — standalone execution (2026-10-12)

The standalone service uses the shared controller and radio products without
Asterisk. Local repeat, courtesy tone, and spoken telemetry were accepted on
node 524950 after the shared-product refactor. Planned appliance and ingress
features remain governed by their separate ADRs and wishlist entries.

## Context

rpt_advanced must initially interoperate with ASL3 while also becoming a small,
fast, standalone radio controller with no Asterisk dependency. USBRadioPlus is
currently an Asterisk channel driver, but standalone operation needs direct
audio I/O and an Asterisk-free radio interface.

## Decision

Keep the controller core, I/O boundaries, and inter-thread communication
lock-free and independent of Asterisk. Build standalone rpt_advanced and
USBRadioPlus as dynamically linked shared objects with a lockstep ABI.
Standalone operation uses PortAudio through its versioned external-dependency
adapter for audio I/O. Asterisk/ASL3 support is provided by thin optional
adapters over that shared core and may be retired without changing standalone
behavior. Standalone operation is the long-term replacement for both the
rpt_advanced Asterisk module and USBRadioPlus's Asterisk dependency.

The module's Asterisk dependency is not an ASL3 dependency. ADR 0036 confines
ASL3-specific code to its optional compatibility adapter; `app_rpt_advanced`
uses public Asterisk APIs and independent radio services.
Its core execution and lifecycle contracts do not depend on Asterisk's thread
model. The replaceable control-path adapter uses Asterisk's taskprocessor in
the current module and a non-Asterisk backend in standalone (ADR 0038). Only
backend/API-specific thread handling stays in adapters under ADR 0036.

The RPT Advanced appliance is one selected standalone audio implementation. It
uses one through four direct-SAI, synchronous codec radio-port modules on a
common carrier clock; it is not a literal CM119 design. The same portable
radio-core contract continues to support separately attached CM119 devices
where they are appropriate. Appliance radio ports are selected by their stable
carrier-port identities, while attached CM119 devices use stable Linux device
identities.

`librptadvradio` is the separately versioned Debian-packaged home for radio
behavior shared by USBRadioPlus and rpt_advanced. It does not depend
on OSS or PortAudio. Radio adapters own CM119 mixer, GPIO, PTT, COR, EEPROM,
and device-selection I/O through a platform-neutral callback contract.
Standalone `rpt-advanced` selects the `librptadvradio` and PortAudio adapter
descriptors; the adapter alone links PortAudio and ALSA. The optional
`app_rpt_advanced.so` uses `RadioPlusAdvanced` instead.

The shared core, PCM rings, and adapter contracts use canonical normalized
`f32` PCM. Asterisk conversion remains at the Asterisk adapter boundary.
The PortAudio adapter uses a `paFloat32` callback so that its core-side PCM
handoff needs no sample-format conversion; PortAudio/ALSA owns conversion to
or from the selected hardware format. ADR 0029 defines this format rule and
the signed-16 shared-ring migration.

The direct PortAudio/ALSA CM119 adapter coexists as a selectable per-node path
with Asterisk adapters. Configuration rejects concurrent ownership of one
device. Each configured radio owns one logical full-duplex 48 kHz stream under
[ADR 0035](0035-fixed-48khz-native-audio.md), using the device's `defaultLowInputLatency` and
`defaultLowOutputLatency`. Independently clocked capture and playback use
separate PortAudio callbacks. Under the accepted 2026-09-13 amendment in ADR
0027, capture calls the local receive worker, which performs receive DSP and
writes processed PCM to the local receive inbound ring. Playback calls the
transmit worker, which mixes native-rate output from that ring, linked-peer
inbound rings, and the telemetry playout ring, then adds profile-selected
CTCSS/DCS and fills PortAudio's output buffer directly. Inbound rings alone
own source-rate and drift correction. Neither callback performs controller,
configuration, or blocking work; their frame counts are independently bounded.
USBRadioPlus implements the independently paced callback entry points. The
controller product implements local, linked-peer, and telemetry inbound rings
and generational station-host ownership. This does not mark the separate
USBRadioPlus direct-hardware ring topology or shared-clock adapter work complete.

Where the adapter knows capture and playback share a clock and can present
aligned frames, it may invoke receive then transmit in the same callback.
ADR 0027's shared-clock mode retains the local ring as unity-rate pass-through
with no adaptive correction and a target reserve equal only to configured
squelch delay. Unknown clock relationships keep separate asynchronous callbacks
and ring recovery.

One ASL3 compatibility implementation remains over the same shared core after
the ADR 0028 cutover. It owns Asterisk/`f32` PCM conversion and fixed
Asterisk-frame assembly. The audio adapter owns hardware callback I/O; neither
boundary makes either shared radio worker depend on Asterisk frame size or APIs.

ADR 0039 removes USBRadioPlus's native software-repeat and native parrot modes
from ASL3 support. rpt_advanced requires neither mode. This does not
remove the shared native DSP, hardware adapters, or the separate controller
transport; ordinary app_rpt compatibility remains outside those retired modes.

ADR 0028 records the completed replacement of `res_usbradio`
hardware ownership with the shared audio, radio-control, and GPIO adapters.
That extraction preserves compatibility behavior while leaving
`librptadvradio` and standalone operation independent of Asterisk.
Every supported CM119 path uses the PortAudio/ALSA audio adapter; no OSS
fallback remains.

Standalone IAX2 interoperability targets current ASL3 behavior, including
ASL's HTTPS registration mechanism rather than retired IAX registration. NAT
shortcomings beyond ASL3 parity are out of scope. `librptadviax2` is our own
separately versioned IAX2 implementation; it does not depend on Asterisk or
ASL3. The protocol engine serializes and parses IAX2 packets without performing
socket I/O. A separate network adapter owns datagram I/O, and codec adapters
provide codecs through released libraries wherever available. All three remain
outside real-time audio callbacks. Initial autopatch, reverse patch, and paging
use an external IAX or SIP connection.

The standalone service runs under its own non-root account under `systemd` and
is upgraded by Debian packages through `apt`. USBRadioPlus and rpt_advanced
packages use exact matching versions for their lockstep ABI. Radio devices use
stable Linux identities and map one-to-one to nodes; an ambiguous or missing
device fails closed. Logging uses `/var/log` with rotation when resources
permit, or an external logging service otherwise. SSH/Linux accounts remain
separate from REST/WebSocket administrative identities.

Direct service-restart and host-reboot DTMF actions require the invoking
source's current administration grant. Standalone opts into a versioned
Product handoff, consumes at most one admitted intent, and releases its
runtime and provider owners before exiting. systemd owns the restart and
reboot. Its post-stop helper requests reboot only for the dedicated normal
reboot exit status of an opted-in service.

## Consequences

### Shared product extraction (2026-10-09)

The approved extraction places USBRadioPlus's adapter-neutral driver, native
station composition, graph preparation, and hardware-provider lifecycle in
`libusbradioplus_product.so.1`. Its C-compatible `usbradioplus.product1`
descriptor owns opaque handles. The ASL3 module supplies Asterisk channel,
frame, option, and delivery services; standalone calls the native station
operations without supplying Asterisk services. Neither consumer statically
embeds the radio product implementation. Native calls retain the existing
callback topology and introduce no program queue or extra audio conversion.

`librptadv_product.so.2` owns controller configuration parsing and inheritance
once. Product ABI 5 (`rptadv.prod5`) provides synchronous configuration and secrets
inspection and a typed, already-authorized site-control operation. Visitors receive typed resolved records and borrowed UTF-8 spans,
valid only during the call. Standalone copies those records; no Rust parser
layout crosses the boundary. Configuration inspection does not create workers,
open devices, alter mixers, or require Asterisk. Secure secrets-file opening and
mode/owner validation remain host I/O. Secret diagnostics never contain input.

The product rejects old descriptors before invoking their operations. This is
an initial-alpha table revision under ADR 0040, not an additional compatibility
implementation. The existing controller-product SONAME remains 1; its shipped
hosts require the matching package build and exact product ABI 5. The new radio
product has separate runtime and development packages, without Asterisk or
controller dependencies. A module installation may require that runtime, but
installing the standalone service must not require either Asterisk module.

The site operation runs on the existing generation-checked control executor.
It uses shared output, fan, alarm and measurement policy; it does not open
hardware or overload the link-command API. Requested output is not proof of
physical service. Manual inhibit release cannot clear alarm protection or a
hardware interlock. Both hosts must reject an older or incomplete product table
before using it. The ABI change requires rebuilding both hosts with the product;
its device-ownership contract is unchanged. The current host-services ABI 7
adds only the control-warning sink specified by ADR 0017.

The native request preserves the current standalone radio-session settings,
explicit processing graphs, gain scales, and one/two-channel physical routing.
It does not apply USBRadioPlus configuration defaults or start touching hardware
mixers that standalone previously left unchanged. This is an ownership refactor,
not a configuration migration or new processing mode.

The shared-product extraction is implemented and has live standalone acceptance
on node 524950. Dynamic-load, independent-install, reload/rollback, and RF-safe
partial-start tests remain regression requirements; implementation status does
not replace the release quality gate or authorize deployment.

No Asterisk type, lock, callback, or lifecycle rule may enter the shared core.
The Debian packages for rpt_advanced and USBRadioPlus must use exact matching
versions. IAX2 and ASL HTTP-registration support belong to standalone
rpt_advanced; adapter code remains limited to translation at the boundary.
Appliance ingress, OIDC, TLS, WAF, and trusted-proxy policy are defined by
ADR 0006.
