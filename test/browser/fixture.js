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


const familyNames = {
  'Radio & Audio': 'Radio',
  'Link & Phone Accounts': 'Links and Phone Patch',
};
const taskNames = { 'Permanent groups': 'Permanent Connections' };

/** Navigate a compact popup or a desktop category before activating the page. */
export async function openNavigationPage(page, ...path) {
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

/** Keep settings workflow fixtures focused on their authored HAL resources. */
export async function openConfigurationTask(page, family, settings) {
  const parent = familyNames[family] ?? family;
  if (family === 'Link & Phone Accounts') {
    const panel = await openNavigationPage(page, parent, 'Accounts');
    await panel.getByRole('button', { name: new RegExp('^Edit.*' + settings) }).click();
    return page.getByRole('dialog');
  }
  return openNavigationPage(page, parent, taskNames[settings] ?? settings);
}
