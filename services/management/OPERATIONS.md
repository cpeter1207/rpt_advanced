# Operating appliance management

## Install or upgrade as one cohort

Use the signed Debian 13 appliance release for the machine architecture.
Preserve the previous boot medium, store and keys before changing packages.
On an existing image use the image migration procedure while you have local
administrator access. Simulate the exact package selection with
`apt-get -s --no-remove install` first. Stop on a missing or held candidate,
a proposed removal or a different version. The first standalone transfer uses
`rpt-advanced=0.1.0~alpha30-1` and `rpt-advanced-management=0.1.0~alpha2-1`
with the matching controller CLI and libraries. On an SD image, use the
exact versions in the verified image release’s `packages.json`. Check
`dpkg-query -S /usr/bin/rpt-advanced-store` for the single new owner.
The existing `init ROOT UUID KEY_ID` command is for empty stores only.

Installation leaves management disabled until provisioning. The image must
preserve the original CA, store identity, key material, profiles, destination,
schedule and receipts. If an existing CA has no signing key, reenroll it
through its owner before enabling management. Check the following settings
when commissioning the appliance.

* The accounts service uses the exact Dex HTTPS issuer in
  `RPT_ADVANCED_MANAGEMENT_ISSUER`. Only the management UID may access
  `/run/rpt-advanced-accounts/management.sock`. An administrator needs both
  global grants `web_console` and `system_administration`.
* The watchdog provisions a server for `management.rpt-advanced.invalid`,
  a dedicated nginx client and the worker credentials. The listener uses
  `rpt-advanced.management.{server-cert,server-key,client-ca,proxy-cert}`
  in DER form. The job and recovery units use PEM files under
  `rpt-advanced.{probe,cli}.{server-ca,client-cert,client-key}`. Pin the
  probe leaf as `appliance-management-probe` on the controller without
  browser delegation. Keep operator keys out of the management listener.
* The image supplies a separate random 32-byte `rpt-advanced.backup-key`
  in `/etc/rpt_advanced/image-credentials/` as a systemd worker credential.
  Keep the store's original `rpt-advanced.aead.*` files there too. The
  helper runs under the station service UID and receives only store keys.
* Include `/usr/share/rpt-advanced-management/nginx/http.conf` in nginx's
  HTTP context and `server.conf` from the same directory in the controller
  HTTPS site. Verify `nginx -t`. Provisioning creates
  `/etc/rpt-advanced-management/enabled` when ready and enables the listener,
  job socket, tick timer, destination and finish units. The offline unit
  runs before the controller. Keep recovery journals intact.

## Select the station readiness probe

Management alpha3 keeps the existing HTTPS check on appliances with no
`/etc/rpt-advanced-management/station-probe` marker. Keep that setting while
the controller lacks the local probe. Management upgrades do not enroll it.

On a compatible standalone image, enable the station's v1 probe first and
verify `/run/rpt-advanced/station-probe.sock` after station startup. Image
provisioning can then install the empty root-owned marker. A new observation
verifies the station account, protocol version, readiness and active revision.
Restart confirmation also checks that the systemd invocation changed and
stayed stable. A missing socket or invalid reply fails the observation.
Management never retries it through HTTPS while the marker is present.

The read-only socket cannot activate a pending restore. Keep the separate
operator credentials and controller API available for conditional activation
until a compatible standalone station provides the recovery socket.

### Activate restored configuration through the station

On a compatible station, provision `RPT_ADVANCED_STATION_RECOVERY=1`
alongside the readiness probe. Verify `/run/rpt-advanced/station-recovery.sock`
and the read-only channel before installing the root-owned
`/etc/rpt-advanced-management/station-recovery` marker. Neither marker
is installed by a package upgrade. The worker checks the desired revision,
records its request under the job directory and confirms the active revision.
If a reply is lost, the worker looks up the same receipt. A new station
boot cannot authorize a replay of the old request.

For an indeterminate result, keep the job files and the restored store
together for reconciliation. Never change transport during an active or
unresolved restore. Before downgrading, verify the HTTPS roles and
credentials. With the job queue idle, remove the station-recovery marker
first and then the station-probe marker.

## Use System Management

Sign in to the appliance over HTTPS. Management discovery at
`/api/v1/management/` works even while the controller is stopped. Use the
same browser session and CSRF protection for edits. Follow the advertised
links and strong validators. The `openapi.json` link describes the writable
fields. A scheduled policy remains in force until an administrator disables it.

* Review installed versions, candidates, holds and index age under Packages.
  Selecting an individual package binds its version. A changed candidate
  requires a fresh selection. Upgrade all allows new dependencies and forbids
  removals. Review the receipt for held packages or a required reboot.
* Restart affects the standalone controller. Reboot affects the whole host.
  Retain the operation URL through a disconnect and check that receipt before
  taking any further action. A new invocation and live revision confirm a
  restart. Only a changed Linux boot ID confirms reboot. After five minutes
  on the same boot the result becomes indeterminate. Investigate locally
  before retrying an indeterminate operation.
* Choose Create backup while the current revision is healthy and applied.
  Resolve pending changes or edit contention first. Backups capture the
  running configuration, excluding service credentials and the appliance CA.
  The schedule starts disabled. For a daily UTC backup use
  `every day at 00:00 in UTC`. An omitted zone follows the appliance.
  Missed occurrences are skipped.
* Restore requires the selected backup UUID and destination UUID. This
  replaces the old controller `restore desired` and `restore last_known_good`
  actions. Expect a controller outage. Check the receipt for the exact new
  revision and systemd invocation or the outcome of the rollback.
  A running receipt marked
  `recovery_pending` means offline recovery can still finish the operation
  on the next boot. Do not resubmit it. Keep the staging directory and
  journal and resolve the reported storage or credential
  fault locally before restarting. Never delete an outstanding reservation.

## Configure the backup destination

The default private directory is bind-mounted at `/mnt/rpt-advanced-backups`.
Do not write to the bare mountpoint. Switching preserves objects at the old
destination. Select that destination again to read them. Check the requested
target, the mounted target and the switch receipt separately. If a remote is
unavailable, the controller can continue running. A busy mount must drain
before another switch. A large verified inventory may require retrying a 503.

Use a private export for NFS. For SMB or cloud storage have a local
administrator create a root-only directory for the selected kind below
`/etc/rpt-advanced-management/profiles` (mode 0700) and root-owned files
(mode 0600). Use a short alphanumeric profile name such as `station`.

* For SMB, create `smb/station.conf` as a native mount.cifs credentials file.
  Bind it to the server and share in `smb/station.json`, for example
  `{"server":"files.example.org","share":"backups"}`.
* For `onedrive`, `dropbox` or `google_drive`, use native `rclone config`
  with a separate `--config` file named `station.conf` in the kind directory.
  Name the remote `station` and use the matching provider. Keep that file
  writable by root for token refresh. Use only a qualified signed rclone
  build. OneDrive for Business requires 1.76 or later by April 1, 2027.

Select the provisioned profile in the console. Never paste passwords,
authorization responses or tokens into the destination fields.

## Protect replacement-media recovery

Before losing the original SD card, mount trusted offline storage and export
the store UUID, store keys and backup key. Choose a strong passphrase of
12–1,024 bytes and keep it separately. The file uses Argon2id and authenticated
encryption. Export refuses to overwrite a file. Repeat with a new file after
key changes. Keep a separate backup of the encrypted configuration off the SD
card. Neither file alone is enough to recover it.

```sh
sudo -v
systemd-ask-password 'Recovery passphrase' | sudo -n /usr/bin/rpt-advanced-management export /media/offline/station.keys
```

On unprovisioned replacement media with first boot still gated and the package
installed, mount the offline copy and run the following from the local console.

```sh
sudo -v
systemd-ask-password 'Recovery passphrase' | sudo -n /usr/bin/rpt-advanced-management import /media/offline/station.keys
```

Import refuses existing appliance identity, service configuration or recovered
state. Provisioning must consume `/etc/rpt_advanced/recovered-store/` before
creating the first store. Reconnect the backup destination and restore the
verified archive. Provider logins and CA enrollment are separate.
To abandon a failed installation, shut down locally and boot the preserved
medium with its matching binaries, credentials and store. Verify the old
helper owner, active revision and station operation before resuming service.
