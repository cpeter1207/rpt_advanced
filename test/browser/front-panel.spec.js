import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "./runner.js";
import { installFixture, port } from "./fixture.js";

function addFrontPanelStatus(selection, snapshot) {
  if (!selection.ports.includes(port)) return snapshot;
  const graphs = Object.fromEntries(
    [["local_rx", ["station_input"]], ["local_tx", ["link_mix_input", "programme"]]]
      .map(([chain_id, stages]) => [chain_id, { chain_id, graph_generation: "1",
        stages: stages.map(id => ({ id, signals: ["mono"], state: "active" })) }]),
  );
  const meters = Object.fromEntries([
    ["local_rx", "station_input", -14, -3],
    ["local_tx", "link_mix_input", -26, -6],
    ["local_tx", "programme", -8, 0],
  ].map(([chain_id, stage_id, rms_dbfs, peak_hold_dbfs]) => [
    [chain_id, stage_id, "mono"].join(":"),
    { chain_id, stage_id, signal: "mono", port_id: port, graph_generation: "1",
      measurement_epoch: "1", monotonic_ms: "10", freshness_ms: 60000, quality: "valid",
      signal_state: "present", rms_dbfs, peak_hold_dbfs },
  ]));
  Object.assign(snapshot.status.ports[port], {
    graphs, meters,
    radio: { receiver_signaling: { carrier_detected: true, ctcss_decode_index: 0, dcs_valid: false } },
    radio_signals: {
      source: { quality: "valid", vad: { mode: "continuous", speech: true } },
      physical_transmit: { quality: "valid", physical_ptt: true },
      transmit: { quality: "valid", ctcss_encoded: null, ctcss_requested: true },
    },
  });
  return snapshot;
}

test("the front panel presents grouped radio meters and LEDs while configuring", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 720 });
  await installFixture(page, { statusSnapshot: addFrontPanelStatus });
  await page.goto("/?view=configuration&port=" + port);
  const panel = page.getByRole("region", { name: "Front panel", exact: true });
  await expect(panel.getByRole("heading", { name: "Receive", exact: true })).toBeVisible();
  await expect(panel.getByRole("heading", { name: "Transmit", exact: true })).toBeVisible();
  const receive = panel.getByRole("table", { name: "Receive meters", exact: true });
  const transmit = panel.getByRole("table", { name: "Transmit meters", exact: true });
  await expect(receive.getByRole("columnheader")).toHaveText(["Meter", "RMS", "Peak", "Clipping"]);
  const reading = (table, name) => table.getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name, exact: true }) });
  const local = reading(receive, "Local receive output");
  await expect(local.getByRole("cell", { name: /-14.*dBFS/ })).toBeVisible();
  await expect(local.getByRole("cell", { name: /-3.*dBFS/ })).toBeVisible();
  await expect(reading(receive, "Link output").getByRole("cell", { name: /-26.*dBFS/ })).toBeVisible();
  await expect(reading(transmit, "Voice and telemetry output").getByRole("cell", { name: "Clipping" })).toBeVisible();
  const rx = panel.getByRole("table", { name: "Receive indicators", exact: true });
  const tx = panel.getByRole("table", { name: "Transmit indicators", exact: true });
  for (const [table, name, value] of [[rx, "COS", "On"], [rx, "CTCSS", "On"], [rx, "DCS", "Off"],
    [rx, "VAD", "On"], [tx, "PTT", "On"], [tx, "CTCSS", "Requested"]]) {
    await expect(reading(table, name).getByRole("cell", { name: value, exact: true })).toBeVisible();
  }
  await expect(panel.getByRole("rowheader", { name: "Age", exact: true })).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
  const accessibility = await new AxeBuilder({ page }).include(".front-panel")
    .options({ rules: { "color-contrast-enhanced": { enabled: true } } }).analyze();
  expect(accessibility.violations).toEqual([]);
  expect(accessibility.passes.some(rule => rule.id === "color-contrast-enhanced")).toBe(true);
  await page.getByRole("link", { name: "Diagnostics", exact: true }).press("Enter");
  await expect(page.getByRole("heading", { name: "Diagnostics", level: 1 })).toBeFocused();
  await expect(panel.getByRole("table", { name: "Receive meters", exact: true })).toBeVisible();
});

test("the front panel distinguishes unavailable observations from clear or off", async ({ page }) => {
  await installFixture(page);
  await page.goto("/?port=" + port);
  const panel = page.getByRole("region", { name: "Front panel", exact: true });
  const link = panel.getByRole("table", { name: "Receive meters" }).getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: "Link output", exact: true }) });
  await expect(link.getByRole("cell")).toHaveText(["Unavailable", "Unavailable", "Unavailable"]);
  const ptt = panel.getByRole("table", { name: "Transmit indicators" }).getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: "PTT", exact: true }) });
  await expect(ptt.getByRole("cell")).toHaveText("Unavailable");
});
