# Command reference inputs

The AMD64 Debian 13 release inventory is in `packages.txt`. Each line has
the binary package name, full Debian version, architecture and SHA-256
(from the signed trixie package list), separated by spaces. It lists
the packages named in the reference table, not the entire dependency set.
The management entry comes from the alpha5 upgrade. The controller accepts
management alpha4 too. Historical appliance versions remain in the appliance
chapter so that operators can identify an older card.

## Review a release in an isolated guest

1. Independently check the archive signature, freshness and index digests.
   Compare each selected package row with that verified index. Stage the
   reviewed archives under their binary names, for example
   `rpt-advanced-cli.deb`, in a directory called `review`.
2. Run `python3 -B tools/verify_packages.py review` before consulting the
   programs. It checks the SHA-256 and control fields in each archive. It
   does not establish trust in the index, install packages or run binaries.
3. Install the signed set and its dependencies in the disposable guest.
   Confirm the installed package versions and owners of the four programs.
   As an unprivileged user with no live station credentials and `LC_ALL=C`,
   compare stdout from `rpt-advanced --help`, `rpt-advanced-cli --help` and
   `rpt-advanced-cli help` with their respective `.help.txt` files.
   Each call must exit successfully with empty stderr. Match line endings
   and whitespace. Review the store and management usage against the two
   `.usage.txt` files. Run each helper without arguments, never in a service
   role. The management diagnostic alone does not enumerate the roles.
   Check the installed units and the corresponding source for those names.
4. Render the manual and inspect the command examples and paths against
   this same set before accepting a new edition. Keep the reviewed usage
   files independent of the programs being checked.

The alpha39 source references are `rust/standalone/src/main.rs`,
`rust/cli/src/main.rs`, `debian/control`, `debian/paired-transition` and
`doc/{configuration,install}.md` at controller tag `v0.1.0-alpha39`.
The pins identify the next comparison. They are not a passing test receipt.

On December 30, 2026 the offline Debian 13 AMD64 guest matched all eleven
archives to this inventory and checked the installed package versions and
executable owners. All five invocations above matched the reference files
byte for byte on the expected output stream. A second clean guest passed
the five package tests, rendered the manual and all five man pages, installed
the resulting data package, verified its installed files and removed it.
