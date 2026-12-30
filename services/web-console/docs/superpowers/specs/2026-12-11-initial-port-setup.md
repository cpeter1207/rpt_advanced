# Guided initial port setup

Help an operator configure and verify a working radio port from the console. The flow covers the interface, receive and transmit paths, decoder calibration, and optional network accounts. Keep advanced settings in the existing Settings screens.

## Architecture

The React console sequences the screens and holds the draft. The controller owns hardware discovery, session and transmit lifetimes, measurements, validation, configuration, and activation. It advertises its capabilities through the existing HAL. Reuse the controller's hardware owner, tuning lease, status, and settings paths where they provide the necessary semantics. Add commissioning-specific operations only for gaps in those paths. This keeps hardware and RF lifecycle enforcement in the controller with no second implementation of screen order there.

Use one bounded commissioning session tied to a browser session, an operator, an exact physical interface, and a current controller generation. Discovery can read hardware identities without opening streams. Acquiring the interface for a test uses the existing exclusive native device owner and rejects devices already claimed, including by another tab. The controller inhibits ordinary repeat, network playback, and RF command dispatch while bringing up the test port. It releases PTT when the test stops, the session is left, the lease expires, or the controller generation changes. A server-side deadline bounds PTT even when a browser fails to send its stop request. Navigation requests stop and checks any available release feedback. The controller restores temporary mixer, signaling, and radio settings on abandonment. Durable hardware writes belong to Save where a temporary change cannot be restored.

The current public port resource can save disabled metadata and apply sections individually. Existing maintenance operates on an active native port. Reuse that owner with an explicit commissioning mode that allows the testing operations without putting the port into ordinary repeat service. Where durable settings are staged through existing section writes, enable the port only after all required sections are accepted. Use the port's exact key, controller resource ID, and accepted revision or receipt to reconcile ambiguous writes before retrying. Back from a service step refers to the same saved port. Capability discovery gates the radio wizard, so consoles talking to earlier controllers can still use port authoring. Start with the existing authoring and account paths, which already work with an isolated controller fixture.

## Screen flow

### 1. Port setup

Offer Single port and Multiple ports from Home for a new site. With exactly one compatible unassigned interface, select Single port and go directly to the interface step. An existing multiport site keeps its site mode when adding a port. With no discovered choice, offer Check again and manual device selection. Multiple ports runs the wizard once per radio and lets the operator decide when to finish.

### 2. Choose and test a radio interface

Use controller-provided capture, playback, and control capability evidence. Show unassigned compatible interfaces by friendly name and disambiguate identical names with a serial number or USB location. Hide interfaces held by other ports and have the controller enforce the same ownership at acquisition. Where a supported adapter cannot be detected automatically, allow explicit selection of compatible audio endpoints and control bindings.

Provide live COS, receive audio, DSP squelch, and PTT indicators. Keep software PTT demand and physical PTT feedback distinct. If needed, ask the operator to open and close the receiver squelch, use the observed transitions to suggest the COS input and active polarity, then provide an override. Reuse existing device settings for compatible COS and PTT source/polarity controls.

Start unsquelched noise calibration automatically. Use ungated samples at the ADC to check for PCM rails. Adjust hardware capture gain when available, retest it, and prompt for a radio/interface level adjustment if the operator needs to correct clipping manually. Ask the operator to open and then restore the radio's squelch only when needed to expose receiver noise or identify COS. For DSP squelch, verify closed with idle noise, open on a carrier, and closed after release. A reliable pass selects DSP squelch and de-emphasis. Check the de-emphasized noise peak before the receive gate and limiter. Keep it below 0 dBFS. On an inconclusive DSP test, default de-emphasis off and offer the applicable external receive qualifier and manual audio type override.

Allow a timed PTT and transmit test that sends a 1 kHz sine at −10.5 dBFS peak at the selected physical DAC's digital input. Route an isolated reference after stages that could otherwise change the specified amplitude, including A/B mapping. Preserve the existing tuner reference. The operator adjusts the voice DAC output until a service monitor reads 3.0 kHz deviation. With another receiver, the operator can confirm PTT and the tone by reception. Instrument readings stay with the operator throughout the wizard. Back and Next stop the test.

### 3. Configure the port

Ask for the callsign and editable display name. Generate a unique internal key for a new port. Offer simplex or full-duplex repeater using advertised profiles and carry forward the interface results. Offer programming of frequency only through capabilities advertised by the selected radio. For manually programmed radios, prompt the operator to check the radio itself.

Use one tone family for the port, chosen from None, CTCSS, or DCS. Receive and transmit can enable that family independently with their own frequency or code and polarity. When receive CTCSS is selected, successful automatic DSP squelch makes DSP CTCSS the default if supported. External signaling remains selectable on capable hardware.

### 4. Receive voice calibration

Ask the operator to key a test radio, speak normally, and release PTT when prompted. The test radio must have CTCSS and DCS off for this sample. Observe voice before receive tone qualification can discard it. Adjust the voice gain toward −23 LUFS integrated loudness, −24 dBFS RMS, and −10.5 dBFS peak. One gain cannot correct arbitrary voice crest factor. Preserve peak headroom when trading off the objectives and show the actual readings. Give the operator Retry.

### 5. DTMF calibration

Ask the operator to key a dead carrier, send 1, A, D, and * with pauses, and release PTT. Try decoder gains against the same bounded measurement where practical. Choose a gain with headroom that reliably decodes the complete sequence in order. Show the decoded keys and offer Retry and optional full keypad verification. An incomplete test remains Needs verification. The controller applies the gain only before RF DTMF detection and intercepts test digits before command dispatch. A neutral gain preserves existing ports and other DTMF sources.

### 6. Receive CTCSS calibration

Show this step only for DSP CTCSS receive. Prompt for a dead carrier with the configured tone while the operator holds PTT. Adjust the decoder input gain to the existing tuner target, 2,400 ±100 PCM codes measured after that gain, and verify stable decode followed by release when the carrier ends. Reuse the provider's CTCSS level. Offer Retry and show Needs verification if the test cannot complete. External CTCSS and DCS need no DSP CTCSS gain test.

### 7. Set transmit CTCSS or DCS level

Show this step only for transmit signaling. Key with the chosen tone or code and suppress program audio for the test. Offer a level slider for the selected encoder. If the tone has its own DAC output, also offer a DAC level slider for that output. Tell the operator to set 0.6 kHz deviation with a service monitor, or to select the lowest level a monitoring radio reliably detects on key-up. Next unkeys and retains the chosen settings. For external generation, the radio or encoder supplies the corresponding adjustment where available.

### 8. Verify and save the port

Check receive open, actual audio, and close with the configured live signal. Allow a controlled transmit check using a monitoring radio. The calibrated DSP levels and available limiter should reserve headroom for signaling as part of the best-effort 5 kHz composite deviation target. A service monitor is the operator's reference for actual RF deviation. Display digital audio levels and what was verified. Allow manual refinements here after the automatic passes and flag the checks affected by changes.

Save port applies the draft through controller validation and reports saved and active outcomes separately. A successful activation reaches the optional account steps. A failed activation keeps the draft and offers a retry or readback. No part of setup requires a service monitor value to be typed into the console.

### 9–11. Optional services

After the port is saved and active, offer writable AllStarLink, EchoLink, and PhonePatch accounts in that order. Back returns to the previous step, Next saves that service for this port, Skip advances without creating it, and Skip remaining services finishes the port. Passwords are write-only through the existing controller settings API. Never resubmit an accepted account on Back or after an uncertain response without checking its identity. Respect existing account ownership and service capability restrictions on this port.

- **AllStarLink.** Ask for node number, editable callsign prefilled from the port, and the node password from the AllStarLink Portal.
- **EchoLink.** Ask for validated account callsign, node number, and password. Preserve the account callsign including its link or repeater suffix.
- **PhonePatch.** Ask for the provider server, username, and password. Offer the advertised protocols and editable protocol port default.

Show authorized live registration status on completion where the controller reports it. The operator can finish the radio port with any combination of services skipped. In multiport mode, offer Set up another port and Finish after optional setup.

## Acceptance

Test with the isolated controller fixture for zero, one, multiple, and claimed interfaces, keyboard navigation and focus, each toggle and conditional step, and recoverable failure or readback after writes. Check forced unkey and restoration on timeout, back navigation, disconnect, and generation change. Measure audio with instrumented samples at the actual input and output stages. Verify optional steps against zero and partial capabilities, per-service and all-service skips, distinct port ownership, and credential redaction. Qualify the one-port and multiport flow against hardware before concluding RF verification is complete.
