# RPT Advanced controller API

This service runs the existing loopback HTTPS listener and WebSocket transport in a separate process. The public URL, client certificates and proxy headers keep their current meanings. The station owns configuration, grants, admission, receipts, WebRTC sessions and the sample clock. The API has no store key or device access.

The API uses the controller's public route definitions and the installed `librptadvcontrollerapi.so.1` provider. The station supplies an authorized public observation for each read. The frontend uses it to render the response, ETag and discovery links. It keeps one public route inventory and OpenAPI document while the station's advertised capabilities match. Browser permissions and resource bodies belong to one response only.

Live status pages use the station's original capture, clock and cursor. They have no configuration ETag. An expired page returns 410 with a fresh snapshot link. A stream GET without a WebSocket upgrade returns 426 with the snapshot link. Reconnecting starts a new snapshot on the current station boot.

Account loss closes delegated browser status streams. Service subscriptions use their independent certificate policy. An admitted media session stays with the station while the API restarts. On recovery, use the original boot and request URL to read an outstanding receipt.

## Process lifetime

Systemd starts a dedicated `rpt-advanced-api` account. Readiness reports that the TLS listener can accept work. A five-second heartbeat checks its event loop and stops if the worker cannot schedule a task within two seconds. The watchdog deadline is 20 seconds. A missing station leaves the listener running. An unavailable station connection returns 503. After an interrupted request, clients look up the original receipt before taking further action. The frontend never retries a write.

Each TLS session authenticates its own connection to `/run/rpt-advanced-control/api.sock`. The two endpoints check kernel peer credentials before version negotiation. The station validates the certificate chain and the applicable browser proxy pins against its own trust policy. Once a status subscription is admitted it uses a dedicated stream. Reconnect to request a fresh snapshot.

## Provisioning

Installing the package creates the user and runtime directory and leaves the unit disabled. This package does not select a listener owner. Leave it disabled when the alpha35 controller still owns the loopback listener. For a split deployment, the controller package owns and provisions the private station socket; the appliance coordinates station and API activation after the socket and service credentials are provisioned. Do not start the API alongside a controller that still owns the same TLS endpoint.

For an app-rpt-advanced station running as the local Asterisk account, the administrator sets `Environment=RPT_ADVANCED_STATION_ACCOUNT=asterisk` under `[Service]` in a root-owned drop-in under `/etc/systemd/system/rpt-advanced-api.service.d/` before activation. For standalone operation omit it (or set `rpt-advanced`). The API authenticates exactly that local account on the private socket; it does not fall back or accept numeric UIDs. The radio host and socket must already be provisioned for that account.

The default private socket remains `/run/rpt-advanced-control/api.sock`. If the administrator provisions a separate runtime directory, set the same `RPT_ADVANCED_STATION_RUNTIME_DIRECTORY` on the station and API units. It must already exist at the exact absolute path (no symlinks), be owned by the selected station account and not writable by group or others. The filename stays `api.sock`; there is no path search or fallback.

The API unit reads the service document as a systemd credential. Provision its referenced server identity, client CA and certificate pins with the same `rpt-advanced.tls.` names as the original listener. Reserve `api-profile` for the service document. The station retains public client trust credentials, store keys and access to its independent recovery channels. Exclude server keys from the station and store keys from the API. Install the independent systemd drop-ins before switching owners of the public listener. Verify the CLI, browser access, subscription and authenticated reload before accepting a cutover.

To roll back to the alpha35 bundled listener, stop and disable the API first. Restore the matching prior station package and its TLS credentials in a maintenance window. Remove any manually installed alpha1 selection marker and drop-in if present, then reload systemd and restart the station. Verify the original URL and receipt history before removing the API package. Do not downgrade only the API if the installed split station requires alpha2.

## Verification

The TLS fixtures come from the public controller. They use disposable keys, real process loss, a surviving station inbox and an independent status subscriber. The appliance integration test is responsible for the real ledger and recovery. See [the quality gate](QUALITY.md) for the required native checks.
