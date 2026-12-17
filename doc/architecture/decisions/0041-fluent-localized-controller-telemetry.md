# ADR 0041: Fluent catalogs own built-in RF telemetry

Status: Implemented; accepted 2026-10-02

## Context

Built-in connect/disconnect, status, time, group, and scheduled-warning messages
must be translatable without changing controller policy. Custom event templates
already have operator-defined wording and remain a separate feature.

## Decision

Use Project Fluent FTL catalogs for controller-owned RF text/status, speech, and
Morse forms. Rust callers select a typed message and provide its defined
arguments; they do not embed built-in wording or choose arbitrary catalog IDs.
Ship a complete `en-US` catalog. A node may select a locale, inherited from the
global setting. Optional translations fall back independently per message
attribute to English; malformed or incomplete required English rejects the
candidate configuration generation and leaves the active generation unchanged.

Install packaged catalogs under
`/usr/share/asterisk/rpt_advanced/messages/<locale>.ftl`. Administrator
overrides use `/etc/asterisk/rpt_advanced/messages/<locale>.ftl` and take
precedence over packaged catalogs for the same locale.

Load, validate, and format catalogs on the serialized control plane. Audio
callbacks receive only already-prepared telemetry media; they never access the
filesystem, Fluent bundles, or translation locks. Custom event templates and
non-RF diagnostics retain their existing formatting behavior.

## Consequences

Approved composed-message extension (2026-10-17): configuration may select
catalog IDs and allowlisted value bindings for read-only message macros.
DTMF supplies only a validated configured selector, never a catalog ID or
expression. Shipped English remains the required baseline; administrator and
packaged language catalogs layer above it, with independent attribute fallback.
Partial administrator files can add messages without copying built-in IDs.
Invalid optional attributes warn and use a lower-precedence valid form. The
127-byte limit applies independently to each rendered segment/form, not to the
entire composition. Runtime integration supports message commands, IDs and
release tails with coherent per-attempt site readings. Localized unavailable
forms preserve the rest of the message when a reading is missing or stale.
These extensions have targeted tests; their full hosted gate remains pending.

Each built-in message maintains `.text`, `.tts`, and `.morse` entries in the
catalog and is included in the installed product package. New built-in RF
wording belongs in the English catalog and is covered by its completeness and
formatting tests. Locale errors are reported as configuration warnings when an
English fallback is possible.

Scheduled-link warnings identify the scheduled group or node and distinguish
connecting from disconnecting. A reusable control-plane duration formatter
returns localized text, speech, and Morse forms. It retains all nonzero units
from months through seconds; zero is expressed as zero seconds. Month length
uses the current local Gregorian month, including leap years. Fluent owns unit
plurals and list joining, including commas and the final conjunction. Morse
uses M, W, D, H, M, and S for months, weeks, days, hours, minutes, and seconds.
Only node identities are spelled as digits; duration quantities remain ordinary
numbers. Warning eligibility, deadlines, input-idle policy, and telemetry
serialization are unchanged.
Unit and target fragments retain the catalog's 127-byte per-form bound. Their
joined duration and warning may exceed one fragment; their budgets include the
bounded inputs plus one catalog-sized literal for each join. The existing
streamed telemetry producer handles that composition as one playback request.

## Implementation status — 2026-10-16

The packaged `en-US` catalog, per-node/global locale selection, administrator
overrides, per-attribute English fallback, built-in RF message migration, and
serialized warning delivery are implemented. The native parrot's peak/RMS
report is a typed catalog message with text, speech, and Morse forms; speech
playback uses the resolved per-node voice, speed, and level. The released
DTMF pad test also uses typed catalog messages for its digit report, empty
capture, and overflow notice. Catalog preparation and formatting remain
outside audio callbacks.

The site extension adds localized read-only meter/input reports and composed
alarm messages. Shared snapshots carry measurement quality and age; reports
never substitute zero for unavailable data. Configured IDs, tails and message
commands reuse that composition path rather than a second formatter.

## Versioned language packages

Current Debian consumers require the signed v1 English data package through
`librptadv-product3`. Standalone and Asterisk load canonical language packs
from `/usr/share/rpt-advanced/messages/v1/<tag>.ftl` on the control plane.
An installed English baseline must validate before overlays; a missing v1 file
retains embedded/legacy compatibility for development and unpackaged consumers.
The v1 English package supersedes legacy packaged English, but administrator
overrides retain precedence. Language packages do not restart services.
An existing station keeps its captured catalog sources until its normal
lifecycle reloads them.

The authenticated browser API entry may embed `rpt:message-locales` with a
`locales` array of canonical tags: English plus fully validated v1 packs from
the station's existing source snapshot. This is on-air language discovery,
not the browser UI language or a rewrite of existing configured values.
