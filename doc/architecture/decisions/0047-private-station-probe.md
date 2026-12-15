# ADR 0047: Private station readiness and revision

Status: Accepted (2026-12-15)

## Context

The appliance job and recovery workers must verify the running station's
adopted revision after restart. A separate HTTP frontend could be down or
restarting during that check. [ADR 0045](0045-modular-json-and-hal-management.md)
defines the current mTLS identity and minimal health projection. A station
connection must preserve those semantics without granting another writer.

## Decision

The standalone systemd service can opt in with
`RPT_ADVANCED_STATION_PROBE=1`. Require the unit's existing
`RUNTIME_DIRECTORY=/run/rpt-advanced` (mode 0700, service umask 0077).
Bind only `/run/rpt-advanced/station-probe.sock` as a Unix stream. Refuse
occupied paths. Keep this opt-in out of the shipped unit and the Asterisk
composition. No certificate, URL, key or socket location comes from the peer.

Check Linux `SO_PEERCRED` before parsing any input. Only UID 0 is authorized
on this socket. The trusted principals are the root job and recovery workers.
The kernel authenticates the UID and does not distinguish individual root
processes. The client must verify the station's `rpt-advanced` UID before
negotiation. Neither the API user nor a browser principal may delegate this
access. Additional service identities and operations need separate admission.

Every frame starts with a four-byte unsigned big-endian byte count followed
by 1 through 1024 bytes of UTF-8 JSON. Each payload is one object. Use one
connection per observation under a single one-second deadline after accept.

1. Client sends `{"versions":[1]}` with its supported unsigned 32-bit versions.
2. Station selects version 1 if offered and sends `{"version":1}`.
3. Client sends `{"op":"health"}`.
4. Station sends `{"ready":true,"active_revision":"<uuid>"}` and closes.

Reject unknown or duplicate fields, incompatible versions, invalid lengths,
incomplete exchanges and any other request by closing without a result.
There is no operation dispatch, credential handling or user activity update.
The station returns a boolean and the actually adopted revision or JSON null
from one live observation. Readiness requires a revision, open admission, no
reload and no management inhibit. An inhibited station can still report its
previous revision. If the publication lock is busy, close without a result.
Historical receipts and desired state cannot establish live adoption.

The client checks the same active systemd invocation before and after the
exchange and compares the revision with the expected operation result.
A lost connection or changed invocation gives no success evidence. Once a
client explicitly selects this transport, authentication or negotiation
failure must not cause a retry over a different transport. Conditional apply
after restore remains a separate authorized operation.

## Consequences

A dedicated I/O worker handles one connection at a time with listen backlog
four. Shutdown cancels any pending exchange and drains the worker through
the station's existing job barrier. Listener failure leaves the station and
HTTPS operating. No socket work enters the control executor or audio callback.
The listener owns neither the store nor a generation lease. Reuse framing
and peer checks for later channels while keeping their authorization and
resource limits separate.

This step changes no Product ABI, SONAME, package dependency, public HAL
representation, reload command or consumer default. The existing mTLS probe
and synchronous CLI reload stay available. Moving the HTTP frontend,
conditional apply and status streaming requires separately tested changes.
