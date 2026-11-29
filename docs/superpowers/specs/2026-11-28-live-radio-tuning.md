# Live radio tuning

A port's audio and signaling editors show the measurements and indicators
that correspond to their settings. Editing a supported value temporarily
applies it to the selected radio so the operator can see the effect through
the existing status feed. Save accepts it through the normal configuration
transaction. Discard returns the radio to its saved effective settings. Reset
to Defaults temporarily applies the same inherited or built-in values the
existing editor would save when overrides are removed.

## Controller contract

Advertise a tuning preview through HAL on port settings that have a reversible
native update. Use the current authenticated browser principal and same-origin
write policy. Reuse the operation resource's client-generated opaque identity
pattern to identify a preview so two tabs for the same principal cannot
accidentally share their changes. A port has one active preview at a time.
The preview is bound to the saved settings reference and the active physical
owner. Site defaults continue to use the ordinary configuration editor.

The preview resource supports GET for the current state, PUT for a replacement
draft, JSON Patch for a partial change, and DELETE for Discard. A creation
uses `If-None-Match: *` with a body containing `base_etag` (the saved
resource's validator) and `configuration` (the proposed configuration
object). Changes to an existing preview use its own strong validator in
`If-Match`. An acknowledged representation reports the normalized settings,
phase, and 60-second lease lifetime. The configured
resource continues to expose its saved representation during a preview. Report
rejections using existing problem responses with value-free diagnostics.
A renewable preview expires when its browser disappears. A normal Save or
external update coordinates with preview restoration before proceeding.
Stopping or restarting the controller ends the preview. Never use a preview
as the saved or last-known-good configuration.

Resolve the candidate using the existing authoring, inheritance, and profile
validation code. Prepare only the affected station. Use the same-radio staged
binding path and wait for the read and write owners to acknowledge the updated
binding. Finish each native transaction promptly so a longer-lived browser
preview leaves no pending station transaction blocking ordinary radio work.
Keep the saved and current effective bindings available to the preview owner.
Discard, expiry, and superseding durable changes restore the saved binding
through the same acknowledgement path. Reject a preview that needs a device
handoff. Use the existing inhibit and error handling when native state cannot
be confirmed.

Audio and signaling preview each use the station's normal processing path.
For ordinary USB COS, the inverse selector must remain validity-aware and
belong to the reversible processing configuration. Device, serial-line and
pin plan changes still use the existing handoff protocol.

## Measurements and interface

Use the existing scoped status subscription. Audio editors show RMS, Peak,
and clipping at the relevant input and output. Signal editors show the decoded
or physical state next to its settings. Keep the indicator's textual state
available for screen-reader table navigation. A provider tap that has no
measurement remains unavailable. For meaningful transmit tuning, expose a
real output measurement after the radio DSP. The programme mix is the input
to that processor. Report the provider's latest-block peak and RMS as
physical audio status with their sampling time and freshness, rather than
describing them as a peak hold or as LUFS measurements.

Coalesce edits while a user drags a slider and keep an invalid or unsupported
draft available for correction. Suppress stale request replies after the
operator changes scope. Use the existing single Save, Discard, and Reset
controls. Routine live changes stay quiet. Announce warnings or errors and
keep the user on the current editor.

## Implementation checks

Review the relevant JSON/REST, status stream and adapter designs, ADRs,
wishlist, current code and tests, and agent rules before each item.

- [ ] Verify that the station applies and reverses a same-radio tuning plan
  while ordinary RX, TX and media callbacks continue.
- [ ] Verify a known DSP adjustment and USB COS polarity with the actual
  provider callback. Cover cold, unavailable, stale and live input.
- [ ] Connect the volatile preview resource to the existing authoring and
  station update paths. Verify conflicting tabs, stale validators, expiry,
  failed restoration, concurrent Save and unchanged durable files during edits.
- [ ] Add or map the actual native audio boundaries for tuning. Verify input
  and output levels change at the expected point in the DSP chain.
- [ ] Connect the browser draft to the advertised preview. Verify a live
  adjustment, Reset, Discard and one ordinary Save in the fixture and on the
  isolated native controller. Verify that changing editors leaves no preview
  running and that status remains on the selected port.
