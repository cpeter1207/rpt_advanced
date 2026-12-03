# Controller Speech Implementation Plan

> Use test-driven development and verify each component before integrating. Review the current design, ADRs, wishlist, code, and agent rules before each item.

The controller owns speech fragments, cached PCM, scheduled validity, and playout. Speech adapters own voice sessions and pronunciation. The station keeps its existing file and Morse paths and the speech provider keeps its published descriptor.

- [x] Verify Fluent date and time formatting, localized clock-part order, English boundary examples, and preservation of display and Morse.
- [x] Implement controller PCM caching shared by idle prewarm and foreground speech. Store trimmed source audio with normalized voice and speed identity, expire scheduled entries at their validity deadline, and restore context-dependent pauses at playout.
- [x] Schedule immediate static warming on activation and accepted saves. Warm predictable clock and event fragments during the minute before their validity, refresh values for held speech, and discard expired scheduled values.
- [x] Keep a bounded time to first audio for due station IDs and use the existing Morse route on expiry or RF interruption.
- [x] Integrate resident Sherpa session, adapter pronunciation, voice migration, and Amy Low fallback. Keep the controller available after a model load error.
- [x] Normalize legacy numeric speed to slow, medium, or fast and update the schema and console controls.
- [x] Run targeted regressions, native build checks, and off-air activation tests. Verify packages independently of the two running nodes.

## Restart and delayed playout

The first tier keeps trimmed source PCM in RAM. The service's state directory contains a bounded second tier for configured speech. A lookup can restore a valid clip into RAM after restarting. The idle warmer writes missing configured clips once and validates the model and speech engine identity. Scheduled values such as current time and countdowns stay in RAM through their validity windows. Live responses do not write to the cache.

- [x] Verify complete speech preparation before first audio. Preserve intentional spacing and the existing station ID fallback.
- [x] Verify persisted PCM across cache restart, reuse by voice and speed, corrupt record recovery, and memory-only transient entries.
- [x] Verify configured message and variable warming across active voices and speeds.
- [x] Verify that an unsolicited message with pending audio has no transmit demand.
- [x] Verify that an operator command with a delayed RF response retains its transmit request and plays the working cue on the originating port. Cover pending synthesis, network or device work, success, failure, cancellation, and transmit inhibit.
