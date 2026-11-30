export const port = "be09725c-7817-4c84-9521-6a70bd882612";
const link = (href) => ({ href });

export async function installFixture(page, { statusSnapshot, resources: extraResources } = {}) {
  const resources = {
    "/api/v1/": { _links: { "rpt:site": link("/api/v1/configuration/site/"), "rpt:ports": link("/api/v1/configuration/ports/"), "rpt:status": link("/api/v1/status/") } },
    "/api/v1/configuration/site/": { configuration: { name: "River County Radio" }, _links: {} },
    "/api/v1/configuration/ports/": { _links: { item: [link("/api/v1/configuration/ports/" + port + "/")] } },
    ["/api/v1/configuration/ports/" + port + "/"]: { id: port, key: "two-meters", configuration: { name: "2 m repeater" }, _links: { "rpt:status": link("/api/v1/status/ports/" + port + "/") } },
    "/api/v1/status/": { _links: { "rpt:status-snapshot": link("/api/v1/status/snapshot/") } },
    ["/api/v1/status/ports/" + port + "/"]: { _links: { "rpt:status-snapshot": link("/api/v1/status/snapshot/?port=" + port) } },
  };
  await page.route("**/api/v1/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/api/v1/status/snapshot/") {
      const selection = {
        site: url.searchParams.get("site") === "true",
        ports: url.searchParams.getAll("port"),
        ...(url.searchParams.get("all_ports") === "true" && { all_ports: true }),
        topics: url.searchParams.get("topics").split(","),
      };
      const snapshot = {
        snapshot_id: "test-cut", boot_id: "test-boot", state_cursor: "1",
        monotonic_ms: "10", observed_at: "2026-11-27T12:00:00Z", page_index: 0, complete: true,
        active_revision: "test-1", selection, _links: {},
        status: {
          ...(selection.site ? { site: { identity: { active_revision: "test-1" } } } : {}),
          ports: Object.fromEntries(selection.ports.map((id) => [id, { identity: { id, key: "two-meters" } }])),
        },
      };
      return route.fulfill({ json: statusSnapshot?.(selection, snapshot) ?? snapshot });
    }
    const body = extraResources?.[url.pathname] ?? resources[url.pathname];
    await route.fulfill({ status: body ? 200 : 404, json: body ?? {} });
  });
}


const radioGroups = {
  'RX audio': 'Receive',
  'RX signaling': 'Receive',
  'TX audio': 'Transmit',
  'TX signaling': 'Transmit',
  Memories: 'Rig Control',
  'Scan lists': 'Rig Control',
  'Rig control': 'Rig Control',
  'Frequency and mode limits': 'Rig Control',
  'Transmit power': 'Rig Control',
};
const equipmentGroups = { Sensors: 'Inputs', Inputs: 'Inputs', Fans: 'Outputs', Outputs: 'Outputs' };

/** Navigate a compact popup or a desktop category before activating the page. */
export async function openNavigationPage(page, ...path) {
  // Let HAL discovery settle before opening a menu whose contents depend on the selected port.
  await page.getByRole('banner').getByRole('link', { name: 'Sign out', exact: true }).waitFor();
  const navigation = page.getByRole('navigation', { name: 'Menu', exact: true });
  const button = navigation.getByRole('button', { name: 'Menu', exact: true });
  const compact = await button.isVisible();
  const popup = name => page.getByRole('menu', { name, exact: true });
  let group = navigation;
  let insidePopup = compact;
  if (compact) {
    if (await button.getAttribute('aria-expanded') !== 'true') await button.press('Enter');
    group = popup('Menu');
  }
  for (const name of path.slice(0, -1)) {
    const parent = group.getByRole(insidePopup ? 'menuitem' : 'button', { name, exact: true });
    if (await parent.getAttribute('aria-expanded') !== 'true') await parent.press('Enter');
    group = popup(name);
    insidePopup = true;
  }
  await group.getByRole(insidePopup ? 'menuitem' : 'link', { name: path.at(-1), exact: true }).press('Enter');
  return page.getByRole('main').locator('.workspace-page');
}

/** Choose a named port from its Home controls. */
async function openPort(page, name, action) {
  await openNavigationPage(page, 'Home');
  await page.getByRole('group', { name, exact: true }).getByRole('button', { name: action, exact: true }).press('Enter');
  return page.getByRole('main').locator('.workspace-page');
}

export async function openPortOverview(page, name = '2 m repeater') {
  await openPortConfiguration(page, name);
  return openNavigationPage(page, 'Overview');
}

export function openPortConfiguration(page, name = '2 m repeater') {
  return openPort(page, name, 'Configure');
}

/** Keep settings workflow fixtures focused on their authored HAL resources. */
export async function openConfigurationTask(page, family, settings) {
  if (family === 'Link & Phone Accounts') {
    const panel = await openNavigationPage(page, 'Links and Phone Patch', 'Accounts');
    await panel.getByRole('button', { name: new RegExp('^Edit.*' + settings) }).click();
    return page.getByRole('dialog');
  }
  if (family === 'General') return openNavigationPage(page, 'General');
  if (family === 'Radio & Audio' || family === 'Memories & Scans') {
    const group = radioGroups[settings];
    return openNavigationPage(page, 'Radio', ...[group, settings].filter(Boolean));
  }
  if (family === 'Equipment') {
    const group = equipmentGroups[settings];
    return openNavigationPage(page, 'Equipment', ...[group, settings].filter(Boolean));
  }
  return openNavigationPage(page, family, settings === 'Permanent groups' ? 'Permanent Connections' : settings);
}
