# Voice messaging, recorded announcements, and account permissions

Draft for review. The operator decisions recorded here were confirmed on December 3, 2026. This design extends the JSON/HAL configuration, reverse-patch, scheduled-message, and speech-cache designs.

## Accounts and permissions

Users and API Keys includes account roles, user groups, and mailbox configuration. Each Linux account can own one site-wide mailbox. One mailbox number identifies that inbox on every port and through every access channel. Bind the mailbox and roles to the managed account's stable identity. A recreated Linux account requires a new association. Disabling or removing an account revokes its access immediately and retains its recordings for explicit disposition.

Roles contain grants. A user group can contain multiple roles and multiple users. A user can belong to multiple user groups. Effective permissions are the union of direct roles and roles supplied by the user's groups. Per-port assignments refer to registered port identities and show display names in the console.

| Grant | Authority |
| --- | --- |
| SSH | Sign in to the Linux host using the existing account. |
| Sudo | Full Linux administration. |
| System administration | Delegate system administration and sudo. The provisioned host owner has this grant implicitly. |
| Web console | Sign in to the console. Each administrative, radio, or messaging action also checks its applicable grant. |
| Account administration | Edit eligible accounts, role assignments, mailbox metadata, and reset passwords and PINs. |
| Account lifecycle | Create or remove eligible accounts. Account administration is also required. |
| Site administration | Configure shared site settings. |
| Port management | Add or remove ports. |
| Port configuration | Configure the assigned port. |
| Port link control | Connect and disconnect linked peers on the assigned port. |
| Port listen, PTT, and DTMF | Independently authorize browser listening, transmitting, and sending DTMF on the assigned port. |
| Voice messaging | Use the account's mailbox and send voice messages after mailbox authentication. |
| Announcement management | Record or replace announcements and set intervals within the assigned scope. An entire-site grant covers site announcements and every port. A port grant covers its assigned ports. |

The broker provisions five factory roles with stable IDs and empty assignments.

| Role | Grants |
| --- | --- |
| System Administrator | All grants, including SSH, sudo, and system administration. |
| Site Administrator | All grants except sudo and system administration. |
| Controller Administrator | The Site Administrator grants except account lifecycle. |
| Control Operator | The Controller Administrator grants except port management. |
| User | Web console, own voice messaging, browser listening, push-to-talk, and DTMF. |

The broker checks the actor's effective grants against assigned privileges on both sides of an account or role edit, including the scopes of port grants. An account administrator without lifecycle access can edit and reset credentials for eligible ordinary accounts. Editing a disabled account still checks its assigned privileges. A System Administrator can directly assign a protected grant or use an authorized group to delegate it. Only the provisioned owner's account keeps its implicit owner grants.

The account broker migrates the private roster to version 3 on first access under its roster lock. Existing account-administration roles gain account lifecycle, and existing site-administration roles gain port management. Existing identities, assignments, custom roles, and user groups are preserved. The new role definitions have no members until assigned. The version includes the seed state so a removed unassigned role stays removed. Restore the previous private roster backup when reverting to a broker that expects version 2.

Apply grants at the Linux login and privilege boundaries, the controller's HAL and media-session boundaries, and command dispatch. Recheck authority when a role, account, PIN, port, or session changes. Account administration can reset a PIN and manage mailbox metadata. Message retrieval is available to the authenticated mailbox owner. Keep API keys as separately scoped machine identities. Interactive mailbox authentication requires a user account.

## Account administration API and console

Extend the existing `/access/users/` HAL collection and user members. Advertise Roles and User Groups as sibling collections through HAL links and the generated OpenAPI document. User groups use the established `/access/role-groups/` resource and `role_groups` account property. Follow the established collection and member pattern. `GET` reads each collection or member, `POST` creates a member, and `PUT`, `PATCH`, and `DELETE` operate on members as advertised. Make the console follow advertised links, schemas, and methods. Use opaque references for role, group, user, and port assignments. A user-group member exposes a `users` array of account identifiers. Supplying `users` replaces the membership atomically. Omitting the field from a PUT preserves membership, and an empty array clears it.

Use strong ETags and `If-Match` for edits and deletion. Use RFC 6901 pointers and RFC 6902 operations for PATCH. Apply a user edit as one validated operation, including role assignments, login grants, and mailbox metadata. An omitted password or PIN preserves the current credential. Return credential configuration indicators and use the existing write-only editing path for the actual credential. Keep API key issue and revocation in the existing access collection and retain its one-time token receipt.

In **Settings → Users and API Keys**, present Users, Roles, User Groups, and API Keys as named tables. Put an Add or Create button above each table that supports creation. Put member actions in a keyboard-operable menu in the rightmost column. Use the console's modal editors, Save and Discard actions, and confirmation for removal. Keep the draft and focus usable when a save fails or a revision conflict occurs.

The username identifies the Linux login and stays fixed on an existing account. A separate optional `first_name` holds up to 64 characters and can be cleared. Add and Edit both accept direct role and user group assignments. The user group editor selects roles and group members by name. The user editor selects user groups by name. Both views edit the same stored memberships. Every listed user has an Edit action, including the protected host owner. Apply the caller's existing permissions to edits and retain the protected owner's implicit grants. A provisioned host-owner login remains protected from deletion. Removing the final managed account returns `409 last_account`. Creating an account with a username already present returns `409 account_exists`.

Put the user's mailbox number, callsign, and PIN in the user Add/Edit flow. Use a masked input for PIN setup and changes, with an indicator when a PIN is already configured. Show role, group, and port display names in labelled multi-select controls. Follow the existing Fluent catalog, native button, table navigation, focus restoration, and mobile layout conventions. Announce validation errors and warnings to assistive technology.

## Authentication and access channels

- **RF.** Prompt for mailbox number and PIN before entry unless the active RF session already holds the grant for that mailbox. A port has one RF mailbox session at a time. Tie it to the originating local receiver and current port generation. Keep private-session prompts and audio on the originating transmitter. Capture recording audio from that receiver and keep it out of the site link mix.
- **Phone.** Use the existing reverse-patch number and its mailbox admission rules. Prompt privately for mailbox number and PIN before any caller action, including depositing a message. After authentication, offer the actions authorized for the caller. Keep voicemail and announcement interaction private to that call. Choosing reverse patch attaches the caller to the phone account's configured port with caller audio initially muted. A caller who enters a private voice session from the patch leaves the mix before any prompt or recording begins. An attached caller can enter `*0` followed by the configured command terminator, or wait for command inactivity, to leave the mix and return to the authenticated main menu. The call remains connected, and only that caller hears the menu. The ready tone follows the complete recording prompt. Capture starts after the tone. The DTMF terminator ends capture and opens a private review with Play, Rerecord, Send or Save, and Back. Send or Save publishes the recording once and prompts for the next main-menu choice. Each submenu offers Back to its parent.
- **Console.** Require the Linux-backed web sign-in and the relevant feature grant. The signed-in account opens its own inbox without entering a PIN. Bind the grant to that account, mailbox, and session. RF and phone still use the mailbox PIN. Record and play audio within the console. Validate browser radio grants separately from voicemail and announcements.

Reuse the existing write-only PIN path and sealed hash store. Keep PIN digits and hashes out of responses, telemetry, logs, and recordings. Finish playing authentication and menu prompts before starting input timers. Accepted DTMF barge-in stops the active prompt.

Provide remappable DTMF commands to enter the voice menu and exit immediately. Recognize exit through the existing DTMF termination rules, stop queued and in-progress private playout as soon as the command is decoded, and discard any unfinished recording. On RF, use ordinary transmit and hangtime behavior. The RF-only inactivity timeout starts when prompts finish or a menu action ends and restarts on accepted activity. Phone hangup, web session termination, or grant revocation also ends their respective sessions.

## Messages and unread announcements

An authenticated sender with voice messaging permission selects a destination mailbox and records a message. The first local unkey completes an RF recording. Phone and console provide an explicit recording stop. A completed nonempty recording becomes visible to the destination owner after the file and its inbox record are durably published. Concurrent operations use the same inbox state across all access channels. The console's Messages navigation displays a badge when the signed-in user's own mailbox has unread messages. The voice session collection GET returns its unread count after the signed-in account and voice grant are verified. Inbox contents and playback still require an authenticated mailbox session.

The owner can play, skip, save, and delete messages. A completed playback marks the message read. Interrupted playback and Skip leave an unread message unread. **Save** moves it to the Saved list and exempts it from automatic expiry. Keep messages until deleted unless expiry is enabled. Bound recording length and stored bytes, and report a full mailbox to the sender before discarding any existing content.

Announce “{callsign} has {count} new messages” with localized singular and plural forms, using the current unread count. Allow designated announcement ports per mailbox, with all ports as the default. A site interval supplies the default for every mailbox. A port can override the interval for all mailboxes it announces or disable those notices. Use existing telemetry timing and politeness. Refresh the count at playout, and retire pending notices when no unread messages remain.

## Recorded periodic announcements

Use the existing Periodic Announcements resources and scheduler. Authorized users can record or replace the audio and set a positive repeat interval through the voice menu over RF or phone, or through the console editor. RF acts on the originating port and completes recording on the first local unkey. Phone acts on its configured port and records privately. The console can edit the site or a selected port when the user's grant covers that scope.

Check the announcement grant before accepting a recording or a timing change. Publish a replacement recording and its metadata together so the prior announcement remains usable until the replacement is ready. Use the usual scheduler, playback, and enabled-state rules once the recording is published.

The console records up to 45 seconds of mono audio at 48 kHz with automatic gain, echo cancellation, and noise suppression disabled. Upload PCM through the announcement endpoint's advertised `pcm_s16le_48000` field and encode it to mono Opus at capture rate. Retain `pcm_s16le_8000` for existing clients. Recorded audio uses unity gain through file preparation and enters the port's configured transmit processing chain.

## Audio files and storage

Store voicemail, recorded announcements, and persistent speech-cache entries as standard mono Ogg Opus files ending in `.opus`. Use capped variable bitrate with a target bitrate and an explicit maximum encoded packet size for the selected frame duration. Test the packet ceiling independently of Ogg framing overhead. Reuse the project Opus codec boundary and give stored audio its own encoder settings. [Ogg Opus specification](https://www.rfc-editor.org/rfc/rfc7845.html) · [Opus encoder controls](https://www.opus-codec.org/docs/opus_api-1.3.1/group__opus__encoderctls.html)

Keep durable recordings in controller-owned storage with authenticated, scope-checked access. Separate their retention and quotas from the regenerable speech cache. Publish only complete recordings. Encoder, decoder, and filesystem work run outside audio callbacks. The controller can keep decoded speech in its in-memory cache while persisting reusable entries in Opus and applying the existing cache warming and expiry rules.

## Node 524950 cutover

During deployment of the new feature, manually associate existing mailbox **2742** with Linux account **asl3** on node **524950**. Preserve the mailbox number and PIN. Use the existing guarded configuration transaction to publish the association and confirm reverse-patch authentication. If the existing declaration is port-owned, move its registry binding to the site and re-seal the existing PIN hash for the site owner inside that transaction. Keep the previous configuration and credential versions available for rollback.

## Cutover procedure

Keep the currently accepted configuration, sealed credentials, Linux account policy, and the service build available for rollback. Verify the selected revision, then handle each service during its approved cutover window.

- On both nodes, the new controller builds and validates the radio-interface migration on its preflight path. Its first clean startup uses the ordinary guarded writer to publish the changed physical selectors. The accepted configuration uses `radio_interface` for the audio backend and `radio_interface_gpio` for GPIO signaling and equipment sources.
- On 524950, mailbox 2742 is currently owned by a port. Start the cutover with `RPT_ADVANCED_CUTOVER_524950_MAILBOX_2742` set to the exact provisioned store UUID in a temporary systemd service drop-in. The guarded startup transaction moves the same mailbox ID to the site, binds it to the enrolled `asl3` account ID, and re-seals the current validated PIN hash to the new owner. Remove the drop-in after confirming the new configuration and testing the old PIN. Leave it unset on 524951.
- Compare updated effective interface, COS, and PTT settings to the pre-cutover readback. Verify physical pin and device assignments, credential configuration indicators, and the local service state before RF testing. Restore the pre-cutover selection before starting an earlier controller build during rollback.
- On 524951, set the SA818 port’s TX Settle to at least 750 ms at cutover. The current port inherits 500 ms. Verify the first audio after a fresh key-up and a short transmission through the buffered playout path.
- Optional retention belongs to the standalone service provisioning object. Set `voice_messaging.retention_days` to a positive number of days to expire unsaved recordings. Leave it unset or at zero to keep recordings until deleted.

## Acceptance

- Verify authenticated deposit, full playback, skip, save, delete, and exit on RF, phone, and console against the same mailbox.
- Verify unauthenticated callers cannot deposit or enter any action. Check that simultaneous calls hear only their own private prompts and audio until each chooses its authorized mode.
- Verify a real local unkey completes an RF recording, while unrelated unkeys cannot complete it. Check RF-only inactivity, prompt barge-in, and ordinary half-duplex hangtime.
- Verify unread notices follow port selection and inherited intervals, use the latest count, and stop at zero.
- Verify entire-site and per-port announcement grants on all three channels, including denied actions and interruption before publication.
- Verify direct REST, media, DTMF, SSH, and sudo access against the role matrix, including revocation while active. Verify API keys stay within their existing scopes.
- Verify HAL discovery, advertised methods and schemas, PATCH and stale ETags, plus keyboard and screen-reader use of the user, role, role-group, and API key tables and dialogs.
- Verify playable Ogg Opus files, packet caps, interrupted writes, full storage, saved-message retention, and speech-cache rebuilds. Verify the one-time mailbox association on 524950 when the feature is deployed.
