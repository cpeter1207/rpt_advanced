# RPT Advanced management service

Design · December 13, 2026

## Service boundaries

`rpt-advanced-management` is a Rust HAL REST service on the controller appliance. Its own systemd unit binds a loopback HTTPS socket. The existing nginx HTTPS site publishes `/api/v1/management/` to the web console. The process runs as a dedicated unprivileged Unix user. It authenticates callers, validates requests, manages backup schedule and destination settings, and returns durable job receipts. Separate, fixed-purpose systemd jobs call APT, configure mounts, capture and restore the controller store, and perform controller restarts and host reboots. The worker handoff authenticates the service UID, validates typed requests again, and takes no executable, shell, raw unit name, environment override, or unrestricted filesystem path from a client.

```mermaid
flowchart LR
    Console[Web console] -->|Same-origin HTTPS| Nginx[nginx and OIDC]
    Nginx -->|mTLS| API[Rust management API]
    API --> Accounts[Read-only account authorization]
    API --> Jobs[Fixed systemd jobs]
    Jobs --> APT[APT and dpkg]
    Jobs --> Store[Standalone controller store tool]
    Store --> Destination[Active Linux backup directory]
    Jobs --> Mounts[systemd mounts or rclone]
    Mounts --> Destination
    Jobs --> System[Controller unit and host reboot]
    Watchdog[Watchdog] -->|Issue and renew| TLS[Appliance CA credentials]
    Watchdog -->|Recover failed unit| API
```

Use the existing Linux services because they already own package transactions, mount lifecycle and service state. The management REST process can remain up during controller failure and can be replaced during its own APT upgrade while an independent job records the transaction result. A root HTTP process or a second package manager would place those responsibilities on a new network-facing component.

## REST contract

Use the controller's origin-relative, trailing-slash HAL URLs, `application/hal+json` profiles, `self`, `up`, `describedby` and namespaced link relations. Expose generated OpenAPI 3.1 from the Rust routes and types. Use strong ETags, `If-None-Match: *` for operation creation, `If-Match` on edits, and RFC 6902 `application/json-patch+json` for PATCH. Publish the writable projection separately from links, metadata and private credential material. Use the controller's structured, secret-free errors and differentiate stale preconditions (412), missing preconditions (428), lifecycle conflicts (409) and dependencies temporarily unavailable (503). Management URLs are discovered from their own root and work independently of controller discovery. [Controller HAL and operation design](https://github.com/cpeter1207/rpt_advanced/blob/f9e90f25fe7610fdeda3203b9603bc1ea6ab1ddd/docs/superpowers/specs/2026-11-18-json-rest-configuration-design.md) · [OpenAPI ADR](https://github.com/cpeter1207/rpt_advanced/blob/f9e90f25fe7610fdeda3203b9603bc1ea6ab1ddd/doc/architecture/decisions/0016-code-derived-openapi-contract.md)

All paths below are relative to `/api/v1/management/`.

| Methods | Resource | Representation and behavior |
| --- | --- | --- |
| GET | `/`, `/health/`, `/openapi.json` | Discover resources, report dependency status, and describe the API. |
| GET | `/packages/`, `/packages/{package_id}/` | Installed packages by name and architecture, installed and APT candidate versions, hold and eligibility flags, package-index freshness, and package action links. Collection pagination is stable over an inventory revision. |
| GET | `/backups/`, `/backups/{backup_id}/` | Committed backups on the active destination, with backup UUID, captured revision, creation time, trigger and size. Bind lookup to the active destination. |
| GET, PUT, PATCH | `/backup-schedule/` | One optional recurring backup policy. Editable `enabled` and authored hron `at`. Read-only resolved timezone, next occurrence and latest scheduled receipt. Disable with `enabled: false`. |
| GET, PUT, PATCH | `/backup-destination/` | Singleton desired destination and active mount status. Set a typed destination or choose local storage explicitly. Include requested and active destination IDs, operation/switch status, and sanitized failure details. |
| GET | `/operations/` | Current management boot UUID, templated operation link and recent receipts. |
| GET, PUT, PATCH | `/operations/{boot_id}/{request_id}/` | Controller-style UUID-keyed draft, conditional submit, and receipt for work with side effects. |

Operation action names are `upgrade_package`, `upgrade_all_packages`, `create_backup`, `restore_backup`, `restart_controller`, and `reboot_host`. Supply an installed package ID and the observed candidate version for an individual upgrade. Supply the selected backup ID and destination ID for restore. Other actions use the fixed local appliance targets. Change `configuration.submitted` to true to freeze the operation. A lost response is resolved by following the same operation URL. Identical retries return that receipt. Old boot drafts expire with 410 and historical committed receipts remain readable within the controller-style bounded retention policy.

Persist the submitted intent and receipt before dispatch. Show queued, running, succeeded, failed, or indeterminate, with separate result detail for skipped or held packages. Recovery reconciles against the actual worker, package state, store transaction, controller invocation ID or Linux boot ID. Replay a destructive action only when its recorded phase proves it never started. A reboot receipt is durable before systemd schedules shutdown and becomes successful when Linux reports a new boot ID. Controller restart success requires a new systemd invocation and controller readiness. Use one appliance-operation worker at a time for APT, restore, restart and reboot. Coordinate backup/schedule admission and destination switching with the same job state and a dedicated mount lease.

Destination edits validate and durably reserve a pending switch before returning 202 and its receipt link. While a switch is pending, competing changes get 409. Conditional retries read the latest representation to reconcile the requested setting. A failed switch retains the previously selected configuration and reports whether the old target could be brought back online.

## Browser and service authentication

Use `127.0.0.1:8445` as the appliance default for management, with a dedicated management DNS SAN for upstream certificate verification.

Use a dedicated nginx location with prefix precedence over the existing controller `/api/v1` regex. Reuse browser session and same-origin CSRF behavior with a cookie-only OAuth subrequest and the existing stable account identity. Bootstrap the shared CSRF cookie on management discovery, including when the controller is down. nginx strips client-supplied identity headers and forwards only its authenticated issuer, subject and canonical Linux principal. Require both `web_console` and the unscoped `system_administration` grant for every request. Add a separate read-only authorization operation in the existing accounts service, restricted to the management UID by Unix peer credentials. Use it again before dispatching a queued manual operation. A saved enabled schedule represents an appliance policy until an administrator disables it.

On the loopback hop nginx verifies the management server's internal CA chain and service SAN, and presents a dedicated management proxy client certificate. The management server verifies the client chain, clientAuth usage, and configured management-proxy identity. Ordinary controller API certificates and its bearer authentication confer no authority here. Serve discovery, schemas and health through the same authentication. Use private keys readable only by the corresponding service and keep release and controller-store credentials out of the REST process. A separate narrowly scoped internal management-to-controller health identity may read readiness and revision status through the existing controller API. [Controller ingress policy](https://github.com/cpeter1207/rpt_advanced/blob/f9e90f25fe7610fdeda3203b9603bc1ea6ab1ddd/debian/nginx/controller-server.conf) · [Account authorization](https://github.com/cpeter1207/rpt_advanced/blob/f9e90f25fe7610fdeda3203b9603bc1ea6ab1ddd/debian/accounts/service.py) · [nginx upstream TLS settings](https://nginx.org/en/docs/http/ngx_http_proxy_module.html)

## APT and system actions

The read path uses dpkg status plus local APT policy and hold data. GET has no package or repository side effects. An upgrade job refreshes signed indexes, checks candidate and held status again, then invokes the installed APT binary with fixed arguments. An individual request uses `apt-get install --only-upgrade` for an exact installed name, architecture and candidate, with removal forbidden. Upgrade all uses the image's no-removal `apt-get upgrade --with-new-pkgs` policy and retains holds, essential-package protection, existing locally edited conffiles and signed sources. Report packages held back and whether the OS requests a reboot. A package can change its own service under standard Debian maintainer scripts, so the job unit and receipt storage outlive the HTTPS process. APT/dpkg locking handles contention with first-boot upgrade, timers or shell maintenance. Report lock contention and interrupted dpkg states in the receipt. Restart and reboot delegate to systemd for the fixed `rpt-advanced.service` unit and the local host. [APT commands and options](https://manpages.debian.org/trixie/apt/apt-get.8.en.html) · [dpkg inventory](https://manpages.debian.org/trixie/dpkg/dpkg-query.1.en.html)

## Standalone backup and restore

Move the source, tests and Debian ownership of `/usr/bin/rpt-advanced-store` to this repository. Run it as a separate, short-lived controller-store owner inside a management-owned job unit. Move backup and restore orchestration into that tool and reuse the controller's versioned store format, graph validation, encryption and checked transaction code through an offline library interface. The initially supported cohort can use the existing versioned store-maintenance descriptor from the installed product library loaded in the helper process. Qualify the descriptor and on-disk format contract on every supported cohort. Keep the binary entry point and other store subcommands, including the image's `init` invocation, available after the package transfer. Replace any controller in-process restore action with the management endpoint and update schema, tests and CLI callers in the same release. The running controller retains regular configuration editing, reload and startup activation, including startup recovery of its store. [Store CLI and descriptor](https://github.com/cpeter1207/rpt_advanced/blob/f9e90f25fe7610fdeda3203b9603bc1ea6ab1ddd/rust/store-maintenance/src/main.rs) · [Controller restore action](https://github.com/cpeter1207/rpt_advanced/blob/f9e90f25fe7610fdeda3203b9603bc1ea6ab1ddd/rust/product/src/management/operations.rs)

**Capture.** Read the committed immutable configuration graph externally with the existing store edit guard. Admission is nonblocking and leaves audio and RF continuously running. Reuse the currently compatible guarded capture initially, then release the guard before compression, hashing outside store validation, or any destination I/O. If the store is busy, defer and retry within a small bounded window. Provision a store inspection projection that identifies captured desired and last-known-good revisions. Require them to agree with the healthy active revision for a backup advertised as the running configuration. If activation is changing, wait or report a conflict. Preserve the native manifest graph, journal as required by the store, and sealed private objects. The bundle records required key IDs. AEAD credentials and the appliance CA stay in separate systemd credentials. [Store maintenance implementation](https://github.com/cpeter1207/rpt_advanced/blob/f9e90f25fe7610fdeda3203b9603bc1ea6ab1ddd/rust/product/src/configuration_transaction/maintenance/ffi.rs)

**Publish.** Create a versioned immutable bundle on a private local POSIX filesystem. Encrypt and authenticate the bundle with a management backup key kept in a separate systemd credential. Write it to the selected Linux directory under an opaque backup UUID. Verify exact ciphertext size and checksum before publishing a small completion record bound to that backup and destination. On local and native network filesystems use same-filesystem staging, flush and rename where supported, and check final data. On cloud targets invoke rclone for a direct remote read-back after VFS upload and confirm the completion record on the backend. Local FUSE read-back alone can still be served from cache. An incomplete or unconfirmed archive is excluded from the backup list. Permit bounded staging space and surface quota or unavailable-destination errors. Preserve backups across mount changes.

**Restore.** Read a committed bundle and authenticate it, copy it privately to local staging, and validate bounds, entry types and canonical layout before controller downtime. Validate source graph and required AEAD keys through the standalone tool. Require the selected appliance store UUID and the original encryption credentials, or report a missing-key or wrong-store error before stopping the controller. Capture a private rollback snapshot of the current store when it is readable. Persist restore intent, stop the controller through systemd and take the exclusive store writer lease. The helper checks destination fingerprints, installs the selected graph using its resumable checked restore, and publishes a fresh desired revision. Start the controller and wait for that active revision and readiness. If activation fails, use the rollback snapshot through the same offline path where viable. Otherwise preserve the failed activation report and the controller's recovery mode. A boot-time recovery unit resolves interrupted offline restore before permitting normal controller startup. Restoring on a replacement SD card requires recovery of the store identity, its original AEAD keys, and the management backup key via separately held recovery material.

**Schedule.** The standby default is disabled. Store the authored hron expression and run the management backup job from a persistent policy checked by a systemd timer using the existing `librptadvschedule` hron-compatible recurrence semantics. Resolve an omitted timezone to the appliance's IANA zone and honor explicit inline zones. Skip nonexistent local minutes and use the first occurrence of a repeated minute. Skip occurrences missed during downtime. Persist an occurrence claim keyed by schedule generation and UTC instant before dispatch. Manual and scheduled backups use the same worker, destination lease, validation and publication. [Controller hron behavior](https://github.com/cpeter1207/rpt_advanced/blob/f9e90f25fe7610fdeda3203b9603bc1ea6ab1ddd/docs/superpowers/specs/2026-11-18-json-rest-configuration-design.md#scheduling-with-hron)

Add a read-only verification mode to the standalone tool for pre-stop graph and key checks, then repeat authoritative checks after acquiring the writer lease. Retain the controller's ordinary-writer admission guard for incomplete restore reservations. After power loss, the recovery unit retries with the same operation identity, staged source and destination fingerprints. An unresolved reservation blocks normal writes and reports recovery required. For replacement-media recovery, document an authenticated local-admin CLI procedure to export the store UUID and both sets of keys to a passphrase-encrypted offline recovery file and import them into protected service credentials before first activation. Recovering external backup data requires that separate recovery file.

### Observing a station while its public API restarts

On a standalone image with the controller's ADR 0047 provider, the privileged
job and recovery workers can read readiness and the active revision directly.
Provision the station first. Select the local transport with the root-owned
`/etc/rpt-advanced-management/station-probe` marker only after verifying
the provider. Without that marker the worker uses its restricted HTTPS probe.
Keep the setting stable for the duration of an operation.

Use the fixed Unix stream at `/run/rpt-advanced/station-probe.sock`. The
station checks the root peer. The worker checks the station UID against its
systemd state directory before writing. Negotiate v1, then send only the
health operation. Use a single one-second deadline, four-byte big-endian
lengths and at most 1,024 bytes per frame. Reject malformed, incomplete,
unready and untrusted replies. Retry a transient failure on the same
transport within the existing readiness budget. Keep both systemd
invocation checks around restart confirmation.

This socket grants no configuration access. Conditional activation uses
the existing separately authorized HTTPS request unless the standalone
installation independently selects the controller's ADR 0048 recovery
socket. Both options require the normal offline restore reservation.

For local recovery, require the read-only probe as well. Match the restored
revision to the station's pending selection. Persist its quoted revision
ETag, station boot UUID, revision and a fresh request UUID under the job
lease before submission. After a lost response read the original receipt.
Only an absent receipt on the same boot and with the same ETag permits an
identical retry. Preserve uncertain jobs for recovery without rolling back
over an unresolved operation. Require live confirmation of the same revision
under one systemd invocation. Disable the recovery selector before the
read-only selector when downgrading an idle installation.

## Backup destination

Management exposes and owns the destination configuration, status and switch receipts. All providers use one fixed directory, `/mnt/rpt-advanced-backups`. The default is a systemd bind mount of a private on-appliance backup directory. One external target can replace it at any time. Keep the mountpoint underlay unwritable to backup workers so a failed mount yields an explicit failure instead of writing files onto the SD card unintentionally.

| `kind` | Configuration fields | Linux service |
| --- | --- | --- |
| `local` | Fixed appliance directory | systemd bind mount |
| `nfs` | Server and exported path | systemd mount unit with `mount.nfs` |
| `smb` | Server, share and provisioned credential reference | systemd mount unit with `mount.cifs` |
| `onedrive`, `dropbox`, `google_drive` | Provisioned native rclone remote and optional relative directory | systemd supervised `rclone mount` with FUSE |

Linux service units and provider options come from fixed templates. Validate provider type, host/share, path, approved profile names and resource limits. Use fixed filesystem safety flags and private service-owned credential storage. SMB profiles are provisioned with native credentials files and cloud profiles through native `rclone config` or `rclone authorize`. The browser can configure and change destinations from these profiles. It receives only approved profile references and readiness, never their passwords, token responses, or mount flags. Provider credentials remain scoped to the destination and available for native refresh. Package and test an rclone build compatible with the supported providers and the image release. [systemd mount units](https://www.freedesktop.org/software/systemd/man/latest/systemd.mount.html) · [rclone mount and writeback](https://rclone.org/commands/rclone_mount/) · [rclone headless credentials](https://rclone.org/remote_setup/)

Jobs acquire a shared destination lease and bind their handles and receipts to that destination and verified mount ID. The switch worker takes the exclusive lease, records the pending change, stops the previous unit, and verifies its ordinary unmount before starting the new unit. Verify the expected mount ID and source plus bounded I/O readiness before committing the selection. Busy unmounts report conflict and keep the prior selection. A failed new target is removed before remounting the old target. A crash or reboot reconciles the journal and actual mounts before admitting any backup or restore. A configured remote that is unreachable stays selected but unavailable. Snapshot packages on the pending or former mount are never moved or deleted by changing the setting.

## Watchdog and SD image

Run provider probes and transfers in isolated worker units. An I/O deadline can expire while a hard NFS mount or FUSE call still blocks. Keep the API and its status available, hold the destination lease, and reject switch requests until the previous I/O and mount are reconciled. For OneDrive for Business, require rclone 1.76 or later by April 1, 2027. Qualify a signed package source for that version because Debian trixie's stock package is older. [Debian rclone package](https://packages.debian.org/trixie/rclone) · [OneDrive compatibility](https://rclone.org/onedrive/#pre-authenticated-urls)

Move the image's first-boot certificate issuance and renewal code into the watchdog package. The image supplies validated hostname and per-appliance settings and invokes the watchdog package's bootstrap helper while first-boot provisioning is still gated. Retain the existing internal appliance CA and its root-only key. Extend the coordinated credential generation with the management server and nginx client credentials and the narrowly scoped status-probe pair/trust as applicable. The watchdog owns the renewal timer, existing leaf validity policy, rotation journal and atomic active-generation switch. Check new credentials and nginx configuration before activation, reload nginx and the management listener, and verify new handshakes. Roll back or resume as appropriate if activation is interrupted. Remove the image's duplicate renewal unit/timer from enabled installations and fix certificate health paths to follow the active generation. Existing images that lack a signing key require explicit reenrollment with their designated CA. [Current image issuer and rotation](https://github.com/cpeter1207/rpt-advanced-sd-image/blob/f792b2e4b43e778be6d1ebbffa4bfb43c74a6a6e/overlay/usr/local/libexec/rpt-advanced-image/provision.py)

Give management `Restart=on-failure` and add its unit to the existing watchdog service list for failed-unit recovery. Preserve the watchdog's distinction between failure and an intentional stop or mask, including during offline restores and package upgrades. The watchdog continues to own service monitoring and PKI. The management process and its worker own backup destination configuration. [Watchdog recovery policy](https://github.com/cpeter1207/rpt-advanced-watchdog/blob/1013ff5b8314ce48644f968494318d386abd8fc2/watchdog.py#L225-L296)

Build architecture-native Debian packages and publish the management package with the existing signed appliance APT distribution. Since this design repository is private, qualify release artifacts through the existing signed archive intake and use a vetted public artifact release or authenticated release CI for the image cohort's independent digest verification. Migrate the existing controller package and the new package together with versioned Debian ownership transfer for `/usr/bin/rpt-advanced-store`. Add the management package to `inputs/components.json`, the image cohort architecture and release-source policy in `scripts/inputs.py`, the release resolver, manifest and package smoke checks. Include `nfs-common`, `cifs-utils`, `rclone` and `fuse3` explicitly where image packages use `--no-install-recommends`.

On a new SD boot, the image writes idempotent service settings, creates protected state and credentials, invokes watchdog CA bootstrap, enables the default local mount and leaves scheduled backups disabled. Install the nginx management route with dedicated upstream TLS before testing and reloading nginx. Preserve existing controller and console startup ordering. Keep the controller operable if a configured external destination is offline. The management unit waits for account authorization and ready credentials, and the backup worker additionally requires the verified active mount. On an upgrade, preserve the active CA, schedules, existing destination state, keys and backups. [SD image component configuration](https://github.com/cpeter1207/rpt-advanced-sd-image/blob/f792b2e4b43e778be6d1ebbffa4bfb43c74a6a6e/inputs/components.json) · [Signed package intake](https://github.com/cpeter1207/USBRadioPlus-Workflows/blob/main/README.md#L72-L91)

## Console workflow and release checks

Add an independently discovered System Management view using the console's existing same-origin HAL, ETag and receipt client. Show Packages, Backups, Backup Destination and system actions. Confirm upgrade all, restore, restart and reboot before submission. Link receipts to their results and retain the pending operation link through reconnect. Destination settings show the configured target separately from active mount health and keep previous backups accessible when their destination is reselected. [Console HAL client](https://github.com/cpeter1207/rpt-advanced-web-console/blob/02092ab446a0c07eaf7722a517ca51537937727e/src/hal/client.js) · [Console operation client](https://github.com/cpeter1207/rpt-advanced-web-console/blob/02092ab446a0c07eaf7722a517ca51537937727e/src/hal/operations.js)

1. Replay the REST and OpenAPI contract through nginx in an image boot test. Include absent, expired, wrong-CA and wrong-role client credentials, ordinary console accounts, browser CSRF failures, stale writes, repeated submissions, and controller-down discovery.
2. Exercise the APT jobs with signed test packages, including a management self-upgrade, locks, holds, missing candidates and interrupted transactions. Verify the controller and host actions using invocation and boot IDs.
3. Stress backup capture alongside live radio activity and configuration churn. Measure controller continuity and lock hold times. Test held edit locks and activation races, damaged backup bundles, missing recovery keys, power loss at each restore phase, and activation rollback.
4. Qualify local, NFS, SMB, OneDrive, Dropbox and Google Drive targets. Test switches in both directions, unavailable credentials, busy unmounts, loss of mount, cloud upload delays, corrupted archives and recovery after an interrupted switch. Verify that failed remote operations never write into the mountpoint underlay or report unverified backups complete.
5. Boot and upgrade the SD image. Confirm signed package provenance, first-boot idempotence, existing CA migration, renewal under overlap, crash restart by watchdog, and accessibility of the full management flow in the console.
