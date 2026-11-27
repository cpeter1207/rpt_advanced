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

test("radio freezes and reads a complete meter set and reconnects after a stream gap", async ({ page }) => {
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
          site: false, ports: [port], topics: url.searchParams.get("topics").split(","),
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
  await page.goto("/?view=radio&port=" + port);
  const peak = page.getByRole("meter");
  await expect(peak).toHaveAttribute("value", "-20");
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
  const captured = await meterAnnouncements.textContent();
  await freeze.press("Space");
  await expect(peak).toHaveAttribute("value", "-10");
  await expect(meterAnnouncements).toHaveText(captured);
  await expect(freeze).toBeFocused();

  streams[0].send(JSON.stringify({
    boot_id: "test-boot", type: "meters", seq: "4", data: [measurement(-3, "1300")],
  }));
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(peak).toHaveAttribute("value", "-10");
  await expect.poll(() => streams.length).toBe(2);
  await expect(peak).toHaveAttribute("value", "-20");
  await expect(page.getByText("Live status connected.")).toBeVisible();
});

async function liveStatus(page) {
  const streams = [];
  let snapshot;
  let revision = "initial-status";
  await page.routeWebSocket("**" + streamHref + "**", (socket) => {
    streams.push(socket);
    socket.send(JSON.stringify({
      boot_id: "test-boot", type: "snapshot", seq: "1",
      data: { ...snapshot, status: { ...snapshot.status, site: {
        identity: { active_revision: streams.length === 1 ? revision : "new-stream-status" },
      } } },
    }));
  });
  await installFixture(page, {
    resources: {
      ["/api/v1/status/ports/" + port + "/"]: { _links: { "rpt:status-snapshot": { href: "/api/v1/status/snapshot/" } } },
    },
    statusSnapshot: (_, cut) => {
      snapshot = { ...cut, status: { ...cut.status, site: { identity: { active_revision: revision } } },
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

test("the live feed retires a selected port while its observations are paused", async ({ page }) => {
  const { streams } = await liveStatus(page);
  await page.goto("/?port=" + port);
  await expect(page.getByText("Live status connected.")).toBeVisible();
  await page.getByRole("button", { name: "Pause status updates" }).press("Space");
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
          site: { identity: { active_revision: retired ? "after-retirement" : "before-retirement" } },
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
    return route.fulfill({ json: { _links: { item: ids.map((id) => ({ href: portCollection + id + "/" })) } } });
  });
  await page.route("**/api/v1/status/snapshot/**", (route) => {
    const selection = new URL(route.request().url()).searchParams;
    return retired && selection.getAll("port").includes(port)
      ? route.fulfill({ status: 404, json: { error: "not_found" } })
      : route.fallback();
  });
  await page.goto("/");
  await expect(page.getByText("Live status connected.")).toBeVisible();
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
  await expect(page.getByText("after-retirement", { exact: true })).toBeVisible();
  await expect(page.getByText("Live status connected.")).toBeVisible();
});

test("site Overview recovers a missed retirement through the advertised port collection", async ({ page }) => {
  const { streams, retire, failReads, failedReads } = await aggregateStatus(page);
  retire();
  failReads(true);
  await streams[0].close({ code: 1001 });
  await expect.poll(failedReads).toBe(1);
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted");
  await expect(page.getByText("before-retirement", { exact: true })).toBeVisible();

  failReads(false);
  await page.getByRole("button", { name: "Refresh status" }).click();
  const scope = page.getByRole("combobox", { name: "Site or port" });
  await expect(scope.locator("option", { hasText: "2 m repeater" })).toHaveCount(0);
  await expect(scope.locator("option", { hasText: "70 cm repeater" })).toHaveCount(1);
  await expect(page.getByText("after-retirement", { exact: true })).toBeVisible();
  await expect(page.getByText("Live status connected.")).toBeVisible();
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
  await expect(page.getByText("Live status connected.")).toBeVisible();
  const radio = page.getByRole("link", { name: "Radio", exact: true });
  await radio.focus();
  await streams[0].close({ code: 1008, reason: "authorization_expired" });
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeVisible();
  await expect(radio).toBeFocused();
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

test("diagnostics shows scoped system, equipment, peer and call observations", async ({ page }) => {
  await installFixture(page, {
    statusSnapshot: (selection, snapshot) => {
      if (!selection.site || !selection.ports.includes(port)) return snapshot;
      snapshot.status.site.resources = {
        cpu: { online_count: 4, host: { percent: 11.5, quality: "valid" } },
        memory: { process: { resident_bytes: 32000000, quality: "valid" } },
        network: { quality: "valid", interfaces: { radio0: {
          rx_bps: 64000, tx_bps: 48000, window_ms: 1000, quality: "valid",
        } } },
      };
      snapshot.status.ports[port].equipment = { alarm: { name: "Cabinet temperature", active: true } };
      snapshot.status.ports[port].links = { link: { type: "allstarlink", node: "506315", state: "connected" } };
      snapshot.status.ports[port].phone_patch = { calls: { call: { call_id: "Fixture phone call", attached: true } } };
      return snapshot;
    },
  });
  await page.goto("/?view=diagnostics&port=" + port);
  await expect(page.getByRole("heading", { name: "Site resources" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "radio0" })).toBeVisible();
  await expect(page.getByText("Received bandwidth (bit/s)", { exact: true })).toBeVisible();
  await expect(page.getByText("Transmitted bandwidth (bit/s)", { exact: true })).toBeVisible();
  await expect(page.getByText("64,000", { exact: true })).toBeVisible();
  await expect(page.getByText("48,000", { exact: true })).toBeVisible();
  await expect(page.getByText("Cabinet temperature", { exact: true })).toBeVisible();
  await expect(page.getByText(/506315/)).toBeVisible();
  await expect(page.getByText("Fixture phone call", { exact: true })).toBeVisible();
});
