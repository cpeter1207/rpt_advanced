% RPT_ADVANCED.SERVICE.JSON(5)

# NAME

rpt_advanced.service.json - select a station configuration store and identify the station and API credentials

# SYNOPSIS

`/etc/rpt_advanced/rpt_advanced.service.json`

    rpt-advanced --check-config /etc/rpt_advanced/rpt_advanced.service.json

# DESCRIPTION

The packaged controller reads this JSON document at startup. It identifies
the configuration store and the credentials needed to use it. Make station
edits through the configuration service. The station settings and their
revisions live in the store.

Keep the document in UTF-8 and at most 64 KiB. Use a regular file owned by
root or the service user. Deny write access to the group and to other users.
Use credential names in this document. Keep private keys, certificates and
passwords in the provisioned credential store.

# REQUIRED FIELDS

**store_path**

:   Absolute path to the service-owned store. Do not use a parent directory
    component (`..`). The example uses `/var/lib/rpt-advanced/configuration`.

**store_uuid**

:   UUID of the intended store. Use the identity assigned when the store
    was created. Copying the UUID of a different station will prevent the
    controller from opening the intended store.

**write_key_id**

:   Credential identifier for writes to this store. Keep this identifier
    consistent with the keys provisioned for the service.

**listen**

:   Loopback socket address of the HTTPS listener, for example
    `127.0.0.1:8443`.

**authorities**

:   Array of accepted HTTP authorities. For example, the shipped document
    lists `localhost:8443`.

**server_chain** and **server_key**

:   Supply an ordered array of certificate credential names for the server
    chain and a single credential name for the associated private key.

**client_issuers** and **clients**

:   Supply an array of trusted issuer credential names and an array of
    client records. Each record gives an **identity** and a
    **leaf_certificate** credential name. The optional
    **browser_principal_proxy** flag defaults to false. Enable it only for
    a client specifically provisioned as a trusted browser proxy.

The four required arrays must each contain between 1 and 32 entries.

# OPTIONAL FIELDS

**origins**

:   Array of allowed browser origins, with at most 32 entries.

**refresh_client_pins**

:   When true, enable client pin refresh from
    `/etc/rpt_advanced/api-client-pins.json`. The default is false.

**access**

:   Object containing an absolute **account_socket** path without parent
    directory components and an HTTPS **issuer** URL. Omit user information,
    query strings and fragments from the URL.

**voice_messaging**

:   Object containing an optional **retention_days** integer. A positive
    value sets the voice message age limit. Zero or omission leaves the
    age limit unset. Mailbox size limits still apply.

**webrtc_bind_address** and **webrtc_turn_credential**

:   Specify a unicast IP address when configuring the WebRTC bind address.
    The controller rejects unspecified and multicast addresses. A TURN
    credential reference also requires a bind address.

# CHECKING THE FILE

Run the check shown above with the service account's access to the selected
store and credentials. It validates the selected configuration without
opening the radio. If it fails, check the file ownership and mode, the
store path and UUID, and the credential names before changing the service.

# FILES

`/usr/share/doc/rpt-advanced/examples/rpt_advanced.service.json`

:   Example supplied by the controller package. Use the station's own
    UUID and credential references when provisioning a station.

# SEE ALSO

**rpt-advanced**(8), **rpt-advanced-cli**(1)
