# Controller provenance and licenses

The console is derived from `web/console` in `cpeter1207/rpt_advanced` at
`66863dd049f78181aa5ea024f04eede60e1f6503`. Its 15 path-specific commits were
replayed at this repository's root with their original authors, author dates
and messages. The application uses the controller's published HAL, status and
WebRTC interfaces. The source controller's approved React design and
implementation checklist remain the records for accessibility and operational
acceptance. [Approved design](https://github.com/cpeter1207/rpt_advanced/blob/66863dd049f78181aa5ea024f04eede60e1f6503/docs/superpowers/specs/2026-11-27-controller-react-management-design.md) · [Implementation checklist](https://github.com/cpeter1207/rpt_advanced/blob/66863dd049f78181aa5ea024f04eede60e1f6503/docs/superpowers/plans/2026-11-27-controller-react-management-implementation.md)

The build compiles and checks the reviewed Fluent mapping against exact copies
of the controller's source contracts. When either input changes upstream,
update the paired files from a known controller revision and rerun
`npm run check` and `npm test`.

| Local input | Controller path | SHA-256 |
| --- | --- | --- |
| `contracts/repeater-management.schema.json` | `repeater-management.schema.json` | `7ccc3613622f5ad3ecea9d2f7f9d63d30d66a0beba231e9ad92f3851dde9131e` |
| `contracts/controller-react-fluent-mapping.tsv` | `docs/superpowers/specs/controller-react-fluent-mapping.tsv` | `88990588fb1414b434284c344749172168aa27a657241418e44e90328b9aebc7` |

The inherited controller terms for the application source and imported inputs
are GPL-2.0-only. [COPYING](COPYING) preserves the controller's license text.
The built app includes third-party JavaScript from the npm lockfile. Vite emits
the bundled dependency attribution in `dist/licenses.md`.

Distribution is deferred. The bundle includes Apache-2.0 `@fluent/bundle`, and
combining Apache-2.0 with GPL-2.0-only requires a licensing decision from the
appropriate rights holders before distribution. The extraction preserves the
existing terms. [Apache Software Foundation guidance](https://apache.org/licenses/GPL-compatibility.html)
