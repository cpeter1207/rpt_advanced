import { expect, test } from "./runner.js";
import { homeHeading, homeActionName, installFixture, openHomePortActions, openNavigationPage, openPortConfiguration, port } from "./fixture.js";
import { installRadio, member as radioSession } from "./radio-fixture.js";

const chain = "local_rx";
const stage = "provider_output";
const key = chain + ":" + stage + ":mono";
const streamHref = "/api/v1/status/stream/";
const portCard = (page, name = "2 m repeater") => page.getByRole("group", { name, exact: true });
const portUrl = (id = port) => new RegExp("[?&]port=" + id + "(?:&|$)");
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
  .getByRole("cell").first();

const diagnosticCpuReading = page => page.getByRole("table", { name: /Host.*CPU/ }).getByRole("row")
  .filter({ has: page.getByRole("rowheader", { name: "Percent", exact: true }) }).getByRole("cell");

async function liveStatus(page, readCpu) {
  const streams = [];
  let snapshot;
  let percent = 12;
  await page.routeWebSocket("**" + streamHref + "**", (socket) => {
    streams.push(socket);
    socket.send(JSON.stringify({
      boot_id: "test-boot", type: "snapshot", seq: "1",
      data: { ...snapshot, status: { ...snapshot.status, site: {
        resources: cpuResources(readCpu ? readCpu("stream") : streams.length === 1 ? percent : 56),
        identity: snapshot.status.site.identity,
      } } },
    }));
  });
  await installFixture(page, {
    resources: {
      ["/api/v1/status/ports/" + port + "/"]: { _links: { "rpt:status-snapshot": { href: "/api/v1/status/snapshot/" } } },
    },
    statusSnapshot: (_, cut) => {
      snapshot = { ...cut, status: { ...cut.status, site: { identity: cut.status.site?.identity,
        resources: cpuResources(readCpu ? readCpu("snapshot") : percent) } },
        _links: { "rpt:status-stream": { href: streamHref } } };
      return snapshot;
    },
  });
  return { streams, revise: next => { percent = next; } };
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

test("Shows only selected-port public telemetry while audio is playing", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 700 });
  const { streams } = await liveStatus(page);
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => streams.length).toBeGreaterThan(0);
  const heading = page.getByRole("main").getByRole("heading", { level: 1 }).first();
  await heading.focus();
  const toast = page.getByRole("complementary", { name: "Playing telemetry" });
  let seq = 1;
  function playback(id, phase, { category = "message", audience = "local", text } = {}) {
    const cursor = String(++seq);
    sendStatusEvent(streams[0], {
      seq: cursor, state_cursor: cursor, scope: { port_id: port },
      subject: { type: "playback", id, generation: "7" },
      operation: phase === "finished" ? "remove" : "upsert",
      kind: "telemetry." + (phase === "playing" ? "started" : phase),
      data: { id, category, audience, phase, quality: "valid", sample_position: cursor,
        ...(text ? { display_text: text } : {}) },
    });
  }
  playback("14", "queued");
  playback("15", "playing", { audience: "originating_peer", text: "private" });
  await expect(toast).toHaveCount(0);
  playback("14", "playing", { text: "Connected to 51018" });
  await expect(toast).toHaveText("Connected to 51018");
  await expect(toast).toHaveAttribute("aria-live", "off");
  await expect(heading).toBeFocused();
  await expect.poll(async () => {
    const box = await toast.boundingBox();
    return Boolean(box && box.x >= 0 && box.x + box.width <= 321);
  }).toBe(true);
  playback("14", "finished");
  await expect(toast).toHaveCount(0);
  playback("16", "playing", { category: "courtesy" });
  await expect(toast).toHaveText("Courtesy tone");
  playback("16", "finished", { category: "courtesy" });
  playback("17", "playing");
  await expect(toast).toHaveText("Controller message");
  await expect(heading).toBeFocused();
  await openNavigationPage(page, "Home");
  await expect(toast).toHaveCount(0);
});

test("Home shows connected-port telemetry in its existing radio status feed", async ({ page }) => {
  let cut;
  let stream;
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    const url = new URL(socket.url());
    expect(url.searchParams.getAll("port")).toEqual([port]);
    expect(url.searchParams.get("topics").split(",")).toContain("telemetry");
    stream = socket;
    socket.send(JSON.stringify({ boot_id: cut.boot_id, type: "snapshot", seq: "1", data: cut }));
  });
  await installRadio(page, { statusSnapshot: (selection, snapshot) => {
    if (!selection.topics.includes("telemetry")) return snapshot;
    cut = { ...snapshot, _links: { "rpt:status-stream": { href: streamHref } } };
    return cut;
  } });
  await page.goto("/");
  const home = homeHeading(page);
  await expect(home).toBeVisible();
  const card = await openHomePortActions(page);
  expect(stream).toBeUndefined();
  const name = "2 m repeater";
  await card.getByRole("menuitem", { name: homeActionName(name, "Connect to") }).press("Enter");
  await expect.poll(() => Boolean(stream)).toBe(true);
  sendStatusEvent(stream, {
    scope: { port_id: port },
    subject: { type: "playback", id: "14", generation: "7" },
    operation: "upsert",
    kind: "telemetry.started",
    data: { id: "14", category: "message", audience: "local", phase: "playing",
      display_text: "No links", quality: "valid", sample_position: "100" },
  });
  const toast = page.getByRole("complementary", { name: "Playing telemetry" });
  await expect(toast).toHaveText("No links");
  await expect(home).toBeVisible();
  sendStatusEvent(stream, {
    seq: "3", state_cursor: "3", scope: { port_id: port },
    subject: { type: "playback", id: "14", generation: "7" },
    operation: "remove",
    kind: "telemetry.finished",
    data: { id: "14", category: "message", phase: "finished" },
  });
  await expect(toast).toHaveCount(0);

  const radio = page.getByRole("region", { name: "Radio connection", exact: true });
  const connected = radio.getByText(/^Connected to /);
  await expect(connected).toBeVisible();
  const closed = page.waitForResponse(response => response.request().method() === "DELETE"
    && new URL(response.url()).pathname === radioSession);
  await card.getByRole("button", { name: homeActionName(name, "Disconnect from") }).press("Enter");
  expect((await closed).ok()).toBe(true);
  await expect(connected).toHaveCount(0);
  await page.unrouteAll({ behavior: "wait" });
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
  await page.goto("/?view=diagnostics&port=" + port);
  const cpu = page.getByRole("table", { name: /Host.*CPU/ }).getByRole("cell");
  await expect(cpu.filter({ hasText: /12.*%/ })).toBeVisible();
  await expect.poll(() => streams.length).toBeGreaterThan(0);

  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  const resume = page.getByRole("button", { name: "Resume status updates" });
  await expect(resume).toBeFocused();
  await expect(page.getByText("Automatic status updates paused. Showing the last captured status.")).toBeVisible();
  sendStatusEvent(streams[0], {
    scope: { site: true }, subject: { type: "resources", id: "site" },
    operation: "upsert", kind: "resources.sampled", data: cpuResources(21),
  });
  await expect(cpu.filter({ hasText: /12.*%/ })).toBeVisible();
  await resume.press("Space");
  await expect(cpu.filter({ hasText: /21.*%/ })).toBeVisible();
  const pause = page.getByRole("button", { name: "Pause status updates" });
  await expect(pause).toBeFocused();
  await pause.press("Space");

  revise(29);
  await page.getByRole("button", { name: "Refresh status" }).press("Space");
  await expect(page.getByText("Status snapshot refreshed.")).toBeVisible();
  await expect.poll(() => streams.length).toBe(2);
  await expect(cpu.filter({ hasText: /29.*%/ })).toBeVisible();
  await expect(cpu.filter({ hasText: /56.*%/ })).toHaveCount(0);
  await expect(resume).toBeVisible();

  await resume.press("Space");
  await expect(cpu.filter({ hasText: /56.*%/ })).toBeVisible();
  await expect(pause).toBeFocused();
  await pause.press("Space");
  await openNavigationPage(page, "Home");
  await expect(pause).toBeVisible();
  await expect(resume).toHaveCount(0);

  await pause.press("Space");
  await openPortConfiguration(page);
  await page.getByRole("button", { name: "Show diagnostics pane" }).press("Enter");
  await expect(pause).toBeVisible();
  await expect(resume).toHaveCount(0);
});

test("recovering from a failed refresh keeps the paused snapshot until Resume", async ({ page }) => {
  const { streams, revise } = await liveStatus(page);
  let failSnapshots = false;
  await page.route("**/api/v1/status/snapshot/**", route => failSnapshots
    ? route.fulfill({ status: 503, json: { error: "unavailable" } })
    : route.fallback());
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => streams.length).toBeGreaterThan(0);
  const original = diagnosticCpuReading(page).filter({ hasText: /12.*%/ });
  await expect(original).toBeVisible();
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");

  failSnapshots = true;
  revise(42);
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
  await expect(diagnosticCpuReading(page).filter({ hasText: /42.*%/ })).toHaveCount(0);
  await expect(page.getByText("Status snapshot refreshed.", { exact: true })).toHaveCount(0);

  await page.getByRole("button", { name: "Resume status updates" }).press("Space");
  await expect(diagnosticCpuReading(page).filter({ hasText: /56.*%/ })).toBeVisible();
  await expect(page.getByRole("button", { name: "Pause status updates" })).toBeFocused();
});

test("the live feed retires a selected port while its observations are paused", async ({ page }) => {
  const { streams } = await liveStatus(page);
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => streams.length).toBeGreaterThan(0);
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  await page.route("**/api/v1/configuration/ports/", route => route.fulfill({
    json: { configuration: { members: [] }, _links: { item: [] } },
  }));
  sendStatusEvent(streams[0], {
    scope: { port_id: port }, subject: { type: "port", id: port },
    operation: "remove", kind: "port.removed", data: {},
  });
  await expect(page).not.toHaveURL(/port=/);
  await openNavigationPage(page, "Home");
  await expect(portCard(page)).toHaveCount(0);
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
    // Choosing a port in Configure may briefly open its configuration-only feed.
    if (new URL(socket.url()).searchParams.get("site") === "true") streams.push(socket);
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

test("the all-port feed assembles pages and restores the Home roster after a new port appears", async ({ page }) => {
  const streams = [];
  let rosterAvailable = true;
  let members = [port];
  let snapshot;
  await installFixture(page, {
    resources: {
      "/api/v1/status/": { _links: { "rpt:status-all-ports": { href: "/api/v1/status/snapshot/" } } },
      [portCollection + otherPort + "/"]: {
        id: otherPort, key: "70cm", configuration: { name: "70 cm repeater" },
      },
    },
    statusSnapshot: (_, cut) => {
      snapshot = {
        ...cut, state_cursor: String(members.length),
        _links: { "rpt:status-stream": { href: streamHref } },
        status: {
          site: { resources: cpuResources(members.length === 1 ? 18 : 47) },
          ports: Object.fromEntries(members.map(id => [id, { identity: { id, generation: "2" } }])),
        },
      };
      return snapshot;
    },
  });
  await page.route("**" + portCollection, route => {
    if (!rosterAvailable) return route.fulfill({ status: 503, json: { error: "unavailable" } });
    return route.fulfill({ json: { configuration: { members }, _links: {
      item: members.map(id => ({ href: portCollection + id + "/" })),
    } } });
  });
  const sendPage = (socket, seq, data) => socket.send(JSON.stringify({
    boot_id: data.boot_id, type: "snapshot", seq, data,
  }));
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    streams.push(socket);
    if (streams.length > 1) sendPage(socket, "1", snapshot);
  });
  await page.goto("/");
  await expect(portCard(page)).toBeVisible();
  await expect(cpuReading(page)).toHaveText(/18.*%/);
  await expect.poll(() => streams.length).toBe(1);
  const feed = new URL(streams[0].url());
  expect(feed.searchParams.get("all_ports")).toBe("true");
  expect(feed.searchParams.has("port")).toBe(false);
  sendPage(streams[0], "1", { ...snapshot, complete: false, status: {
    site: { resources: cpuResources(33) },
  } });
  sendPage(streams[0], "2", { ...snapshot, page_index: 1, status: { ports: snapshot.status.ports } });
  await expect(cpuReading(page)).toHaveText(/33.*%/);

  members = [port, otherPort];
  rosterAvailable = false;
  const added = {
    scope: { port_id: otherPort }, subject: { type: "port", id: otherPort, generation: "2" },
    kind: "port.added", operation: "upsert", data: { id: otherPort, generation: "2" },
  };
  const unavailableRoster = page.waitForResponse(response =>
    response.status() === 503 && new URL(response.url()).pathname === portCollection);
  sendStatusEvent(streams[0], { ...added, seq: "3" });
  await unavailableRoster;
  await expect(cpuReading(page)).toHaveText(/47.*%/);
  await expect.poll(() => streams.length).toBe(2);
  await expect(portCard(page, "70 cm repeater")).toHaveCount(0);

  rosterAvailable = true;
  await page.getByRole("button", { name: "Refresh status" }).press("Space");
  await expect(portCard(page, "70 cm repeater")).toBeVisible();
  await expect.poll(() => streams.length).toBe(3);

  // A duplicate announcement and an old owner's retirement leave the current feed intact.
  sendStatusEvent(streams[2], { ...added, state_cursor: "3" });
  sendStatusEvent(streams[2], {
    ...added, subject: { ...added.subject, generation: "1" },
    seq: "3", state_cursor: "4", kind: "port.removed", operation: "remove", data: {},
  });
  sendStatusEvent(streams[2], {
    seq: "4", state_cursor: "5", scope: { site: true }, subject: { type: "resources", id: "site" },
    kind: "resources.sampled", data: cpuResources(61), operation: "upsert",
  });
  await expect(cpuReading(page)).toHaveText(/61.*%/);
  await expect(portCard(page, "70 cm repeater")).toBeVisible();
  expect(streams).toHaveLength(3);
});

test("site Overview drops a retired port even while its observations are paused", async ({ page }) => {
  const { streams, retire } = await aggregateStatus(page);
  await portCard(page).getByRole("button", { name: "2 m repeater", exact: true }).click();
  const retiredPanel = page.getByRole("region", { name: /2 m repeater.*front panel/i });
  await expect(retiredPanel).toBeVisible();
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");

  retire();
  sendStatusEvent(streams[0], {
    scope: { port_id: port }, subject: { type: "port", id: port, generation: "12" },
    operation: "remove", kind: "port.removed", data: { id: port, reason: "retired" },
  });
  await expect(portCard(page)).toHaveCount(0);
  await expect(page).not.toHaveURL(/port=/);
  await expect(portCard(page, "70 cm repeater")).toBeVisible();
  await expect(cpuReading(page)).toHaveText(/18.*%/);
  await expect(retiredPanel).toHaveCount(0);
  await expect(portCard(page, "70 cm repeater").getByRole("button", { name: "70 cm repeater", exact: true }))
    .toHaveAttribute("aria-expanded", "false");
  await expect.poll(() => streams.at(-1) && new URL(streams.at(-1).url()).searchParams.getAll("port"))
    .toEqual([otherPort]);
  await page.getByRole("button", { name: "Resume status updates" }).press("Space");
  await expect(cpuReading(page)).toHaveText(/36.*%/);
});

test("site Overview recovers a missed retirement through the advertised port collection", async ({ page }) => {
  const { streams, retire, failReads, failedReads } = await aggregateStatus(page);
  await portCard(page).getByRole("button", { name: "2 m repeater", exact: true }).click();
  retire();
  failReads(true);
  await streams[0].close({ code: 1001 });
  await expect.poll(failedReads).toBeGreaterThan(0);
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(page.getByRole("region", { name: /2 m repeater.*front panel/i })).toBeVisible();

  failReads(false);
  await page.getByRole("button", { name: "Refresh status" }).click();
  await expect(portCard(page)).toHaveCount(0);
  await expect(portCard(page, "70 cm repeater")).toBeVisible();
  await expect(cpuReading(page)).toHaveText(/36.*%/);
  await expect(page.getByRole("region", { name: /2 m repeater.*front panel/i })).toHaveCount(0);
  await expect(portCard(page, "70 cm repeater").getByRole("button", { name: "70 cm repeater", exact: true }))
    .toHaveAttribute("aria-expanded", "false");
  await expect.poll(() => streams.at(-1) && new URL(streams.at(-1).url()).searchParams.getAll("port"))
    .toEqual([otherPort]);
});

test("refreshing Home retains its scope when the port roster is temporarily unavailable", async ({ page }) => {
  const { streams, failReads, failedReads } = await aggregateStatus(page);
  failReads(true);
  const refresh = page.getByRole("button", { name: "Refresh status", exact: true });
  await refresh.press("Enter");
  await expect.poll(failedReads).toBeGreaterThan(0);
  await expect(page.getByText("Status snapshot refreshed.", { exact: true })).toBeVisible();
  await expect(cpuReading(page)).toHaveText(/18.*%/);
  await expect(portCard(page)).toBeVisible();
  await expect(portCard(page, "70 cm repeater")).toBeVisible();
  await expect.poll(() => streams.length).toBe(2);
  await expect(refresh).toBeFocused();
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("Home omits feed controls when the controller offers no status snapshot", async ({ page }) => {
  await installFixture(page, { resources: { "/api/v1/status/": { _links: {} } } });
  await page.goto("/");
  const main = page.getByRole("main");
  await expect(portCard(page)).toBeVisible();
  await expect(main.getByText("Controller status is unavailable.", { exact: true })).toBeVisible();
  await expect(main.getByRole("button", { name: "Refresh status" })).toHaveCount(0);
  await expect(main.getByRole("button", { name: "Pause status updates" })).toHaveCount(0);
  await expect(cpuReading(page)).toHaveText("Unavailable");
});

test("leaving Home detaches the retired status socket before returning to a fresh feed", async ({ page }) => {
  const { streams } = await liveStatus(page, source => source === "stream" ? 61 : 15);
  await page.addInitScript(() => {
    const NativeWebSocket = window.WebSocket;
    window.statusSockets = [];
    window.WebSocket = class extends NativeWebSocket {
      constructor(target, protocols) {
        super(target, protocols);
        if (protocols === "rptadv.status.v1") window.statusSockets.push(this);
      }
    };
  });
  await page.goto("/");
  await expect(cpuReading(page)).toHaveText(/61.*%/);
  await expect.poll(() => streams.length).toBe(1);
  await openNavigationPage(page, "Controller Settings", "Application Settings");
  await expect.poll(() => page.evaluate(() => {
    const retired = window.statusSockets[0];
    return retired?.readyState >= WebSocket.CLOSING && !retired.onmessage && !retired.onclose;
  })).toBe(true);
  await page.goBack();
  await expect.poll(() => streams.length).toBe(2);
  await expect(cpuReading(page)).toHaveText(/61.*%/);
});

test("a missing selected-port snapshot clears held status and leaves the surviving port selectable", async ({ page }) => {
  const { streams, retire } = await aggregateStatus(page);
  const main = page.getByRole("main");
  const pause = main.getByRole("button", { name: "Pause status updates" });
  const resume = main.getByRole("button", { name: "Resume status updates" });

  await openPortConfiguration(page);
  await page.getByRole("button", { name: "Show diagnostics pane", exact: true }).press("Enter");
  await expect.poll(() => streams.length).toBe(2);
  expect(new URL(streams[1].url()).searchParams.getAll("port")).toEqual([port]);
  await expect(diagnosticCpuReading(page)).toHaveText(/18.*%/);
  await pause.press("Space");
  await expect(resume).toBeFocused();
  await expect(diagnosticCpuReading(page)).toHaveText(/18.*%/);

  retire();
  await Promise.all([
    page.waitForResponse(response => {
      const url = new URL(response.url());
      return response.status() === 404 && url.pathname === "/api/v1/status/snapshot/" &&
        url.searchParams.getAll("port").length === 1 && url.searchParams.get("port") === port;
    }),
    main.getByRole("button", { name: "Refresh status" }).press("Space"),
  ]);
  await expect(page).not.toHaveURL(/port=/);
  await openNavigationPage(page, "Home");
  await expect(portCard(page)).toHaveCount(0);
  await expect(homeHeading(page)).toBeFocused();
  await expect(resume).toHaveCount(0);
  await expect(cpuReading(page)).not.toHaveText(/18.*%/);
  await expect(cpuReading(page)).toHaveText(/36.*%/);
  await expect.poll(() => streams.length).toBe(3);
  expect(new URL(streams.at(-1).url()).searchParams.getAll("port")).toEqual([otherPort]);

  const subscriptions = streams.length;
  await openPortConfiguration(page, "70 cm repeater");
  await page.getByRole("button", { name: "Show diagnostics pane", exact: true }).press("Enter");
  await expect(page).toHaveURL(portUrl(otherPort));
  await expect.poll(() => streams.length).toBe(subscriptions + 1);
  expect(new URL(streams.at(-1).url()).searchParams.getAll("port")).toEqual([otherPort]);
  await expect(pause).toBeVisible();
});

test("a deleted port retires after its accepted configuration roster recovers", async ({ page }) => {
  const { streams, retire, failReads, failedReads } = await aggregateStatus(page);
  await openPortConfiguration(page);
  await page.getByRole("button", { name: "Show diagnostics pane", exact: true }).press("Enter");
  await expect.poll(() => streams.length).toBe(2);
  await expect.poll(() => streams.length).toBeGreaterThan(0);

  retire();
  failReads(true);
  sendStatusEvent(streams[1], {
    scope: { port_id: port }, subject: { type: "port", id: port, generation: "12" },
    operation: "remove", kind: "port.removed", data: { id: port, reason: "retired" },
  });
  await expect.poll(failedReads).toBeGreaterThan(0);
  await expect(page).toHaveURL(portUrl());
  failReads(false);

  await expect(page).not.toHaveURL(/port=/);
  await openNavigationPage(page, "Home");
  await expect(portCard(page)).toHaveCount(0);
  await expect(portCard(page, "70 cm repeater")).toBeVisible();
  await expect(cpuReading(page)).toHaveText(/36.*%/);
});

test("a selected port reconnects after a retirement with an unavailable roster", async ({ page }) => {
  const { streams } = await liveStatus(page);
  let rosterAvailable = true;
  await page.route("**" + portCollection, route => route.fulfill({ json: {
    ...(rosterAvailable && { configuration: { members: [port] } }),
    _links: { item: [{ href: portCollection + port + "/" }] },
  } }));
  await page.goto("/?view=diagnostics&port=" + port);
  const live = page.getByText("Live status connected.", { exact: true });
  await expect(live).toBeVisible();

  rosterAvailable = false;
  sendStatusEvent(streams[0], {
    scope: { port_id: port }, subject: { type: "port", id: port },
    operation: "remove", kind: "port.removed", data: {},
  });
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(page).toHaveURL(portUrl());
  rosterAvailable = true;
  await expect.poll(() => streams.length).toBe(2);
  await expect(live).toBeVisible();
  await expect(page).toHaveURL(portUrl());
});

test("a successor keeps its selected port when the previous owner's roster read finishes late", async ({ page }) => {
  const { streams } = await liveStatus(page);
  const live = page.getByText("Live status connected.", { exact: true });
  await page.goto("/?view=diagnostics&port=" + port);
  await expect(live).toBeVisible();

  const checked = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route("**" + portCollection, async route => {
    checked.resolve();
    await release.promise;
    await route.fulfill({ json: { configuration: { members: [] }, _links: { item: [] } } });
  }, { times: 1 });
  const event = { scope: { port_id: port }, subject: { type: "port", id: port } };
  sendStatusEvent(streams[0], { ...event, operation: "remove", kind: "port.removed", data: {} });
  await checked.promise;

  sendStatusEvent(streams[0], {
    ...event, seq: "3", state_cursor: "3", subject: { ...event.subject, generation: "2" },
    operation: "upsert", kind: "port.added", data: { id: port, generation: "2" },
  });
  await expect.poll(() => streams.length).toBe(2);
  await expect(diagnosticCpuReading(page)).toHaveText(/56.*%/);
  const returned = page.waitForResponse(response => new URL(response.url()).pathname === portCollection);
  release.resolve();
  await (await returned).finished();

  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  await expect(page.getByRole("button", { name: "Resume status updates" })).toBeFocused();
  await expect(page).toHaveURL(portUrl());
  await page.getByRole("button", { name: "Resume status updates" }).press("Space");
  await expect(live).toBeVisible();
});

test("a successor snapshot makes an already scheduled roster retry unnecessary", async ({ page }) => {
  const { streams } = await liveStatus(page);
  const live = page.getByText("Live status connected.", { exact: true });
  await page.goto("/?view=diagnostics&port=" + port);
  await expect(live).toBeVisible();
  const now = new Date();
  await page.clock.install({ time: now });
  await page.clock.pauseAt(new Date(now.getTime() + 1_000));
  await page.route("**" + portCollection, route => route.fulfill({
    json: { _links: { item: [{ href: portCollection + port + "/" }] } },
  }), { times: 1 });

  const event = { scope: { port_id: port }, subject: { type: "port", id: port } };
  sendStatusEvent(streams[0], { ...event, operation: "remove", kind: "port.removed", data: {} });
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  sendStatusEvent(streams[0], {
    ...event, seq: "3", state_cursor: "3", subject: { ...event.subject, generation: "2" },
    operation: "upsert", kind: "port.added", data: { id: port, generation: "2" },
  });
  await expect.poll(() => streams.length).toBe(2);
  await expect(live).toBeVisible();
  await page.clock.runFor(1_500);
  sendStatusEvent(streams[1], {
    scope: { site: true }, subject: { type: "resources", id: "site" },
    operation: "upsert", kind: "resources.sampled", data: cpuResources(64),
  });
  await expect(diagnosticCpuReading(page)).toHaveText(/64.*%/);
  expect(streams).toHaveLength(2);
  await expect(page).toHaveURL(portUrl());
});

test("a selected port survives a snapshot 404 while it is still configured", async ({ page }) => {
  const { streams } = await liveStatus(page);
  let missing = true;
  await page.route("**/api/v1/status/snapshot/**", route => missing
    ? route.fulfill({ status: 404, json: { error: "not_found" } })
    : route.fallback());
  await page.goto("/?view=diagnostics&port=" + port);
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(page).toHaveURL(portUrl());
  missing = false;
  await expect.poll(() => streams.length).toBeGreaterThan(0);
  await expect(page).toHaveURL(portUrl());
});

test("leaving Diagnostics cancels the roster check after a selected snapshot is missing", async ({ page }) => {
  const { streams } = await liveStatus(page);
  await page.goto("/?view=diagnostics&port=" + port);
  await expect(page.getByText("Live status connected.", { exact: true })).toBeVisible();
  const requested = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route("**/api/v1/status/snapshot/**", route =>
    new URL(route.request().url()).searchParams.get("topics").split(",").includes("diagnostics")
      ? route.fulfill({ status: 404, json: { error: "not_found" } }) : route.fallback());
  await page.route("**" + portCollection, async route => {
    requested.resolve(route.request());
    await release.promise;
    await route.abort();
  }, { times: 1 });

  try {
    await page.getByRole("button", { name: "Refresh status" }).press("Space");
    const request = await requested.promise;
    const canceled = page.waitForEvent("requestfailed", candidate => candidate === request);
    await openNavigationPage(page, "Home");
    await canceled;
  } finally {
    release.resolve();
  }
  await expect(page).not.toHaveURL(/port=/);
  await expect(portCard(page)).toBeVisible();
  await expect(cpuReading(page)).toHaveText(/56.*%/);
  await expect(page.getByText("That port is unavailable. Showing the site.")).toHaveCount(0);
  expect(streams).toHaveLength(2);
});

test("a missing port status descriptor waits for a valid roster before retiring the port", async ({ page }) => {
  await installFixture(page);
  await page.goto("/");
  await expect(portCard(page)).toBeVisible();
  const descriptor = "/api/v1/status/ports/" + port + "/";
  let descriptorReads = 0;
  await page.route("**" + descriptor, route => {
    descriptorReads++;
    return route.fulfill({ status: 404, json: { error: "not_found" } });
  });
  // Settings can also read this collection. Keep the roster invalid until
  // the status descriptor itself retries, independent of those other reads.
  await page.route("**" + portCollection, route => route.fulfill({ json: {
    configuration: { members: descriptorReads < 2 ? ["not-a-port-id"] : [] }, _links: { item: [] },
  } }));
  const now = new Date();
  await page.clock.install({ time: now });
  await page.clock.pauseAt(new Date(now.getTime() + 1_000));
  const invalidRoster = page.waitForResponse(response =>
    descriptorReads === 1 && new URL(response.url()).pathname === portCollection);
  await openPortConfiguration(page);
  await invalidRoster;
  const removed = page.getByRole("alert").filter({ hasText: "That port is unavailable. Showing the site." });
  expect(descriptorReads).toBe(1);
  await expect(page).toHaveURL(portUrl());
  await expect(removed).toHaveCount(0);

  await expect.poll(async () => {
    await page.clock.runFor(1_500);
    return descriptorReads;
  }).toBe(2);
  await expect(removed).toBeVisible();
  await expect(page).not.toHaveURL(/port=/);
  expect(descriptorReads).toBe(2);
  await openNavigationPage(page, "Home");
  await expect(portCard(page)).toHaveCount(0);
});

for (const pending of ["status descriptor", "configuration roster"]) {
  test(`returning Home cancels a pending port ${pending} read`, async ({ page }) => {
    await installFixture(page);
    await page.goto("/");
    await expect(portCard(page)).toBeVisible();
    const descriptor = "/api/v1/status/ports/" + port + "/";
    const requested = Promise.withResolvers();
    const release = Promise.withResolvers();
    const hold = async route => {
      requested.resolve(route.request());
      await release.promise;
      await route.abort();
    };
    if (pending === "status descriptor") await page.route("**" + descriptor, hold);
    else {
      await page.route("**" + descriptor, route => route.fulfill({ status: 404, json: { error: "not_found" } }));
      await page.route("**" + portCollection, hold);
    }

    try {
      await openPortConfiguration(page);
      const request = await requested.promise;
      const canceled = page.waitForEvent("requestfailed", candidate => candidate === request);
      await expect(page).toHaveURL(portUrl());
      await openNavigationPage(page, "Home");
      await canceled;
    } finally {
      release.resolve();
    }
    await expect(page).not.toHaveURL(/port=/);
    await expect(portCard(page)).toBeVisible();
    await expect(page.getByText("That port is unavailable. Showing the site.")).toHaveCount(0);
  });
}

test("Home recovers if another port is removed during status roster reconciliation", async ({ page }) => {
  let members = [port, otherPort];
  const scopes = [];
  await installFixture(page, {
    resources: {
      [portCollection + otherPort + "/"]: { id: otherPort, configuration: { name: "70 cm repeater" } },
    },
    statusSnapshot: (selection, cut) => {
      cut.status.site.resources = cpuResources(27);
      return cut;
    },
  });
  await page.route("**" + portCollection, route => route.fulfill({ json: {
    configuration: { members },
    _links: { item: members.map(id => ({ href: portCollection + id + "/" })) },
  } }));
  await page.route("**/api/v1/status/snapshot/**", route => {
    const selected = new URL(route.request().url()).searchParams.getAll("port");
    scopes.push(selected);
    if (!selected.length) return route.fallback();
    members = members.slice(1);
    return route.fulfill({ status: 404, json: { error: "not_found" } });
  });

  await page.goto("/");
  await expect(cpuReading(page)).toHaveText(/27.*%/);
  await expect(portCard(page)).toHaveCount(0);
  await expect(portCard(page, "70 cm repeater")).toHaveCount(0);
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(scopes).toEqual([[port, otherPort].sort(), [otherPort], []]);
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
  await expect(portCard(page)).toBeVisible();
  expect(rosterReads).toBe(2);

  await page.getByRole("button", { name: "Refresh status" }).click();
  await expect(cpuReading(page)).toHaveText(/27.*%/);
  expect(snapshotPorts).toEqual([[port], [port], [port]]);
  expect(rosterReads).toBe(3);
});

test("expired authorization clears the paused observations and moves focus to sign-in", async ({ page }) => {
  const { streams } = await liveStatus(page);
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => streams.length).toBeGreaterThan(0);
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  await streams[0].close({ code: 1008, reason: "authorization_expired" });
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeFocused();
  await expect(cpuReading(page).filter({ hasText: /12.*%/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Resume status updates" })).toHaveCount(0);
});

test("authorization expiry preserves focus on persistent navigation", async ({ page }) => {
  const { streams } = await liveStatus(page);
  await page.goto("/");
  await expect.poll(() => streams.length).toBe(1);
  const settings = page.getByRole("banner").getByRole("button", { name: "Controller Settings", exact: true });
  await settings.focus();
  await streams[0].close({ code: 1008, reason: "authorization_expired" });
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await expect(settings).toBeFocused();
});

test("manual status refresh retires paused data when the snapshot session expires", async ({ page }) => {
  const { streams } = await liveStatus(page);
  let expired = false;
  await page.route("**/api/v1/status/snapshot/**", route => expired
    ? route.fulfill({ status: 401, json: { error: "unauthorized" } })
    : route.fallback());
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => streams.length).toBe(1);
  await expect(diagnosticCpuReading(page)).toHaveText(/12.*%/);
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  expired = true;
  await page.getByRole("button", { name: "Refresh status" }).press("Space");
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeFocused();
  await expect(page.getByRole("button", { name: "Resume status updates" })).toHaveCount(0);
  await expect(page.getByRole("table", { name: /Host.*CPU/ })).toHaveCount(0);
  expect(streams).toHaveLength(1);
});

test("a malformed stream frame preserves the last status cut until reconnection", async ({ page }) => {
  const { streams } = await liveStatus(page, source => source === "stream" ? 24 : 12);
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => streams.length).toBe(1);
  await expect(diagnosticCpuReading(page)).toHaveText(/24.*%/);
  streams[0].send("{ incomplete");
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(diagnosticCpuReading(page)).toHaveText(/24.*%/);
  await expect.poll(() => streams.length).toBe(2);
  await expect(page.getByRole("alert").filter({ hasText: "Status feed interrupted" })).toHaveCount(0);
  await expect(diagnosticCpuReading(page)).toHaveText(/24.*%/);
});

test("a conflicting port-removal scope leaves the station status in place until resynchronized", async ({ page }) => {
  const { streams } = await liveStatus(page, source => source === "stream" ? 24 : 12);
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => streams.length).toBe(1);
  await expect(diagnosticCpuReading(page)).toHaveText(/24.*%/);
  sendStatusEvent(streams[0], {
    scope: { site: true, port_id: port }, subject: { type: "port", id: port, generation: "1" },
    kind: "port.removed", operation: "remove", data: {},
  });
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(diagnosticCpuReading(page)).toHaveText(/24.*%/);
  await expect.poll(() => streams.length).toBe(2);
  await expect(page.getByRole("alert").filter({ hasText: "Status feed interrupted" })).toHaveCount(0);
  await expect(diagnosticCpuReading(page)).toHaveText(/24.*%/);
  await expect(page).toHaveURL(portUrl(port));
});

test("an HTTPS console subscribes to the status stream with secure WebSocket", async ({ page, baseURL }) => {
  const origin = "https://console.fixture.test";
  await page.route(origin + "/**", async route => {
    const url = new URL(route.request().url());
    const response = await route.fetch({ url: new URL(url.pathname + url.search, baseURL).href });
    await route.fulfill({ response });
  });
  const { streams } = await liveStatus(page);
  await page.goto(origin + "/?view=diagnostics&port=" + port);
  await expect(page.getByText("Live status connected.", { exact: true })).toBeVisible();
  expect(streams).toHaveLength(1);
  const feed = new URL(streams[0].url());
  expect(feed.origin).toBe("wss://console.fixture.test");
  expect(feed.pathname).toBe(streamHref);
  await expect(diagnosticCpuReading(page)).toHaveText(/12.*%/);
});

test("a non-expiry policy close preserves the session and the frozen stale readings", async ({ page }) => {
  const { streams } = await liveStatus(page);
  await page.goto("/?view=diagnostics&port=" + port);
  await expect(diagnosticCpuReading(page)).toHaveText(/12.*%/);
  await expect.poll(() => streams.length).toBe(1);
  const now = new Date();
  await page.clock.install({ time: now });
  await page.clock.pauseAt(new Date(now.getTime() + 1_000));
  await streams[0].close({ code: 1008, reason: "subscription_changed" });
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  const resume = page.getByRole("button", { name: "Resume status updates" });
  await expect(resume).toBeFocused();
  await page.clock.runFor(1_500);
  await expect.poll(() => streams.length).toBe(2);
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toHaveCount(0);
  await expect(diagnosticCpuReading(page)).toHaveText(/12.*%/);

  await resume.press("Space");
  await expect(diagnosticCpuReading(page)).toHaveText(/56.*%/);
  await expect(page).toHaveURL(portUrl());
});

test("a scoped status denial leaves authorized console navigation available", async ({ page }) => {
  await installFixture(page);
  await page.route("**/api/v1/status/snapshot/**", (route) =>
    route.fulfill({ status: 403, json: { error: "forbidden" } }));
  await page.goto("/");
  await expect(page.getByRole("alert")).toContainText("Access to this status view was denied");
  await portCard(page).getByLabel(/^Actions for .*2 m repeater/).click();
  await expect(portCard(page).getByRole("menuitem", { name: /^Settings for .*2 m repeater/ })).toBeEnabled();
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toHaveCount(0);
});

test("narrow Home presents current resources as a named table and omits controller health", async ({ page }) => {
  await installFixture(page, {
    statusSnapshot: (selection, cut) => {
      if (selection.site) cut.status.site.resources = cpuResources(27);
      return cut;
    },
  });
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/");
  const table = page.getByRole("table", { name: "Site resources", exact: true });
  await expect(table.getByRole("rowheader", { name: "CPU usage" })).toHaveAttribute("scope", "row");
  await expect(cpuReading(page)).toHaveText(/27.*%/);
  await expect(page.getByRole("table", { name: "Controller health" })).toHaveCount(0);
  const spoken = await table.evaluate(async element => {
    const { readStructure } = await import("/test/browser/reader.js");
    return readStructure(element);
  });
  expect(spoken.join("\n")).toMatch(/Site resources.*row\s*header, CPU usage.*27.*%/is);
});

test("Home presents measured network units and marks unavailable interface readings", async ({ page }) => {
  let available = true;
  await installFixture(page, {
    statusSnapshot: (selection, cut) => {
      if (selection.site) cut.status.site.resources = {
        cpu: { host: { percent: available ? 0 : 101, quality: "valid" } },
        memory: { host: { available_bytes: available ? "1024" : "4096", total_bytes: "2048", quality: "valid" } },
        network: { interfaces: { lan0: {
          name: "lan0", rx_bps: "1250000000", tx_bps: "2400000",
          quality: available ? "valid" : "unavailable",
        } } },
      };
      return cut;
    },
  });
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/");
  const table = page.getByRole("table", { name: "Site resources", exact: true });
  const reading = (name) => table.getByRole("row").filter({
    has: page.getByRole("rowheader", { name, exact: true }),
  }).getByRole("cell");
  await expect(reading("CPU usage")).toHaveText(/0.*%/);
  await expect(reading("Memory usage")).toHaveText(/50.*%/);
  await expect(reading(/lan0.* receive bandwidth/)).toHaveText(/1\.25.*Gbps/);
  await expect(reading(/lan0.* transmit bandwidth/)).toHaveText(/2\.4.*Mbps/);

  available = false;
  await page.getByRole("button", { name: "Refresh status" }).press("Space");
  await expect(table.getByRole("cell")).toHaveText(Array(4).fill("Unavailable"));
  await expect(reading(/lan0.* receive bandwidth/)).toHaveText("Unavailable");
  await expect(reading(/lan0.* transmit bandwidth/)).toHaveText("Unavailable");
  await page.setViewportSize({ width: 1400, height: 800 });
  await expect(table.getByRole("columnheader", { name: /lan0.* receive bandwidth/ })).toBeVisible();
  await expect(table.getByRole("cell")).toHaveText(Array(4).fill("Unavailable"));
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
  await page.getByRole("button", { name: "Unnamed port", exact: true }).click();
  await expect(page.getByRole("region", { name: /Unnamed port.*front panel/i })).toBeVisible();
  await expect(page.getByRole("main")).not.toContainText(port);
  await openPortConfiguration(page, "Unnamed port");
  await expect(page.getByRole("heading", { name: /Unnamed port.*radio/i })).toBeVisible();
  await expect(page.getByRole("table", { name: "Controller health" })).toHaveCount(0);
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
  await expect(page.getByRole("table", { name: "Unnamed link", exact: true })).toBeVisible();
  await expect(page.getByRole("option", { name: /Audio path.*Device input/ })).toBeAttached();
  const main = page.getByRole("main");
  await expect(main.getByRole("table", { name: /receiver quality|calibrated rssi/i })).toHaveCount(0);
  await expect(main).not.toContainText(/fixture-rf-input|calibrated_rssi/);
  await expect(main).not.toContainText(binding);
  await expect(main).not.toContainText(port);
});


test("diagnostics names registrations from port accounts and recovers account labels after refresh", async ({ page }) => {
  const portHref = "/api/v1/configuration/ports/" + port + "/";
  const allstarlink = portHref + "protocols/allstarlink/";
  const echolink = portHref + "protocols/echolink/";
  const phonepatch = portHref + "protocols/phone-patch/";
  const ids = {
    asl: "4e79627d-8ca5-4be1-a582-601ef842a658",
    echoPrimary: "78902d7d-e82b-4531-bbb0-a13d0d9c3ce4",
    echoSecondary: "557655e6-a744-4e70-86bd-2362727d20f8",
    echoIdentity: "144186e9-b4bf-471f-b655-53ce26b7995c",
    phone: "e89c1785-2a3c-4b9a-bf67-1a33205f660f",
  };
  const memberHref = (id) => echolink + id + "/";
  const registration = { state: "registered", generation: 1, registered: true };
  await installFixture(page, {
    resources: {
      [portHref]: { id: port, key: "two-meters", configuration: { name: "2 m repeater" }, _links: {
        "rpt:status": { href: "/api/v1/status/ports/" + port + "/" },
        "rpt:allstarlink": { href: allstarlink }, "rpt:echolink": { href: echolink },
        "rpt:phone-patch": { href: phonepatch },
      } },
      [allstarlink]: { configuration: { members: [ids.asl] } },
      [phonepatch]: { configuration: { members: [ids.phone] } },
      [echolink]: { configuration: { members: [ids.echoPrimary, ids.echoSecondary, ids.echoIdentity] }, _links: {
        item: [ids.echoSecondary, ids.echoPrimary, ids.echoIdentity].map(id => ({ href: memberHref(id) })),
      } },
      [memberHref(ids.echoPrimary)]: { id: ids.echoPrimary, configuration: { name: "County dispatch" } },
      [memberHref(ids.echoIdentity)]: { id: ids.echoIdentity, key: "Club relay" },
      [memberHref(ids.echoSecondary)]: { id: ids.echoSecondary, configuration: { name: "Account " + ids.echoSecondary, callsign: "W1EX-R" } },
    },
    statusSnapshot: (selection, snapshot) => {
      if (selection.ports.includes(port)) Object.assign(snapshot.status.ports[port], {
        link_registrations: { registrations: {
          [ids.echoSecondary]: { state: "unavailable", registered: false },
          [ids.asl]: registration, [ids.echoPrimary]: registration, [ids.echoIdentity]: registration,
        } },
        phone_patch: { registrations: {} },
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

  await page.goto("/?view=diagnostics&port=" + port);
  await expect(page.getByRole("heading", { name: "Diagnostics", exact: true, level: 1 })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Account registrations" })).toBeVisible();
  await expect(page.getByRole("table", { name: "Link service registration", exact: true })).toHaveCount(0);
  for (const service of [/EchoLink.*County dispatch/, /EchoLink.*Club relay/, "EchoLink", "Phone patch"]) {
    const observed = page.getByRole("table", { name: service, exact: typeof service === "string" });
    await expect(observed.getByRole("columnheader")).toHaveText(["Registration detail", "Value"]);
    await expect(observed.getByRole("rowheader", { name: "Registered", exact: true })).toBeVisible();
  }
  const failed = page.getByRole("table", { name: "EchoLink", exact: true });
  await expect(failed.getByRole("cell", { name: "Not registered", exact: true })).toBeVisible();
  await expect(failed.getByRole("rowheader", { name: "Reason", exact: true })).toBeVisible();
  const missing = page.getByRole("table", { name: "Phone patch", exact: true });
  await expect(missing.getByRole("row").filter({ has: page.getByRole("rowheader", { name: "Registered", exact: true }) })
    .getByRole("cell", { name: "Unavailable", exact: true })).toBeVisible();

  metadataUnavailable = false;
  await page.getByRole("button", { name: "Refresh status" }).press("Space");
  await expect(page.getByText("Status snapshot refreshed.", { exact: true })).toBeVisible();
  await expect(page.getByRole("table", { name: "AllStarLink", exact: true })).toBeVisible();
  await expect(page.getByRole("table", { name: /EchoLink.*W1EX-R/ })
    .getByRole("rowheader", { name: "Registered", exact: true })).toBeVisible();
  await expect(page.getByRole("table", { name: "EchoLink", exact: true })).toHaveCount(0);

  const pending = Promise.withResolvers();
  const release = Promise.withResolvers();
  const settled = Promise.withResolvers();
  let reads = 0;
  await page.route("**" + memberHref(ids.echoPrimary), async (route) => {
    if (++reads === 1) {
      pending.resolve();
      await release.promise;
      try {
        await route.fulfill({ json: { id: ids.echoPrimary, configuration: { name: "Superseded dispatch" } } });
      } finally {
        settled.resolve();
      }
      return;
    }
    await route.fulfill({ json: { id: ids.echoPrimary, configuration: { name: "New dispatch" } } });
  });
  const refresh = page.getByRole("button", { name: "Refresh status" });
  try {
    await refresh.press("Space");
    await pending.promise;
    await expect(refresh).toBeEnabled();
    await refresh.press("Space");
    await expect(page.getByRole("table", { name: /EchoLink.*New dispatch/ })).toBeVisible();
  } finally {
    release.resolve();
  }
  await settled.promise;
  await expect(page.getByRole("table", { name: /EchoLink.*New dispatch/ })).toBeVisible();
  await expect(page.getByRole("table", { name: /EchoLink.*Superseded dispatch/ })).toHaveCount(0);
  for (const id of Object.values(ids)) await expect(page.getByRole("main")).not.toContainText(id);
});

test("denying a manual status refresh clears paused values without changing the selected port", async ({ page }) => {
  const { streams, revise } = await liveStatus(page);
  let denied = false;
  await page.route("**/api/v1/status/snapshot/**", route => denied
    ? route.fulfill({ status: 403, json: { error: "forbidden" } })
    : route.fallback());
  await page.goto("/?view=diagnostics&port=" + port);
  await expect.poll(() => streams.length).toBeGreaterThan(0);
  const before = diagnosticCpuReading(page).filter({ hasText: /12.*%/ });
  await expect(before).toBeVisible();
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
  await expect(page.getByRole("button", { name: "Resume status updates" })).toBeFocused();

  denied = true;
  const refresh = page.getByRole("button", { name: "Refresh status" });
  await refresh.press("Space");
  await expect(page.getByRole("alert")).toContainText("Access to this status view was denied");
  await expect(before).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Resume status updates" })).toHaveCount(0);
  await expect(page).toHaveURL(portUrl());
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toHaveCount(0);

  denied = false;
  revise(48);
  await refresh.press("Space");
  await expect.poll(() => streams.length).toBe(2);
  await expect(diagnosticCpuReading(page).filter({ hasText: /56.*%/ })).toBeVisible();
  await expect(page.getByRole("alert").filter({ hasText: "Access to this status view was denied" })).toHaveCount(0);
  await expect(before).toHaveCount(0);
  await expect(page).toHaveURL(portUrl());
});

test("site Diagnostics distinguishes an unknown alarm condition from a healthy latched alarm", async ({ page }) => {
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
  await page.goto("/?view=diagnostics");
  const alarm = page.getByRole("table", { name: "Unnamed equipment", exact: true });
  const refresh = page.getByRole("button", { name: "Refresh status" });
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

test("Diagnostics keeps same-key site and port sensor readings under their own table captions", async ({ page }) => {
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
  await page.goto("/?view=diagnostics&port=" + port);
  await expect(value(override)).toHaveText("10");
  await expect(site).toHaveCount(0);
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
  await expect(site).toHaveCount(0);
  await expect(refresh).toBeFocused();
  await expect(main).not.toContainText(siteSensor);
  await expect(main).not.toContainText(portSensor);
});

test("a replacement port restores its unchanged equipment from a complete status cut", async ({ page }) => {
  const alarmId = "9bcc48db-e0db-4e21-8e39-b1474ae1602e";
  let generation = "12";
  let cut;
  let holdRoster = false;
  const streams = [];
  const checkingRoster = Promise.withResolvers();
  const releaseRoster = Promise.withResolvers();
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
  await page.route("**" + portCollection, async route => {
    if (!holdRoster) return route.fallback();
    holdRoster = false;
    checkingRoster.resolve();
    await releaseRoster.promise;
    return route.fulfill({ headers: { ETag: '"old-roster"' },
      json: { configuration: { members: [] }, _links: { item: [] } } });
  });

  await page.goto("/?view=diagnostics&port=" + port);
  const main = page.getByRole("main");
  const alarm = main.getByRole("table", { name: "Cabinet alarm", exact: true });
  const active = alarm.getByRole("row", { name: "Active Yes", exact: true });
  await expect(active).toBeVisible();
  await expect(main.getByText("Live status connected.", { exact: true })).toBeVisible();
  const pause = main.getByRole("button", { name: "Pause status updates" });
  await pause.focus();
  holdRoster = true;
  try {
    sendStatusEvent(streams[0], {
      scope: { port_id: port }, subject: { type: "port", id: port, generation },
      operation: "remove", kind: "port.removed", data: { id: port, reason: "retired" },
    });
    await expect(alarm).toHaveCount(0);
    await checkingRoster.promise;
    generation = "13";
    sendStatusEvent(streams[0], {
      seq: "3", state_cursor: "3", scope: { port_id: port }, subject: { type: "port", id: port, generation },
      operation: "upsert", kind: "port.added", data: { id: port, key: "two-meters", generation, state: "active" },
    });
    // The native publisher sends no equipment.changed for an unchanged alarm.
    await expect(active).toBeVisible();
    await expect.poll(() => streams.length).toBe(2);
    const oldRoster = page.waitForResponse(response => response.headers().etag === '"old-roster"');
    releaseRoster.resolve();
    await (await oldRoster).finished();
  } finally {
    releaseRoster.resolve();
  }
  sendStatusEvent(streams[1], {
    state_cursor: "4", scope: { port_id: port }, subject: { type: "equipment", id: alarmId },
    operation: "upsert", kind: "equipment.changed",
    data: { key: "Cabinet alarm", active: false, acknowledged: false, unsafe: false, reset_ready: false },
  });
  await expect(alarm.getByRole("row", { name: "Active No", exact: true })).toBeVisible();
  await expect(main.getByText("Live status connected.", { exact: true })).toBeVisible();
  await expect(pause).toBeFocused();
  await expect(page).toHaveURL(portUrl());
});

test("compact site status discovers a newly added port and reads its complete status", async ({ page }) => {
  const status = "/api/v1/status/";
  const streams = [];
  const selections = [];
  let added = false;
  let rosterReadsAfterAdd = 0;
  let cut;
  await installFixture(page, {
    resources: {
      [status]: { _links: { "rpt:status-all-ports": { href: status + "snapshot/?all_ports=true" } } },
    },
    statusSnapshot: (selection, snapshot) => {
      selections.push(selection);
      snapshot.status = { site: { ...snapshot.status.site, resources: cpuResources(added ? 38 : 24) } };
      if (added) snapshot.status.ports = { [port]: { identity: { id: port, generation: "1" },
        radio_signals: { physical_transmit: { quality: "valid", physical_ptt: false } } } };
      snapshot._links["rpt:status-stream"] = { href: streamHref };
      snapshot.state_cursor = added ? "2" : "1";
      cut = snapshot;
      return snapshot;
    },
  });
  await page.route("**" + portCollection, route => {
    if (added && ++rosterReadsAfterAdd === 1) {
      return route.fulfill({ status: 503, json: { error: "unavailable" } });
    }
    return route.fulfill({ json: {
      configuration: { members: added ? [port] : [] },
      _links: { item: added ? [{ href: portCollection + port + "/" }] : [] },
    } });
  });
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    streams.push(socket);
    socket.send(JSON.stringify({ boot_id: cut.boot_id, type: "snapshot", seq: "1", data: cut }));
  });
  await page.goto("/");
  await expect(cpuReading(page)).toHaveText(/24.*%/);
  await expect(portCard(page)).toHaveCount(0);
  await expect.poll(() => streams.length).toBe(1);

  added = true;
  sendStatusEvent(streams[0], {
    scope: { port_id: port }, subject: { type: "port", id: port, generation: "1" },
    operation: "upsert", kind: "port.added", data: { id: port, generation: "1", state: "active" },
  });
  await expect(portCard(page)).toBeVisible();
  expect(rosterReadsAfterAdd).toBe(2);
  await expect(cpuReading(page)).toHaveText(/38.*%/);
  await expect.poll(() => streams.length).toBe(2);
  await portCard(page).getByRole("button", { name: "2 m repeater", exact: true }).press("Enter");
  await expect(portCard(page).getByRole("row", { name: "PTT Off", exact: true })).toBeVisible();
  expect(selections).toHaveLength(2);
  for (const selection of selections) expect(selection).toMatchObject({ all_ports: true, ports: [] });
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
  const refresh = main.getByRole("button", { name: "Refresh status" });
  const resume = main.getByRole("button", { name: "Resume status updates" });
  await expect(cpuReading(page)).toHaveText(/61.*%/);
  await expect(portCard(page)).toHaveCount(0);
  await main.getByRole("button", { name: "Pause status updates" }).press("Space");

  members = [port];
  snapshotCpu = 42;
  await refresh.press("Space");
  await expect(portCard(page)).toBeVisible();
  await expect(page).not.toHaveURL(/port=/);
  await expect(portCard(page).getByRole("button", { name: "2 m repeater", exact: true }))
    .toHaveAttribute("aria-expanded", "false");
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

test("Home refreshes its paused status when the configured-port roster is temporarily unavailable", async ({ page }) => {
  const { streams, revise } = await liveStatus(page);
  await page.goto("/");
  await expect.poll(() => streams.length).toBe(1);
  await expect(cpuReading(page)).toHaveText(/12.*%/);
  await expect(portCard(page)).toBeVisible();
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");

  await page.route("**" + portCollection, route => route.fulfill({
    status: 503, json: { error: "unavailable" },
  }));
  revise(43);
  await page.getByRole("button", { name: "Refresh status" }).press("Space");
  await expect(page.getByText("Status snapshot refreshed.", { exact: true })).toBeVisible();
  await expect(cpuReading(page)).toHaveText(/43.*%/);
  await expect(portCard(page)).toBeVisible();
  await expect.poll(() => streams.length).toBe(2);

  await page.getByRole("button", { name: "Resume status updates" }).press("Space");
  await expect(cpuReading(page)).toHaveText(/56.*%/);
  await expect(portCard(page)).toBeVisible();
});
