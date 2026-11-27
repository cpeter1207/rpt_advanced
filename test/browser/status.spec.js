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
