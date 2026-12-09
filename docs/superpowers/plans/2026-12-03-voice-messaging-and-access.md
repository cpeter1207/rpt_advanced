# Voice messaging and account permissions implementation plan

Read the [approved design](../specs/2026-12-03-voice-messaging-and-access-design.md), the applicable repository rules, and the affected configuration, account, reverse-patch, scheduled-message, and media decisions before editing each area. Work in the existing controller and console checkouts.

## Account ownership and grants

- [x] Verify independent role grants and additive role groups against table-driven authorization fixtures, including protected-owner administration and exact port scopes.
- [x] Extend the existing Linux account helper and PAM composition for separate SSH, sudo, and browser grants. Revoke effective permissions when an account is removed, disabled, or replaced.
- [ ] Extend the `/access/users/` resource and advertise roles and role groups in HAL and OpenAPI. Check RFC 6902 edits, strong edit preconditions, omitted credential preservation, and safe account-role changes.
- [x] Bind a site mailbox to a stable managed account identity through the normal configuration and credential owners. Preserve the PIN on metadata edits and reject ambiguous ownership.
- [ ] Enforce each grant at configuration, link, WebRTC, DTMF, login, and account-management boundaries. Test independent listen, PTT, and DTMF grants and live revocation. Preserve the separate API-key boundary.

## Recorded audio and inbox

- [x] Test capped mono Ogg Opus encoding, exact decoded length, and bounded malformed-file handling. Share its encoder and decoder across recordings and the speech disk cache using independent stored-audio settings.
- [x] Test durable mailbox publication and concurrent operations in an isolated store. Add play completion, save, skip, delete, unread counts, saved expiry exemptions, and full-storage behavior.
- [x] Convert persistent speech-cache files to Opus and verify existing cache identities, corruption handling, and eviction with audio decoding outside real-time callbacks.

## Runtime and management

- [x] Put phone authentication and private mode selection before attachment. Exercise invalid PIN, authenticated deposits, source isolation, initially muted reverse patch, and switching back to private mode.
- [x] Use remappable DTMF entry and exit, private source-bound session state, bounded capture, the first RF unkey, prompt completion and barge-in, RF-only inactivity, and normal transmitter hangtime.
- [ ] Play and manage the same inbox from RF, phone, and browser. Check ownership and the current session grant at every operation. Distinguish completed playback from interrupted playback and download.
- [ ] Reuse existing periodic-announcement preparation and publication. Test recordings and interval edits through all three channels under site and port announcement grants.
- [x] Schedule localized unread notices from live inbox counts, permit selected ports, resolve site/port intervals, and cancel queued notices when the count reaches zero.

## Console and verification

- [x] Extend Settings → Users and API Keys using the existing named tables, action menus, and modal editor. Add role/group forms and an account mailbox/PIN editor with read-only configured indicators.
- [x] Provide authenticated inbox, recording and playback controls, and recording in Periodic Announcements. Preserve labelled controls, keyboard focus, responsive layout, and Fluent integration.
- [ ] Exercise HTTP preconditions, permission failures, authentication revocation, and server/console contract with current fixtures. Run native controller tests and the affected browser checks.
- [ ] Prepare and verify the one-time 524950 mailbox association in an isolated accepted configuration fixture. Perform the live association when deploying the completed feature with rollout authorization.
