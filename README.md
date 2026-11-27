# Console development

The console is a static React app backed by the controller's HAL API. Build from
the repository checkout so the catalog compiler can read the approved Fluent
mapping and JSON schema.

- Run npm ci once with a Node version supported by package.json.
- Run npm run check and npm test for the catalog and unit checks.
- Run npm run build for static assets in dist.
- Run npx playwright install chromium, then npm run test:e2e for browser
  checks. RPT_CONSOLE_BROWSER can point to a compatible installed executable.
  Set RPT_CONSOLE_BROWSER_ENGINE to choose chromium, firefox or webkit. Install
  that engine with Playwright before running its tests. Set
  RPT_CONSOLE_TEST_PORT for a concurrent fixture on a different port.

The test server runs on loopback with synthetic controller data and audio.

## Assistive technology tests

Run npm run test:assistive on a dedicated interactive Windows or macOS
desktop after installing the platform assets with Guidepup setup. It uses
the platform screen reader in a headed browser. Use the installed browser
selected by the Guidepup runner or set the browser options above. The suite
checks spoken headings and scope labels and the authorization-expiry
announcement. Use npm run test:assistive -- --list to check discovery
without starting a screen reader.
[Guidepup machine setup](https://www.guidepup.dev/docs/guides/machine-setup)

## Ingress integration

Serve the static assets alongside the same-origin controller API using the
existing authenticated deployment. Keep the API prefix outside the static
asset handler. The default HAL entry point is /api/v1/. The ingress can provide
a different same-origin entry point in the rpt-api-root document metadata.

Use the deployment's existing authenticated session and CSRF exchange. An
ingress that uses X-CSRF-Token can supply the current user's token via
rpt-csrf-token in the authenticated document. Keep that delivery outside
cacheable static assets. Optional rpt-sign-in and rpt-sign-out document
metadata point at the deployment's same-origin account links.

Optional rpt-browser-ice-config document metadata can point to an approved
same-origin credential issuer. The href may include a HAL-style port query
template. The authorized response provides an iceServers array with browser
RTCIceServer entries. Use short-lived browser-scoped credentials. Keep
controller systemd credentials at the controller. Without a browser issuer,
the peer connection starts with its normal host candidates. The configured
controller can supply its own candidates through WebRTC signaling.

The implementation checklist records the remaining release and accessibility
evidence.
