# RPT Advanced Console development rules

Follow [QUALITY.md](QUALITY.md) and the [controller provenance](PROVENANCE.md).
The browser consumes the published HAL, status and WebRTC contracts. The
controller retains configuration, runtime and transmit authority. Keep controller
requests same-origin, use the approved OIDC and CSRF flow, and keep tokens,
credentials and live media metadata out of durable browser storage and logs.

Use native buttons for in-console navigation and actions. Reserve HTML anchor
elements for links to external websites. Open external links in a new browser
tab with `target="_blank"` and `rel="noopener"`. Preserve keyboard activation
and focus behavior when changing navigation or skip controls.

Keep required accessibility behavior and the documented pending acceptance
work. Verify changes against the isolated controller fixture. Live-node
deployment and release publication require explicit authorization.

Run the applicable targeted checks before a local recovery commit. Follow the
shared RPT Advanced quality baseline for pushes, pull requests and releases.
Use the workflow companion for reusable CI implementation. Keep scratch
evidence under ignored `.work/`. When using containers, start them via the
project's labeled launcher with a freshly verified image digest and clean only
containers owned by that run.
