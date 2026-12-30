# Guided initial port setup implementation plan

> Execute as independent console and controller slices, with a fixture or native test for each change and an integrated check before release.

## Goal

Bring a new radio port into receive and transmit service using the [approved setup flow](../specs/2026-12-11-initial-port-setup.md).

## Architecture

The React console sequences the flow using same-origin HAL. The Rust controller and its existing native providers retain ownership of device access, test audio, PTT, settings and activation. Credential authoring and account status reuse the existing port-scoped API. No monitor measurement is an input to any step.

## 1. Optional service screens

- [x] Exercise the optional flow in `test/browser/configuration.spec.js`, including per-service and all-service skipping, account registration, Back without resubmitting, multiport repeat, disabled ports, denied saves, and uncertain or superseded account saves.
- [x] Wire `src/configuration/tasks.jsx` to the exact saved port from existing authoring. `src/configuration/setup-services.jsx` renders the available account steps through the existing schema editor, with write-only credential submission and registration readback for the submitted account.
- [x] Run the isolated browser setup cases, `npm run check`, and `npm test`.
- [ ] Connect this account component to the verified activation step when the commissioning steps are integrated.

## 2. RF DTMF input gain

- [x] Add a native test at the existing RF decoder ingress. The test checks weak-tone boost, loud-tone attenuation, the existing tone-muting behavior, and the unchanged neutral default.
- [x] Add a neutral-default gain to the typed DTMF settings and the public authoring schema. Apply it in the RF detector's input path. The controller switches the gain on configuration activation, and the console keeps the current gain when previewing other receive signaling settings.
- [x] Run the core and native maintenance tests and update both copies of the schema and the console's Fluent mapping. The controller worktree has this slice in `926cd65d1`.

## 3. Interface selection and commissioning ownership

- [ ] Extend controller site inventory only after tracing the provider's capture/playback pairing and control discovery. Exercise a paired adapter, duplicate labels or alias paths, a missing channel, and an interface already claimed through another identifier. Return an exact stable identity and available receive/transmit capabilities.
- [ ] Introduce the smallest controller-advertised commissioning operation that acquires an exclusive unassigned device without enabling normal traffic. Reuse `RadioPreparationApi::prepare_station`, the existing station binding, and the native device owner. Attach an isolated receive tap to that owner. Before advertising test transmit, route keyed demand through the controller's normal transmit protection so cooling and site inhibit can withdraw it throughout the test. Test two competing clients, lease loss, generation replacement, cooling and site inhibit transitions, and uncertain writes. A server deadline bounds each PTT test independently of browser cleanup. Restore temporary level edits on abandonment and keep non-restorable writes for Save.
- [ ] Add the console capability gate and the first two steps under the existing Home port actions. Fixture assertions cover zero, one, multiple, and claimed interfaces, rescan and manual selection, input focus and back navigation, live COS/PTT feedback, and release on navigation. A controller without commissioning retains existing supported port authoring.

## 4. Receive measurement and port settings

- [ ] Expose bounded fresh measurement windows on the existing provider paths. Observe raw ADC rails and de-emphasized noise before the receive gate and limiter; test idle, carrier, and release while varying hardware gain. Keep a manual COS/polarity override and handle input that is already hardware-squelched.
- [ ] Reuse capability-backed port settings for callsign, generated key, simplex/repeater profile, and controllable frequency. Use one CTCSS/DCS mode for the port with independent RX and TX settings. Exercise no tone, DSP CTCSS, external qualification, and DCS.
- [ ] Reuse audio meter conventions for the voice step. Feed controlled voice samples and confirm −23 LUFS, −24 dBFS RMS and −10.5 dBFS peak are reported with an explicit headroom priority. Run the decoder capture sequence through the dedicated RF DTMF gain before command dispatch. Use the existing post-gain CTCSS observation for the agreed 2,400 ±100-code target and test that the configured tone releases after unkey. Add fixture tests for retries and skipped inapplicable steps.

## 5. Transmit references and final activation

- [ ] Add a commissioning reference mode to the existing TX path without changing the legacy tuner reference. Prove 1 kHz at −10.5 dBFS peak at the selected DAC path. Exercise mono and split A/B mapping, program muting, tone-only CTCSS or DCS, and lease expiry. Preserve the calibrated voice DAC level and allow a separate tone DAC slider only for separate outputs.
- [ ] Add the manual signaling sliders, final checks and optional refinement. A service monitor informs the operator's adjustments for the 3.0 kHz voice reference, 0.6 kHz signaling, and best-effort 5 kHz composite target. Browser tests verify controls, results, and that no measurement-entry field exists.
- [ ] Commit radio settings before activating through the controller's existing transaction owner. Where the existing API uses staged writes, keep the port disabled until all required sections are accepted and recover partial success by exact resource and revision readback. Exercise double submit, failed activation, and resumption from an accepted write without creating a second port.
- [ ] Feed the verified port into the optional service screens. Finish will show the observed outcomes and offer Set up another port in multiport mode.

## Release verification

Run the pinned console checks, the isolated browser fixture and accessibility coverage, and the controller's native provider and transaction checks. Test on the supported Debian architectures through the existing release workflow. Confirm real RF behavior with an authorized hardware setup, including no-carrier and voice level, COS/PTT, reference amplitude, signaling on separate and shared outputs, and release on fault. Deploy only through the separately authorized release path.
