import { expect, test } from "./runner.js";
import { installFixture, port } from "./fixture.js";

test("Diagnostics shows the negotiated codec only when the controller reports it", async ({ page }) => {
  await installFixture(page, { statusSnapshot: (selection, snapshot) => {
    if (selection.ports.includes(port)) snapshot.status.ports[port].links = {
      active: { type: "allstarlink", node: 123456, state: "connected", media: { codec: "g722" } },
      wide: { type: "allstarlink", node: 123458, state: "connected", media: { codec: "slin@44100" } },
      legacy: { type: "allstarlink", node: 123457, state: "connected", media: { received_packets: 17 } },
    };
    return snapshot;
  } });
  await page.goto("/?view=diagnostics&port=" + port);
  const codec = page.getByRole("row").filter({ has: page.getByRole("rowheader", { name: "Codec", exact: true }) });
  await expect(codec).toHaveCount(2);
  await expect(codec.getByRole("cell", { name: "G.722", exact: true })).toBeVisible();
  await expect(codec.getByRole("cell", { name: /Signed linear PCM.*44,100[^\d]*Hz/ })).toBeVisible();
});

test("Diagnostics keeps an opaque telemetry reason out of the public status table", async ({ page }) => {
  const reason = "b7399865-cc81-4e18-9177-95978a13d2f0";
  await installFixture(page, { statusSnapshot: (selection, snapshot) => {
    if (selection.ports.includes(port)) snapshot.status.ports[port].telemetry = {
      "14": { id: "14", category: "message", audience: "local", phase: "failed", reason },
    };
    return snapshot;
  } });
  await page.goto("/?view=diagnostics&port=" + port);
  const main = page.getByRole("main");
  const telemetry = main.getByRole("table", { name: /Telemetry.*14/ });
  const row = telemetry.getByRole("row").filter({
    has: page.getByRole("rowheader", { name: "Reason", exact: true }),
  });
  await expect(row.getByRole("cell")).toHaveText("Unavailable");
  await expect(main).not.toContainText(reason);
});

test("Diagnostics preserves link meters and masks embedded connection identifiers", async ({ page }) => {
  const id = "8fd247d5-ba11-4325-a076-4d817e670bc6";
  const chain = "link:" + id + ":egress";
  const stage = "opus_encoder_input";
  const signal = "mono";
  await installFixture(page, { statusSnapshot: (selection, snapshot) => {
    if (!selection.ports.includes(port)) return snapshot;
    const owner = snapshot.status.ports[port];
    const entity = { type: "link", id, generation: "1" };
    owner.links = { [id]: { type: "webrtc", state: "connected", connection_generation: "1",
      name: "Browser radio", media: { source_name: chain, sent_packets: 15 } } };
    owner.graphs = { [chain]: { chain_id: chain, direction: "egress", entity, graph_generation: "1",
      stages: [{ id: stage, state: "active", signals: [signal] }] } };
    owner.meters = { [chain + ":" + stage + ":" + signal]: {
      port_id: port, chain_id: chain, stage_id: stage, signal, entity,
      graph_generation: "1", measurement_epoch: "1", monotonic_ms: snapshot.monotonic_ms,
      freshness_ms: 10000, quality: "valid", signal_state: "present", peak_dbfs: -17,
    } };
    return snapshot;
  } });
  await page.goto("/?view=diagnostics&port=" + port);
  const main = page.getByRole("main");
  await expect(main.getByRole("table", { name: "Browser radio", exact: true })).toBeVisible();
  const diagnostics = main.getByRole("table", { name: "Media counters", exact: true });
  await expect(diagnostics.getByRole("row").filter({ hasText: "source_name" }).getByRole("cell"))
    .toHaveText("Unavailable");
  await expect(main.getByRole("combobox", { name: "Meter stage" }).locator("option:checked"))
    .toHaveText(/Audio path.*Opus encoder input/);
  await expect(main.getByRole("meter", { name: "Peak (dBFS)" })).toHaveAttribute("aria-valuetext", "-17");
  await expect(main).not.toContainText(id);
});

test("diagnostics keyboard controls reflow with enlarged and spaced text", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 });
  await installFixture(page);
  await page.goto("/?view=diagnostics&port=" + port);
  await page.addStyleTag({ content: `
    html { font-size: 200%; }
    * { line-height: 1.5 !important; letter-spacing: .12em !important; word-spacing: .16em !important; }
    p { margin-block-end: 2em !important; }
  ` });

  const main = page.getByRole("main");
  const pause = main.getByRole("button", { name: "Pause status updates" });
  const resume = main.getByRole("button", { name: "Resume status updates" });
  const refresh = main.getByRole("button", { name: "Refresh status" });

  for (const viewport of [{ width: 320, height: 640 }, { width: 640, height: 320 }]) {
    await page.setViewportSize(viewport);
    await pause.press("Space");
    await expect(resume).toBeFocused();
    await expect(resume).toBeInViewport({ ratio: 1 });
    await resume.press("Space");
    await expect(pause).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(refresh).toBeFocused();
    await expect(refresh).toBeInViewport({ ratio: 1 });
    const { width, height } = await refresh.boundingBox();
    expect(width).toBeGreaterThanOrEqual(44);
    expect(height).toBeGreaterThanOrEqual(44);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(viewport.width);
  }
});

test.describe("localized Diagnostics", () => {
  test.use({ locale: "de-DE" });

  test("Diagnostics preserves number formatting with the English catalog fallback", async ({ page }) => {
    const start = new Date("2026-11-27T12:00:00Z");
    await page.clock.install({ time: start });
    await page.clock.pauseAt(new Date(start.getTime() + 1000));
    await installFixture(page, {
      statusSnapshot: (selection, snapshot) => {
        snapshot.status.site.resources = {
          cpu: { host: { percent: 11.5, quality: "valid" } },
          network: { interfaces: { radio0: { rx_bps: "64000" } } },
        };
        snapshot.monotonic_ms = "1000";
        if (selection.ports.includes(port)) Object.assign(snapshot.status.ports[port], {
          graphs: { local_rx: { chain_id: "local_rx", graph_generation: "1",
            stages: [{ id: "provider_output", signals: ["mono"] }] } },
          meters: { "local_rx:provider_output:mono": {
            port_id: port, chain_id: "local_rx", stage_id: "provider_output", signal: "mono",
            graph_generation: "1", measurement_epoch: "1", monotonic_ms: "700",
            freshness_ms: 1000, quality: "valid", signal_state: "present", peak_dbfs: -12.5,
          } },
        });
        return snapshot;
      },
    });
    await page.goto("/?view=diagnostics&port=" + port);

    await expect(page.locator("html")).toHaveAttribute("lang", "en-US");
    await expect(page.getByRole("heading", { name: "Site resources" })).toBeVisible();
    await expect(page.getByRole("cell", { name: /11,5.*%/ })).toBeVisible();
    const bandwidth = page.getByRole("table", { name: /Network interface.*radio0/ });
    await expect(bandwidth.getByRole("rowheader", { name: "Received bandwidth (bit/s)" })).toBeVisible();
    await expect(bandwidth.getByRole("cell")).toHaveText("64.000");

    await page.clock.runFor(500);
    await page.getByRole("button", { name: "Pause status updates" }).press("Space");
    const main = page.getByRole("main");
    const readings = main.getByRole("table", { name: "Audio meter readings" });
    await expect(readings.getByRole("cell", { name: "-12,5", exact: true })).toBeVisible();
    await expect(readings.getByRole("rowheader", { name: "Age", exact: true })).toHaveCount(0);
    await expect(main.getByText(/seconds? old/)).toHaveCount(0);

    const stale = main.getByText("Meter readings are stale.", { exact: true });
    await page.clock.runFor(500);
    await expect(stale).toHaveCount(0);
    await main.getByRole("button", { name: "Resume status updates" }).press("Space");
    await page.clock.runFor(500);
    await expect(stale).toBeVisible();
    await main.getByRole("button", { name: "Read current levels" }).press("Space");
    const readout = main.locator(".status-meters").getByRole("status");
    await expect(readout).toContainText("Meter readings are stale.");
    await expect(readout).not.toContainText(/\b(?:Age|seconds? old)\b/);
  });
});
