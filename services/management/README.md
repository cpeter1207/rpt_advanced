# RPT Advanced Management

This package runs the appliance management API and its local jobs on Debian 13.
See the [service design](docs/superpowers/specs/2026-12-13-management-service-design.md)
for the trust model and the [operator guide](OPERATIONS.md) for backup,
recovery and upgrade procedures.

## Building and checking a candidate

Use the pinned Rust toolchain and Cargo.lock. The shared quality workflow uses
the project's Debian 13 image and labeled launcher. In that environment run
`make -j2 lint static-analysis` before pushing. The PR gate runs
`make -j3 quality`, then `make platform-verify` on native amd64 and arm64
and `make coverage` on amd64. The latter uses the pinned nightly LLVM tools,
merges duplicate object counts at identical source locations and checks all
production lines and branch outcomes. The integration checks use signed
Product and schedule libraries, a disposable store, generated test identities
and nginx on loopback. No controller or mount is enabled by the package build.

* `src/listener.rs` terminates the private HTTPS hop. `src/api` implements
  conditional requests, OpenAPI, the durable ledger and schedule claims.
* `src/worker.rs` verifies the connecting UID, admits one mutating job and
  persists its intent before acknowledging it. `src/system`, `src/destination`
  and `src/archive` handle fixed local operations. Keep these privileges
  out of the HTTP process.
* `rust/store-maintenance` loads the installed Product maintenance descriptor
  v1 from the Debian multiarch directory. Its CLI and binary path are stable.
  The configuration graph, validation and writer lease remain in Product.
* `tests/installed.py` checks the owner and exercises the actual helper with
  synthetic data. Run it with `--owner rpt-advanced` on the alpha29 reference
  installation and `--owner rpt-advanced-management` after the paired upgrade.

## Release boundary

Starting in alpha2, the HTTPS listener waits up to six seconds for a running
dispatch to release the ledger before rotating the invocation ID. A later
failure still reaches systemd for restart. Concurrent edits continue to
return an immediate conflict while the ledger is busy.

The first management release is `0.1.0~alpha1-1`. The standalone controller
from `0.1.0~alpha30-1` requires management. Management breaks and replaces
earlier controller file owners. Depending directly on Product and the CLI
avoids a Debian dependency cycle and keeps offline maintenance possible.
The schedule provider must be at least `0.1.0~alpha3-1`. No SONAME changes.

The tag workflow publishes the tested package set to this private repository.
The source tarball uses a build input allowlist. It excludes the private design,
git history and local test work. Verify the tested tree, both architectures,
the source tarball and all release hashes before transferring approved artifacts
to signed intake. A private tag alone cannot satisfy appliance delivery.
