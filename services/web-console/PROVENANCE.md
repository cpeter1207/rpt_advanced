# Controller provenance and licenses

The console is derived from `web/console` in `cpeter1207/rpt_advanced` at
`66863dd049f78181aa5ea024f04eede60e1f6503`. Its 15 path-specific commits were
replayed at this repository's root with their original authors, author dates
and messages. The application uses the controller's published HAL, status and
WebRTC interfaces. The source controller's approved React design and
implementation checklist remain the records for accessibility and operational
acceptance. [Approved design](https://github.com/cpeter1207/rpt_advanced/blob/66863dd049f78181aa5ea024f04eede60e1f6503/docs/superpowers/specs/2026-11-27-controller-react-management-design.md) · [Implementation checklist](https://github.com/cpeter1207/rpt_advanced/blob/66863dd049f78181aa5ea024f04eede60e1f6503/docs/superpowers/plans/2026-11-27-controller-react-management-implementation.md)

The build compiles and checks the reviewed Fluent mapping against the bundled
controller schema. The schema includes the AllStarLink codec contract from
controller revision `50b748357542a3710be7700eff3840c70a890769` and the TX settle
grace period. It also carries RF DTMF decoder gain from controller revision
`926cd65d1f8e4cc666bf2e5a07978870962c0ad5`. The mapping extends the original
controller catalog with contextual labels for these settings. The bundled telemetry
contract includes the default courtesy sequence, level and delay. The obsolete
controller restore action has been removed from the label mapping. Appliance
backup and restore use the separately discovered management API.
When either input changes, rerun `npm run check` and `npm test`.

| Local input | Controller path | SHA-256 |
| --- | --- | --- |
| `contracts/repeater-management.schema.json` | `repeater-management.schema.json` | `87dc56b5f3e3d95d17469d76878b5b4a7054a9d0567a1bb352b41ff0dee74d49` |
| `contracts/controller-react-fluent-mapping.tsv` | Based on `docs/superpowers/specs/controller-react-fluent-mapping.tsv` | `4cb8a5f574a6459dd25e03be03d287b6b1df24d092ece6f94bf744b18d68e23a` |

## Console license and browser dependencies

The console source and its contract inputs are licensed under
GPL-2.0-or-later. [COPYING](COPYING) contains GPL version 2 and
[COPYING-GPL-3](COPYING-GPL-3) contains GPL version 3. The combined browser
bundle is conveyed under GPL version 3, which is compatible with its
Apache-2.0 dependency. [Apache Software Foundation guidance](https://www.apache.org/licenses/GPL-compatibility.html)

| Runtime component | License |
| --- | --- |
| `@fluent/bundle` | Apache-2.0 |
| `lucide-react` | ISC with MIT notices for inherited Feather icons |
| `react`, `react-dom`, `scheduler` | MIT |

The npm lock file records exact versions and integrity hashes. Vite retains
third-party attribution in `dist/licenses.md`. The build adds the complete
GNU GPL version 3 and Apache-2.0 texts and Fluent's upstream notice, which is
absent from its published npm package. [Fluent 0.19.1 license and notices](https://github.com/projectfluent/fluent.js/tree/88582193c29a689241a4f7b2ca7086c802840264)

Release assets include a corresponding source archive built from the same
revision and identified in the bundle's license document. The archive
includes Debian build instructions, compiler inputs, and the npm lock file
that identifies exact dependencies. To unpack it, extract the release's
source archive and run `dpkg-source -x` on its `.dsc` file. Then follow the
development and Debian package instructions in [README.md](README.md).
Distributors must keep the matching source available to binary recipients.
[GNU GPL version 3](https://www.gnu.org/licenses/gpl-3.0.en.html)
