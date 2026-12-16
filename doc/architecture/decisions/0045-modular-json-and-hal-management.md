# ADR 0045: Modular JSON configuration and authenticated HAL management

Status: Accepted 2026-11-19; implementation in progress

## Context

The owner approved a modular JSON configuration contract, JSON Patch updates,
HAL discovery and authenticated local management, then authorized implementation
using the updated checklist. The old controller INI parser and Unix maintenance
socket cannot satisfy that contract. The separately released USBRadioPlus
product still needs its public INI configuration format.

## Decision

Use separate JSON resources and sparse built-in/site/port inheritance. Keep
resource UUIDs/local keys/names separate from network identities. Protocol
defaults do not create accounts or sessions; AllStarLink, EchoLink and phone
patch have independent optional instances. Named maps merge recursively,
arrays/scalars replace, and a local mailbox shadows a complete identity.

Preserve ADR 0019's warning/default policy for JSON: log warnings and ignore
unknown keys and unknown/invalid/unsupported setting values. Resolve ignored
fields through inheritance/defaults. Normalize accepted state before canonical
schema validation; malformed JSON, duplicate members and unsafe structural or
lifecycle relationships remain errors when no safe deterministic state exists.
Core returns value-free diagnostics; the host/control owner logs warnings for
recoverable failures and errors for fatal connection/controller failures.

The internal `rptadv-json` foundation owns token-aware JSON syntax decoding,
shared by core configuration and existing host/product input boundaries. It has
no controller policy, native descriptor or host dependency. Preserve actual JSON
wire types when enabling shared Serde features; objects must not become numbers
or strings through library-internal token names. Scope metadata and inheritance
remain in core. No new external ABI or independently deployed provider is added.

The core modular candidate uses an authoritative UUID/key/kind/owner registry
and identified captured bytes. Ordinary missing records mean empty overrides
with retained identity. Site protocol defaults and explicit port instances have
separate presence semantics. All ordinary kinds support site defaults. The
candidate is staging data until domain validation; raw bodies are not public
HAL or accepted runtime settings. Filesystem capture and publication stay with
the host/product control plane.

Site metadata declares whether multiple ports can be configured. Until setup
creates the first port, a single-port site can be empty. Ordinary configuration
writes and working-file reloads cannot remove the configured port or add a
second port while single-port mode remains in effect. Legacy sites with multiple
ports and no declaration retain multiport mode. Removing ports so only one or
none remain persists the legacy mode unless the same working edit supplies an
explicit choice. An explicit single-port choice with multiple ports is invalid. The console exposes the sole port's Radio and
Links editors under Site Settings with their existing resource identities and
permission checks.

Typed protocol profiles normalize sparse public AllStarLink, EchoLink and phone
settings, resolve each port independently and retain value-free source fallback
diagnostics. Shared jitter preserves source histories for later provider limits.
Network accounts remain separate from local port keys/UUIDs; final public
identity projections are inputs to private adoption, not evidence that a stored
credential is usable. Canonical endpoint validation occurs after normalization;
directory arrays enter shared typed settings without delimiter serialization.

The resource-local management patch stage uses maintained RFC 6901/6902
primitives and exact recursive decimal tests. It applies all operations to a
bounded disposable sparse authoring body before inheritance/normalization.
Credential owners receive neutral slots independently of saved private state.
Secret and ancestor reads, and indirect secret destinations, are forbidden;
explicit writes become opaque zeroizing companion edits. Stored credentials
never enter this stage. Shared borrowed JSON validation protects raw private
scalars and decoded member names until the credential handler resolves them.
The host still owns original request buffers, final policy and durable commit.

Product calls the v1 descriptor in `librptadvcontrollerapi.so.1` after
authentication and authorization. The route owner selects the mode and
supplies trusted writable, server-owned and write-only paths separately
from the request. Operation drafts retain their placeholder policy. Only
command authoring can select the existing malformed-admin-array exception.
Core retains the typed policy and result containers. Product validates the
borrowed public span, checks each edit against the ordered policy slots and
copies its token into a zeroizing owner before releasing the provider's
result. Omission, explicit removal and a supplied JSON value remain distinct.
No station, storage or listener authority crosses this boundary. The public
Product descriptor and HTTP contracts remain unchanged.

Core and Product use the same
[route and resource definitions](https://github.com/cpeter1207/librptadvcontrollerapi/tree/a9d5ec43a9fe6959cbc800a2c4f4aebc4d00a667/src/contract)
as the installed API provider. Core uses only the typed inventory. Product
selects the mount, commissioned services and status profile and passes these
public inputs to the provider's `describe` entry point. The entry is appended
to the v1 table. Require alpha2 or later and check the descriptor size before
accessing it. Keep SONAME 1. Registry presence, authorization and controller
effects stay local. Rolling back the controller requires no store migration.

The first filesystem slice captures only an authoritative registered selection.
The existing host-glue crate owns safe bounded reads, a preprovisioned stable
edit lock and content fingerprints; a thin product adapter owns the UUID/kind
path mapping into the core candidate. Readers do not create or repair files.
Rechecks open the current working directory again and preserve external edits.
Fingerprints cover selected paths and absence markers, not an undiscovered tree;
full reload requires a complete allowed-inventory/discovery integration later.

Store accepted resources and private records as immutable objects selected by
one durably committed manifest/state pointer. Keep editable working files
separate and import them only on explicit reload. Validate, save and activate
writes automatically while retaining desired/active/last-known-good distinctions
and inhibited-transmitter management recovery.

The initial immutable installer writes only public object/manifest artifacts in
preprovisioned protected directories, under the existing edit guard. It stages
independent bytes, syncs the file, publishes without replacement and syncs the
parent. Conflicting immutable bytes are preserved; equal retries verify content
and synchronize it. A post-rename durability failure is explicit, not a claim
that storage is unchanged. This primitive does not validate or select accepted
configuration and cannot write state, private, journal or working namespaces.
Directory provisioning and the complete transaction protocol remain separate.

The public-manifest staging codec uses format_version/id/revision/site_uuid/
port_keys/resources and exact-byte SHA-256 references. Empty ordinary bindings
retain identities; metadata and port protocol instances require referenced
objects. A selecting owner supplies the trusted manifest ID, revision and digest.
The protected readback layer never infers accepted state from files it finds.
Private graphs remain explicitly unsupported until their codec exists; unknown
extra members retain the warning policy. Candidate assembly borrows the owned
manifest registry without making raw section bodies runtime-ready.

The first sealed-record primitive uses a four-member format-1 envelope
(format_version/key_id/nonce/ciphertext) and binary, versioned authenticated
context. Store/credential/version UUIDs remain trusted external selection, and
key ID is authenticated routing metadata. Nonce and object version are fresh
per seal. Decryption returns opaque zeroizing bytes, not a validated account.
The systemd key loader has no path/key fallback and accommodates manager-owned
named-ACL delivery. Private graph/payload integration and encrypted file
publication remain separate before credentials can be used at runtime.

The typed private-artifact bridge admits writes only from its encryption
preparation method. It privately derives record/version UUID paths and reuses
the existing immutable engine. A retry borrows the same prepared envelope,
including its original nonce/version. Readback intersects limits, verifies the
ciphertext digest, decodes with trusted external context, loads only the systemd
key and authenticates before returning opaque bytes. Missing keys, corruption
and authentication failures preserve input. This does not establish account
bindings or make a private manifest acceptable to the public-only loader.

The host can explicitly provision a protected empty store and atomically
compare/replace its state selector under the existing edit guard. Product
installs the prepared public objects, verifies the selected graph, stages its
immutable journal and rechecks the complete catalog inventory before switching.
It replays only hash-matched changes and records a clean fingerprint after
full readback. Recovery first proves the visible selector durable before working writes.
Explicit bootstrap can resume only with its expected protected UUID marker.

Explicit initialization of a new store stages the portable site sections from
`/usr/share/rpt-advanced/factory-defaults-v1.json` in that same first
publication. The file belongs to the independent `rpt-advanced-defaults`
package. It is read only during provisioning or defaults-related authoring,
never to replace accepted configuration or govern loaded runtime behavior.
Recovery proves the original seed against the selected immutable manifest and
objects, not against the currently installed catalog. The initial site has
zero ports. Account and equipment bindings come from later configuration.
Accepted installations keep their configuration and existing fallback behavior
through an upgrade.

The optional `configuration.factory_profile` selector on the port collection's
POST applies the selected setup in the port creation transaction. The selector
is consumed before storing port metadata. Selecting Network Hub
(`network-hub`) writes `audio.backend = "network_hub"` to the port's interface
resource independently of the factory catalog. This backend ignores authored or
inherited physical interface bindings while preserving port identity and
ordinary link-service configuration.
The site authoring schema supplies the portable settings as
`x-factory-defaults` for an explicit site reset. Port resets continue to use
site inheritance. Independent new identifiers and courtesies can use a
generic interval or tone. A port override of a site member inherits that
member's settings.
Baseline publication syncs edited regular files and working directories before
declaring clean. Restore can deliberately replace an interrupted journal with
a verified retained graph and an exact observed working fingerprint. Port
order and named membership survive reload, and bounded directory retirement
frees capacity for new ports.
A confirmed on-disk result is historical and never marks a running owner active.
Private shards may be provisioned only for typed prepared records. The
account-binding owner validates the reference-only encrypted index and leaves
against final protocol/mailbox/command identities. Public and private changes
select through one manifest/state pointer. Every production host supplies its
external write-key policy; locked graphs retain public reads and block writes
and activation. Runtime credential handoff remains a separate join.

Format-1 state and journal fields, import grammar and manifest member order
are specified in the linked storage design. Core owns those durable identity
and path rules. A helper and receiver use identical full-inventory capture.
A startup with interrupted activation stays management-only until recovery.

Protected-store backup, restore, reachability collection and re-encryption
belong to the existing product transaction/private owners. Their executable
consumer uses a separately versioned optional dynamic product descriptor; the
existing product table and ordinary radio/HTTP resource schemas remain unchanged.
Read-only backup captures consistent selected immutable bytes under the edit
guard. Writing/deletion additionally requires the separately opened, same-root
exclusive directory WriterLease held for the complete offline session.

The version 1 maintenance descriptor also accepts operation 8 for read-only
restore preflight. The staged selector must match the trusted store UUID.
Verify the graph and required credentials, including the configured write
key, under its edit guard. This check grants no authority to write. Restore
repeats source and destination checks with the destination writer lease.
Inspection, backup and preflight report the desired and last-known-good
revisions from the same captured state as the digest. The descriptor
layout and Product SONAME stay unchanged. Callers using operation 8 need
`librptadv-product3` from 0.1.0~alpha29-1 or later.

The service checks ordinary writer admission against its provisioned store UUID
under the edit guard. A pending or invalid maintenance receipt leaves a fresh
startup read-only with transmit inhibited and releases its attempted writer
lease. Management can also serve reads while an offline writer holds the
directory lease. A competing owner of a verifiably healthy store excludes a
second writer. When a reader holds the edit guard at opening, the lease is
provisional. The first guarded admission check promotes it or releases it on
denial. If the public coordinator cannot inspect at startup, it releases the
unresolved lease. The native service can finish that inspection at its single
scheduled cold-start and releases the ownerless lease if still blocked.
After offline completion, a submitted explicit apply can reacquire the
lease and check admission before writing its operation ledger. The management
worker and native runtime share the admitted lease through stop and drain,
including when native adoption or bookkeeping is uncertain.

The optional bounded format-1 state `retained_recovery` extension persists
explicit physical manifest roots at the same atomic selector commit. Missing
means empty for existing stores; unsafe rows fail closed. Ordinary transactions
preserve roots, but normal startup does not authenticate historical private
graphs. Maintenance does authenticate them before collection/copy/rotation.
Rotation refuses unresolved working edits and any selected publication journal;
it never infers an unrecorded prior private root. After reconciliation it retains
original physical roots and replacement refs while preserving
logical revisions and historical activation; it never claims process adoption.
Old ciphertext and keys remain separately recoverable, and no automatic pruning,
key export, replacement-key fallback or installed-service operation is implied.

Replace the Unix maintenance socket with loopback HTTPS/HAL. Require authorized
mTLS on every backend route, with separate proxy and CLI identities. Expose
GET everywhere, PUT/PATCH on writable resources, and POST/DELETE on creatable
collections. Use RFC 6901/6902 resource-local updates, conditional writes and
write-only encrypted protocol credentials supplied through a separate systemd
credential. ADRs 0006/0016 frontend OIDC policy does not bypass backend mTLS.

The transport component owns bounded TLS/HTTP work and an opaque secret-safe
request body. Its coordinator claim is nonblocking and rechecks current
identity authorization and expiry. Hosts consume coalesced listener faults.
This component is staged independently of HAL routing and runtime adoption.

Account menus use existing durable port operations. Optional link_type on
disconnect_all, pause_permanent_links and resume_permanent_links limits the
operation to the named AllStarLink or EchoLink account protocol. The serialized
owner filters existing peers, retries and configured routes by that protocol.
Scoped disconnect_all drops temporary intent so operators can dial temporary
links again. Requests without link_type keep their port-wide behavior. Account status
reports the protocol's permanent_links_paused flag even when no link is
connected or its provider registration is unavailable. A management
phone_hangup parameter selects one opaque live call or all established calls
on the same port. An omitted parameter retains the unique outgoing-call
behavior.

The status API extends the same mTLS and origin policy to the read-only
`rptadv.status.v1` WebSocket and HAL snapshots. Both use Product's public
observation capture. Snapshot selection and subscription registration share one
publication boundary. Keep ordered state changes and replaceable measurements
in separate bounded lanes. On lost state, close the stream and require a fresh
capture. Retain only bounded reader-bound REST pages. Audio callbacks publish
only bounded observations and never wait for a reader. The CLI reads point-in-time
snapshots through HAL discovery. See the
[status-stream design](../../../docs/superpowers/specs/2026-11-25-controller-status-stream-design.md).

Following [ADR 0011](0011-versioned-functional-components.md), Product links
`librptadvstatus.so.1` for snapshot and stream query parsing, canonical
selectors, negotiated meter rates and the HAL and OpenAPI discovery profiles.
The v1 descriptor and both entry points must be usable before API creation
succeeds. The consumer borrows each JSON document until decoding finishes
and returns it to the provider. Only Product binds UUIDs to station records,
authorizes access, owns continuation pages and observes live state. No
provider operation runs on a media callback. The Product ABI remains unchanged.

Ship the operator client as the separately installable `rpt-advanced-cli`
Debian package. It has no Product or radio-library dependency. Members of
`rpt-advanced-admin` may use the separately provisioned CLI credential. The
standalone service depends on the matching CLI package and uses it for a
synchronous, authenticated `ExecReload`. [ADR 0049](0049-station-reload.md)
replaces only that service invocation's HTTPS dependency with a private
station channel. The operator-facing CLI continues to use mTLS.

Temporary maintenance uses a bounded boot-scoped lease resource bound to
the authenticated TLS connection, actor, port, active revision and runtime
generation. The connection owner supplies its lifetime proof; request
headers cannot create one. Typed operations retain their durable request
identity and carry that exact lease. The physical owner rechecks admission
and clears manual PTT, tone and signaling overrides after cancellation,
expiry, connection loss or owner replacement. A lease never retains a
generation-work guard while awaiting operator input.

Remove controller INI at the coordinated cutover, including reconstructed
processing text, private-secret and static-node INI readers. Preserve external
directory-feed decoding and USBRadioPlus's public INI format. Reuse typed native
fields and extend checked preparation inputs only where needed; never serialize
controller JSON back through provider INI as a hidden compatibility layer.

Standalone and Asterisk prepare a typed station binding before managed radio
adoption. The lease retains that candidate through staging and commit or
rollback. The provider's existing radio update callback completes or continues
the typed commit or rollback while the radio remains owned.

Typed action preparation shares the audited command inventory across macros
and DTMF mappings. It preserves exact parameter text and fixed setting types,
resolves the longest mapping before argument/grant checks, and rejects known
macro cycles. Preparation grants no runtime authority: source, owner, generation
and provider capability admission remain mandatory at execution.

Reuse existing lifecycle/media owners. Preserve connections and local/phone
audio across ordinary link changes; normal jitter/PLC adjustments do not tear
down sessions. Configuration work, diagnostics, storage and HTTP remain outside
audio callbacks. Build/test on the designated node at major milestones without
altering its installed service or live configuration.

A DTMF binding can store `binding_enabled` to switch the mapping off while
retaining its digits and action settings. It defaults to true through
inheritance. An empty command remains disabled. Matching and duplicate-code
checks consider enabled, nonempty codes. Action operands such as `enabled`
continue to describe the selected action.
Optional `binding_name` is display metadata and inherits independently of the
stable mapping key and action operands.

The published schema includes definitions reached by local JSON Pointers to
property and variant subschemas.

A scheduled event can have an editable display `name` separate from its stable
key. `replace_permanent` lists the saved group keys that the event holds while
its window is active. An empty list clears inheritance. Existing single-group
strings still load, and effective reads return a list for configured groups.
Any replacement requires an end boundary. Adjacent windows carry forward
only holds shared by the two occurrences.

## Consequences

The linked design and checklist contain the complete scheduler, action, DTMF,
message, radio and secret-store contract. The first implementation milestone is
a JSON resource-model foundation plus shared wire decoding; it does not cut over configuration storage or management transport.
Provider extensions, API/storage activation and native amd64/arm64 verification
remain tracked implementation work. No obsolete alpha compatibility shim or
new feature is implied by this staging.

- [Design](../../../docs/superpowers/specs/2026-11-18-json-rest-configuration-design.md)
- [Checklist](../../../docs/superpowers/plans/2026-11-19-json-rest-implementation-checklist.md)
- [Baseline and progress](../../../docs/superpowers/plans/2026-11-19-json-rest-implementation-progress.md)

## nginx ingress and console package

The owner selected nginx and an independently installable React console
package on 2026-11-27. The console package depends on nginx and can run on a
separate web host. The controller provides deliberately enabled nginx
configuration assets. Its management service stays loopback-only and
continues to authenticate the trusted proxy by mTLS.

The separate console host uses its own verified TLS forwarding identity to
reach the controller-host nginx ingress. The controller-host nginx remains the
OIDC and browser-policy owner and forwards authenticated subject assertions
to the loopback API. It uses the configured public browser origin for Origin
and CSRF checks and authentication callbacks. This leaves the app, API and
status stream on one browser origin in either deployment. WebRTC signaling
uses that path. The media and data association retains the separate transport
defined by ADR 0046.

## Appliance management clients

The standalone Debian package requires `rpt-advanced-management` from
0.1.0~alpha1-1. That package now owns the standalone store CLI, including
the existing absolute path and argument grammar. It replaces and breaks
earlier file owners. Its dependency on the installed Product descriptor
preserves offline use without a second copy of the transaction engine.
Product retains the maintenance capability, including read-only verification
and the exclusive offline restore protocol. No ABI or SONAME changes.

The separate appliance API accepts `restore_backup` with both a backup UUID
and a destination UUID. The controller accepts neither new restore drafts
nor submissions. Its ledger still validates and returns eligible historical
receipts with their original configuration, without replay. The controller
retains conditional apply, working-tree reload and startup reconciliation.
Asterisk continues to support reload and unload in the running process.
Protected station commands and RF authorization are unchanged.

The dedicated `appliance-management-probe` TLS identity can read only
`GET /api/v1/health/`. Check the pinned identity before delegated browser
or machine authorization. Return live readiness and the active revision from
one observation without inspecting storage or registering user activity.
Readiness requires an active revision, a runtime accepting work, no reload
in progress and no management inhibit. Historical activation alone cannot
establish readiness. The backup worker must match this active revision to
both revisions in the captured selector.

The accounts service checks the management UID on a separate read-only Unix
socket. It binds the appliance's configured issuer and Dex PAM subject to
the current Linux account and its stable UUID. Both global `web_console`
and `system_administration` grants are required. The API checks each request
and the worker rechecks authorization before dispatching a manual operation.
The controller admin socket remains private to its original caller.

## Shared station equipment

Station equipment uses a site-owned device collection and site-owned input,
output, sensor, and fan declarations. A site's alarm runs once. A same-name
port alarm inherits site fields and runs as its own policy instance. The port
view of an unchanged inherited alarm reports the site instance. Existing
port-local equipment in an accepted configuration can still run. New shared
equipment is authored at the site.

The device collection advertises discovered serial, parallel, and GPIO
devices. Configuration records identify the provider and device. General
digital inputs and outputs select a device and pin. A radio retains its
choices for carrier, subaudible signaling, and PTT. A configured line on an
active radio interface or parallel radio bank uses that bank's existing owner and
must fit its unreserved capacity. Other hardware uses one site worker per
physical device. Serial equipment cannot open a second handle to an active
CAT or RF modem device. Linux labels and aliases cannot override ownership.

Each digital input or output can name allowed and denied ports by their exact
registered keys. An empty allow list admits all ports and deny takes
precedence. Site policy can operate its own resources. Port policy, DTMF, and
management commands retain their originating port during authorization.
Denied inputs supply no port reading or trigger. All ports observe the same
requested output and most recently submitted state, with physical readback
reported only when available.

The device owner serializes writes and preserves unrelated bits. The last
successful write determines the shared output. Input reads reuse the shared
snapshot. Reconfiguration keeps the existing generation and safe-state
barriers. The transmit and encoder interlocks keep authority over their
reserved lines. Hardware operations remain off the audio callback.
