# Platform and quality requirements

The RPT Advanced shared baseline applies to this repository. Debian 13 amd64
and arm64 are the supported build and installation targets. Debian 12 checks
run only on request. The console Debian package is architecture-independent.

Run applicable formatting, lint and static checks for pushes. The complete
pull-request gate runs the source checks once, then runs the native Debian 13
build, tests, packaging and staged-install checks on amd64 and arm64. Require
100% line and branch coverage of production code on amd64. Report the evidence
from the affected checks and resolve failures before merging. Releases use a
merged revision that passed the complete gate and verify release artifacts.

| Check | Command |
| --- | --- |
| Install the locked build dependencies | `npm ci --ignore-scripts --no-audit --no-fund` |
| JavaScript lint and Fluent contract validation | `npm run check` |
| Unit tests | `npm test` |
| Browser workflows against isolated controller data | `npm run test:e2e` |
| Combined production line and branch coverage | `npm run coverage` |
| Production bundle | `npm run build` |
| Debian package | `dpkg-buildpackage -A -us -uc` |
| Package metadata and nginx fixture | `python3 tests/test_console_package.py ../rpt-advanced-console_*_all.deb` |
| Installed package metadata and nginx fixture | `python3 tests/test_console_package.py --installed` |

Browser CI uses the workflow companion's isolated runners. The ordinary
browser suite includes virtual assistive technology checks. The real Guidepup
suite needs a dedicated interactive desktop. Physical browser, assistive
technology, deployment and radio acceptance remain tracked in the approved
design and its checklist.

The Debian 13 amd64 coverage gate runs the unit and browser suites with
matching source counters in disposable builds. CI runs the browser suite in
two shards on native runners, with four workers each; only the first shard
collects the unit counters. The required aggregate verifies that every discovered
browser case ran and reported coverage exactly once. Local coverage stays
single-worker. It counts every authored
runtime JS and JSX file and reports uncovered code in `coverage/summary.json`
and `coverage/combined.json`. The regular bundle and Debian package use the
unmodified sources.

## Adaptive layout checks

Use the site and port views at compact and expanded widths. The layout follows
Material 3's adaptive size classes and keeps the original navigation and
radio footer landmarks in their DOM order. Check a 320 CSS pixel viewport, a
compact landscape viewport, text resizing, and right-to-left content. Console
controls use 48 CSS pixel touch targets and the browser retains pinch zoom.
[Material adaptive layout](https://developer.android.com/codelabs/adaptive-material-guidance)

On iOS, check that the header, navigation, and radio footer respect safe areas
in both orientations. Focus should remain visible through zoom, screen-reader
navigation and an open onscreen keyboard. Use the browser and assistive
technology qualification for those checks. The fixture checks size and reflow,
and the device matrix records the actual environment used.
[Apple layout guidance](https://developer.apple.com/design/human-interface-guidelines/layout)

## Operator usability checks

Use the configuration, radio and connection workflows to review console
usability. [IxDF user interface guidelines](https://ixdf.org/literature/article/user-interface-design-guidelines-10-rules-of-thumb)

- Verify that Save shows progress and the controller's outcome in the editor.
  Routine meter and keying changes stay visible and quiet.
- Check familiar radio terms, friendly port and link names, consistent action
  labels, and persistent field instructions for constrained values.
- Check Back, forward navigation, draft retention after a rejected request,
  and a deliberate retry. When transmission of a command is uncertain, keep
  its receipt or error visible so the operator can verify the outcome.
- Check native input validation, discrete choices when available, confirmation
  of disruptive actions, and recovery guidance specific to the errors shown.
- Check that frequent actions work directly. One Save applies a settings
  draft. Keyboard shortcuts and DTMF remain available while navigating.
  Keep detailed diagnostics off the front panel.

Keep reusable workflow implementation in the companion repository and verify
workflow-only changes there independently of production test results.
