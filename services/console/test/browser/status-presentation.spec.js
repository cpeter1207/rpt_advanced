import { expect, test } from "./runner.js";
import { installFixture, port } from "./fixture.js";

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
