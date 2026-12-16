# ADR 0050. Standalone API listener and station channel

Accepted for opt-in preparation. Appliance activation requires a compatible
API package and a separate provisioning step.

## Decision

Keep the public HTTPS URL and status WebSocket protocol. The standalone
service normally starts the embedded listener. A provisioned standalone
unit with `RPT_ADVANCED_EXTERNAL_API=1` and the station runtime directory
`/run/rpt-advanced` instead opens `/run/rpt-advanced-control/api.sock`.
The independent `rpt-advanced-api` account owns HTTPS and the server key.
Keep the station's client trust, service pins and browser policy in the
station. Reject an invalid selector or missing trust during preparation.
Refuse an occupied socket on startup. Never start a second listener as a recovery action.

The API and station check the kernel peer UID before negotiating version
1 of the [station framing protocol](0047-private-station-probe.md). Each
TLS connection has its own Unix stream. The API is trusted to terminate
TLS and forward the authenticated certificate chain. On each request the
station verifies that chain against its current trust and identifies the
caller. Service identity alone grants no public operation. Station
authorization and admission still precede any effects.

An appliance with `refresh_client_pins` enabled publishes a root-owned
`/etc/rpt_advanced/api-client-pins.json` when the watchdog selects or
restores a certificate generation. Each property names one provisioned
client leaf and contains the 32 SHA-256 digest bytes of its DER certificate.
On a new authenticated private connection the station checks the complete
set within a 16 KiB limit, retains its original CA, identities and proxy
permissions and rechecks queued requests after a change. An unavailable
or invalid set refuses that connection. Restart only the TLS owner during
rotation. The station keeps its media sessions and store open.

The stream carries bounded length-prefixed JSON. Binary bodies and header
values use base64. Allow 8 MiB plus 128 KiB per frame so the existing
6 MiB announcement limit fits. Keep the original 1 MiB ordinary request
and 4 MiB public response limits. Admission has a two-second deadline and
the station reply has a fifteen-second deadline. A status upgrade moves
the connection out of the 16 control slots into a separate pool of 64
viewers. Reconnecting always starts a fresh snapshot.

For both listeners, bind an account-authorized status stream to the stable
account UUID. While any such streams are open, the station's status worker
checks one bounded account roster once a second, outside the publication
lock. Drop publishers for absent or disabled accounts and accounts that
lose the global `web_console` grant. An unavailable roster ends all
account-authorized streams. Service-only subscriptions continue under the
existing certificate policy.

## Ownership

The station passes the selected route inventory and an authorized read
to the frontend. The API uses the original public target for discovery,
media type, validators, cache policy and method headers. Generate OpenAPI
in the API process from the station-selected capabilities. Reuse a single
public inventory until the mount, owner selection or status profile
changes. Never retain permissions, observations or resource bodies in
that cache. Bound concurrent renders to four and keep those tasks off
the station's execution path.

For operation reads the station selects ledger entries in their original
order and supplies only the public request fields and outcomes. The API
checks the boot and request IDs against the admitted URL before rendering
the receipt. It also renders the collection links and the template for
requests on the current boot. Both listener modes share the formatter so
conditional edits use the same validator after a listener restart.

The station selects an immutable status page and checks the cursor against
its original reader. The listener builds the snapshot links, the restart
link for an expired cursor and the upgrade response for an ordinary stream
GET. Live responses carry no configuration validator. WebSocket snapshots
share the page formatter and use the canonical link on every page. The
station keeps the captured records, event cursor and page expiry timer.

Product retains registry and property visibility, observed state,
browser and radio grants, WebRTC media, status capture, the configuration
writer and the durable operation ledger. Specialized responses and
mutations can return complete HTTP responses. The frontend submits a
mutation only once. If a client loses the reply it can query that original
operation after reconnecting. Replacing the API closes its client connections.
The station boot and admitted media sessions survive.

## Deployment and rollback

Use the independent [probe](0047-private-station-probe.md),
[restore activation](0048-private-station-recovery.md) and
[service reload](0049-station-reload.md) paths before removing HTTPS
from station lifecycle management. Install a compatible API service
before selecting it. Provision the protected control directory, separate
TLS credentials and unit configuration as one change. Leave the public
proxy routes and client pins intact.

To roll back, finish or reconcile pending effects, stop the external
listener, restore the station server credentials and embedded listener
selection, then restart the station in a maintenance window. Verify the
original URL, active revision and history before removing the API
package. The store layout and public Product ABI are unchanged.
