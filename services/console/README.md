# RPT Advanced Console

The console manages a single RPT Advanced repeater site. The repeater hardware
normally serves the static React app through nginx. The console edits controller
configuration, displays site and port status, and provides WebRTC listening and
push to talk. Development uses an isolated fixture with synthetic controller
data and audio.

HAL link handling, configuration validation, status interpretation and the
radio protocol have code paths independent of the React views. That boundary
allows later evaluation for reuse by mobile clients. Review reuse rights and
dependency licenses against [PROVENANCE.md](PROVENANCE.md) before sharing or
distributing application code.

## Development

From a standalone repository checkout, use the Node version supported by
`package.json` and run `npm ci --ignore-scripts --no-audit --no-fund`. Run
`npm run check` for lint and the Fluent catalog, `npm test` for unit tests,
and `npm run build` for production assets in `dist`. See [QUALITY.md](QUALITY.md)
for the package tests and [PROVENANCE.md](PROVENANCE.md) for the pinned contract
inputs and licensing context.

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
