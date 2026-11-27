import { expect, test } from "./runner.js";
import { installFixture, port } from "./fixture.js";

test("denied diagnostics retires frozen meter values and the spoken readout", async ({ page }) => {
  let peak = -20;
  const chain = "local_rx";
  const stage = "provider_output";
  await installFixture(page, {
    statusSnapshot: (selection, snapshot) => {
      if (!selection.ports.includes(port)) return snapshot;
      const owner = snapshot.status.ports[port];
      owner.graphs = { [chain]: {
        chain_id: chain, graph_generation: "1",
        stages: [{ id: stage, state: "active", signals: ["mono"] }],
      } };
      owner.meters = { [chain + ":" + stage + ":mono"]: {
        port_id: port, chain_id: chain, stage_id: stage, signal: "mono",
        graph_generation: "1", measurement_epoch: "1", monotonic_ms: snapshot.monotonic_ms,
        freshness_ms: 500, quality: "valid", signal_state: "present",
        peak_dbfs: peak, peak_hold_dbfs: peak, rms_dbfs: peak - 3, lufs: peak - 5,
      } };
      return snapshot;
    },
  });
  await page.goto("/?view=diagnostics&port=" + port);

  const panel = page.locator(".status-meters");
  const meter = panel.getByRole("meter", { name: "Peak (dBFS)" });
  const stagePicker = panel.getByRole("combobox", { name: "Meter stage" });
  const freeze = panel.getByRole("button", { name: "Freeze meters" });
  const read = panel.getByRole("button", { name: "Read current levels" });
  const readout = panel.getByRole("status");
  await expect(meter).toHaveAttribute("aria-valuetext", "-20");
  await freeze.press("Space");
  await expect(freeze).toBeFocused();
  await expect(freeze).toHaveAttribute("aria-pressed", "true");
  await expect(stagePicker).toBeDisabled();
  await expect(readout).toBeEmpty();
  await read.press("Enter");
  await expect(read).toBeFocused();
  await expect(readout).toContainText(/Peak \(dBFS\)[\s\u2068\u2069]+-20/);
  await expect(readout).toContainText(/RMS audio level \(dBFS\)[\s\u2068\u2069]+-23/);

  const snapshot = "**/api/v1/status/snapshot/**";
  const refresh = page.getByRole("button", { name: "Refresh status" });
  await page.route(snapshot, route => route.fulfill({ status: 403, json: { error: "forbidden" } }));
  await refresh.press("Enter");
  await expect(page.getByRole("alert")).toContainText("Access to this status view was denied");
  await expect(refresh).toBeFocused();
  await expect(meter).toHaveCount(0);
  await expect(read).toHaveCount(0);
  await expect(readout).toBeEmpty();

  peak = -11;
  await page.unroute(snapshot);
  await refresh.press("Enter");
  await expect(meter).toHaveAttribute("aria-valuetext", "-11");
  await expect(freeze).toHaveAttribute("aria-pressed", "false");
  await expect(stagePicker).toBeEnabled();
  await expect(readout).toBeEmpty();
});
