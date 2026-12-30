% RPT-ADVANCED(8)

# NAME

rpt-advanced - check or run the RPT Advanced standalone radio controller

# SYNOPSIS

    rpt-advanced --check-config <FILE>
    rpt-advanced --check-providers
    rpt-advanced --foreground <SERVICE-JSON>
    rpt-advanced --help

# DESCRIPTION

**rpt-advanced** runs the station as an unprivileged Linux service.
On a packaged installation, systemd starts the controller as
`rpt-advanced` when the service JSON file exists. The file selects
the station's configuration store and identifies the credentials the
station needs.

Use the packaged service to run the station. For a configuration check,
use the service account's access to the store and the same systemd
credentials. A copy of the example file alone cannot provision a station.

# OPTIONS

`--check-config` *FILE*
:   Read the service JSON document and check the selected configuration
    without opening radio hardware. The argument is the provisioning
    document. Supply the path to that file, even when checking a change
    to the store. On success the program prints `configuration valid`.
    Review warnings on standard error.

`--check-providers`
:   Load and validate the installed runtime providers. On success the
    program prints `runtime providers valid`. This check takes no file
    argument.

`--foreground` *SERVICE-JSON*
:   Start the station using the specified service JSON file and keep
    running in the foreground. The controller refuses to start as root.

`--help`
:   Print usage and exit.

# FILES

`/etc/rpt_advanced/rpt_advanced.service.json`
:   The service JSON file used by the packaged unit. Use a regular file
    owned by root or the service account. Only the owner may have write
    permission. The maximum size is 64 KiB.

`/usr/share/doc/rpt-advanced/examples/rpt_advanced.service.json`
:   The example supplied by the controller package. Set the actual store
    path, store UUID, key ID and service settings before use. Provision
    the matching credentials separately.

# RELOADING THE STATION

After editing the working JSON files, request a checked reload and
inspect the service journal.

    sudo systemctl reload rpt-advanced
    sudo journalctl -u rpt-advanced -n 50 --no-pager

The packaged reload command waits for confirmation from the station.
If it times out, use the boot ID and request ID in the journal to check
the original receipt and the active revision through the authenticated
API before requesting another reload.

# SIGNALS

**SIGHUP**
:   Request a checked reload of the working JSON store. Check the result
    before assuming the changes took effect.

**SIGINT**, **SIGTERM**
:   Request an orderly shutdown.

# EXIT STATUS

**0**
:   The check succeeded, help was displayed or the station stopped normally.

**1**
:   A check failed or the station reported a startup or runtime failure.

**2**
:   The invocation was invalid.

**75**
:   The station requested a service restart. The packaged unit restarts it.

**76**
:   The station requested a host reboot. The packaged unit processes this
    request after a successful shutdown.

# SEE ALSO

**rpt-advanced-cli**(1), **rpt_advanced.service.json**(5)
