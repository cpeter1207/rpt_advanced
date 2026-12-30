import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "./runner.js";
import { installFixture, openNavigationPage, openPortConfiguration, port } from "./fixture.js";
import { installRadio } from "./radio-fixture.js";

function addFrontPanelStatus(selection, snapshot, selected = port) {
  if (!selection.ports.includes(selected)) return snapshot;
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
    { chain_id, stage_id, signal: "mono", port_id: selected, graph_generation: "1",
      measurement_epoch: "1", monotonic_ms: "10", freshness_ms: 60000, quality: "valid",
      signal_state: "present", rms_dbfs, peak_hold_dbfs },
  ]));
  Object.assign(snapshot.status.ports[selected], {
    graphs, meters,
    radio: { receiver_signaling: { carrier_detected: true, ctcss_decode_index: 0, dcs_valid: false } },
    radio_signals: {
      source: { quality: "valid", vad: { mode: "continuous", speech: true } },
      physical_transmit: { quality: "valid", physical_ptt: true },
      transmit: { quality: "valid", transmit_key_requested: true, ctcss_encoded: null, ctcss_requested: true },
    },
  });
  return snapshot;
}


test("Home puts each idle port name and its Actions popup on one line", async ({ page }) => {
  await installFixture(page);
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/");
  const card = page.getByRole("group", { name: "2 m repeater", exact: true });
  const name = card.getByRole("button", { name: "2 m repeater", exact: true });
  const actions = card.getByRole("button", { name: /^Actions for .*2 m repeater/ });
  const panel = page.getByRole("region", { name: /2 m repeater.*front panel/i });
  await expect(name).toHaveAttribute("aria-expanded", "false");
  await expect(panel).toHaveCount(0);
  await expect(actions).toHaveAccessibleName(/^Actions for .*2 m repeater/);
  await expect(actions.locator('svg.control-icon[aria-hidden="true"][focusable="false"]')).toHaveCount(1);
  const [left, right] = await Promise.all([name.boundingBox(), actions.boundingBox()]);
  expect(right.y + right.height).toBeGreaterThan(left.y);
  expect(right.y).toBeLessThan(left.y + left.height);
  expect(right.x).toBeGreaterThanOrEqual(left.x + left.width);
  const labels = [/^Connect to .*2 m repeater/, /^Settings for .*2 m repeater/, /^Remove .*2 m repeater/];
  const controls = labels.map(label => card.getByRole("button", { name: label }));
  const popupItems = labels.map(label => card.getByRole("menuitem", { name: label }));
  for (const button of controls) await expect(button).toHaveCount(0);
  await actions.press("Enter");
  for (const item of popupItems) await expect(item).toBeVisible();
  await expect(popupItems[0]).toBeFocused();
  for (const horizontal of ["ArrowLeft", "ArrowRight"]) {
    await page.keyboard.press(horizontal);
    await expect(popupItems[0]).toBeFocused();
  }
  await page.keyboard.press("ArrowDown");
  await expect(popupItems[1]).toBeFocused();
  await page.keyboard.press("End");
  await expect(popupItems[2]).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(actions).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(popupItems[2]).toBeFocused();
  await page.keyboard.press("Home");
  await expect(popupItems[0]).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(actions).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(actions).toHaveAttribute("aria-expanded", "false");
  await actions.press("ArrowDown");
  await expect(popupItems[0]).toBeFocused();
  await popupItems[0].press("Escape");
  await expect(actions).toBeFocused();
  await expect(popupItems[0]).toHaveCount(0);
  await actions.press("ArrowDown");
  await expect(popupItems[0]).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(actions).toHaveAttribute("aria-expanded", "false");
  await actions.press("ArrowDown");
  await page.keyboard.press("ArrowUp");
  await expect(actions).toBeFocused();
  await page.keyboard.press("Shift+Tab");
  await expect(actions).toHaveAttribute("aria-expanded", "false");
  await expect(name).toBeFocused();
  await actions.click();
  await expect(actions).toHaveAttribute("aria-expanded", "true");
  await actions.click();
  await expect(actions).toHaveAttribute("aria-expanded", "false");
  await expect(actions).toBeFocused();
  await actions.click();
  await expect(actions).toHaveAttribute("aria-expanded", "true");
  await page.getByRole("heading", { name: "River County Radio", exact: true }).click();
  await expect(actions).toHaveAttribute("aria-expanded", "false");
  await name.press("Enter");
  await expect(name).toHaveAttribute("aria-expanded", "true");
  await expect(panel).toBeVisible();
  await expect(actions).toHaveCount(0);
  for (const button of controls) await expect(button).toBeVisible();
  for (const button of controls) await expect(button.locator('svg.control-icon[aria-hidden="true"]')).toHaveCount(1);
  const [face, connect, settings] = await Promise.all([
    panel.boundingBox(), controls[0].boundingBox(), controls[1].boundingBox(),
  ]);
  expect(connect.x).toBeGreaterThanOrEqual(face.x + face.width);
  expect(connect.y).toBeLessThan(face.y + face.height);
  expect(connect.width).toBeCloseTo(settings.width, 0);
  await expect(controls[1]).not.toHaveAttribute("aria-haspopup", "menu");
  const target = await name.getAttribute("aria-controls");
  expect(await panel.evaluate((element, id) => document.getElementById(id)?.contains(element), target)).toBe(true);
  await name.press("Space");
  await expect(name).toHaveAttribute("aria-expanded", "false");
  await expect(name).toBeFocused();
  await expect(panel).toHaveCount(0);

  await page.setViewportSize({ width: 360, height: 800 });
  await name.press("Enter");
  await expect(controls[0]).toBeVisible();
  const [narrowFace, narrowAction] = await Promise.all([panel.boundingBox(), controls[0].boundingBox()]);
  expect(narrowAction.y).toBeGreaterThanOrEqual(narrowFace.y + narrowFace.height);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(360);
});

test("the connected Home port stays expanded and follows the site's live and paused meters", async ({ page }) => {
  const second = "d74a271e-a87c-4218-8c90-f23c39451ab5";
  const collection = "/api/v1/configuration/ports/";
  const streamPath = "/api/v1/status/site-panel-stream/";
  let socket;
  let siteCut;
  await installRadio(page, { statusSnapshot: (selection, cut) => {
    addFrontPanelStatus(selection, cut);
    if (selection.ports.includes(second)) {
      siteCut = cut;
      cut._links["rpt:status-stream"] = { href: streamPath };
    }
    return cut;
  } });
  await page.route("**" + collection, route => route.fulfill({ json: { _links: {
    item: [port, second].map(id => ({ href: collection + id + "/" })),
  } } }));
  await page.route("**" + collection + second + "/", route => route.fulfill({ json: {
    id: second, configuration: { name: "70 cm repeater" }, _links: {},
  } }));
  await page.routeWebSocket("**" + streamPath + "**", reader => {
    socket = reader;
    reader.send(JSON.stringify({ boot_id: siteCut.boot_id, type: "snapshot", seq: "1", data: siteCut }));
  });
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/");
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable");
  const main = page.getByRole("main");
  const card = main.getByRole("group", { name: "2 m repeater", exact: true });
  const name = card.getByRole("button", { name: "2 m repeater", exact: true });
  const panel = main.getByRole("region", { name: /2 m repeater.*front panel/i });
  await expect(name).toHaveAttribute("aria-expanded", "false");
  await card.getByLabel(/^Actions for .*2 m repeater/).press("Enter");
  await card.getByRole("menuitem", { name: /^Connect to .*2 m repeater/ }).press("Enter");
  const disconnect = card.getByRole("button", { name: /^Disconnect from .*2 m repeater/ });
  await expect(name).toBeDisabled();
  await expect(name).toHaveAttribute("aria-expanded", "true");
  await expect(disconnect).toBeFocused();
  const otherCard = main.getByRole("group", { name: "70 cm repeater", exact: true });
  const otherName = otherCard.getByRole("button", { name: "70 cm repeater", exact: true });
  await expect(otherName).toHaveAttribute("aria-expanded", "false");
  const otherActions = otherCard.getByRole("button", { name: /^Actions for .*70 cm repeater/ });
  const otherConnect = otherCard.getByRole("menuitem", { name: /^Connect to .*70 cm repeater/ });
  await otherActions.press("ArrowDown");
  await expect(otherConnect).toBeFocused();
  await expect(otherConnect).toBeDisabled();
  await page.keyboard.press("Enter");
  await expect(otherConnect).toBeFocused();
  await expect(otherName).toHaveAttribute("aria-expanded", "false");
  await expect(disconnect).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(otherActions).toBeFocused();
  await expect(panel).toBeVisible();
  await expect.poll(() => Boolean(socket)).toBe(true);
  const level = value => panel.getByRole("cell", { name: new RegExp(value + ".*dBFS") });
  const reading = siteCut.status.ports[port].meters["local_rx:station_input:mono"];
  const send = (seq, rms) => socket.send(JSON.stringify({ boot_id: siteCut.boot_id, type: "meters", seq: String(seq),
    data: [{ ...reading, rms_dbfs: rms, monotonic_ms: String(100 * seq) }] }));
  send(2, -37);
  await expect(level(-37)).toBeVisible();
  await main.getByRole("button", { name: "Pause status updates" }).click();
  send(3, -23);
  await expect(level(-37)).toBeVisible();
  await main.getByRole("button", { name: "Resume status updates" }).click();
  await expect(level(-23)).toBeVisible();
  await disconnect.click();
  await expect(name).toBeEnabled();
  await expect(name).toHaveAttribute("aria-expanded", "true");
  await expect(panel).toBeVisible();
  await name.press("Enter");
  await expect(name).toBeFocused();
  await expect(name).toHaveAttribute("aria-expanded", "false");
  await expect(panel).toHaveCount(0);

  const actions = card.getByRole("button", { name: /^Actions for .*2 m repeater/ });
  await actions.press("ArrowDown");
  await page.keyboard.press("ArrowUp");
  await expect(actions).toBeFocused();
  // Assistive technology can invoke a menu item without moving DOM focus.
  await card.getByRole("menuitem", { name: /^Connect to .*2 m repeater/ }).evaluate(button => button.click());
  await expect(disconnect).toBeVisible();
  await expect(disconnect).not.toBeFocused();
});

test("site Overview shows all named front panels and compact host readings", async ({ page }) => {
  const second = "d74a271e-a87c-4218-8c90-f23c39451ab5";
  const ports = "/api/v1/configuration/ports/";
  const streamPath = "/api/v1/status/stream/";
  const streams = [];
  let cut;
  await page.routeWebSocket("**" + streamPath + "**", socket => {
    streams.push(socket);
    socket.send(JSON.stringify({ boot_id: cut.boot_id, type: "snapshot", seq: "1", data: cut }));
  });
  await installFixture(page, {
    resources: {
      [ports]: { _links: { item: [port, second].map(id => ({ href: ports + id + "/" })) } },
      [ports + second + "/"]: { id: second, key: second, configuration: { name: second }, _links: {
        "rpt:status": { href: "/api/v1/status/ports/" + second + "/" },
      } },
    },
    statusSnapshot: (selection, snapshot) => {
      addFrontPanelStatus(selection, snapshot);
      addFrontPanelStatus(selection, snapshot, second);
      if (selection.ports.includes(second)) {
        const radio = snapshot.status.ports[second];
        radio.identity.key = second;
        radio.radio_signals.physical_transmit.physical_ptt = false;
        radio.meters["local_rx:station_input:mono"].rms_dbfs = -32;
      }
      if (selection.site) {
        Object.assign(snapshot.status.site.identity, { activation: "confirmed", storage: "ready" });
        snapshot.status.site.resources = {
          cpu: { host: { percent: 40, quality: "valid" }, process: { percent: 150, quality: "valid" } },
          memory: { host: { total_bytes: "1600", available_bytes: "600", quality: "valid" } },
          network: { interfaces: {
            eth0: { rx_bps: "1250000", tx_bps: "24000", quality: "valid" },
            eth1: { rx_bps: "2500000000", tx_bps: "0", quality: "valid" },
          } },
        };
      }
      cut = { ...snapshot, _links: { "rpt:status-stream": { href: streamPath } } };
      return cut;
    },
  });
  await page.setViewportSize({ width: 320, height: 720 });
  await page.goto("/");
  const main = page.getByRole("main");
  const firstPanel = main.getByRole("region", { name: /2 m repeater.*front panel/i });
  const secondPanel = main.getByRole("region", { name: /Unnamed port.*front panel/i });
  const rx = main.getByRole("table", { name: /2 m repeater.*Receive meters/i });
  const tx = panel => panel.getByRole("table", { name: /Transmit indicators/i })
    .getByRole("row").filter({ has: page.getByRole("rowheader", { name: "PTT", exact: true }) });
  const firstToggle = main.getByRole("button", { name: "2 m repeater", exact: true });
  const secondToggle = main.getByRole("button", { name: "Unnamed port", exact: true });
  await expect(firstToggle).toHaveAttribute("aria-expanded", "false");
  await firstToggle.press("Enter");
  await expect(firstPanel).toBeVisible();
  await expect(secondPanel).toHaveCount(0);
  await secondToggle.press("Space");
  await expect(secondPanel).toBeVisible();
  await expect(rx.getByRole("cell", { name: /-14.*dBFS/ })).toBeVisible();
  await expect(secondPanel.getByRole("cell", { name: /-32.*dBFS/ })).toBeVisible();
  await expect(tx(firstPanel).getByRole("cell")).toHaveText("On");
  await expect(tx(secondPanel).getByRole("cell")).toHaveText("Off");

  const system = main.getByRole("table", { name: "Site resources", exact: true });
  const reading = label => system.getByRole("row").filter({
    has: page.getByRole("rowheader", { name: label }),
  }).getByRole("cell");
  await expect(reading("CPU usage")).toHaveText(/40.*%/);
  await expect(reading("Memory usage")).toHaveText(/62\.5.*%/);
  await expect(reading(/eth0.*receive bandwidth/)).toHaveText(/1\.25.*Mbps/);
  await expect(reading(/eth0.*transmit bandwidth/)).toHaveText(/24.*kbps/);
  await expect(reading(/eth1.*receive bandwidth/)).toHaveText(/2\.5.*Gbps/);
  await expect(reading(/eth1.*transmit bandwidth/)).toHaveText(/0.*kbps/);
  await expect(main.getByText("Live status connected.", { exact: true })).toHaveCount(0);
  await expect(main.getByRole("table", { name: "Controller health", exact: true })).toHaveCount(0);
  await expect(main.getByText(/^(Confirmed|Ready)$/)).toHaveCount(0);
  await expect(main).not.toContainText(second);
  const footer = main.getByRole("region", { name: "Radio connection", exact: true });
  await expect(footer.getByRole("button", { name: "Push to Talk", exact: true })).toBeDisabled();
  await expect(footer.getByRole("button", { name: "Disconnect", exact: true })).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);

  await expect.poll(() => streams.length).toBe(1);
  const query = new URL(streams[0].url()).searchParams;
  expect(query.getAll("port").sort()).toEqual([port, second].sort());
  expect(query.get("topics").split(",")).toEqual(expect.arrayContaining(["radio", "meters", "resources"]));
  expect(query.get("meter_hz")).toBe("10");

  await openPortConfiguration(page);
  await expect(page.getByRole("contentinfo")).toHaveCount(0);
  await expect(main.getByRole("region", { name: "Front panel", exact: true })).toBeVisible();
  await expect(secondPanel).toHaveCount(0);
});

test("Home resources use meter columns on wide screens and metric rows on narrow screens", async ({ page }) => {
  await installFixture(page);
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/");
  const table = page.getByRole("table", { name: "Site resources", exact: true });
  const cpu = table.getByRole("columnheader", { name: "CPU usage", exact: true });
  const memory = table.getByRole("columnheader", { name: "Memory usage", exact: true });
  const bandwidth = table.getByRole("columnheader", { name: "Bandwidth", exact: true });
  await expect(cpu).toHaveAttribute("scope", "col");
  await expect(memory).toHaveAttribute("scope", "col");
  await expect(bandwidth).toHaveAttribute("scope", "col");
  const [cpuColumn, memoryColumn] = await Promise.all([cpu.boundingBox(), memory.boundingBox()]);
  expect(memoryColumn.x).toBeGreaterThan(cpuColumn.x);
  expect(memoryColumn.y).toBe(cpuColumn.y);
  await page.setViewportSize({ width: 320, height: 800 });
  const cpuRow = table.getByRole("rowheader", { name: "CPU usage", exact: true });
  await expect(cpuRow).toHaveAttribute("scope", "row");
  await expect(table).toHaveCount(1);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(320);
});

test("a large site uses one advertised compact live scope and freezes all its panels together", async ({ page }) => {
  const site = "/api/v1/status/";
  const collection = "/api/v1/configuration/ports/";
  const ids = Array.from({ length: 48 }, (_, index) =>
    "361c602c-7664-4600-990d-" + String(index + 1).padStart(12, "0"));
  const lastPort = ids.at(-1);
  const statusStream = site + "stream/?site=true&all_ports=true";
  const readers = [];
  let cut;
  await page.routeWebSocket("**" + site + "stream/**", socket => {
    readers.push(socket);
    socket.send(JSON.stringify({ boot_id: cut.boot_id, type: "snapshot", seq: "1", data: cut }));
  });
  await installFixture(page, {
    resources: {
      [site]: { _links: {
        "rpt:status-snapshot": { href: site + "snapshot/" },
        "rpt:status-all-ports": { href: site + "snapshot/?site=true&all_ports=true" },
      } },
      [collection]: { _links: { item: ids.map(id => ({ href: collection + id + "/" })) } },
      ...Object.fromEntries(ids.map((id, index) => [collection + id + "/", {
        id, configuration: { name: "Radio port " + (index + 1) }, _links: {},
      }])),
    },
    statusSnapshot: (selection, snapshot) => {
      if (selection.all_ports) {
        snapshot.status.ports = Object.fromEntries(ids.map(id => [id, {
          identity: { id, generation: "1" },
          radio_signals: { physical_transmit: { quality: "valid", physical_ptt: false } },
        }]));
        snapshot._links["rpt:status-stream"] = { href: statusStream };
      }
      cut = snapshot;
      return cut;
    },
  });
  const requests = [];
  page.on("request", request => {
    if (new URL(request.url()).pathname === site + "snapshot/") requests.push(new URL(request.url()));
  });
  await page.goto("/");
  const main = page.getByRole("main");
  await expect(main.getByRole("button", { name: /^Radio port \d+$/ })).toHaveCount(48);
  await expect(main.getByRole("region", { name: /Radio port .* front panel/i })).toHaveCount(0);
  await main.getByRole("button", { name: "Radio port 48", exact: true }).click();
  const last = main.getByRole("region", { name: /Radio port 48.*front panel/i });
  const reading = last.getByRole("table", { name: /Transmit indicators/i }).getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: "PTT", exact: true }) }).getByRole("cell");
  await expect(reading).toHaveText("Off");
  await expect.poll(() => readers.length).toBe(1);
  expect(requests).toHaveLength(1);
  for (const url of [requests[0], new URL(readers[0].url())]) {
    expect(url.searchParams.get("all_ports")).toBe("true");
    expect(url.searchParams.getAll("port")).toEqual([]);
    expect((url.pathname + url.search).length).toBeLessThan(2048);
  }

  await main.getByRole("button", { name: "Pause status updates" }).click();
  readers[0].send(JSON.stringify({
    type: "event", boot_id: cut.boot_id, seq: "2", state_cursor: "2", monotonic_ms: "20",
    scope: { port_id: lastPort }, subject: { type: "radio", id: "physical_transmit", generation: "1" },
    operation: "upsert", kind: "transmit.physical_changed",
    data: { quality: "valid", physical_ptt: true },
  }));
  await expect(reading).toHaveText("Off");
  await main.getByRole("button", { name: "Resume status updates" }).click();
  await expect(reading).toHaveText("On");
  expect(readers).toHaveLength(1);
});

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
  const local = reading(receive, "Receiver");
  await expect(local.getByRole("cell", { name: /-14.*dBFS/ })).toBeVisible();
  await expect(local.getByRole("cell", { name: /-3.*dBFS/ })).toBeVisible();
  await expect(local.locator("meter").first()).toHaveCSS("background-image", /repeating-linear-gradient/);
  await expect(reading(receive, "Link").getByRole("cell", { name: /-26.*dBFS/ })).toBeVisible();
  await expect(reading(transmit, "Transmitter").getByRole("cell", { name: "Clipping" })).toBeVisible();
  const rx = panel.getByRole("table", { name: "Receive indicators", exact: true });
  const tx = panel.getByRole("table", { name: "Transmit indicators", exact: true });
  for (const [table, name, value] of [[rx, "COS", "On"], [rx, "CTCSS", "On"], [rx, "DCS", "Off"],
    [rx, "VAD", "On"], [tx, "PTT", "On"], [tx, "CTCSS", "On"]]) {
    await expect(reading(table, name).getByRole("cell", { name: value, exact: true })).toBeVisible();
  }
  await expect(panel.getByRole("rowheader", { name: "Age", exact: true })).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
  const accessibility = await new AxeBuilder({ page }).include(".front-panel")
    .options({ rules: { "color-contrast-enhanced": { enabled: true } } }).analyze();
  expect(accessibility.violations).toEqual([]);
  expect(accessibility.passes.some(rule => rule.id === "color-contrast-enhanced")).toBe(true);
  await page.getByRole("button", { name: "Show diagnostics pane", exact: true }).press("Enter");
  await expect(page.getByRole("heading", { name: "Diagnostics", level: 2, exact: true })).toBeVisible();
  await expect(panel.getByRole("table", { name: "Receive meters", exact: true })).toBeVisible();
});

test("the front panel distinguishes unavailable observations from clear or off", async ({ page }) => {
  await installFixture(page);
  await page.goto("/?port=" + port);
  const panel = page.getByRole("region", { name: "Front panel", exact: true });
  const link = panel.getByRole("table", { name: "Receive meters" }).getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: "Link", exact: true }) });
  await expect(link.getByRole("cell")).toHaveText(["Unavailable", "Unavailable", "Unavailable"]);
  const ptt = panel.getByRole("table", { name: "Transmit indicators" }).getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: "PTT", exact: true }) });
  await expect(ptt.getByRole("cell")).toHaveText("Unavailable");
});

test("transmit lamps distinguish readback, feedback and idle or active requests", async ({ page }) => {
  const streamHref = "/api/v1/status/stream/";
  let cut, stream;
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    stream = socket;
    socket.send(JSON.stringify({ type: "snapshot", boot_id: cut.boot_id, seq: "1", data: cut }));
  });
  await installFixture(page, { statusSnapshot: (selection, snapshot) => {
    addFrontPanelStatus(selection, snapshot);
    const owner = snapshot.status.ports[port];
    Object.assign(owner.radio, {
      quality: "valid", physical_ptt: null, transmit_key_requested: false,
      feedback: { quality: "unavailable", rendered_ptt: false, serviced_ptt: null },
    });
    delete owner.radio_signals.physical_transmit;
    owner.radio_signals.transmit = {
      quality: "valid", transmit_key_requested: false, ctcss_requested: true, ctcss_encoded: null,
    };
    cut = { ...snapshot, _links: { "rpt:status-stream": { href: streamHref } } };
    return cut;
  } });
  await page.goto("/?view=diagnostics&port=" + port);

  const table = page.getByRole("region", { name: "Front panel", exact: true })
    .getByRole("table", { name: "Transmit indicators", exact: true });
  const lamp = label => table.getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: label, exact: true }) }).getByRole("cell");
  const ptt = lamp("PTT");
  const ctcss = lamp("CTCSS");
  await expect(ptt).toHaveText("Off");
  await expect(ctcss).toHaveText("Off");
  await expect.poll(() => Boolean(stream)).toBe(true);

  let sequence = 1;
  function emit(id, kind, data) {
    const seq = String(++sequence);
    stream.send(JSON.stringify({
      type: "event", boot_id: cut.boot_id, seq, state_cursor: seq, monotonic_ms: "20",
      scope: { port_id: port }, subject: { type: "radio", id, generation: "1" },
      operation: "upsert", kind, data,
    }));
  }
  function request(keyed, encoded = null, tone = true) {
    emit("transmit", "transmit.ptt_changed", {
      quality: "valid", transmit_key_requested: keyed, ctcss_requested: tone, ctcss_encoded: encoded,
    });
  }
  function feedback(observed, rendered, serviced, quality = "unavailable") {
    emit("physical_transmit", "transmit.physical_changed", {
      quality, physical_ptt: observed, rendered_ptt: rendered, serviced_ptt: serviced,
    });
  }

  emit(port, "radio.changed", { quality: "valid", physical_ptt: true });
  await expect(ptt).toHaveText("On");
  feedback(null, null, null);
  await expect(ptt).toHaveText("Off");
  request(true);
  await expect(ptt).toHaveText("On");
  await expect(ctcss).toHaveText("On");
  feedback(null, false, null);
  await expect(ptt).toHaveText("Off");
  feedback(null, true, null);
  await expect(ptt).toHaveText("On");
  feedback(null, true, false);
  await expect(ptt).toHaveText("Off");
  feedback(null, false, true);
  await expect(ptt).toHaveText("On");
  request(false);
  await expect(ctcss).toHaveText("Off");
  await expect(ptt).toHaveText("On");
  emit(port, "radio.changed", {
    quality: "valid", physical_ptt: null, transmit_key_requested: false, feedback: null,
  });
  await expect(ptt).toHaveText("Off");
  feedback(true, null, null, "valid");
  await expect(ptt).toHaveText("On");
  feedback(null, false, true);
  await expect(ptt).toHaveText("Off");
  emit(port, "radio.changed", {
    quality: "valid", physical_ptt: null, transmit_key_requested: false,
    feedback: { quality: "unavailable", rendered_ptt: false, serviced_ptt: true },
  });
  await expect(ptt).toHaveText("On");
  feedback(false, true, true, "valid");
  await expect(ptt).toHaveText("Off");

  request(true, false);
  await expect(ctcss).toHaveText("Off");
  request(false, true);
  await expect(ctcss).toHaveText("On");
  request(true, null, false);
  await expect(ctcss).toHaveText("Off");
  feedback(null, null, null);
  await expect(ptt).toHaveText("On");
  request(false);
  await expect(ptt).toHaveText("Off");
  await expect(ctcss).toHaveText("Off");
  feedback(null, true, true, "fault");
  await expect(ptt).toHaveText("Fault");
});

test("a present signal without a held peak does not report the clipping lamp as clear", async ({ page }) => {
  await installFixture(page, { statusSnapshot: (selection, snapshot) => {
    addFrontPanelStatus(selection, snapshot);
    const meter = snapshot.status.ports[port]?.meters["local_tx:link_mix_input:mono"];
    if (meter) meter.peak_hold_dbfs = null;
    return snapshot;
  } });
  await page.goto("/?port=" + port);
  const receive = page.getByRole("region", { name: "Front panel", exact: true })
    .getByRole("table", { name: "Receive meters", exact: true });
  const link = receive.getByRole("row").filter({ has: page.getByRole("rowheader", { name: "Link", exact: true }) });
  await expect(link.getByRole("cell")).toHaveText([/-26.*dBFS/, "Unavailable", "Unavailable"]);
});

test("the front panel retains a clipped peak during silence and clears it on the next reported window", async ({ page, browserName }) => {
  const streamHref = "/api/v1/status/stream/";
  const programmeKey = "local_tx:programme:mono";
  let cut;
  let stream;
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    stream = socket;
    socket.send(JSON.stringify({ boot_id: cut.boot_id, type: "snapshot", seq: "1", data: cut }));
  });
  await installFixture(page, { statusSnapshot: (selection, snapshot) => {
    addFrontPanelStatus(selection, snapshot);
    const owner = snapshot.status.ports[port];
    owner.radio_signals.source.vad = { mode: "disabled", speech: false };
    owner.radio_signals.transmit.ctcss_requested = false;
    cut = { ...snapshot, _links: { "rpt:status-stream": { href: streamHref } } };
    return cut;
  } });
  await page.goto("/?view=diagnostics&port=" + port);

  const panel = page.getByRole("region", { name: "Front panel", exact: true });
  const reading = (table, name) => panel.getByRole("table", { name: table, exact: true })
    .getByRole("row").filter({ has: page.getByRole("rowheader", { name, exact: true }) }).getByRole("cell");
  const programme = reading("Transmit meters", "Transmitter");
  await expect(programme).toHaveText([/-8.*dBFS/, /0.*dBFS/, "Clipping"]);
  await expect(reading("Receive indicators", "VAD")).toHaveText("Disabled");
  await expect(reading("Transmit indicators", "CTCSS")).toHaveText("Off");
  await expect.poll(() => Boolean(stream)).toBe(true);

  const initial = cut.status.ports[port].meters[programmeKey];
  function observe(sequence, time, heldPeak, quality) {
    stream.send(JSON.stringify({ boot_id: cut.boot_id, type: "meters", seq: sequence, data: [{
      ...initial, monotonic_ms: time, quality, signal_state: "silence",
      rms_dbfs: null, peak_dbfs: null, peak_hold_dbfs: heldPeak, lufs: null,
    }] }));
  }
  observe("2", "120", 0, "valid");
  await expect(programme).toHaveText(["Silent", /0.*dBFS/, "Clipping"]);
  if (browserName === "chromium") {
    await page.emulateMedia({ forcedColors: "active" });
    expect(await page.evaluate(() => matchMedia("(forced-colors: active)").matches)).toBe(true);
    const clip = panel.getByRole("cell", { name: "Clipping", exact: true });
    await expect(clip).toBeVisible();
    const colors = await clip.evaluate(cell => {
      const surface = cell.closest(".front-panel");
      const swatch = document.createElement("span");
      swatch.style.cssText = "forced-color-adjust:none;color:CanvasText;background:Canvas";
      surface.append(swatch);
      const { color: canvasText, backgroundColor: canvas } = getComputedStyle(swatch);
      swatch.remove();
      const { backgroundColor, borderTopColor } = getComputedStyle(surface);
      return { canvas, canvasText, backgroundColor, borderTopColor, color: getComputedStyle(cell).color };
    });
    expect(colors.canvasText).not.toBe(colors.canvas);
    expect(colors).toMatchObject({
      backgroundColor: colors.canvas, borderTopColor: colors.canvasText, color: colors.canvasText,
    });
    await expect(panel.getByRole("meter")).toHaveCount(0);
  }
  observe("3", "2050", null, "valid");
  await expect(programme).toHaveText(["Silent", "Silent", "Clear"]);
  await expect(panel.getByRole("status")).toHaveCount(0);

  const diagnostics = page.locator(".status-meters");
  const stages = diagnostics.getByRole("combobox", { name: "Meter stage", exact: true });
  await stages.focus();
  await stages.selectOption(programmeKey);
  await expect(stages).toBeFocused();
  await expect(diagnostics.getByRole("meter")).toHaveAttribute("aria-valuetext", "Silence");

  observe("4", "2100", null, "fault");
  await expect(programme).toHaveText(["Fault", "Fault", "Fault"]);
  const fault = diagnostics.getByRole("alert");
  await expect(fault).toHaveText("Meter readings are unavailable due to a fault.");
  await expect(fault).toBeVisible();
  await expect(stages).toBeFocused();
  await expect(diagnostics.getByRole("meter")).toHaveCount(0);

  observe("5", "2200", null, "valid");
  await expect(programme).toHaveText(["Silent", "Silent", "Clear"]);
  await expect(diagnostics.getByRole("alert")).toHaveCount(0);
  await expect(diagnostics.getByRole("status")).toBeEmpty();
  await expect(stages).toBeFocused();
});

test("the front-panel landmark and tables remain readable with enlarged text", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 });
  await installFixture(page, { statusSnapshot: addFrontPanelStatus });
  await page.goto("/?view=diagnostics&port=" + port);
  const panel = page.getByRole("region", { name: "Front panel", exact: true });
  const receive = panel.getByRole("table", { name: "Receive meters", exact: true });
  await expect(receive.getByRole("cell", { name: /-14.*dBFS/ })).toBeVisible();
  await page.addStyleTag({ content: `
    html { font-size: 200%; }
    * { line-height: 1.5 !important; letter-spacing: .12em !important; word-spacing: .16em !important; }
    p { margin-block-end: 2em !important; }
  ` });

  for (const [table, cues] of [
    [receive, /Receive meters.*column\s*header, RMS.*column\s*header, Peak.*row\s*header, Receiver.*-14.*dBFS.*-3.*dBFS/is],
    [panel.getByRole("table", { name: "Receive indicators", exact: true }),
      /Receive indicators.*column\s*header, State.*row\s*header, COS.*\bOn\b.*row\s*header, DCS.*\bOff\b/is],
    [panel.getByRole("table", { name: "Transmit meters", exact: true }),
      /Transmit meters.*row\s*header, Transmitter.*-8.*dBFS.*Clipping/is],
    [panel.getByRole("table", { name: "Transmit indicators", exact: true }),
      /Transmit indicators.*row\s*header, PTT.*\bOn\b.*row\s*header, CTCSS.*\bOn\b/is],
  ]) {
    const spoken = await table.evaluate(async element => {
      const { readStructure } = await import("/test/browser/reader.js");
      return readStructure(element);
    });
    expect(spoken[0]).toMatch(/^table\b/i);
    expect(spoken.join("\n")).toMatch(cues);
  }

  for (const viewport of [{ width: 320, height: 640 }, { width: 640, height: 320 }]) {
    await page.setViewportSize(viewport);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(viewport.width);
    await expect(panel.getByRole("heading", { name: "Front panel", level: 2 })).toBeVisible();
  }
});

test("the front panel keeps retained observations stale while a refresh is pending", async ({ page }) => {
  const start = new Date("2026-11-27T12:00:00Z");
  await page.clock.install({ time: start });
  await page.clock.pauseAt(new Date(start.getTime() + 1000));
  const requested = Promise.withResolvers();
  const release = Promise.withResolvers();
  let attempts = 0;
  await installFixture(page, { statusSnapshot: (selection, snapshot) => {
    addFrontPanelStatus(selection, snapshot);
    if (attempts === 3) {
      const observed = snapshot.status.ports[port];
      observed.radio_signals.physical_transmit.physical_ptt = false;
      observed.radio.receiver_signaling.ctcss_decode_index = null;
    }
    return snapshot;
  } });
  await page.route("**/api/v1/status/snapshot/**", async route => {
    attempts++;
    if (attempts === 2) return route.fulfill({ status: 503, json: { error: "unavailable" } });
    if (attempts === 3) {
      requested.resolve();
      await release.promise;
    }
    return route.fallback();
  });
  await page.goto("/?view=diagnostics&port=" + port);

  const panel = page.getByRole("region", { name: "Front panel", exact: true });
  const lamp = (group, name) => panel.getByRole("table", { name: group, exact: true }).getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name, exact: true }) }).getByRole("cell");
  const ptt = lamp("Transmit indicators", "PTT");
  const ctcss = lamp("Receive indicators", "CTCSS");
  const refresh = page.getByRole("button", { name: "Refresh status" });
  await expect(ptt).toHaveText("On");
  await expect(ctcss).toHaveText("On");

  await refresh.press("Space");
  await expect(page.getByRole("alert").filter({ hasText: "Status feed interrupted" })).toBeVisible();
  await expect(ptt).toHaveText("Stale");
  await expect(ctcss).toHaveText("Stale");

  try {
    await refresh.press("Space");
    await requested.promise;
    await expect(page.getByText("Loading controller status.", { exact: true })).toBeVisible();
    await expect(ptt).toHaveText("Stale");
    await expect(ctcss).toHaveText("Stale");
  } finally {
    release.resolve();
  }

  await expect(ptt).toHaveText("Off");
  await expect(ctcss).toHaveText("Off");
});

test("an initial snapshot failure leaves unsampled front-panel indicators unavailable", async ({ page }) => {
  await installFixture(page);
  await page.route("**/api/v1/status/snapshot/**", route =>
    route.fulfill({ status: 503, json: { error: "unavailable" } }));
  await page.goto("/?view=diagnostics&port=" + port);
  await expect(page.getByRole("alert").filter({ hasText: "Status feed interrupted" })).toBeVisible();
  const panel = page.getByRole("region", { name: "Front panel", exact: true });
  const ptt = panel.getByRole("table", { name: "Transmit indicators" }).getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: "PTT", exact: true }) });
  await expect(ptt.getByRole("cell")).toHaveText("Unavailable");
});

test("native receiver lamp updates follow the live radio record independently of source events", async ({ page }) => {
  const streamHref = "/api/v1/status/stream/";
  let stream, cut;
  let sequence = 1;
  let snapshots = 0;
  let physical = { quality: "valid", carrier_detected: false, ctcss_decode_index: null, dcs_valid: false };
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    stream = socket;
    stream.send(JSON.stringify({ type: "snapshot", boot_id: cut.boot_id, seq: "1", data: cut }));
  });
  await installFixture(page, { statusSnapshot: (selection, snapshot) => {
    addFrontPanelStatus(selection, snapshot);
    snapshots++;
    const owner = snapshot.status.ports[port];
    owner.identity.generation = "1";
    owner.radio.receiver_signaling = { ...physical, monotonic_ms: snapshot.monotonic_ms };
    owner.radio_signals.source.vad.speech = false;
    cut = { ...snapshot, _links: { "rpt:status-stream": { href: streamHref } } };
    return cut;
  } });
  await page.goto("/?view=configuration&port=" + port);
  const lamps = page.getByRole("region", { name: "Front panel", exact: true })
    .getByRole("table", { name: "Receive indicators", exact: true });
  const lamp = name => lamps.getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name, exact: true }) }).getByRole("cell");
  const check = async (cos, ctcss, dcs, vad) => {
    for (const [name, value] of [["COS", cos], ["CTCSS", ctcss], ["DCS", dcs], ["VAD", vad]]) {
      await expect(lamp(name)).toHaveText(value);
    }
  };
  const emit = (id, kind, data) => {
    const seq = String(++sequence);
    stream.send(JSON.stringify({
      type: "event", boot_id: cut.boot_id, seq, state_cursor: seq, monotonic_ms: String(10 + sequence),
      scope: { port_id: port }, subject: { type: "radio", id, generation: "1" },
      kind, operation: "upsert", data,
    }));
  };
  const physicalChange = patch => {
    physical = { ...physical, ...patch, monotonic_ms: String(11 + sequence) };
    emit(port, "radio.changed", { quality: "valid", receiver_signaling: physical });
  };

  await expect.poll(() => Boolean(stream)).toBe(true);
  await check("Off", "Off", "Off", "Off");
  physicalChange({ carrier_detected: true });
  await check("On", "Off", "Off", "Off");
  physicalChange({ ctcss_decode_index: 0 });
  await check("On", "On", "Off", "Off");
  physicalChange({ dcs_valid: true });
  await check("On", "On", "On", "Off");

  emit("source", "radio.rx.source_changed", {
    quality: "valid", raw_keyed: true, qualified_carrier: true,
    physical_cos: null, ctcss: null, dcs: null, vad: { mode: "continuous", speech: true },
  });
  await check("On", "On", "On", "On");
  emit(port, "radio.changed", { quality: "valid", receiver_signaling: null });
  await check("Unavailable", "Unavailable", "Unavailable", "On");
  expect(snapshots).toBe(1);
});

test("Home keeps a configured port while its receiver status owner is replaced", async ({ page }) => {
  const streamPath = "/api/v1/status/home-receiver-stream/";
  const readers = [];
  let generation = "1";
  let cut;
  await page.routeWebSocket("**" + streamPath + "**", socket => {
    readers.push(socket);
    socket.send(JSON.stringify({ type: "snapshot", boot_id: cut.boot_id, seq: "1", data: cut }));
  });
  await installFixture(page, {
    resources: {
      "/api/v1/configuration/ports/": {
        configuration: { members: [port] }, _links: { item: [{ href: "/api/v1/configuration/ports/" + port + "/" }] },
      },
    },
    statusSnapshot: (selection, snapshot) => {
      if (!selection.ports.includes(port)) return snapshot;
      const owner = snapshot.status.ports[port];
      owner.identity.generation = generation;
      owner.radio = { receiver_signaling: {
        quality: "valid", monotonic_ms: snapshot.monotonic_ms,
        carrier_detected: generation === "1", ctcss_decode_index: null, dcs_valid: false,
      } };
      if (generation === "2") snapshot.state_cursor = "3";
      cut = { ...snapshot, _links: { "rpt:status-stream": { href: streamPath } } };
      return cut;
    },
  });
  await page.goto("/");
  const card = page.getByRole("group", { name: "2 m repeater", exact: true });
  const disclosure = card.getByRole("button", { name: "2 m repeater", exact: true });
  await disclosure.press("Enter");
  const indicators = card.getByRole("table", { name: /2 m repeater.*Receive indicators/ });
  const carrier = indicators.getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: "COS", exact: true }) }).getByRole("cell");
  await expect(carrier).toHaveText("On");
  await expect.poll(() => readers.length).toBe(1);

  const checkedRoster = page.waitForResponse(response =>
    new URL(response.url()).pathname === "/api/v1/configuration/ports/");
  const event = { type: "event", boot_id: cut.boot_id, monotonic_ms: "10", scope: { port_id: port } };
  readers[0].send(JSON.stringify({
    ...event, seq: "2", state_cursor: "2", subject: { type: "port", id: port, generation },
    kind: "port.removed", operation: "remove", data: {},
  }));
  expect((await (await checkedRoster).json()).configuration.members).toEqual([port]);
  await expect(carrier).toHaveText("Unavailable");
  await expect(disclosure).toHaveAttribute("aria-expanded", "true");
  expect(readers).toHaveLength(1);

  generation = "2";
  readers[0].send(JSON.stringify({
    ...event, seq: "3", state_cursor: "3", subject: { type: "port", id: port, generation },
    kind: "port.added", operation: "upsert", data: { id: port, generation },
  }));
  await expect.poll(() => readers.length).toBe(2);
  await expect(carrier).toHaveText("Off");
  readers[1].send(JSON.stringify({
    ...event, seq: "2", state_cursor: "4", subject: { type: "radio", id: port, generation },
    kind: "radio.changed", operation: "upsert", data: {
      receiver_signaling: { quality: "valid", monotonic_ms: "10", carrier_detected: true },
    },
  }));
  await expect(carrier).toHaveText("On");
  await expect(disclosure).toHaveAttribute("aria-expanded", "true");
  await expect(page).toHaveURL("/");
});

test("Configuration reports a lost front-panel feed once and keeps the operator's place", async ({ page }) => {
  let cut, socket, denied = false;
  let snapshots = 0;
  const streamHref = "/api/v1/status/stream/";
  await page.routeWebSocket("**" + streamHref + "**", current => {
    socket = current;
    current.send(JSON.stringify({ type: "snapshot", boot_id: cut.boot_id, seq: "1", data: cut }));
  });
  await installFixture(page, { statusSnapshot: (selection, snapshot) => {
    addFrontPanelStatus(selection, snapshot);
    cut = { ...snapshot, _links: { "rpt:status-stream": { href: streamHref } } };
    return cut;
  } });
  await page.route("**/api/v1/status/snapshot/**", route => {
    if (!new URL(page.url()).searchParams.has("port")) return route.fallback();
    snapshots++;
    return denied ? route.fulfill({ status: 403, json: {} }) : route.fallback();
  });
  await page.goto("/?view=configuration&port=" + port);
  const panel = page.getByRole("region", { name: "Front panel", exact: true });
  const ptt = panel.getByRole("table", { name: "Transmit indicators" }).getByRole("row")
    .filter({ has: page.getByRole("rowheader", { name: "PTT", exact: true }) }).getByRole("cell");
  const back = page.getByRole("button", { name: "Back", exact: true });
  const alert = text => page.getByRole("alert").filter({ hasText: text });
  const interruption = alert("Status feed interrupted.");
  const access = alert("Access to this status view was denied.");
  await expect(ptt).toHaveText("On");
  await expect.poll(() => Boolean(socket)).toBe(true);
  await back.focus();
  socket.send(JSON.stringify({ type: "event", boot_id: cut.boot_id, seq: "2", state_cursor: "2",
    monotonic_ms: "20", scope: { port_id: port }, subject: { type: "radio", id: "physical_transmit" },
    operation: "upsert", kind: "transmit.physical_changed", data: { quality: "valid", physical_ptt: false } }));
  await expect(ptt).toHaveText("Off");
  await expect(panel.getByRole("alert")).toHaveCount(0);
  await expect(back).toBeFocused();

  await socket.close({ code: 1011, reason: "fixture interruption" });
  await expect(ptt).toHaveText("Stale");
  await expect(interruption).toHaveCount(1);
  await expect(back).toBeFocused();
  await expect(ptt).toHaveText("On");
  await expect(interruption).toHaveCount(0);
  await expect(back).toBeFocused();

  denied = true;
  await page.getByRole("button", { name: "Show diagnostics pane", exact: true }).press("Enter");
  await expect(access).toHaveCount(1);
  await expect(page.getByRole("heading", { level: 2, name: "Diagnostics", exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Hide diagnostics", exact: true }).press("Enter");
  await expect(access).toHaveCount(1);
  await expect(page.getByRole("heading", { level: 1, name: "General Settings" })).toBeVisible();
  const spoken = await access.evaluate(async warning => {
    const { readStructure } = await import("/test/browser/reader.js");
    return readStructure(warning.parentElement);
  });
  expect(spoken.join(" ")).toContain("Access to this status view was denied.");
  await expect(ptt).toHaveText("Unavailable");
  const portReads = snapshots;
  await openNavigationPage(page, "Home");
  await expect(panel).toHaveCount(0);
  await expect(access).toHaveCount(0);
  expect(snapshots).toBe(portReads);
});
