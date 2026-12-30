# RPT Advanced operator documentation

The Debian package `rpt-advanced-doc` installs the offline manual at
`/usr/share/doc/rpt-advanced-doc/index.html` and five Unix man pages.
Open the HTML locally or use `man rpt-advanced` to read the controller reference.

Build on Debian 13 with Python 3 and Pandoc. Run
`bash build-package.sh 1.0.0-1 out` to produce the architecture-independent package.
For the renderer and package tests, install mandoc, groff-base and bsdextrautils
and run `python3 -B -m unittest discover -s tests -v`. Run
`bash tests/transition.sh` as root in a disposable guest or container to exercise
installation, upgrade, downgrade and removal in a temporary dpkg root.

The [command reference inputs](tests/help/README.md) identify the signed
programs used to check the manual. Pull requests exercise both native
architectures. A version tag publishes the package and corresponding source
after the merged tree passes those checks.
