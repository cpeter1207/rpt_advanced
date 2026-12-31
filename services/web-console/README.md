# RPT Advanced Console

The console manages a single RPT Advanced repeater site. The repeater hardware
normally serves the static React app through nginx. The console edits controller
configuration, displays site and port status, and provides WebRTC listening and
push to talk. Development uses an isolated fixture with synthetic controller
data and audio.

The console source is licensed under GPL-2.0-or-later. The combined browser
bundle uses GPL version 3 and includes its third-party license notices.
See [PROVENANCE.md](PROVENANCE.md) for the exact runtime licenses and
corresponding source information.

## System Management

Sign in with web console and system administration access to open **System
Management**. The console discovers `/api/v1/management/` separately on the
same origin. If the controller is stopped, open `/?view=management` to check
receipts and restart it. On installations without the service the ordinary
controller workflows remain available.

Review installed package versions and holds before upgrading. **Backups**
lists verified copies on the active destination and lets you set a recurring
schedule. Use **Backup destination** to select local storage, NFS, SMB,
OneDrive, Dropbox or Google Drive. SMB and cloud storage require an approved
profile provisioned on the appliance. Check the active storage and readiness
after changing the requested destination.

The appliance retains operation receipts. When a connection drops, the
console checks the original receipt again. After a reload, review recent
operations before starting another job. If an outcome is unknown, verify the
appliance state first. The browser keeps the current receipt link in memory.

## Development

From a standalone repository checkout, use the Node version supported by
`package.json` and run `npm ci --ignore-scripts --no-audit --no-fund`. Run
`npm run check` for lint and the Fluent catalog, `npm test` for unit tests,
and `npm run build` for production assets in `dist`. See [QUALITY.md](QUALITY.md)
for the package tests and [PROVENANCE.md](PROVENANCE.md) for the pinned contract
inputs and licensing context.

Keep operator-facing copy, including page titles and accessible labels, in
the Fluent catalogs under `src`. Add messages to the feature's `en-US.ftl`
catalog and use the same IDs in translated locale catalogs. Name the files
with canonical language tags such as `fr.ftl` or `zh-Hant.ftl`. The browser's
language preferences select the catalog, with English fallback for untranslated
messages. Render copy with `t()`, or use the approved Fluent mapping for
controller configuration labels. Leave protocol values and operator-entered
names in their original form.

Run `npx playwright install chromium`, then `npm run test:e2e` for browser
checks. Set `RPT_CONSOLE_BROWSER` to use a compatible installed browser or
`RPT_CONSOLE_BROWSER_ENGINE` to select an installed Playwright engine. Set
`RPT_CONSOLE_TEST_PORT` for a concurrent fixture on a different loopback port.

Run `npm run test:assistive` on a dedicated interactive Windows or macOS
desktop after installing the platform assets with Guidepup setup. It verifies
spoken headings and labels and the authorization-expiry announcement. Run
`npm run test:assistive -- --list` to check discovery without a screen reader.
[Guidepup machine setup](https://www.guidepup.dev/docs/guides/machine-setup)

## Debian package and nginx

Build `rpt-advanced-console` with `dpkg-buildpackage -A -us -uc`. The package
depends on nginx and installs its bundle under
`/usr/share/rpt-advanced-console/www`. The nginx includes and examples are under
`/usr/share/rpt-advanced-console/nginx` for administrator configuration.

For the primary single-site deployment, install the package on the controller
host and include `console-static.conf` in the controller's public HTTPS server.
That vhost serves the static app, the authenticated controller API and the
account endpoints on one origin.

For a separate console host, configure `separate-console-site.conf` on that host
and configure the controller's private nginx ingress to accept its dedicated
web-forwarder client certificate. Both ingresses use the console's public HTTPS
authority for browser requests and OIDC redirects. The console nginx verifies
the private controller ingress by its own DNS name and CA. Keep the forwarding
key on the console host and the backend mTLS key with the controller ingress.

The default API entry point is `/api/v1/`. The controller nginx integration
returns the `__Host-rpt-csrf` cookie in an authenticated API response. The app
reads it at write time and sends it in `X-CSRF-Token`. The account links default
to the same-origin OAuth2 Proxy endpoints. Other deployments can provide
same-origin endpoints via `rpt-api-root`, `rpt-sign-in` and `rpt-sign-out` in
the document metadata. Deliver any `rpt-csrf-token` metadata through an
authenticated document outside cacheable static assets.

Optional `rpt-browser-ice-config` document metadata can name an approved
same-origin issuer for a response containing an `iceServers` array. The href
may include a HAL-style port query template. Use short-lived browser-scoped
credentials. Without a browser issuer, the peer connection starts with its
normal host candidates. The controller can supply its own candidates through
WebRTC signaling.
