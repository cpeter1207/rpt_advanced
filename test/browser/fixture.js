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


// Open the named operator task, then select its settings only when it offers a choice.
export async function openConfigurationTask(page, tab, settings) {
  await page.getByRole('tab', { name: tab, exact: true }).click();
  const panel = page.getByRole('tabpanel', { name: tab, exact: true });
  if (settings) {
    const picker = panel.getByRole('combobox', { name: 'Settings to edit', exact: true });
    const heading = panel.getByRole('heading', { name: settings, exact: true });
    await picker.or(heading).first().waitFor();
    if (await picker.count()) await picker.selectOption({ label: settings });
  }
  return panel;
}
