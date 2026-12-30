% RPT-ADVANCED-MANAGEMENT(8)

# NAME

rpt-advanced-management - manage an RPT Advanced appliance and prepare recovery media

# SYNOPSIS

    rpt-advanced-management export FILE
    rpt-advanced-management import FILE

Systemd starts the service roles listed below.

    rpt-advanced-management serve
    rpt-advanced-management tick
    rpt-advanced-management job
    rpt-advanced-management destination
    rpt-advanced-management offline
    rpt-advanced-management finish

# DESCRIPTION

Use **System Management** on a provisioned appliance to update packages,
schedule or create backups, restore a backup, restart the controller or
reboot the host. Browser access requires both the global `web_console`
and `system_administration` grants. The management API has its own
discovery path, `/api/v1/management/`.

Installing the Debian package leaves the units disabled on a new system.
Appliance provisioning supplies the credentials and enables the units.
The HTTPS service listens on loopback for the appliance proxy.

# BACKUP AND RESTORE

The management service can capture the selected station configuration
while the controller runs. To restore it, choose a completed backup on
the active destination. Confirm the backup and destination together.
An API request for `restore_backup` identifies both `backup_id` and
`destination_id`.

Allow for a service interruption. After preflight, the restore stops
the controller. Keep the operation receipt and check that same receipt
after reconnecting. Confirm that the station reports readiness and the
expected active revision. A successful HTTP response alone gives no
assurance that the station has activated the restored configuration.

# RECOVERY ON REPLACEMENT MEDIA

Recovery requires both the configuration backup and the means to read
it. The local commands below transfer the store identity and keys.
Keep the corresponding configuration backup available separately.

Both commands require root and one absolute file path. They read the
passphrase from non-terminal standard input. Use a protected prompt
that pipes the passphrase to the command. The program accepts 12 to
1024 bytes after removing one trailing newline. Keep the passphrase
off the command line.

`export FILE`
:   Write an encrypted recovery file containing the store identity,
    store keys and backup key. Choose a new file name. Export refuses
    to overwrite an existing file.

`import FILE`
:   Read a regular recovery file on unprovisioned replacement media.
    Import stages the recovered identity and keys. It refuses to
    overwrite a previous import or an existing appliance identity.
    Configuration restore and activation are separate steps.

# SYSTEMD ROLES

Leave these roles to the packaged units. Each unit supplies the
appropriate account, access and startup order.

`serve`
:   Run the management HTTPS service as `rpt-advanced-management`.

`tick`
:   Check scheduled backups and reconcile operation receipts when the
    timer runs.

`job`
:   Handle an appliance job passed through the systemd job socket.

`destination`
:   Reconcile the backup destination after the network comes online.

`offline`
:   Resolve incomplete store maintenance before the controller starts.

`finish`
:   Verify the active revision after offline recovery and controller startup.

# FILES

`/etc/rpt-advanced-management/enabled`
:   The management units check for this provisioning marker.

`/etc/rpt_advanced/recovered-store/`
:   The location of the imported store identity and keys. Import requires
    this directory, `/etc/rpt_advanced/rpt_advanced.service.json` and
    `/etc/rpt_advanced/image-identity.json` to be absent.

# EXIT STATUS

The program returns 0 on success and 1 on failure. On failure it writes
`management:` followed by a diagnostic code to standard error. Invoking
it without arguments prints `management: usage` and returns 1.

# SEE ALSO

**rpt_advanced.service.json**(5), **rpt-advanced**(8),
**rpt-advanced-store**(8)
