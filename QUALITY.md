# Platform and quality requirements

These are the established USBRadioPlus requirements applied to rpt_advanced.
They are requirements, not claims of completed implementation or passing tests.

## Supported platforms

| Operating system | Architecture | Target |
| --- | --- | --- |
| Debian 13 (Trixie) | amd64 | Intel/AMD PC |
| Debian 13 (Trixie) | arm64 | 64-bit Raspberry Pi |

Build and installation testing uses the necessary ASL3 packages. Debian 12 is
aspirational and is built manually only when explicitly requested.

## Required quality gate

- No compiler errors or warnings; compile with warnings treated as errors.
- Formatting checks, Ruff, ShellCheck, Cppcheck, Clang-Tidy, Rustfmt, Clippy,
  and Rustdoc must pass for their applicable source types. Validation must not
  modify source files.
- No dead code or diagnostic suppression used to conceal defects.
- Rust production code has concise Rustdoc. The metadata shim and public C
  adapter headers have concise Doxygen comments. Both applicable documentation
  checks run with zero errors or warnings. Publish generated documentation to
  GitHub Pages after a merged pull request.
- Unit, functional, and integration tests must pass on Debian 13 amd64 and
  arm64. Require 100% line and branch coverage of production code on Debian 13
  amd64 only.
- Build, packaging, and installation checks must pass on native Debian 13 amd64
  and arm64.
- A production push runs only formatting, lint, and static analysis. It does
  not run Rustdoc/Doxygen, the platform matrix, coverage, packaging, or
  installation checks.
- The complete gate runs for every pull request and is required before merging.
  A release relies on the successful gate already run for the merged pull
  request and performs only release-artifact validation; it does not repeat the
  complete gate.

The complete pull-request gate runs platform-independent formatting, lint,
static analysis, Rustdoc, and applicable Doxygen checks once, concurrently
where independent, before the native Debian 13 platform matrix. Run platform
tests concurrently. Keep failures tied to real validation failures, not fragile
environmental or timing assumptions.

Coverage selects the instrumented workspace reviewer immediately after the
workspace tests, before installation fixtures can change build inputs.
Standalone and managed EchoLink then execute that same pinned binary
without calling Cargo again.
Install a compatible `rpt-advanced-lang-en-us` from signed APT before
compiling test targets or running Clippy on all targets. The test-only
fixture reads `/usr/share/rpt-advanced/messages/v1/en-US.ftl` at compile
time. Isolated loader tests seed private package and override directories
from that fixture. Runtime binaries read only the installed data.
Stage both the language pack and `rpt-advanced-defaults` from the same
verified archives in the isolated TURN and managed EchoLink reviewers.
The extracted SDK alone does not provide those files.

Before releasing this consumer, confirm the language package has passed
its own release gate and has the same hash in the signed Debian 13 amd64
and arm64 indexes. Check a clean Standalone install and an upgrade. Verify
the shared data file belongs only to the language package. Hold controller
and media binaries fixed through a data upgrade and downgrade. Check the
running catalog, separate activation, all three output forms and speech
cache invalidation on changed wording.

`make check` runs the Rust workspace tests. `make rust-check` runs Rustfmt,
Clippy with warnings denied, Rustdoc with warnings denied, and the workspace
tests. `make rust-coverage` reports production Rust coverage on Debian 13 amd64
using `nightly-2025-06-24` with LLVM branch instrumentation, `llvm-tools-preview`,
and `cargo-llvm-cov`. Normal builds and tests use pinned Rust 1.88.0. Source
builds require Cargo and rustc 1.88 or newer. The RPT quality image installs
genuine compiler packages from signed Debian trixie-backports to satisfy the
package build dependencies, while Rustup supplies the pinned build compiler.
Both compilers pass an optimized atomic trait-object regression required by
the SIP signaling dependency. Other shared providers retain their own MSRVs.
The dependency-free `rptadv-jitter-client` wrapper explicitly retains Rust 1.85
so separately released protocol providers can continue to reuse it.
The only production C checks cover the
metadata shim and C-compatible public adapter headers; no C controller archive
or legacy controller headers are packaged.

## Test containers

Provide prebuilt clean ASL3 test images for native Debian 13 amd64 and arm64
installation tests. Provide images derived from those clean images with
rpt_advanced installed for functional and integration tests. Build new installed
images for every release.

Clean up project-owned stale test containers at test start and on test exit,
whether tests pass or fail. Do not remove unrelated containers.

Use the deterministic launcher maintained in `rpt_advanced-workflows` for every
explicitly started test container. It labels only project-owned containers,
cleans those labels before launch, and installs an exit cleanup trap. Quality
images intentionally use their published `latest` tags; do not replace that
policy with ad-hoc local builds during normal validation.

## Radio signaling and hardware admission contract

`make radio-interlock-check` compiles a hardware-free C consumer against the
installed radio ABI 5 and GPIO ABI 1 shared objects. Required descriptor tails
must be present; missing functionality is a failure, not a skipped test. The
test is part of `make check` and the source archive. Its C formatting and static
analysis run with the platform-independent checks.

Candidate provider revisions and runtime/development packages are pinned in
`.github/dependencies.json`. Install those packages into the disposable native
Debian 13 test image before running the target. No provider source is copied
into the controller, and no static provider is linked. `readelf -d` and `ldd`
can confirm the versioned libraries used by `build/test_radio_interlock`.

Seven covered ports and a separate ordinary hardware context exercise normalized
receive snapshots, independent CTCSS assignments, native DCS, exact callback
spans, live inhibit, fresh arm epochs, fault invalidation and safe shutdown.
The transport fixture is test-only. This does not qualify physical watchdogs,
pin mappings, power gates, or post-DAC attenuation.

## Workflow separation

Workflow implementations reside in
[rpt_advanced-workflows](https://github.com/cpeter1207/rpt_advanced-workflows).
Production-repository callers follow that repository's `main` branch so workflow
fixes do not require caller-pin changes. The push caller runs only formatting,
lint, and static analysis; the pull-request caller runs the complete quality
gate. A workflow-only update must not itself start a production build/test
cycle.

Validate workflow changes independently of production tests so a broken
production workflow can be repaired without a circular gate dependency.

## Setup status

The reusable workflows are active. Branch protection requires the full
pull-request quality gate, pull requests, linear history, and resolved review
conversations, and prohibits force pushes and branch deletion. The gate runs
applicable checks for the source types present. Ruff covers the Python
fixtures, Cppcheck covers the remaining C-native checks, and Doxygen validates
public adapter headers. Rustfmt, Clippy, Rustdoc, and 100% line and branch
coverage cover the surviving Rust production code.

See [implementation status](doc/implementation-status.md) for the distinction
between tested components and the remaining module, container, release, and
documentation-publication work. Version-tag releases invoke the reusable release
workflow, which verifies release images and artifacts without repeating the
complete pull-request gate before publishing the source archive and checksum.
