# ADR 0049: Synchronous standalone service reload

Status: Accepted (2026-12-15)

## Context

The standalone service must reload registered working files and report
actual adoption even while the HTTP frontend is down. The existing host
reload path captures the desired ETag and working fingerprint, validates
the selection and owns its durable operation through final confirmation.
The service needs a direct way to invoke that path and reconcile a lost
reply. [ADR 0001](0001-reload-without-asterisk-restart.md) and
[ADR 0026](0026-generational-real-time-runtime-lifecycle.md) still govern
publication, rollback and retirement.

## Decision

The standalone systemd unit sets `RPT_ADVANCED_STATION_RELOAD=1` and
uses `ExecReload=/usr/bin/rpt-advanced-cli station-reload`. Run both
processes as the existing dedicated service user. Bind a Unix stream at
`/run/rpt-advanced/station-reload.sock` only under the service's private
runtime directory (mode 0700 and umask 0077). Refuse occupied paths.
The station verifies the peer's Linux `SO_PEERCRED` UID equals its own
effective UID. The client verifies the same UID and the exact systemd
`MAINPID` on each connection before negotiation. This trusts processes
sharing the station account. Keep a separate HTTP frontend on its own
account. Browser identity, API credentials and request fields cannot
grant service reload authority.

Use the [ADR 0047](0047-private-station-probe.md) version 1 framing,
1024-byte bound, separate listener, backlog four and one-second station
exchange deadline. The internal `rptadv-station-ipc` crate shares
credential checks and framing without a Product dependency in the CLI.
Reject malformed, duplicate and unknown fields. Only these messages
are valid on this socket.

| Request | Result |
| --- | --- |
| `{"op":"boot"}` | `{"boot":"<station boot UUID>"}` |
| `{"op":"reload","boot":"<uuid>","request":"<uuid>"}` | `{"state":"completed"}` or another receipt state |
| `{"op":"receipt","boot":"<uuid>","request":"<uuid>"}` | The identified lifecycle reload's state |

Use the receipt states and error codes from
[ADR 0048](0048-private-station-recovery.md). Keep both root-only sockets
separate. The reload client generates one random request UUID, writes the
boot and request IDs to the service journal, and submits exactly once.
After a transport failure, read only that receipt. Waiting for a submitted
operation uses the CLI's existing 30-second deadline. Only a completed
receipt is success. A missing, rejected or indeterminate result fails the
unit reload. Do not retry the write or fall back to another transport.

Use the existing exclusive admission slot, service-owned working-file
selection, `@host-lifecycle` actor and operation ledger. The station
continues completion after a client disconnect. Refuse a reload for an
older boot. Look up an existing request before capturing a new fingerprint
because the first reload may itself have changed that fingerprint. Only
lifecycle reload receipts can be read here, including retained prior boots.

## Consequences

This supersedes the HTTPS transport for the standalone service invocation
in [ADR 0045](0045-modular-json-and-hal-management.md). Preserve the
operator's mTLS `reload` command, server and store credentials, Asterisk
reload and the existing Product ABI and SONAME. The matching CLI package
remains required. Rolling back the pair restores the original unit and its
reload credential requirements. Listener failure prevents service reload
while leaving the current station generation and other endpoints running.
