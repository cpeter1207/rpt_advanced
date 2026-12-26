# ADR 0041: Fluent catalogs own built-in RF telemetry

Status: Accepted 2026-10-02, updated 2026-12-16 for the shared renderer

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

Standalone uses the catalog and projection v1 tables in `librptadvmedia.so.1`
from `librptadvmedia1` and `librptadvmedia-dev` version `0.1.0~alpha2-1`
or later. Core checks each table's size, version, capability and required
operations before use. The provider captures the installed files once,
validates each new catalog, resolves Fluent references and supplies rendered
forms and static speech cues. The controller retains configuration inheritance,
authority over source identities and live values, and playback scheduling.
The provider accepts only the selected generation's compiled fragments.
The four compound built-ins keep their existing input-dependent budgets.
No provider calls run on an audio callback.

The Rust-only `NativePattern::dependencies`, `NativeReference` and
`PatternDependencies` helpers now live with the linker in the media library.
Core uses opaque patterns and copies borrowed composition parts during
their visit. Public controller C interfaces, CLI arguments, locale selection
and the catalog file format remain unchanged.

Standalone uses the versioned directory
`/usr/share/rpt-advanced/messages/v1/`. The `rpt-advanced-lang-en-us` package
owns `en-US.ftl`. It ships only the catalog and Debian documentation, with
`Architecture: all` and `Multi-Arch: foreign`. The shared Product runtime
requires version `>= 1.0.0-1` and `<< 2~`. The controller ships no catalog
bytes in its runtime packages or binaries.

Capture installed files once at Standalone startup. Validate packaged
English independently before applying overrides.
A missing, unreadable, malformed or incomplete baseline returns
`CatalogError::InvalidEnglish` and prevents adoption even if an administrator
file contains every required form. Product logs the required package name
without recording any file contents and returns its existing unavailable
fault. A live generation retains its original
sources through package upgrades and downgrades. A configuration reload
uses those same sources. Activate new data on the next Standalone start.

For each locale, overlay `/etc/asterisk/rpt_advanced/messages/<locale>.ftl`
and then `/etc/rpt_advanced/messages/<locale>.ftl` above its packaged forms.
Retain site and port inheritance. Optional locale failures fall back by
attribute. The v1 contract includes the required IDs, typed arguments,
three forms and rendering bounds. Wording-only updates use the supported
prebuilt consumers. Add each future locale as a separate data package with
a canonical locale filename. A new required message raises the minimum
compatible package version. An incompatible contract needs a new versioned
directory and a coordinated consumer release.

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
catalog in the required language package. New built-in RF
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
