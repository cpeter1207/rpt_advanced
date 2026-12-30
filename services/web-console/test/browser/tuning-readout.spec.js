import { expect, test } from "./runner.js";
import { installFixture, openNavigationPage, port } from "./fixture.js";

test("port audio and signaling editors use the selected port's existing live status feed", async ({ page }) => {
  const root = "/api/v1/configuration/ports/" + port + "/";
  const audio = root + "rx/audio/";
  const signals = root + "rx/signaling/";
  const streamPath = "/api/v1/status/stream/";
  const link = href => ({ href });
  const rxAudioProfile = "/api/v1/profiles/rx-audio/";
  const rxSignalsProfile = "/api/v1/profiles/rx-signaling/";
  let cut;
  const sockets = [];
  const reading = {
    chain_id: "local_rx", stage_id: "provider_output", signal: "mono", port_id: port,
    graph_generation: "1", measurement_epoch: "1", monotonic_ms: "10", freshness_ms: 60_000,
    quality: "valid", signal_state: "present", rms_dbfs: -18, peak_hold_dbfs: -7,
  };
  await page.routeWebSocket("**" + streamPath + "**", socket => {
    sockets.push(socket);
    socket.send(JSON.stringify({ boot_id: cut.boot_id, type: "snapshot", seq: "1", data: cut }));
  });
  await installFixture(page, {
    resources: {
      [root]: { id: port, key: "two-meters", configuration: { name: "2 m repeater" }, _links: {
        "rpt:status": link("/api/v1/status/ports/" + port + "/"),
        "rpt:rx-audio": link(audio), "rpt:rx-signaling": link(signals),
      } },
      [audio]: { configuration: { input_gain_db: -4 }, _links: { profile: link(rxAudioProfile) } },
      [signals]: { configuration: { squelch: { enabled: true } }, _links: { profile: link(rxSignalsProfile) } },
      [rxAudioProfile]: { profile: "rx-audio", _links: { describedby: link("/api/v1/schemas/rx-audio/") } },
      [rxSignalsProfile]: { profile: "rx-signaling", _links: { describedby: link("/api/v1/schemas/rx-signaling/") } },
      "/api/v1/schemas/rx-audio/": { type: "object", properties: { configuration: {
        type: "object", properties: { input_gain_db: { type: "number" } },
      } } },
      "/api/v1/schemas/rx-signaling/": { type: "object", properties: { configuration: {
        type: "object", properties: { squelch: {
          type: "object", properties: { enabled: { type: "boolean" } },
        } },
      } } },
    },
    statusSnapshot: (selection, snapshot) => {
      if (!selection.ports.includes(port)) return snapshot;
      Object.assign(snapshot.status.ports[port], {
        radio: { receiver_signaling: { carrier_detected: true, dcs_valid: false } },
        radio_signals: { source: { quality: "valid" } },
        graphs: { local_rx: {
          chain_id: "local_rx", graph_generation: "1",
          stages: ["device_input", "provider_output"].map(id => ({ id, signals: ["mono"], state: "active" })),
        } },
        meters: { "local_rx:provider_output:mono": reading },
      });
      cut = { ...snapshot, _links: { "rpt:status-stream": link(streamPath) } };
      return cut;
    },
  });
  await page.goto("/?view=configuration&port=" + port);
  const main = await openNavigationPage(page, "Radio", "Receive", "RX audio");
  const levels = main.getByRole("region", { name: "Levels", exact: true });
  const output = levels.getByRole("row").filter({ has: page.getByRole("rowheader", { name: "Output", exact: true }) });
  await expect(output).toContainText(/-18.*dBFS/);
  const input = levels.getByRole("row").filter({ has: page.getByRole("rowheader", { name: "Input", exact: true }) });
  await expect(input).toContainText("Unavailable");
  await expect.poll(() => sockets.length).toBe(1);
  sockets[0].send(JSON.stringify({
    boot_id: cut.boot_id, type: "meters", seq: "2", data: [{ ...reading, monotonic_ms: "20", rms_dbfs: -12 }],
  }));
  await expect(output).toContainText(/-12.*dBFS/);
  function observePhysicalAudio(seq, offset, rx_input, rx_input_rail_samples) {
    const monotonic_ms = String(BigInt(cut.monotonic_ms) + offset);
    sockets[0].send(JSON.stringify({
      boot_id: cut.boot_id, type: "event", seq, state_cursor: String(BigInt(cut.state_cursor) + offset),
      monotonic_ms, kind: "radio.changed", operation: "upsert", scope: { port_id: port },
      subject: { type: "radio", id: port },
      data: { ...cut.status.ports[port].radio, physical_audio: {
        quality: "valid", monotonic_ms, rx_input, rx_input_rail_samples,
        rx_output: { peak: 1, rms: 0.5 }, rx_output_rail_samples: "2",
      } },
    }));
  }
  const inputCells = input.getByRole("cell");
  const outputCells = output.getByRole("cell");
  const clipping = [/-6.*dBFS/, /Last block.*0.*dBFS/, "Clipping"];
  observePhysicalAudio("3", 1n, { peak: 1, rms: 0.5 }, "2");
  await expect(inputCells).toHaveText(clipping);
  await expect(outputCells).toHaveText([/-12.*dBFS/, /-7.*dBFS/, "Clear"]);

  sockets[0].send(JSON.stringify({
    boot_id: cut.boot_id, type: "meters", seq: "4", data: [
      { ...reading, monotonic_ms: "30", rms_dbfs: -11 },
      { ...reading, stage_id: "device_input", monotonic_ms: "30", rms_dbfs: -24, peak_hold_dbfs: null },
    ],
  }));
  await expect(outputCells).toHaveText([/-11.*dBFS/, /-7.*dBFS/, "Clear"]);
  await expect(inputCells).toHaveText(clipping);
  observePhysicalAudio("5", 2n, { peak: 0, rms: 0 }, "0");
  await expect(inputCells).toHaveText(["Silent", /Last block.*Silent/, "Clear"]);
  await openNavigationPage(page, "Radio", "Receive", "RX signaling");
  const lamps = main.getByRole("region", { name: "Signals", exact: true });
  await expect(lamps.getByRole("row").filter({ has: page.getByRole("rowheader", { name: "COS", exact: true }) }))
    .toContainText("On");
  await expect(levels).toHaveCount(0);
  expect(sockets).toHaveLength(1);
});
