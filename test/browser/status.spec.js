import { expect, test } from "./runner.js";
import { installFixture, port } from "./fixture.js";

const chain = "local_rx";
const stage = "provider_output";
const key = chain + ":" + stage + ":mono";
const streamHref = "/api/v1/status/stream/";
const measurement = (peak, time) => ({
  port_id: port, chain_id: chain, stage_id: stage, signal: "mono",
  graph_generation: "9", measurement_epoch: "13", monotonic_ms: time, observed_at: null,
  freshness_ms: 500, quality: "valid", signal_state: "present",
  peak_dbfs: peak, peak_hold_dbfs: peak, rms_dbfs: peak - 3, lufs: peak - 5,
});

test("Diagnostics freezes and reads a complete meter set and reconnects after a stream gap", async ({ page }) => {
  const streams = [];
  await page.routeWebSocket("**" + streamHref + "**", (socket) => {
    streams.push(socket);
    const url = new URL(socket.url());
    socket.send(JSON.stringify({
      boot_id: "test-boot", type: "snapshot", seq: "1",
      data: {
        snapshot_id: "stream-cut", boot_id: "test-boot", state_cursor: "1",
        monotonic_ms: "1000", observed_at: null, page_index: 0, complete: true,
        active_revision: "test-1", selection: {
          site: url.searchParams.get("site") === "true", ports: [port], topics: url.searchParams.get("topics").split(","),
        },
        status: {
          ports: { [port]: {
            identity: { id: port, key: "two-meters" },
            graphs: { [chain]: {
              chain_id: chain, graph_generation: "9",
              stages: [{ id: stage, state: "active", signals: ["mono"] }],
            } },
            meters: { [key]: measurement(-20, "1000") },
          } },
        },
      },
    }));
  });
  await installFixture(page, { statusSnapshot: (selection, snapshot) => selection.ports.includes(port)
    ? { ...snapshot, _links: { "rpt:status-stream": { href: streamHref } } } : snapshot });
  await page.goto("/?view=diagnostics&port=" + port);
  const peak = page.getByRole("meter");
  await expect(peak).toHaveAttribute("value", "-20");
  const meterReadings = page.getByRole("table", { name: "Audio meter readings" });
  await expect(meterReadings.getByRole("columnheader")).toHaveText(["Meter", "Level"]);
  await expect(meterReadings.getByRole("rowheader", { name: "Quality", exact: true })).toHaveCount(0);
  const peakRow = meterReadings.getByRole("row").filter({
    has: page.getByRole("rowheader", { name: "Peak (dBFS)", exact: true }),
  });
  await expect(peakRow.getByRole("cell")).toHaveText("-20");
  expect(streams).toHaveLength(1);
  const freeze = page.getByRole("button", { name: "Freeze meters" });
  await freeze.press("Space");
  await expect(freeze).toHaveAttribute("aria-pressed", "true");
  streams[0].send(JSON.stringify({
    boot_id: "test-boot", type: "meters", seq: "2", data: [measurement(-10, "1200")],
  }));
  await expect(freeze).toBeFocused();
  await expect(peak).toHaveAttribute("value", "-20");
  const meterAnnouncements = page.locator(".status-meters").getByRole("status");
  await expect(meterAnnouncements).toBeEmpty();
  await page.getByRole("button", { name: "Read current levels" }).click();
  await expect(meterAnnouncements).toContainText("Reading");
  await expect(meterAnnouncements).toContainText(/Peak \(dBFS\)[\s\u2068\u2069]+-20/);
  await expect(meterAnnouncements).toContainText(/RMS audio level \(dBFS\)[\s\u2068\u2069]+-23/);
  await expect(meterAnnouncements).not.toContainText(/\b(?:Age|Quality|seconds? old)\b/);
  const captured = await meterAnnouncements.textContent();
  await freeze.press("Space");
  await expect(peak).toHaveAttribute("value", "-10");
  await expect(meterAnnouncements).toHaveText(captured);
  await expect(freeze).toBeFocused();

  streams[0].send(JSON.stringify({
    boot_id: "test-boot", type: "meters", seq: "4", data: [measurement(-3, "1300")],
  }));
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(page.getByText("Meter readings are stale.", { exact: true })).toBeVisible();
  await expect(peak).toHaveAttribute("value", "-10");
  await expect.poll(() => streams.length).toBe(2);
  await expect(peak).toHaveAttribute("value", "-20");
  await expect(page.getByRole("region", { name: "Front panel", exact: true })
    .getByText("Live status connected.", { exact: true })).toHaveCount(0);
});

const cpuResources = percent => ({ cpu: { host: { percent, quality: "valid" } } });
const cpuReading = page => page.getByRole("table", { name: "Site resources", exact: true })
  .getByRole("row").filter({ has: page.getByRole("rowheader", { name: "CPU usage", exact: true }) })
  .getByRole("cell");

async function liveStatus(page, readCpu) {
  const streams = [];
  let snapshot;
  let revision = "initial-status";
  await page.routeWebSocket("**" + streamHref + "**", (socket) => {
    streams.push(socket);
    socket.send(JSON.stringify({
      boot_id: "test-boot", type: "snapshot", seq: "1",
      data: { ...snapshot, status: { ...snapshot.status, site: {
        ...(readCpu && { resources: cpuResources(readCpu("stream")) }),
        identity: { active_revision: streams.length === 1 ? revision : "new-stream-status" },
      } } },
    }));
  });
  await installFixture(page, {
    resources: {
      ["/api/v1/status/ports/" + port + "/"]: { _links: { "rpt:status-snapshot": { href: "/api/v1/status/snapshot/" } } },
    },
    statusSnapshot: (_, cut) => {
      snapshot = { ...cut, status: { ...cut.status, site: { identity: { active_revision: revision },
        ...(readCpu && { resources: cpuResources(readCpu("snapshot")) }) } },
        _links: { "rpt:status-stream": { href: streamHref } } };
      return snapshot;
    },
  });
  return { streams, revise: (next) => { revision = next } };
}

function sendStatusEvent(socket, changes) {
  socket.send(JSON.stringify({
    boot_id: "test-boot", type: "event", seq: "2", state_cursor: "2", monotonic_ms: "100",
    ...changes,
  }));
}

test("Radio keeps expired PTT and RX feedback and transmit policy marked until the source recovers", async ({ page }) => {
  let stream, snapshot;
  const sampled = { monotonic_ms: "10", observed_at: null, quality: "valid" };
  const source = { ...sampled, raw_keyed: true, qualified_carrier: true,
    physical_cos: null, ctcss: null, dcs: null, vad: { mode: "continuous", speech: false } };
  const admission = { ...sampled, qualified: true, duration_ms: null };
  const protection = { ...sampled, inhibited: true, timed_out: false, traffic_holding: true };
  const physical = { quality: "valid", physical_ptt: true, rendered_ptt: true, serviced_ptt: true,
    reason: null, monotonic_ms: "10", observed_at: null };
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    stream = socket;
    socket.send(JSON.stringify({ boot_id: snapshot.boot_id, type: "snapshot", seq: "1", data: snapshot }));
  });
  await installFixture(page, {
    statusSnapshot: (_, cut) => {
      if (cut.status.ports?.[port]) {
        Object.assign(cut.status.ports[port], {
          radio: { transmit_key_requested: true, physical_ptt: true, transmit_policy: protection,
            receiver_signaling: { ...sampled, carrier_detected: true, qualified: true },
          },
          radio_signals: {
            source, physical_transmit: physical,
            transmit: { ...sampled, transmit_key_requested: true, physical_ptt: null },
          },
        });
      }
      snapshot = { ...cut, _links: { "rpt:status-stream": { href: streamHref } } };
      return snapshot;
    },
  });
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => Boolean(stream)).toBe(true);

  const read = (table, name) => page.getByRole("table", { name: table, exact: true }).getByRole("row").filter({
    has: page.getByRole("rowheader", { name, exact: true }),
  }).getByRole("cell");
  const requested = read("Transmit", "PTT requested");
  const observed = read("Transmit", "Observed PTT");
  for (const [name, headers] of [
    ["Receive", ["Signal", "Reading"]],
    ["Transmit", ["Signal", "Reading"]],
    ["Transmit policy", ["Condition", "State"]],
  ]) {
    await expect(page.getByRole("table", { name, exact: true }).getByRole("columnheader")).toHaveText(headers);
  }
  const rendered = read("Transmit", "Rendered PTT");
  const serviced = read("Transmit", "Serviced PTT");
  const qualified = read("Receive", "Qualified carrier");
  const carrier = read("Receive", "Carrier detected");
  const raw = read("Receive", "Raw input keyed");
  const speech = read("Receive", "Speech");
  const inhibited = read("Transmit policy", "Inhibited");
  const timedOut = read("Transmit policy", "Timed out");
  const holding = read("Transmit policy", "Traffic holding");
  await expect(requested).toHaveText("Yes");
  await expect(observed).toHaveText("Yes");
  await expect(qualified).toHaveText("Yes"); // Admission and protection only have polled values yet.
  await expect(inhibited).toHaveText("Yes");

  let seq = 1;
  function update(id, kind, data) {
    const cursor = String(++seq);
    sendStatusEvent(stream, {
      seq: cursor, state_cursor: cursor, monotonic_ms: String(100 + seq),
      scope: { port_id: port }, subject: { type: "radio", id, generation: "1" },
      operation: "upsert", kind,
      data: { ...data, monotonic_ms: kind === "radio.changed" ? sampled.monotonic_ms : String(100 + seq) },
    });
  }
  update("admission", "radio.rx.keyed", admission);
  update("transmit_policy", "transmit.protection_changed", protection);
  for (const [id, record] of [["physical_transmit", physical], ["source", source],
    ["admission", admission], ["transmit_policy", protection]]) {
    update(id, "radio.changed", { ...record, quality: "stale" });
  }
  for (const observation of [observed, rendered, serviced, raw, qualified, inhibited, holding]) {
    await expect(observation).toHaveText(/^\u2068?Yes\u2069? \(last observed\)$/);
  }
  for (const observation of [speech, timedOut]) {
    await expect(observation).toHaveText(/^\u2068?No\u2069? \(last observed\)$/);
  }
  await expect(requested).toHaveText("Yes");
  await expect(carrier).toHaveText("Yes");
  await expect(page.getByText("Status feed interrupted", { exact: false })).toHaveCount(0);

  update("physical_transmit", "transmit.physical_changed", { ...physical, quality: "unavailable",
    physical_ptt: null, reason: "readback_unavailable" });
  update("source", "radio.rx.source_lost", { ...source, quality: "fault",
    raw_keyed: null, qualified_carrier: null, vad: null });
  update("admission", "radio.rx.unavailable", { ...admission, quality: "unavailable", qualified: null,
    reason: "receive_path_unavailable" });
  update("transmit_policy", "transmit.protection_changed", { ...sampled, quality: "unavailable",
    inhibited: null, timed_out: null, traffic_holding: null });
  await expect(observed).toHaveText("Unavailable");
  await expect(rendered).toHaveText("Yes");
  await expect(qualified).toHaveText("Unavailable");
  const receiverWarning = page.getByRole("alert").filter({ hasText: "Radio receiver observation failed." });
  await expect(receiverWarning).toBeVisible();
  await expect(speech).toHaveText("Unavailable");
  await expect(inhibited).toHaveText("Unavailable");

  update("physical_transmit", "transmit.physical_changed", { ...physical, physical_ptt: false });
  update("source", "radio.rx.source_changed", { ...source, raw_keyed: false });
  update("admission", "radio.rx.observed", { ...admission, qualified: false });
  update("transmit_policy", "transmit.protection_changed", { ...protection, inhibited: false });
  await expect(observed).toHaveText("No");
  await expect(qualified).toHaveText("No");
  await expect(receiverWarning).toHaveCount(0);
  await expect(raw).toHaveText("No");
  await expect(inhibited).toHaveText("No");
  await expect(requested).toHaveText("Yes");
});

test("Radio announces failures without reading routine telemetry or changing focus", async ({ page }) => {
  let stream;
  let snapshot;
  await page.routeWebSocket("**" + streamHref + "**", (socket) => {
    stream = socket;
    socket.send(JSON.stringify({ boot_id: snapshot.boot_id, type: "snapshot", seq: "1", data: snapshot }));
  });
  await installFixture(page, {
    statusSnapshot: (_, cut) => {
      snapshot = { ...cut, _links: { "rpt:status-stream": { href: streamHref } } };
      return snapshot;
    },
  });
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => Boolean(stream)).toBe(true);

  const main = page.getByRole("main");
  const failure = main.getByRole("alert").filter({ hasText: /^Public telemetry failed\.$/ });
  await expect(main.getByRole("checkbox", { name: "Announce connection changes and observation failures" })).toHaveCount(0);

  let sequence = 1;
  function playback(id, failed) {
    const cursor = String(++sequence);
    sendStatusEvent(stream, {
      seq: cursor, state_cursor: cursor, scope: { port_id: port },
      subject: { type: "playback", id, generation: "7" },
      operation: failed ? "remove" : "upsert",
      kind: failed ? "telemetry.failed" : "telemetry.queued",
      data: {
        id, category: "message", audience: "local", phase: failed ? "failed" : "queued",
        quality: failed ? "fault" : "valid", sample_position: String(sequence * 48),
        deadline_sample: null, reason: failed ? "media_source" : null,
      },
    });
  }

  playback("14", false);
  await expect(main.getByRole("heading", { name: "Public telemetry" })).toBeVisible();
  const table = main.getByRole("table", { name: /Telemetry.*14/ });
  await expect(table.getByRole("columnheader")).toHaveText(["Telemetry detail", "Value"]);
  await expect(table.getByRole("cell", { name: "Queued", exact: false })).toBeVisible();
  await expect(main.getByRole("alert")).toHaveCount(0);

  const feed = main.locator(".status-feed");
  await feed.getByRole("button", { name: "Pause status updates" }).press("Space");
  const resume = feed.getByRole("button", { name: "Resume status updates" });
  await expect(resume).toBeFocused();
  await expect(feed.getByText("Automatic status updates paused.", { exact: false })).toBeVisible();
  await expect(feed.getByRole("status")).toHaveCount(0);

  playback("14", true);
  playback("15", false);
  await expect(failure).toHaveCount(1);
  await expect(failure).toBeVisible();
  await expect(resume).toBeFocused();
  await expect(table).toBeVisible();
  await resume.press("Space");
  await expect(table).toHaveCount(0);
});

test("status pause holds a scoped cut while live observations and manual refresh continue", async ({ page }) => {
  const { streams, revise } = await liveStatus(page);
  await page.goto("/?port=" + port);
  await expect(page.getByText("initial-status", { exact: true })).toBeVisible();
  await expect(page.getByText("Live status connected.")).toBeVisible();

  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  const resume = page.getByRole("button", { name: "Resume status updates" });
  await expect(resume).toBeFocused();
  await expect(page.getByText("Automatic status updates paused. Showing the last captured status.")).toBeVisible();
  sendStatusEvent(streams[0], {
    scope: { site: true }, subject: { type: "site", id: "site" },
    operation: "upsert", kind: "site.updated", data: { active_revision: "hidden-live-status" },
  });
  await expect(page.getByText("initial-status", { exact: true })).toBeVisible();
  await resume.press("Space");
  await expect(page.getByText("hidden-live-status", { exact: true })).toBeVisible();
  const pause = page.getByRole("button", { name: "Pause status updates" });
  await expect(pause).toBeFocused();
  await pause.press("Space");

  revise("manual-status");
  await page.getByRole("button", { name: "Refresh status" }).press("Space");
  await expect(page.getByText("Status snapshot refreshed.")).toBeVisible();
  await expect.poll(() => streams.length).toBe(2);
  await expect(page.getByText("manual-status", { exact: true })).toBeVisible();
  await expect(page.getByText("new-stream-status", { exact: true })).toHaveCount(0);
  await expect(resume).toBeVisible();

  await resume.press("Space");
  await expect(page.getByText("new-stream-status", { exact: true })).toBeVisible();
  await expect(pause).toBeFocused();
  await pause.press("Space");
  await page.getByRole("link", { name: "Diagnostics" }).press("Enter");
  await expect(pause).toBeVisible();
  await page.getByRole("link", { name: "Overview" }).press("Enter");
  await expect(pause).toBeVisible();
  await expect(resume).toHaveCount(0);

  await pause.press("Space");
  const scope = page.getByRole("combobox", { name: "Site or port" });
  await scope.selectOption("site");
  await expect(pause).toBeVisible();
  await scope.selectOption(port);
  await expect(pause).toBeVisible();
  await expect(resume).toHaveCount(0);
});

test("recovering from a failed refresh keeps the paused snapshot until Resume", async ({ page }) => {
  const { streams, revise } = await liveStatus(page);
  let failSnapshots = false;
  await page.route("**/api/v1/status/snapshot/**", route => failSnapshots
    ? route.fulfill({ status: 503, json: { error: "unavailable" } })
    : route.fallback());
  await page.goto("/?port=" + port);
  await expect(page.getByText("Live status connected.")).toBeVisible();
  const original = page.getByText("initial-status", { exact: true });
  await expect(original).toBeVisible();
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");

  failSnapshots = true;
  revise("background-recovery-status");
  const rejected = page.waitForResponse(response => response.url().includes("/api/v1/status/snapshot/")
    && response.status() === 503);
  await page.getByRole("button", { name: "Refresh status" }).press("Space");
  await rejected;
  const interruption = page.getByRole("alert").filter({ hasText: "Status feed interrupted" });
  await expect(interruption).toBeVisible();
  await expect(original).toBeVisible();

  failSnapshots = false;
  await expect.poll(() => streams.length).toBe(2);
  await expect(interruption).toHaveCount(0);
  await expect(original).toBeVisible();
  await expect(page.getByText("background-recovery-status", { exact: true })).toHaveCount(0);
  await expect(page.getByText("Status snapshot refreshed.", { exact: true })).toHaveCount(0);

  await page.getByRole("button", { name: "Resume status updates" }).press("Space");
  await expect(page.getByText("new-stream-status", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Pause status updates" })).toBeFocused();
});

test("the live feed retires a selected port while its observations are paused", async ({ page }) => {
  const { streams } = await liveStatus(page);
  await page.goto("/?port=" + port);
  await expect(page.getByText("Live status connected.")).toBeVisible();
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  await page.route("**/api/v1/configuration/ports/", route => route.fulfill({
    json: { configuration: { members: [] }, _links: { item: [] } },
  }));
  sendStatusEvent(streams[0], {
    scope: { port_id: port }, subject: { type: "port", id: port },
    operation: "remove", kind: "port.removed", data: {},
  });
  await expect(page.getByRole("combobox", { name: "Site or port" })).toHaveValue("site");
  await expect(page.locator("option", { hasText: "2 m repeater" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Resume status updates" })).toHaveCount(0);
});

const otherPort = "d74a271e-a87c-4218-8c90-f23c39451ab5";
const portCollection = "/api/v1/configuration/ports/";

async function aggregateStatus(page) {
  const streams = [];
  let snapshot;
  let retired = false;
  let failCollection = false;
  let failedReads = 0;
  await page.routeWebSocket("**" + streamHref + "**", (socket) => {
    streams.push(socket);
    socket.send(JSON.stringify({ boot_id: "test-boot", type: "snapshot", seq: "1", data: snapshot }));
  });
  await installFixture(page, {
    resources: {
      [portCollection + otherPort + "/"]: {
        id: otherPort, key: "70cm", configuration: { name: "70 cm repeater" },
      },
    },
    statusSnapshot: (selection, cut) => {
      snapshot = {
        ...cut,
        _links: { "rpt:status-stream": { href: streamHref } },
        status: {
          site: {
            identity: { active_revision: retired ? "after-retirement" : "before-retirement" },
            ...(selection.topics.includes("resources") && { resources: cpuResources(retired ? 36 : 18) }),
          },
          ports: Object.fromEntries(selection.ports.map((id) => [id, {
            identity: { id, key: id === port ? "two-meters" : "70cm", generation: "12" },
          }])),
        },
      };
      return snapshot;
    },
  });
  await page.route("**" + portCollection, (route) => {
    if (failCollection) {
      failedReads++;
      return route.fulfill({ status: 503, json: { error: "unavailable" } });
    }
    const ids = retired ? [otherPort] : [port, otherPort];
    return route.fulfill({ json: {
      configuration: { members: ids }, _links: { item: ids.map((id) => ({ href: portCollection + id + "/" })) },
    } });
  });
  await page.route("**/api/v1/status/snapshot/**", (route) => {
    const selection = new URL(route.request().url()).searchParams;
    return retired && selection.getAll("port").includes(port)
      ? route.fulfill({ status: 404, json: { error: "not_found" } })
      : route.fallback();
  });
  await page.goto("/");
  await expect.poll(() => streams.length).toBe(1);
  await expect(cpuReading(page)).toHaveText(/18.*%/);
  return {
    streams,
    retire: () => { retired = true; },
    failReads: (fail) => { failCollection = fail; },
    failedReads: () => failedReads,
  };
}

test("site Overview drops a retired port announced by its status stream", async ({ page }) => {
  const { streams, retire } = await aggregateStatus(page);
  const scope = page.getByRole("combobox", { name: "Site or port" });
  await expect(scope.locator("option", { hasText: "2 m repeater" })).toHaveCount(1);

  retire();
  sendStatusEvent(streams[0], {
    scope: { port_id: port }, subject: { type: "port", id: port, generation: "12" },
    operation: "remove", kind: "port.removed", data: { id: port, reason: "retired" },
  });
  await expect(scope.locator("option", { hasText: "2 m repeater" })).toHaveCount(0);
  await expect(scope).toHaveValue("site");
  await expect(scope.locator("option", { hasText: "70 cm repeater" })).toHaveCount(1);
  await expect(cpuReading(page)).toHaveText(/36.*%/);
  await expect(page.getByRole("region", { name: /2 m repeater.*front panel/i })).toHaveCount(0);
  await expect(page.getByRole("region", { name: /70 cm repeater.*front panel/i })).toBeVisible();
  await expect.poll(() => streams.at(-1) && new URL(streams.at(-1).url()).searchParams.getAll("port"))
    .toEqual([otherPort]);
});

test("site Overview recovers a missed retirement through the advertised port collection", async ({ page }) => {
  const { streams, retire, failReads, failedReads } = await aggregateStatus(page);
  retire();
  failReads(true);
  await streams[0].close({ code: 1001 });
  await expect.poll(failedReads).toBe(1);
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(page.getByRole("region", { name: /2 m repeater.*front panel/i })).toBeVisible();

  failReads(false);
  await page.getByRole("button", { name: "Refresh status" }).click();
  const scope = page.getByRole("combobox", { name: "Site or port" });
  await expect(scope.locator("option", { hasText: "2 m repeater" })).toHaveCount(0);
  await expect(scope.locator("option", { hasText: "70 cm repeater" })).toHaveCount(1);
  await expect(cpuReading(page)).toHaveText(/36.*%/);
  await expect(page.getByRole("region", { name: /2 m repeater.*front panel/i })).toHaveCount(0);
  await expect(page.getByRole("region", { name: /70 cm repeater.*front panel/i })).toBeVisible();
  await expect.poll(() => streams.at(-1) && new URL(streams.at(-1).url()).searchParams.getAll("port"))
    .toEqual([otherPort]);
});

test("a missing selected-port snapshot clears held status and leaves the surviving port selectable", async ({ page }) => {
  const { streams, retire } = await aggregateStatus(page);
  const scope = page.getByRole("combobox", { name: "Site or port" });
  const main = page.getByRole("main");
  const pause = main.getByRole("button", { name: "Pause status updates" });
  const resume = main.getByRole("button", { name: "Resume status updates" });

  await scope.selectOption(port);
  await expect.poll(() => streams.length).toBe(2);
  expect(new URL(streams[1].url()).searchParams.getAll("port")).toEqual([port]);
  await expect(main.getByText("Live status connected.")).toBeVisible();
  await pause.press("Space");
  await expect(resume).toBeFocused();
  await expect(main.getByText("before-retirement", { exact: true })).toBeVisible();

  retire();
  await Promise.all([
    page.waitForResponse(response => {
      const url = new URL(response.url());
      return response.status() === 404 && url.pathname === "/api/v1/status/snapshot/" &&
        url.searchParams.getAll("port").length === 1 && url.searchParams.get("port") === port;
    }),
    main.getByRole("button", { name: "Refresh status" }).press("Space"),
  ]);
  await expect(scope).toHaveValue("site");
  await expect(scope.locator("option", { hasText: "2 m repeater" })).toHaveCount(0);
  await expect(page).not.toHaveURL(/port=/);
  await expect(main.getByRole("heading", { name: "Overview", exact: true })).toBeFocused();
  await expect(resume).toHaveCount(0);
  await expect(main.getByText("before-retirement", { exact: true })).toHaveCount(0);
  await expect(cpuReading(page)).toHaveText(/36.*%/);
  await expect.poll(() => streams.length).toBe(3);
  expect(new URL(streams.at(-1).url()).searchParams.getAll("port")).toEqual([otherPort]);

  const subscriptions = streams.length;
  await scope.selectOption(otherPort);
  await expect(scope).toHaveValue(otherPort);
  await expect.poll(() => streams.length).toBe(subscriptions + 1);
  expect(new URL(streams.at(-1).url()).searchParams.getAll("port")).toEqual([otherPort]);
  await expect(pause).toBeVisible();
});

test("a deleted port retires after its accepted configuration roster recovers", async ({ page }) => {
  const { streams, retire, failReads, failedReads } = await aggregateStatus(page);
  const scope = page.getByRole("combobox", { name: "Site or port" });
  await scope.selectOption(port);
  await expect.poll(() => streams.length).toBe(2);
  await expect(page.getByText("Live status connected.", { exact: true })).toBeVisible();

  retire();
  failReads(true);
  sendStatusEvent(streams[1], {
    scope: { port_id: port }, subject: { type: "port", id: port, generation: "12" },
    operation: "remove", kind: "port.removed", data: { id: port, reason: "retired" },
  });
  await expect.poll(failedReads).toBeGreaterThan(0);
  await expect(scope).toHaveValue(port);
  failReads(false);

  await expect(scope).toHaveValue("site");
  await expect(scope.locator("option", { hasText: "2 m repeater" })).toHaveCount(0);
  await expect(scope.locator("option", { hasText: "70 cm repeater" })).toHaveCount(1);
  await expect(cpuReading(page)).toHaveText(/36.*%/);
});

test("a selected port survives a snapshot 404 while it is still configured", async ({ page }) => {
  await liveStatus(page);
  let missing = true;
  await page.route("**/api/v1/status/snapshot/**", route => missing
    ? route.fulfill({ status: 404, json: { error: "not_found" } })
    : route.fallback());
  await page.goto("/?port=" + port);
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  const scope = page.getByRole("combobox", { name: "Site or port" });
  await expect(scope).toHaveValue(port);
  missing = false;
  await expect(page.getByText("Live status connected.", { exact: true })).toBeVisible();
  await expect(scope).toHaveValue(port);
});

test("an unchanged port roster permits one automatic snapshot retry", async ({ page }) => {
  await installFixture(page, { statusSnapshot: (selection, cut) => {
    if (selection.topics.includes("resources")) cut.status.site.resources = cpuResources(27);
    return cut;
  } });
  let rosterReads = 0;
  const snapshotPorts = [];
  await page.route("**/api/v1/configuration/ports/", route => {
    rosterReads++;
    return route.fallback();
  });
  await page.route("**/api/v1/status/snapshot/**", route => {
    snapshotPorts.push(new URL(route.request().url()).searchParams.getAll("port"));
    return snapshotPorts.length <= 2
      ? route.fulfill({ status: 404, json: { error: "not_found" } })
      : route.fallback();
  });
  await page.goto("/");
  await expect.poll(() => snapshotPorts.length).toBe(2);
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(page.getByRole("combobox", { name: "Site or port" }).locator("option", { hasText: "2 m repeater" }))
    .toHaveCount(1);
  expect(rosterReads).toBe(2);

  await page.getByRole("button", { name: "Refresh status" }).click();
  await expect(cpuReading(page)).toHaveText(/27.*%/);
  expect(snapshotPorts).toEqual([[port], [port], [port]]);
  expect(rosterReads).toBe(3);
});

test("expired authorization clears the paused observations and moves focus to sign-in", async ({ page }) => {
  const { streams } = await liveStatus(page);
  await page.goto("/?port=" + port);
  await expect(page.getByText("Live status connected.")).toBeVisible();
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  await streams[0].close({ code: 1008, reason: "authorization_expired" });
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeFocused();
  await expect(page.getByText("initial-status", { exact: true })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Resume status updates" })).toHaveCount(0);
});

test("authorization expiry preserves focus on persistent navigation", async ({ page }) => {
  const { streams } = await liveStatus(page);
  await page.goto("/");
  await expect.poll(() => streams.length).toBe(1);
  const diagnostics = page.getByRole("link", { name: "Diagnostics", exact: true });
  await diagnostics.focus();
  await streams[0].close({ code: 1008, reason: "authorization_expired" });
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeVisible();
  await expect(diagnostics).toBeFocused();
});

test("a scoped status denial leaves authorized console navigation available", async ({ page }) => {
  await installFixture(page);
  await page.route("**/api/v1/status/snapshot/**", (route) =>
    route.fulfill({ status: 403, json: { error: "forbidden" } }));
  await page.goto("/");
  await expect(page.getByRole("alert")).toContainText("Access to this status view was denied");
  await expect(page.getByRole("combobox", { name: "Site or port" })).toBeEnabled();
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toHaveCount(0);
});

test("site and port summaries expose named native tables with row headers", async ({ page }) => {
  await installFixture(page, {
    statusSnapshot: (selection, snapshot) => {
      if (selection.ports.includes(port)) snapshot.status.ports[port].radio = { physical_ptt: false };
      return snapshot;
    },
  });
  await page.goto("/?port=" + port);
  const controller = page.getByRole("table", { name: "Controller health" });
  await expect(controller.getByRole("columnheader")).toHaveText(["Indicator", "Value"]);
  await expect(controller.getByRole("rowheader", { name: "Active revision" })).toHaveAttribute("scope", "row");
  await expect(controller.getByRole("cell")).toHaveText("test-1");
  const summary = page.getByRole("table", { name: "2 m repeater", exact: true });
  await expect(summary.getByRole("columnheader")).toHaveText(["Indicator", "Value"]);
  await expect(summary.getByRole("rowheader", { name: "Observed PTT" })).toBeVisible();
  await expect(summary.getByRole("cell")).toHaveText("No");

  for (const [table, spokenOrder] of [
    [controller, /Controller health.*column\s*header, Indicator.*column\s*header, Value.*row\s*header, Active revision.*\btest-1\b/is],
    [summary, /2 m repeater.*column\s*header, Indicator.*column\s*header, Value.*row\s*header, Observed PTT.*\bNo\b/is],
  ]) {
    const spoken = await table.evaluate(async element => {
      const { readStructure } = await import("/test/browser/reader.js");
      return readStructure(element);
    });
    expect(spoken[0]).toMatch(/^table\b/i);
    expect(spoken.join("\n")).toMatch(spokenOrder);
  }
});

test("Overview uses a generic name for an unnamed port and hides UUID revisions", async ({ page }) => {
  const resource = "/api/v1/configuration/ports/" + port + "/";
  await installFixture(page, {
    resources: {
      [resource]: { id: port, key: port, configuration: { name: "Port " + port }, _links: {
        "rpt:status": { href: "/api/v1/status/ports/" + port + "/" },
      } },
    },
    statusSnapshot: (selection, snapshot) => {
      if (selection.ports.includes(port)) {
        snapshot.status.ports[port].identity.key = port;
        snapshot.status.ports[port].radio = { physical_ptt: false };
      }
      if (selection.site) snapshot.status.site.identity.active_revision = port;
      return snapshot;
    },
  });
  await page.goto("/");
  await expect(page.getByRole("region", { name: /Unnamed port.*front panel/i })).toBeVisible();
  await expect(page.getByRole("main")).not.toContainText(port);
  await page.getByRole("combobox", { name: "Site or port" }).selectOption(port);
  await expect(page.getByRole("table", { name: "Unnamed port", exact: true })).toBeVisible();
  await expect(page.getByRole("table", { name: "Controller health" })).not.toContainText(port);
  await expect(page.getByRole("main")).not.toContainText(port);
});

test("diagnostics shows accessible scoped observations without horizontal overflow", async ({ page }) => {
  const binding = "09b6ab40-fb2d-4aca-8377-ce5632f9f63f";
  await page.setViewportSize({ width: 320, height: 800 });
  await installFixture(page, {
    statusSnapshot: (selection, snapshot) => {
      if (!selection.site || !selection.ports.includes(port)) return snapshot;
      snapshot.status.site.resources = {
        cpu: { online_count: 4, host: { percent: 11.5, window_ms: "1000", quality: "valid" } },
        memory: {
          process: { resident_bytes: 32000000, quality: "valid" },
          service: { current_bytes: "24000000", limit_bytes: "30000000", limit_quality: "valid" },
        },
        network: { quality: "valid", interfaces: { radio0: {
          rx_bps: 64000, tx_bps: 48000, window_ms: 1000, quality: "valid",
        } } },
      };
      snapshot.status.ports[port].equipment = { alarm: { name: "Cabinet temperature", active: true } };
      const peer = "webrtc:" + binding;
      snapshot.status.ports[port].links = {
        "allstarlink:506315": { type: "allstarlink", node: "506315", state: "connected", quality: "valid" },
        [peer]: {
          type: "webrtc", media_binding: binding, connection_generation: "3", direction: "incoming",
          mode: "transceive", state: "connected", quality: "valid", transmit_keyed: true, active: true, muted: false,
          media: {
            sender_relative_clock: { ssrc: 1234, rtp_ticks: "9600", sender_elapsed_ns: "200000000",
              receiver_elapsed_ns: "200000000" },
            receiver_quality_origin: "authenticated_peer_report",
            receiver_quality: [{
              binding, epoch: "1", source_generation: "1", clock_epoch: "1",
              start: "48000", end: "48960", rate_hz: 48000, timestamp: null,
              measurement: { kind: "calibrated_rssi", dbm: -103.25, calibration_id: "fixture-rf-input", uncertainty_db: 1.5 },
            }],
          },
        },
      };
      const peerChain = "link:" + peer + ":egress";
      snapshot.status.ports[port].phone_patch = { calls: {
        call: { name: "Fixture phone call", call_id: port, attached: true },
        [port]: { call_id: port, attached: true },
      } };
      snapshot.status.ports[port].graphs = {
        [peerChain]: { chain_id: peerChain, graph_generation: "9", stages: [{ id: "device_input", signals: ["mono"] }] },
      };
      return snapshot;
    },
  });
  await page.goto("/?view=diagnostics&port=" + port);
  await expect(page.getByRole("heading", { name: "Site resources" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "radio0" })).toBeVisible();
  const bandwidth = page.getByRole("table", { name: /Network interface.*radio0/ });
  await expect(bandwidth.getByRole("columnheader")).toHaveText(["Direction", "Rate"]);
  await expect(bandwidth.getByRole("rowheader", { name: "Received bandwidth (bit/s)" })).toBeVisible();
  await expect(bandwidth.getByRole("rowheader", { name: "Transmitted bandwidth (bit/s)" })).toBeVisible();
  await expect(bandwidth.getByRole("cell", { name: "64,000" })).toBeVisible();
  await expect(bandwidth.getByRole("cell", { name: "48,000" })).toBeVisible();
  await expect(page.getByText(/11\.5[\s\u2068\u2069]*%/)).toBeVisible();
  await page.locator("summary").filter({ hasText: "Sender relative clock" }).click();
  await expect(page.getByRole("cell", { name: "1,234", exact: true })).toBeVisible();
  await expect(page.getByRole("rowheader", { name: /quality|window/i })).toHaveCount(0);
  await expect(page.locator("summary").filter({ hasText: /receiver quality|window/i })).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
  await expect(page.getByText("Cabinet temperature", { exact: true })).toBeVisible();
  await expect(page.getByText(/506315/)).toBeVisible();
  await expect(page.getByRole("table", { name: "Fixture phone call", exact: true })).toBeVisible();
  await expect(page.getByRole("table", { name: "Unnamed call", exact: true })).toBeVisible();
  await expect(page.getByRole("table", { name: "Unnamed peer", exact: true })).toBeVisible();
  await expect(page.getByRole("option", { name: /Audio path.*Device input/ })).toBeAttached();
  const main = page.getByRole("main");
  await expect(main.getByRole("table", { name: /receiver quality|calibrated rssi/i })).toHaveCount(0);
  await expect(main).not.toContainText(/fixture-rf-input|calibrated_rssi/);
  await expect(main).not.toContainText(binding);
  await expect(main).not.toContainText(port);
});


test("connections names registrations from port accounts and recovers account labels after refresh", async ({ page }) => {
  const portHref = "/api/v1/configuration/ports/" + port + "/";
  const allstarlink = portHref + "protocols/allstarlink/";
  const echolink = portHref + "protocols/echolink/";
  const ids = {
    asl: "4e79627d-8ca5-4be1-a582-601ef842a658",
    echoPrimary: "78902d7d-e82b-4531-bbb0-a13d0d9c3ce4",
    echoSecondary: "557655e6-a744-4e70-86bd-2362727d20f8",
    phone: "e89c1785-2a3c-4b9a-bf67-1a33205f660f",
  };
  const memberHref = (id) => echolink + id + "/";
  const registration = { state: "registered", generation: 1, registered: true };
  await installFixture(page, {
    resources: {
      [portHref]: { id: port, key: "two-meters", configuration: { name: "2 m repeater" }, _links: {
        "rpt:status": { href: "/api/v1/status/ports/" + port + "/" },
        "rpt:allstarlink": { href: allstarlink }, "rpt:echolink": { href: echolink },
      } },
      [allstarlink]: { configuration: { members: [ids.asl] } },
      [echolink]: { configuration: { members: [ids.echoPrimary, ids.echoSecondary] }, _links: {
        item: [{ href: memberHref(ids.echoSecondary) }, { href: memberHref(ids.echoPrimary) }],
      } },
      [memberHref(ids.echoPrimary)]: { id: ids.echoPrimary, configuration: { name: "County dispatch" } },
      [memberHref(ids.echoSecondary)]: { id: ids.echoSecondary, configuration: { name: "Account " + ids.echoSecondary, callsign: "W1EX-R" } },
    },
    statusSnapshot: (selection, snapshot) => {
      if (selection.ports.includes(port)) Object.assign(snapshot.status.ports[port], {
        link_registrations: { registrations: {
          [ids.echoSecondary]: registration, [ids.asl]: registration, [ids.echoPrimary]: registration,
        } },
        phone_patch: { registrations: { [ids.phone]: registration } },
      });
      return snapshot;
    },
  });
  let metadataUnavailable = true;
  for (const href of [allstarlink, memberHref(ids.echoSecondary)]) {
    await page.route("**" + href, (route) => metadataUnavailable
      ? route.fulfill({ status: 503, json: { error: "unavailable" } })
      : route.fallback());
  }

  await page.goto("/?view=connections&port=" + port);
  await expect(page.getByRole("heading", { name: "Account registrations" })).toBeVisible();
  for (const service of ["Link service registration", /EchoLink.*County dispatch/, "EchoLink", "PhonePatch"]) {
    const observed = page.getByRole("table", { name: service, exact: typeof service === "string" });
    await expect(observed.getByRole("columnheader")).toHaveText(["Registration detail", "Value"]);
    await expect(observed.getByRole("rowheader", { name: "Registered", exact: true })).toBeVisible();
  }

  metadataUnavailable = false;
  await page.getByRole("button", { name: "Refresh status" }).press("Space");
  await expect(page.getByText("Status snapshot refreshed.", { exact: true })).toBeVisible();
  await expect(page.getByRole("table", { name: "AllStarLink", exact: true })).toBeVisible();
  await expect(page.getByRole("table", { name: /EchoLink.*W1EX-R/ })
    .getByRole("rowheader", { name: "Registered", exact: true })).toBeVisible();
  await expect(page.getByRole("table", { name: "EchoLink", exact: true })).toHaveCount(0);
  for (const id of Object.values(ids)) await expect(page.getByRole("main")).not.toContainText(id);
});

test("denying a manual status refresh clears paused values without changing the selected port", async ({ page }) => {
  const { streams, revise } = await liveStatus(page);
  let denied = false;
  await page.route("**/api/v1/status/snapshot/**", route => denied
    ? route.fulfill({ status: 403, json: { error: "forbidden" } })
    : route.fallback());
  await page.goto("/?port=" + port);
  await expect(page.getByText("Live status connected.")).toBeVisible();
  const selected = page.getByRole("combobox", { name: "Site or port" });
  const before = page.getByText("initial-status", { exact: true });
  await expect(before).toBeVisible();
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  await expect(page.getByRole("button", { name: "Resume status updates" })).toBeFocused();

  denied = true;
  const refresh = page.getByRole("button", { name: "Refresh status" });
  await refresh.press("Space");
  await expect(page.getByRole("alert")).toContainText("Access to this status view was denied");
  await expect(before).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Resume status updates" })).toHaveCount(0);
  await expect(selected).toHaveValue(port);
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toHaveCount(0);

  denied = false;
  revise("recovered-status");
  await refresh.press("Space");
  await expect.poll(() => streams.length).toBe(2);
  await expect(page.getByText("new-stream-status", { exact: true })).toBeVisible();
  await expect(page.getByRole("alert").filter({ hasText: "Access to this status view was denied" })).toHaveCount(0);
  await expect(before).toHaveCount(0);
  await expect(selected).toHaveValue(port);
});

test("Overview reads the controller's activation and storage states as named health rows", async ({ page }) => {
  let restored = false;
  await installFixture(page, {
    statusSnapshot: (selection, cut) => {
      if (selection.site) Object.assign(cut.status.site.identity, restored
        ? { activation: "confirmed", storage: "ready" }
        : { activation: "recovery_required", storage: "storage_fault" });
      return cut;
    },
  });
  await page.goto("/?port=" + port);
  const health = page.getByRole("table", { name: "Controller health", exact: true });
  const value = name => health.getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name, exact: true }) }).getByRole("cell");
  await expect(value("Activation")).toHaveText("Recovery required");
  await expect(value("Configuration storage")).toHaveText("Storage fault");
  await expect(page.getByRole("main").getByRole("rowheader", { name: /^\d+$/ })).toHaveCount(0);

  restored = true;
  const refresh = page.getByRole("button", { name: "Refresh status" });
  await refresh.press("Space");
  await expect(value("Activation")).toHaveText("Confirmed");
  await expect(value("Configuration storage")).toHaveText("Ready");
  await expect(refresh).toBeFocused();
});

test("Overview distinguishes an unknown alarm condition from a healthy latched alarm", async ({ page }) => {
  const alarmId = "9bcc48db-e0db-4e21-8e39-b1474ae1602e";
  let unsafe = true;
  await installFixture(page, {
    statusSnapshot: (selection, cut) => {
      if (selection.site) cut.status.site.equipment = {
        [alarmId]: { active: true, acknowledged: true, unsafe, reset_ready: unsafe === false },
      };
      if (selection.ports.includes(port)) cut.status.ports[port].identity.state = "active";
      return cut;
    },
  });
  await page.goto("/?port=" + port);
  const alarm = page.getByRole("table", { name: "Unnamed equipment", exact: true });
  const portSummary = page.getByRole("table", { name: "2 m repeater", exact: true });
  const refresh = page.getByRole("button", { name: "Refresh status" });
  await expect(portSummary.getByRole("row", { name: "State Active", exact: true })).toBeVisible();
  await expect(alarm.getByRole("columnheader")).toHaveText(["Indicator", "Value"]);
  await expect(alarm.getByRole("rowheader")).toHaveText(["Active", "Acknowledged", "Unsafe condition", "Reset ready"]);
  await expect(alarm.getByRole("cell")).toHaveText(["Yes", "Yes", "Yes", "No"]);
  await expect(page.getByRole("main")).not.toContainText(alarmId);

  unsafe = null;
  await refresh.press("Space");
  await expect(alarm.getByRole("cell")).toHaveText(["Yes", "Yes", "Unavailable", "No"]);
  unsafe = false;
  await refresh.press("Space");
  await expect(alarm.getByRole("cell")).toHaveText(["Yes", "Yes", "No", "Yes"]);
  await expect(refresh).toBeFocused();
});

test("Overview keeps same-key site and port sensor readings under their own table captions", async ({ page }) => {
  const siteSensor = "419334bf-e4c2-4437-b816-98ebbece3ed3";
  const portSensor = "8171a948-71a5-45b9-95f9-5a0124085e35";
  const reading = (value, name) => ({
    key: "sense", ...(name && { name }), quality: "valid", observed_at_ms: 10, value,
    smoothed: value, minimum: value, minimum_at_ms: 10, maximum: value, maximum_at_ms: 10,
  });
  let portLabel = "Port gauge radio";
  await installFixture(page, {
    statusSnapshot: (selection, cut) => {
      if (selection.site) cut.status.site.equipment = { [siteSensor]: reading(5, "Site gauge") };
      if (selection.ports.includes(port)) cut.status.ports[port].equipment = {
        [portSensor]: reading(10, portLabel),
      };
      return cut;
    },
  });

  await page.goto("/?view=diagnostics");
  const main = page.getByRole("main");
  const table = (name) => main.getByRole("table", { name, exact: true });
  const value = (sensor) => sensor.getByRole("row").filter({
    has: page.getByRole("rowheader", { name: "Value", exact: true }),
  }).getByRole("cell");
  const site = table("Site gauge");
  const override = table("Port gauge radio");
  await expect(value(site)).toHaveText("5");
  await expect(override).toHaveCount(0);
  await page.getByRole("combobox", { name: "Site or port" }).selectOption(port);
  await page.getByRole("link", { name: "Overview", exact: true }).press("Enter");
  await expect(value(override)).toHaveText("10");
  await expect(value(site)).toHaveText("5");
  const spoken = await override.evaluate(async element => {
    const { readStructure } = await import("/test/browser/reader.js");
    return readStructure(element);
  });
  expect(spoken.join("\n")).toMatch(/Port gauge radio.*row\s*header, Value.*\b10\b/is);

  portLabel = undefined;
  const refresh = main.getByRole("button", { name: "Refresh status" });
  await refresh.press("Space");
  await expect(value(table("sense"))).toHaveText("10");
  await expect(override).toHaveCount(0);
  await expect(value(site)).toHaveText("5");
  await expect(refresh).toBeFocused();
  await expect(main).not.toContainText(siteSensor);
  await expect(main).not.toContainText(portSensor);
});

test("a replacement port restores its unchanged equipment from a complete status cut", async ({ page }) => {
  const alarmId = "9bcc48db-e0db-4e21-8e39-b1474ae1602e";
  let generation = "12";
  let cut;
  const streams = [];
  await installFixture(page, {
    resources: { [portCollection]: { configuration: { members: [port] }, _links: {
      item: [{ href: portCollection + port + "/" }],
    } } },
    statusSnapshot: (selection, snapshot) => {
      if (selection.ports.includes(port)) Object.assign(snapshot.status.ports[port], {
        identity: { id: port, key: "two-meters", generation, state: "active" },
        equipment: { [alarmId]: { key: "Cabinet alarm", active: true, acknowledged: false,
          unsafe: true, reset_ready: false } },
      });
      cut = { ...snapshot, snapshot_id: "owner-" + generation, state_cursor: generation === "12" ? "1" : "3",
        _links: { "rpt:status-stream": { href: streamHref } } };
      return cut;
    },
  });
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    streams.push(socket);
    socket.send(JSON.stringify({ boot_id: cut.boot_id, type: "snapshot", seq: "1", data: cut }));
  });

  await page.goto("/?port=" + port);
  const main = page.getByRole("main");
  const alarm = main.getByRole("table", { name: "Cabinet alarm", exact: true });
  const active = alarm.getByRole("row", { name: "Active Yes", exact: true });
  await expect(active).toBeVisible();
  await expect(main.getByText("Live status connected.", { exact: true })).toBeVisible();
  const pause = main.getByRole("button", { name: "Pause status updates" });
  await pause.focus();
  sendStatusEvent(streams[0], {
    scope: { port_id: port }, subject: { type: "port", id: port, generation },
    operation: "remove", kind: "port.removed", data: { id: port, reason: "retired" },
  });
  await expect(alarm).toHaveCount(0);
  generation = "13";
  sendStatusEvent(streams[0], {
    seq: "3", state_cursor: "3", scope: { port_id: port }, subject: { type: "port", id: port, generation },
    operation: "upsert", kind: "port.added", data: { id: port, key: "two-meters", generation, state: "active" },
  });
  // The native publisher sends no equipment.changed for an unchanged alarm.
  await expect(active).toBeVisible();
  await expect(main.getByText("Live status connected.", { exact: true })).toBeVisible();
  await expect(pause).toBeFocused();
  await expect(page.getByRole("combobox", { name: "Site or port" })).toHaveValue(port);
});

test("refreshing paused site Overview discovers a new port and keeps the current snapshot until Resume", async ({ page }) => {
  let snapshotCpu = 15;
  const { streams } = await liveStatus(page, source => source === "stream" ? 61 : snapshotCpu);
  const writes = [];
  page.on("request", request => {
    if (!["GET", "HEAD"].includes(request.method())) writes.push(request.method());
  });
  let members = [];
  let rosterReads = 0;
  await page.route("**" + portCollection, route => {
    rosterReads++;
    return route.fulfill({ json: { configuration: { members }, _links: {
      item: members.map(id => ({ href: portCollection + id + "/" })),
    } } });
  });
  await page.goto("/");
  const main = page.getByRole("main");
  const scope = page.getByRole("combobox", { name: "Site or port" });
  const refresh = main.getByRole("button", { name: "Refresh status" });
  const resume = main.getByRole("button", { name: "Resume status updates" });
  await expect(cpuReading(page)).toHaveText(/61.*%/);
  await expect(scope.getByRole("option")).toHaveCount(1);
  await main.getByRole("button", { name: "Pause status updates" }).press("Space");

  members = [port];
  snapshotCpu = 42;
  await refresh.press("Space");
  await expect(scope.getByRole("option", { name: /2 m repeater/ })).toHaveCount(1);
  await expect(scope).toHaveValue("site");
  await expect(main.getByRole("region", { name: /2 m repeater.*front panel/i })).toBeVisible();
  await expect(cpuReading(page)).toHaveText(/42.*%/);
  await expect(main.getByText("Status snapshot refreshed.", { exact: true })).toBeVisible();
  await expect(refresh).toBeFocused();
  await expect.poll(() => streams.length).toBe(2);
  expect(new URL(streams[1].url()).searchParams.getAll("port")).toEqual([port]);
  await expect(cpuReading(page)).toHaveText(/42.*%/);

  await resume.press("Space");
  await expect(cpuReading(page)).toHaveText(/61.*%/);
  await expect(main.getByRole("button", { name: "Pause status updates" })).toBeFocused();
  expect(rosterReads).toBe(2);
  expect(writes).toEqual([]);
});
