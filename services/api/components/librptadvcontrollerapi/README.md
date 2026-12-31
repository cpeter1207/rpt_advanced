# Controller authoring and OpenAPI

`librptadvcontrollerapi1` stages authorized resource edits and describes public routes. It has no
network listener, station handle, or persistence. Install
`librptadvcontrollerapi-dev` for the C header and `pkg-config` metadata.
Use `pkg-config --cflags --libs rptadvcontrollerapi` to link a consumer.
The [C example](tests/descriptor_smoke.c) checks both outcomes and ownership.

## Use the descriptor

Call `rptadv_controller_api_descriptor_v1` and verify the major version,
table size and both function pointers. Supply two buffers. The first is
trusted context assembled by the authenticated route handler from its
current public authoring projection and access policy. Never accept this
buffer from an HTTP client. The second contains the original request body.

```json
{
  "mode": "patch",
  "prior": {"configuration": {}},
  "writable": ["/configuration"],
  "server_owned": ["/_links", "/meta"],
  "secret_slots": ["/configuration/password"]
}
```

Use `patch` for ordinary resources, `draft` for operation drafts and
`replace` for a complete body. Only command profiles with the controller’s
malformed-admin-array policy use `admin_patch` and `admin_replace`.
Keep the context within 2 MiB and the body within 1 MiB. The controller’s
operation, pointer, depth and intermediate stage limits still apply.

On success, adopt public fields only after normal domain validation.
Process separate private tokens in policy order. An omitted slot has no
edit. A null data pointer indicates removal. Never log tokens or the
request buffer. Wipe the request and call `release` once on the returned
owner before unloading the provider. On failure no handle is returned.
The operation index is zero-based or `SIZE_MAX` when inapplicable.

## Generate the public OpenAPI document

Alpha2 appends `describe` to the v1 table. The alpha1 prefix and SONAME 1
are unchanged. Existing binaries keep using `stage` and `release`. A caller
using the new field must require `librptadvcontrollerapi1 (>= 0.1.0~alpha2-1)`
and check the descriptor size before reading the field.

Build the description from the configured mount, the available live owners
and the installed status profile. Keep this input private to the host.
Supply at most 1 MiB of JSON, for example

```json
{
  "mount": "/api/v1",
  "webrtc": true,
  "preview": false,
  "access": true,
  "voice": false,
  "commissioning": false,
  "stream_profile": {}
}
```

A successful result has one public document and zero private edits. Call
`release` once after copying the document. Invalid arguments return -1.

The [Rust route contract](src/contract) supplies the shared identifiers
and method table. Use the presentation feature for public response types.
The dynamic library owns JSON staging and document generation. The host
owns authentication, live state and effects.

## Verification

The [original staging code and tests](https://github.com/cpeter1207/rpt_advanced/tree/5751f384/rust/core/src/management)
use the same pinned JSON decoder. Run `make ci` on Debian 13 and the
production coverage gate on amd64. See [QUALITY.md](QUALITY.md).
