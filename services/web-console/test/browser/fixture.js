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
  'Scanning': 'Rig Control',
  'Rig Control': 'Rig Control',
  'Rig Settings': 'Rig Control',
};
const equipmentGroups = { Sensors: 'Inputs', Inputs: 'Inputs', Fans: 'Outputs', Outputs: 'Outputs' };

/** Locate Home's station heading independently of the configured station name. */
export function homeHeading(page) {
  return page.getByRole('banner').getByRole('heading', { level: 1 });
}

/** Navigate the station controls or a settings category before activating the page. */
export async function openNavigationPage(page, ...path) {
  // Let HAL discovery settle before opening a menu whose contents depend on the selected port.
  const main = page.getByRole('main');
  const workspace = main.locator('.port-settings-workspace:visible');
  const navigation = page.getByRole('navigation', { name: 'Menu', exact: true }).and(page.locator('[aria-busy="false"]'));
  const [destination] = path;
  if (destination === 'System Settings' && path.length > 1) {
    await openNavigationPage(page, 'System Settings');
    return selectPortSetting(page, path.at(-1));
  }
  const portMenu = ['Station', 'Radio', 'Links and Phone Patch'].includes(destination);
  await navigation.or(workspace).first().waitFor();
  if (await workspace.isVisible()) {
    const scoped = new URL(page.url()).searchParams.has('port');
    if (destination === 'Controller Settings' && !scoped) return selectPortSetting(page, path[1] ?? 'Application Settings');
    if (portMenu && (scoped || destination === 'Station')) {
      return selectPortSetting(page, path.at(-1) === 'Settings' ? path.at(-2) : path.at(-1));
    }
    const back = workspace.getByRole('button', { name: 'Back', exact: true });
    const results = workspace.getByRole('region', { name: 'Search results', exact: true });
    if (await results.isVisible()) {
      await back.press('Enter');
      await results.waitFor({ state: 'hidden' });
    }
    if (new URL(page.url()).searchParams.has('part')) {
      await back.press('Enter');
      await page.waitForURL(url => !url.searchParams.has('part'));
    }
    await back.press('Enter');
    await homeHeading(page).waitFor();
    if (destination === 'Home') return main.locator('.workspace-page');
  }
  await navigation.waitFor();
  if (destination === 'Home' && await homeHeading(page).isVisible()) return main.locator('.workspace-page');
  if (destination === 'Controller Settings' && path.length > 1) {
    await openNavigationPage(page, 'Controller Settings');
    return selectPortSetting(page, path.at(-1));
  }
  if (portMenu) {
    const portId = new URL(page.url()).searchParams.get('port');
    await openNavigationPage(page, 'Home');
    if (path[0] === 'Station' && !portId) return openNavigationPage(page, 'Controller Settings', ...path.slice(1));
    const name = portId ? await page.locator('[data-port-id="' + portId + '"]').getAttribute('aria-label') : undefined;
    return openPortTask(page, name ?? '2 m repeater', ...path);
  }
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
  await group.getByRole(insidePopup ? 'menuitem' : 'button', { name: path.at(-1), exact: true })
    .and(group.locator(':not([data-menu-key="collapse"])')).press('Enter');
  return main.locator('.workspace-page');
}

export function homeActionName(name, ...actions) {
  const escape = value => value.replace(/[.*+?^$(){}|[\]\\]/g, '\\$&');
  return new RegExp('^\u2068?(?:' + actions.map(escape).join('|') + ')\u2069? \\u2068?' + escape(name) + '\\u2069?$');
}

/** Open a Home port's Actions menu. */
export async function openHomePortActions(page, name = '2 m repeater') {
  const card = page.getByRole('group', { name, exact: true });
  const button = card.getByRole('button', { name: homeActionName(name, 'Actions for') });
  if (await button.getAttribute('aria-expanded') !== 'true') await button.press('Enter');
  return card;
}

/** Enter the selected port's settings, whether its Home card is expanded or collapsed. */
export async function enterPortSettings(page, name = '2 m repeater') {
  const card = page.getByRole('group', { name, exact: true });
  const title = homeActionName(name, 'Settings for');
  const inline = card.getByRole('button', { name: title });
  if (await inline.isVisible()) await inline.press('Enter');
  else {
    await openHomePortActions(page, name);
    await card.getByRole('menuitem', { name: title }).press('Enter');
  }
  return page.getByRole('main').locator('.workspace-page');
}

export async function selectPortSetting(page, title) {
  const workspace = page.getByRole('main').locator('.port-settings-workspace');
  await workspace.waitFor();
  const categories = workspace.getByRole('navigation', { name: 'Settings categories', exact: true });
  if (!await categories.isVisible()) {
    await workspace.locator('summary').filter({ hasText: /^Settings categories$/ }).press('Enter');
  }
  await categories.getByRole('button', { name: title, exact: true }).press('Enter');
  return page.getByRole('main').locator('.workspace-page');
}

export async function openPortTask(page, name, ...path) {
  const card = page.getByRole('group', { name, exact: true });
  if (!(await card.isVisible()) && new URL(page.url()).searchParams.has('port')) await openNavigationPage(page, 'Home');
  await enterPortSettings(page, name);
  const setting = path.at(-1) === 'Settings' ? path.at(-2) : path.at(-1);
  return selectPortSetting(page, setting);
}

export async function openPortConfiguration(page, name = '2 m repeater') {
  await openNavigationPage(page, 'Home');
  return enterPortSettings(page, name);
}
export const accountMenu = (panel, service) => panel.getByRole('button', {
  name: new RegExp('^(?:\u2068?' + service + '\u2069? actions|actions for \u2068?' + service + '\u2069?)$', 'i'),
});

export async function chooseAccountAction(page, service, action, panel = page.getByRole('main')) {
  await accountMenu(panel, service).press('Enter');
  await page.getByRole('menuitem', { name: action, exact: true }).press('Enter');
}

/** Keep settings workflow fixtures focused on their authored HAL resources. */
export async function openConfigurationTask(page, family, settings) {
  if (family === 'Link & Phone Accounts') {
    const panel = await openNavigationPage(page, 'Links and Phone Patch', 'Accounts');
    await chooseAccountAction(page, settings, 'Edit', panel);
    return page.getByRole('dialog');
  }
  if (family === 'General Settings') return openNavigationPage(page, 'Station', 'General Settings');
  if (family === 'Radio & Audio' || family === 'Memories & Scans') {
    const group = radioGroups[settings];
    return openNavigationPage(page, 'Radio', ...[group, settings].filter(Boolean));
  }
  if (family === 'Equipment') {
    const group = equipmentGroups[settings];
    return openNavigationPage(page, 'Station', 'Equipment', ...[group, settings].filter(Boolean));
  }
  return openNavigationPage(page, family, settings === 'Permanent groups' ? 'Permanent Connections' : settings);
}
