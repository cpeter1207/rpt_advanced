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
  const announce = main.getByRole("checkbox", { name: "Announce connection changes and observation failures" });

  for (const viewport of [{ width: 320, height: 640 }, { width: 640, height: 320 }]) {
    await page.setViewportSize(viewport);
    await pause.press("Space");
    await expect(resume).toBeFocused();
    await expect(resume).toBeInViewport({ ratio: 1 });
    await resume.press("Space");
    await expect(pause).toBeFocused();
    for (const control of [refresh, announce]) {
      await page.keyboard.press("Tab");
      await expect(control).toBeFocused();
      await expect(control).toBeInViewport({ ratio: 1 });
      const { width, height } = await control.boundingBox();
      expect(width).toBeGreaterThanOrEqual(44);
      expect(height).toBeGreaterThanOrEqual(44);
    }
    const checked = await announce.isChecked();
    await page.keyboard.press("Space");
    await expect(announce).toBeChecked({ checked: !checked });

    const layout = await announce.evaluate(input => {
      const { clientWidth, scrollWidth } = document.documentElement;
      const text = document.createRange();
      text.selectNodeContents(input.labels[0]);
      const labelWithinViewport = [...text.getClientRects()].every(({ left, right }) =>
        left >= 0 && right <= clientWidth + 1);
      return { clientWidth, scrollWidth, labelWithinViewport };
    });
    expect(layout).toEqual({ clientWidth: viewport.width, scrollWidth: viewport.width, labelWithinViewport: true });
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
    await expect(page.locator(".status-feed").getByText(/0,5.*seconds old/)).toBeVisible();
    const readings = page.getByRole("table", { name: "Audio meter readings" });
    const age = readings.getByRole("row").filter({ has: page.getByRole("rowheader", { name: "Age", exact: true }) });
    await expect(age.getByRole("cell")).toHaveText(/0,8.*seconds old/);
  });
});
