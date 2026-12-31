import { expect, test } from "./runner.js";
import { installFixture, port } from "./fixture.js";

const chain = "local_rx";
const providerStage = "provider_output";
const stationStage = "station_input";
const key = stage => chain + ":" + stage + ":mono";

function meterSample(stage, peak, time) {
  return {
    port_id: port, chain_id: chain, stage_id: stage, signal: "mono",
    graph_generation: "1", measurement_epoch: "1", monotonic_ms: time,
    freshness_ms: 500, quality: "valid", signal_state: peak === null ? "silence" : "present",
    peak_dbfs: peak, peak_hold_dbfs: peak, rms_dbfs: peak === null ? null : peak - 3,
    lufs: peak === null ? null : peak - 5,
  };
}

function addMeters(snapshot, samples) {
  const owner = snapshot.status.ports[port];
  owner.graphs = { [chain]: {
    chain_id: chain, graph_generation: "1",
    stages: samples.map(sample => ({ id: sample.stage_id, state: "active", signals: ["mono"] })),
  } };
  owner.meters = Object.fromEntries(samples.map(sample => [key(sample.stage_id), sample]));
}

async function pauseMeterClock(page) {
  const start = new Date("2026-11-27T12:00:00Z");
  await page.clock.install({ time: start });
  await page.clock.pauseAt(new Date(start.getTime() + 1000));
}

test("Diagnostics keeps the incoming-text stage selectable while its meter starts and stops", async ({ page }) => {
  await pauseMeterClock(page);
  const transmit = "local_tx";
  const stage = "incoming_text";
  const meterKey = transmit + ":" + stage + ":mono";
  let peak = null;
  await installFixture(page, {
    statusSnapshot: (selection, snapshot) => {
      if (!selection.ports.includes(port)) return snapshot;
      const owner = snapshot.status.ports[port];
      const active = peak !== null;
      owner.graphs = { [transmit]: {
        chain_id: transmit, direction: "transmit", graph_generation: "1",
        sample_rate_hz: 48000, sample_type: "float32", channels: ["mono"],
        stages: [
          { id: stage, purpose: "independent_local_text", position: 4, inputs: [],
            state: active ? "active" : "unavailable", signals: active ? ["mono"] : [] },
          { id: "programme", purpose: "combined_controller_programme", position: 6, state: "active",
            inputs: ["voice", "telemetry", stage, "regeneration"], signals: ["mono"] },
        ],
      } };
      owner.meters = {
        [transmit + ":programme:mono"]: { ...meterSample("programme", -24, snapshot.monotonic_ms), chain_id: transmit },
      };
      if (active) owner.meters[meterKey] = { ...meterSample(stage, peak, snapshot.monotonic_ms), chain_id: transmit };
      return snapshot;
    },
  });
  await page.goto("/?view=diagnostics&port=" + port);

  const main = page.getByRole("main");
  const panel = main.locator(".status-meters");
  const picker = panel.getByRole("combobox", { name: "Meter stage" });
  const meter = panel.getByRole("meter", { name: "Peak (dBFS)" });
  const readings = panel.getByRole("table", { name: "Audio meter readings" });
  const refresh = main.getByRole("button", { name: "Refresh status" });
  const read = panel.getByRole("button", { name: "Read current levels" });
  const readout = panel.getByRole("status");
  await expect(meter).toHaveAttribute("aria-valuetext", "-24");
  await picker.selectOption(meterKey);
  await expect(picker.locator("option:checked")).toHaveText(/Local transmit.*Incoming text/);
  await expect(picker).toHaveValue(meterKey);
  await expect(meter).toHaveCount(0);
  await expect(readings.getByRole("cell", { name: "Unavailable", exact: true })).toHaveCount(4);

  peak = -18;
  await refresh.press("Enter");
  await expect(meter).toHaveAttribute("aria-valuetext", "-18");
  await expect(picker).toHaveValue(meterKey);
  await read.press("Enter");
  await expect(readout).toContainText(/Incoming text.*Peak \(dBFS\)[\s\u2068\u2069]+-18/);

  peak = null;
  await refresh.press("Enter");
  await expect(meter).toHaveCount(0);
  await expect(picker).toHaveValue(meterKey);
  await read.press("Enter");
  await expect(readout).toContainText(/Incoming text.*Peak \(dBFS\)[\s\u2068\u2069]+Unavailable/);
});

test("denied diagnostics retires frozen meter values and the spoken readout", async ({ page }) => {
  await pauseMeterClock(page);
  let peak = -20;
  await installFixture(page, {
    statusSnapshot: (selection, snapshot) => {
      if (selection.ports.includes(port)) addMeters(snapshot, [meterSample(providerStage, peak, snapshot.monotonic_ms)]);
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

  // A fresh, fully warmed window of digital silence has null logarithmic levels.
  peak = null;
  await page.unroute(snapshot);
  await refresh.press("Enter");
  await expect(meter).toHaveAttribute("aria-valuetext", "Silence");
  await expect(panel.getByRole("table", { name: "Audio meter readings" })
    .getByRole("cell", { name: "Silence", exact: true })).toHaveCount(4);
  await expect(freeze).toHaveAttribute("aria-pressed", "false");
  await expect(stagePicker).toBeEnabled();
  await expect(readout).toBeEmpty();
  await read.press("Enter");
  await expect(read).toBeFocused();
  await expect(readout).toContainText(/Peak \(dBFS\)[\s\u2068\u2069]+Silence/);
  await expect(readout).toContainText(/Peak hold \(dBFS\)[\s\u2068\u2069]+Silence/);
  await expect(readout).toContainText(/Loudness \(LUFS\)[\s\u2068\u2069]+Silence/);
});

test("Diagnostics keeps the selected stage frozen and resumes its latest sample", async ({ page }) => {
  await pauseMeterClock(page);
  const streamHref = "/api/v1/status/stream/";
  const peer = "allstarlink:123456";
  const egress = "link:" + peer + ":egress";
  const codecKey = egress + ":codec_input:mono";
  const entity = { type: "link", id: peer, generation: "1" };
  let stream;
  let cut;
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    stream = socket;
    socket.send(JSON.stringify({ boot_id: "test-boot", type: "snapshot", seq: "1", data: cut }));
  });
  await installFixture(page, {
    statusSnapshot: (selection, snapshot) => {
      if (selection.ports.includes(port)) {
        addMeters(snapshot, [
          meterSample(providerStage, -20, snapshot.monotonic_ms),
          meterSample(stationStage, -32, snapshot.monotonic_ms),
        ]);
        const owner = snapshot.status.ports[port];
        owner.links = { [peer]: { type: "allstarlink", node: 123456, state: "connected", connection_generation: "1" } };
        owner.graphs[egress] = {
          chain_id: egress, direction: "egress", entity, graph_generation: "1",
          stages: [{ id: "codec_input", state: "active", signals: ["mono"] }],
        };
        owner.meters[codecKey] = { ...meterSample("codec_input", -26, snapshot.monotonic_ms), chain_id: egress, entity };
        cut = { ...snapshot, _links: { "rpt:status-stream": { href: streamHref } } };
        return cut;
      }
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
  const frontReceive = page.getByRole("table", { name: "Receive meters", exact: true }).getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: "Receiver", exact: true }) });
  await expect.poll(() => Boolean(stream)).toBe(true);
  await expect(stagePicker).toHaveValue(key(providerStage));
  await expect(meter).toHaveAttribute("aria-valuetext", "-20");
  await stagePicker.selectOption(key(stationStage));
  await expect(meter).toHaveAttribute("aria-valuetext", "-32");
  await freeze.press("Space");
  await expect(freeze).toHaveAttribute("aria-pressed", "true");
  await expect(stagePicker).toBeDisabled();

  for (const [seq, time, providerPeak, stationPeak] of [["2", "11", -10, -18], ["3", "12", -6, -9]]) {
    stream.send(JSON.stringify({ boot_id: "test-boot", type: "meters", seq, data: [
      meterSample(providerStage, providerPeak, time), meterSample(stationStage, stationPeak, time),
    ] }));
    // The unfrozen front panel establishes that the new sample reached the console.
    await expect(frontReceive.getByRole("cell", { name: new RegExp(stationPeak + ".*dBFS") })).toBeVisible();
    await expect(stagePicker).toHaveValue(key(stationStage));
    await expect(meter).toHaveAttribute("aria-valuetext", "-32");
    await expect(readout).toBeEmpty();
  }

  await expect(freeze).toBeFocused();
  await read.press("Enter");
  await expect(readout).toContainText("Station receive mix input");
  await expect(readout).toContainText(/Peak \(dBFS\)[\s\u2068\u2069]+-32/);
  const frozenReadout = await readout.textContent();
  await freeze.press("Space");
  await expect(freeze).toBeFocused();
  await expect(freeze).toHaveAttribute("aria-pressed", "false");
  await expect(stagePicker).toBeEnabled();
  await expect(stagePicker).toHaveValue(key(stationStage));
  await expect(meter).toHaveAttribute("aria-valuetext", "-9");
  await expect(readout).toHaveText(frozenReadout);
  await read.press("Enter");
  await expect(readout).toContainText(/Peak \(dBFS\)[\s\u2068\u2069]+-9/);

  await stagePicker.focus();
  await stagePicker.selectOption(codecKey);
  await expect(stagePicker).toBeFocused();
  await expect(stagePicker.locator("option:checked")).toHaveText(/link:allstarlink:123456:egress.*codec_input/);
  await expect(meter).toHaveAttribute("aria-valuetext", "-26");
  await expect(panel.getByRole("table", { name: "Audio meter readings" }).getByRole("columnheader"))
    .toHaveText(["Meter", "Level"]);
  await read.press("Enter");
  await expect(read).toBeFocused();
  await expect(readout).toContainText("codec_input");
  await expect(readout).toContainText(/Peak \(dBFS\)[\s\u2068\u2069]+-26/);
});
