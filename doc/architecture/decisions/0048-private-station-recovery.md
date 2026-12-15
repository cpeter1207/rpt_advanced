# ADR 0048: Conditional activation for appliance recovery

Status: Accepted (2026-12-15)

## Context

An offline restore may leave a pending desired revision. The appliance job
worker must be able to activate that exact selection even if an HTTP frontend
is unavailable. [ADR 0047](0047-private-station-probe.md) authorizes only a
live observation. [ADR 0045](0045-modular-json-and-hal-management.md) defines
the existing conditional apply operation, admission rules and durable receipts.

## Decision

The standalone station can separately opt in with
`RPT_ADVANCED_STATION_RECOVERY=1` and its existing
`RUNTIME_DIRECTORY=/run/rpt-advanced` (0700, service umask 0077).
Bind only `/run/rpt-advanced/station-recovery.sock`. Refuse occupied paths.
The station checks the connecting Linux `SO_PEERCRED` UID is 0 before
reading. The client checks the listening station's `rpt-advanced` UID
before negotiation. All local root processes share this trust boundary.
Neither the API service nor a delegated browser user has this authority.
The readiness socket accepts only its original health request.

Use ADR 0047 framing, 1 to 1024 UTF-8 JSON bytes per frame with a four-byte
unsigned big-endian length. Negotiate `{"versions":[1]}` and `{"version":1}`,
then exchange one request and one reply. Reject malformed input, duplicate
or unknown members and unsupported operations by closing the connection.
A dedicated cancellable worker serves one connection at a time, with listen
backlog four and a one-second total deadline. The station writer has a
single admission slot shared with HTTPS and lifecycle reload. Disconnect
and timeout release the socket while accepted work runs to completion.

| Request | Reply |
| --- | --- |
| `{"op":"desired"}` | `{"boot":"<uuid>","revision":"<desired>","etag":"<quoted ETag>","pending":true}` |
| `{"op":"apply","boot":"<uuid>","request":"<uuid>","revision":"<expected>","etag":"<quoted ETag>"}` | `{"state":"completed"}` or another receipt state |
| `{"op":"receipt","boot":"<uuid>","request":"<uuid>"}` | `{"state":"completed"}` or another receipt state |

The client persists the current station boot UUID, a fresh request UUID,
the expected revision and the exact quoted desired ETag before submitting.
Use canonical lowercase UUIDs. The station checks both revision and ETag.
Before a new activation, require a pending selection under the edit guard
and recheck its revision-bound ETag through the existing
`apply_configuration` path. No other action, actor, URL, path, working
edit or credential can be submitted. An identical retry in the same boot
returns the frozen receipt without reactivation while the selection matches.

Use the existing ledger format and retention. The station reserves
`station-recovery.<boot UUID>` for local recovery and refuses that exact
actor at HTTP operation admission. The boot identity belongs to the
station. This keeps the actor readable by older releases. The recovery
reader returns only this actor's apply receipts for the supplied boot.
Historical reads survive station restart. A previous boot's unfinished
admission becomes indeterminate under the normal ledger rules.

Receipt states are `submitted`, `completed`, `rejected` and `indeterminate`.
Errors carry a single `error` field with `busy`, `missing`, `precondition`,
`conflict` or `unavailable`. After a lost reply, query the original receipt.
Retry only an identical request in the same boot after a missing receipt.
Never replay across boots or switch transports on failure. Require live
readiness and the expected active revision from the same active systemd
invocation before reporting success.

## Consequences

No Product ABI, SONAME, public HAL, package dependency, unit default,
CLI or Asterisk lifecycle changes. The existing mTLS workflow remains
available during rollout and rollback. Listener failure leaves station
control, the other private channel and HTTPS running independently.
Offline restore, key handling and final reconciliation stay in the
appliance worker.
