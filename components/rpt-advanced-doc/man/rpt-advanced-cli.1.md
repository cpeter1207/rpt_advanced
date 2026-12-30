% RPT-ADVANCED-CLI(1)

# NAME

rpt-advanced-cli - inspect and operate a local RPT Advanced station

# SYNOPSIS

    rpt-advanced-cli [--url URL] [--ca FILE] [--cert FILE]
                     [--key FILE] COMMAND
    rpt-advanced-cli --help
    rpt-advanced-cli help

# DESCRIPTION

**rpt-advanced-cli** uses a client certificate to access the local HTTPS
API. Start with `discover` to see the links available to your identity.
Use `get` to read a resource and its current entity tag before editing it.

A *REL* names a relation in the API root's `_links` object. An *HREF*
is a link path on the same origin, starting with a single slash and
containing no fragment. Use the paths returned by the API.

# CONNECTION OPTIONS

Put these options before the command.

`--url URL`
:   Set the API root. The default is `https://localhost:8443/api/v1/`.
    The host must resolve only to loopback addresses. Omit user information,
    query strings and fragments. The client does not follow redirects.

`--ca FILE`
:   Read trusted server CA certificates in PEM format.
    The default is `/etc/rpt_advanced/cli/server-ca.pem`.

`--cert FILE`
:   Read the client certificate chain in PEM format.
    The default is `/etc/rpt_advanced/cli/client.pem`.

`--key FILE`
:   Read the client private key in PEM format.
    The default is `/etc/rpt_advanced/cli/client.key`.

# READING STATUS AND RESOURCES

`discover [REL|HREF]`
:   Print the links advertised by the selected resource or the API root.

`get [REL|HREF]`
:   Print the selected resource or the API root. When the server returns
    an ETag, the client writes it to standard error.

`status [REL]`
:   Read station status. An optional relation selects a link on the status
    resource. The `rpt:` prefix is optional here.

`status snapshot [--site] [--port ID]... [--topics LIST]`
:   Assemble one point-in-time capture into a single JSON document.
    With no selectors, read the site summary. Use `--site` to include
    the site, repeat `--port` for each port resource ID, and supply a
    comma-separated list to `--topics`. If the capture expires, request
    a fresh snapshot.

# EDITING A RESOURCE

    put REL|HREF --if-match ETAG FILE|-
    patch REL|HREF --if-match ETAG FILE|-
    post REL|HREF --if-match ETAG FILE|-
    delete REL|HREF --if-match ETAG

Supply the strong ETag from `get` for that exact resource. Preserve the
double quotes around the tag when passing it through the shell.
If the resource has changed, read it again and review the change before
submitting a new edit.

Use a HAL JSON body for `put` and `post`, and a JSON Patch document for
`patch`. A single `-` reads the body from standard input. The body limit
is 4 MiB. The `delete` command takes no body.

# OPERATIONS

`operation draft [--request UUID]`
:   Create a draft and return its receipt.

`operation submit-draft HREF --if-match ETAG`
:   Submit the draft with its current strong ETag and wait for completion.

`operation submit FILE|- [--request UUID]`
:   Submit an operation document in the format required by the server.
    Set `configuration.submitted` to `true`. Read from a file or use
    `-` for standard input. Wait for completion.

`operation show HREF`
:   Read the current receipt once.

`operation wait HREF`
:   Follow the existing receipt until the operation completes, fails or
    remains pending at the polling deadline.

`apply [--request UUID]`
:   Request activation of the desired configuration and wait for the result.

`reload [--request UUID]`
:   Request a checked reload of the working JSON files and wait for the
    result. The request uses the current desired revision's ETag and
    the working files' fingerprint.

Where accepted, `--request` supplies the request UUID. Otherwise the
client generates one. Save the receipt path printed on standard error.
If a wait ends while the operation is pending, use `operation show` or
`operation wait` with that path before deciding whether to issue another
request. A pending receipt can still complete.

# RADIO TUNING

`tune PORT-HREF`
:   Acquire a maintenance lease on the selected port. Send one
    `radio_maintenance` JSON object per input line. The client prints
    the result of each completed action. Enter `quit` or close standard
    input to end the session and request release of the lease.

# EXAMPLE

Read a site summary using the configured client credentials.

    rpt-advanced-cli status snapshot

# OUTPUT AND EXIT STATUS

The client writes JSON results to standard output. ETags, receipt paths
and diagnostics go to standard error. A rejected or indeterminate
operation can print its receipt even when the command fails.

The exit status is 0 on success and 1 on error. Check the exit status
even when a receipt was printed. Use `--help` or `help` alone to print
usage without connecting.

# SEE ALSO

**rpt-advanced**(8)
