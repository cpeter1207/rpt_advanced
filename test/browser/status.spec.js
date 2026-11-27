import { expect, test } from "@playwright/test";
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
