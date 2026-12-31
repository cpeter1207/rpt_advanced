# Operate and recover a Raspberry Pi appliance

## Check the installed versions first

**Preserve the working card before connecting an older image with a pending
first-boot update.** The image can install new packages automatically.
An update that crosses the controller alpha36 boundary can leave the
console without a station connection.

The Raspberry Pi release `image-15-2` shipped with the following packages.
Open **Packages** under **System Management** to check the versions installed on
your appliance. They can differ from the original image.

| Package | Version on the image |
|---|---|
| `rpt-advanced` | `0.1.0~alpha30-1` |
| `rpt-advanced-console` | `0.1.0~alpha7` |
| `rpt-advanced-management` | `0.1.0~alpha2-1` |
| `rpt-advanced-watchdog` | `0.1.0~alpha2-1` |

**Standalone alpha36 is a separate controller release.** It removes the
built-in HTTPS listener. It requires `rpt-advanced-api` alpha3 or later
and conflicts with watchdog versions earlier than alpha4. Installing the
API package leaves it disabled until provisioned. The separate API image
migration also requires management alpha4 or later.

To cross that boundary, wait for a matching image release with a verified
`packages.json` and its own migration instructions. Keep the working
installation intact. Neither a package upgrade nor the `image-15-2`
migration below provisions the separate API. If an upgrade already left
alpha36 without an enrolled API, return to the preserved pre-upgrade card.
Do not downgrade the controller alone.

## Sign in and check station health

On a new `image-15-2` card, verify the compressed image against the release's
`SHA256SUMS`. Use Raspberry Pi Imager to choose a stable hostname, network
and Linux account. The first enrolled user becomes the console owner.
For replacement media, follow the recovery steps below **before first boot**.

Retrieve `/etc/rpt_advanced/appliance-ca.pem` from the Pi using its local
console or SSH. Trust that certificate on your console computer. Open
`https://<hostname>.local/` with the chosen hostname and sign in with the
Linux account. A fresh site starts with no active radio ports. Complete
first-port setup before enabling a transmitter.

On a provisioned appliance, **System Management** requires the global
`web_console` and `system_administration` grants. If the controller stops,
open `/?view=management` on the same console host. Check **Job Status**
before starting another job. **Restart controller** interrupts
radio traffic and calls. **Reboot appliance** also disconnects the console.

With an authorized local CLI account, check the station after a restart
or restore.

```sh
rpt-advanced-cli get rpt:health
```

Check that `status.ready` is true and that `status.active_revision` is
the expected revision. See [the CLI reference](../man/rpt-advanced-cli.1.md)
for connection options.

## Find help and manage the appliance

Open **Help** on the console toolbar. Expand a category and select a chapter
or subsection. Search for words in the manual to narrow the list. Reopen
Help after upgrading `rpt-advanced-doc` to read the updated manual.

In **System Management**, open **Packages**. Switch from **Available updates**
to **All installed packages** to check installed versions. The package list
refreshes every 15 minutes. Select **Refresh packages** to check now. Use the actions
in a package row to upgrade that package or select **Roll Back**. Check **Job Status**
for progress and the outcome before starting another upgrade.

Open **Logs** and browse folders under `/var/log`. Select a file to read,
search or download a snapshot. Close and reopen it to see newer entries.

## Back up the active configuration

Keep a configuration backup for restoring settings, a recovery export for
recovering keys and a complete offline card copy for rollback.

1. Finish pending edits. Wait for the intended configuration to become
   active. The backup can run while the station operates.
2. Open **Backups** and select **Create backup** to save to local storage.
   Check **Job Status** for completion. Locate the verified entry and record
   its time, backup ID, revision and active destination ID.
3. Keep a copy off the appliance. Preserve both files with their original
   names, `<backup-id>.rpt` and `<backup-id>.json`. The encrypted archive
   needs its matching completion record. The service checks the destination
   identity too.

For recurring backups, open **Backup schedule**, enable **Scheduled
backups**, set the time and select **Save schedule**. Check the schedule
time zone, the next occurrence in your local time and the latest scheduled
receipt. Scheduling starts disabled on the image.

## Export the recovery keys

Use a private removable medium and a new absolute filename. Replace the
example path with the mounted path. Run the commands at the appliance
console and enter a strong passphrase of 12 to 1,024 bytes at the prompt.

```sh
sudo -v
systemd-ask-password 'Recovery passphrase' | sudo -n rpt-advanced-management export /absolute/path/to/recovery.bin
```

Keep the passphrase separately. The encrypted export contains the store
identity, store keys and backup key. You still need the configuration
backup. See [the management reference](../man/rpt-advanced-management.8.md).

## Restore a configuration

Plan an interruption. After checking the backup, the service stops the
controller to install the configuration and starts it again.

1. Verify the active destination. In **Backups**, match the backup ID,
   time and revision. If the entry is missing, check the destination and
   the two backup files before continuing.
2. Select **Restore backup** on that entry, check the ID and choose
   **Confirm** once.
3. If the connection drops, reopen **Job Status** and follow the
   original operation. If recovery is pending, allow it to finish at the
   next startup. Do not resubmit the restore. For an unknown outcome,
   verify the appliance state before taking another action.
4. Check the receipt and station health. A restore publishes a new
   revision. Verify the expected station settings. If the receipt reports
   that the previous configuration was restored, the requested restore
   did not take effect.

## Recover on replacement media

For `image-15-2`, use a fresh card and a matching recovery export and
backup. Confirm that the backup destination will be available and that
the replacement can stay on compatible package versions through enrollment.

1. Customize the Linux account in Imager. Before first boot, create an
   empty file named `rpt-advanced-recovery` at the root of the FAT boot
   partition. Keep the export off that partition. The marker pauses
   enrollment.
2. Boot the Pi, sign in locally and mount the private medium. If enrollment
   has already completed, start again with fresh media.
3. Import the recovery file from its absolute path using the original passphrase.

   ```sh
   sudo -v
   systemd-ask-password 'Recovery passphrase' | sudo -n rpt-advanced-management import /absolute/path/to/recovery.bin
   ```

4. **Only after import succeeds**, run
   `sudo rm /boot/firmware/rpt-advanced-recovery` and restart the Pi.
   Retrieve and trust its new appliance CA.
5. Sign in, make the original backup destination available and follow
   **Restore a configuration** above. Importing keys alone leaves the
   station configuration to be restored.

## Migrate an older card to System Management

This procedure targets **only** the move from an older card without
System Management to `image-15-2`. Skip it if you have already enrolled
in System Management.
It requires a working sign-in, healthy active controller, original appliance
CA signing key and a completed first-boot package update. Check progress
with `journalctl -u rpt-advanced-image-apt.service`.

Use a maintenance window. Finish pending edits and package operations.
At the local console, use the trusted `image-15-2` release source tree
and keep its verified `packages.json` on separate media. The signed
package candidates must still match that release exactly. If a required
package is held, missing or different, stop. Never add a fresh-image
first-boot marker to an existing installation.

1. From the release source directory on the original Pi, run
   `sudo python3 scripts/migrate_image.py checkpoint`. On success,
   shut down immediately.
2. Make a complete offline copy. Store the original offline. Only one
   card may be online at a time because both have the same identity.
3. Boot the copy. From the same release source directory, supply the
   actual absolute path to the verified manifest.

   ```sh
   sudo python3 scripts/migrate_image.py migrate-clone --original-offline /absolute/path/to/packages.json
   ```

4. Sign in as the owner, open **System Management**, check the station
   revision and verify a new backup before accepting the migration.

### Roll back the card migration

If migration fails or the station checks fail, shut down the clone and put
it aside. Boot the preserved original. From the same migration source tree
run `sudo python3 scripts/migrate_image.py verify-rollback`. Check console
sign-in and station operation. The original retains the packages and
enrollment state it had at the checkpoint. Changes made on the clone stay
on that card.
