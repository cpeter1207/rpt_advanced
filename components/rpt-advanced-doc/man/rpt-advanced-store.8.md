% RPT-ADVANCED-STORE(8)

# NAME

rpt-advanced-store - inspect, back up and maintain a local RPT Advanced configuration store

# SYNOPSIS

    rpt-advanced-store init ROOT UUID KEY_ID
    rpt-advanced-store inspect ROOT UUID
    rpt-advanced-store gc ROOT UUID STATE
    rpt-advanced-store backup ROOT UUID DEST
    rpt-advanced-store verify-restore BACKUP UUID KEY_ID
    rpt-advanced-store restore ROOT UUID BACKUP KEY_ID
                       STATE_OR_none WORKING_OR_empty
    rpt-advanced-store rotate ROOT UUID OLD_KEY_ID NEW_KEY_ID STATE
    rpt-advanced-store retain ROOT UUID STATE KEY_ID ROOTS_JSON

# DESCRIPTION

**rpt-advanced-store** works on a local configuration store. The
`rpt-advanced-management` package supplies the command. Run it as the
station service account with the required store credentials available.
Use the store path, UUID and write key ID from the station's service JSON.

You can inspect a running station, capture a backup or check a staged
backup before downtime. For operations that change the station store,
stop its writer first. A backup needs exclusive access to its destination.

# ARGUMENTS

*ROOT*
:   Path to the station store. Use the absolute path from the service
    document. The directory must belong to the account running the
    command and have mode 0700. Avoid symbolic links in the path.

*UUID*
:   Trusted store identifier. For recovery, use the identifier expected
    by the appliance.

*KEY_ID*, *OLD_KEY_ID*, *NEW_KEY_ID*
:   Names identifying the systemd credentials delivered to the process.
    For example, the write key ID selects `rpt-advanced.aead.<write_key_id>`.
    Supply only the ID as the argument. Keep key material off the command
    line and preserve the keys needed by earlier backups.

*STATE*
:   The `state_sha256` value from a current inspection of the target
    store. If the state has changed, inspect it again and review the
    changes before continuing.

# COMMANDS

`init ROOT UUID KEY_ID`
:   Initialize an empty, service-owned directory with a zero-port site.
    The first desired revision awaits activation. Confirm the revision
    through authenticated management before enabling ports.

`inspect ROOT UUID`
:   Read the selected state and check the maintenance status. A complete
    inspection reports the state digest, desired revision, last known
    good revision if present, artifact count and required key IDs.
    The `working_sha256` field identifies the current working files
    when available.

`gc ROOT UUID STATE`
:   Remove registered artifacts no longer reachable from the selected
    state. Unknown files are preserved. A pending publication journal
    prevents deletion. Check the reported `removed` count.

`backup ROOT UUID DEST`
:   Capture the selected state and its referenced artifacts in a separate
    local directory. Use an empty directory owned by the service account
    with mode 0700. The backup excludes the delivered keys and does not
    copy uncommitted edits to the working files.

`verify-restore BACKUP UUID KEY_ID`
:   Verify a locally staged native store backup using the trusted UUID
    and configured write key ID. Pass the backup directory as *BACKUP*.
    Check the returned summary and resolve any missing keys or identity
    mismatch before stopping the station. The check leaves the store
    unchanged.

`restore ROOT UUID BACKUP KEY_ID STATE_OR_none WORKING_OR_empty`
:   Restore the staged native backup into *ROOT*. For an existing target,
    supply its `state_sha256` and `working_sha256` from `inspect` in
    that order. Both describe the destination before restore.
    The literal `none` requires an absent selected state. The literal
    `empty` requires an empty working inventory. These are checked
    conditions. A successful restore selects a new desired revision
    with activation pending. Verify activation and station readiness
    separately.

`rotate ROOT UUID OLD_KEY_ID NEW_KEY_ID STATE`
:   Protect the selected data under a different delivered key. Both
    keys must be available. Rotation preserves the desired revision
    and activation state and retains the original recovery references.
    Check which key IDs are still required before retiring any key.

`retain ROOT UUID STATE KEY_ID ROOTS_JSON`
:   Replace the list of retained recovery references. Pass *ROOTS_JSON*
    as one argument containing a JSON array. Each entry has the string
    fields `manifest`, `revision` and `sha256`. An empty array clears
    the list. Review the full replacement before running garbage
    collection.

# OUTPUT AND EXIT STATUS

Check the exit status and the JSON result on standard output.
Exit status 0 means the command returned a result. An inspection can
still report `unavailable` or `unselected`. Check `maintenance.status`
and confirm that the expected digests are present before using them.

Exit status 1 indicates a failure. A failed operation can return JSON
with `status` set to `failed` and an `error` field. An unavailable
command or invalid invocation can instead print usage on standard error.
To display usage without requesting an operation, omit all arguments.

# SEE ALSO

**rpt_advanced.service.json**(5), **rpt-advanced**(8),
**rpt-advanced-management**(8)
