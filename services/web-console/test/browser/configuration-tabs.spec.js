import { expect, test } from './runner.js';
import { homeHeading, enterPortSettings, homeActionName, installFixture, openConfigurationTask, openHomePortActions, openNavigationPage, openPortTask, port, selectPortSetting } from './fixture.js';

async function installNavigationFixture(page, access = false) {
  const site = '/api/v1/configuration/site/';
  const roster = '/api/v1/configuration/ports/';
  const selected = roster + port + '/';
  const rx = selected + 'rx/audio/';
  const radio = selected + 'radio/';
  const rxProfile = '/api/v1/profiles/rx-audio/';
  const rxSchema = '/api/v1/schemas/rx-audio/';
  const maintenance = '/api/v1/maintenance/';
  const command = selected + 'command/settings/';
  const credentials = command + 'credentials/';
  const announcements = selected + 'telemetry/announcements/';
  const rig = site + 'control/';
  const device = site + 'interface/';
  const link = href => ({ href });
  const requested = [];
  page.on('request', request => requested.push(new URL(request.url()).pathname));
  await installFixture(page, { resources: {
    '/api/v1/': { _links: {
      'rpt:site': link(site), 'rpt:ports': link(roster), describedby: link('/api/v1/openapi.json'),
      ...(access && {
        'rpt:access-users': link('/api/v1/access/users/'), 'rpt:api-keys': link('/api/v1/access/api-keys/'),
        'rpt:access-roles': link('/api/v1/access/roles/'), 'rpt:access-role-groups': link('/api/v1/access/role-groups/'),
      }),
    } },
    [site]: { configuration: { name: 'Hilltop repeater' }, _links: {
      'rpt:control': link(rig), 'rpt:interface': link(device),
    } },
    [roster]: { _links: { item: [link(selected)] } },
    [selected]: { id: port, configuration: { name: 'Hilltop port' }, _links: {
      'rpt:rx-audio': link(rx), 'rpt:radio': link(radio), 'rpt:maintenance': link(maintenance),
      'rpt:command': link(command), 'rpt:announcements': link(announcements),
      'rpt:sections': [link(radio), link(rx), link(maintenance), link(command), link(announcements)],
    } },
    ...(access && Object.fromEntries(['users', 'api-keys', 'roles', 'role-groups']
      .map(path => ['/api/v1/access/' + path + '/', { _links: { item: [] } }]))),
    [radio]: { configuration: {}, _links: {} },
    [announcements]: { _links: { item: [] } },
    [command]: { configuration: {}, _links: { self: link(command), 'rpt:credentials': link(credentials) } },
    [credentials]: { meta: { credentials: {}, secrets_state: 'ready' }, _links: { self: link(credentials) } },
    [rxProfile]: { profile: 'rx-audio', _links: { describedby: link(rxSchema) } },
    [rxSchema]: { type: 'object', properties: { configuration: {
      type: 'object', properties: { input_gain_db: { type: 'number' } },
    } } },
    '/api/v1/openapi.json': { servers: [{ url: '/api/v1/' }], paths: {
      [rx.slice('/api/v1'.length)]: { get: {}, patch: {
        requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
      } },
    } },
  } });
  await page.route('**' + rx, route => route.fulfill({
    headers: { ETag: '"tabs-rx-1"' },
    json: { configuration: { input_gain_db: -4 }, _links: { profile: link(rxProfile) } },
  }));
  return { requested, rx, maintenance, rig, device };
}

for (const width of [320, 1280]) {
  test('port Settings opens the same workspace across pages at width ' + width, async ({ page }) => {
    await page.setViewportSize({ width, height: 800 });
    const { requested, rx } = await installNavigationFixture(page);
    await page.goto('/');
    const home = homeHeading(page);
    const card = await openHomePortActions(page, 'Hilltop port');
    const opener = card.getByRole('menuitem', { name: homeActionName('Hilltop port', 'Settings for') });
    await expect(opener).not.toHaveAttribute('aria-haspopup', 'menu');
    await opener.press('Enter');
    const main = page.getByRole('main');
    const back = main.getByRole('button', { name: 'Back', exact: true });
    await expect(back).toBeVisible();
    await expect(home).toHaveCount(0);
    await expect(main.getByRole('heading', { name: 'General Settings', exact: true, level: 1 })).toBeFocused();
    await expect(main.getByRole('searchbox')).toBeVisible();
    const workspace = main.locator('.port-settings-workspace');
    const navigation = workspace.getByRole('navigation', { name: 'Settings categories', exact: true });
    const disclosure = workspace.locator('summary').filter({ hasText: /^Settings categories$/ });
    await expect(navigation).toBeVisible();
    await expect(disclosure).toBeVisible();
    if (width === 1280) {
      const side = await navigation.boundingBox();
      const content = await workspace.locator('.port-settings-content').boundingBox();
      expect(side.x + side.width).toBeLessThan(content.x);
    }
    expect(requested).not.toContain(rx);

    await selectPortSetting(page, 'RX audio');
    await expect(main.getByRole('heading', { name: 'Radio · RX audio', exact: true })).toBeFocused();
    await expect.poll(() => requested).toContain(rx);
    await expect(back).toBeVisible();
    await expect(main.getByRole('searchbox')).toBeVisible();
    await expect(navigation).toHaveCount(0);
    await disclosure.press('Enter');
    await expect(disclosure).toBeFocused();
    await expect(navigation.getByRole('button', { name: 'RX audio', exact: true })).toHaveAttribute('aria-current', 'page');
    await disclosure.press('Enter');
    await back.press('Enter');
    await expect(home).toBeFocused();
    expect(new URL(page.url()).searchParams.has('port')).toBe(false);
    await expect(page.getByRole('group', { name: 'Hilltop port', exact: true })).toBeVisible();
    await enterPortSettings(page, 'Hilltop port');
    await expect(navigation).toBeVisible();
  });
}

test('Back clears search before leaving a nested port setting', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await installNavigationFixture(page);
  await page.goto('/');
  await enterPortSettings(page, 'Hilltop port');
  await selectPortSetting(page, 'DTMF Commands');
  await selectPortSetting(page, 'Credentials');
  const heading = page.getByRole('heading', { level: 1 });
  await expect(heading).toContainText('Credentials');
  const search = page.getByRole('searchbox', { name: 'Search settings' });
  await search.fill('RX audio');
  await expect(page.getByRole('region', { name: 'Search results' })).toBeVisible();
  const back = page.getByRole('button', { name: 'Back', exact: true });
  await back.press('Enter');
  await expect(search).toBeFocused();
  await expect(search).toHaveValue('');
  await expect(heading).toContainText('Credentials');
  await back.press('Enter');
  await expect(heading).toHaveText(/DTMF Commands$/);
  await expect(heading).toBeFocused();
  await back.press('Enter');
  await expect(homeHeading(page)).toBeFocused();
});

test('Controller Settings separates site and application configuration from System Settings security', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await installNavigationFixture(page, true);
  await page.goto('/');
  const main = page.getByRole('main');
  const settings = page.getByRole('navigation', { name: 'Menu', exact: true })
    .getByRole('button', { name: 'Controller Settings', exact: true });
  await expect(main.getByRole('button', { name: 'Station', exact: true })).toHaveCount(0);
  await expect(settings).not.toHaveAttribute('aria-haspopup', 'menu');
  await settings.press('Enter');
  await expect(main.getByRole('heading', { name: 'Application Settings', level: 1 })).toBeFocused();
  const sidebar = main.getByRole('navigation', { name: 'Settings categories' });
  const categories = main.locator('summary').filter({ hasText: /^Settings categories$/ });
  const editor = main.locator('.port-settings-content');
  await expect(categories).toBeVisible();
  const expandedEditor = await editor.boundingBox();
  await categories.press('Enter');
  await expect(categories).toBeFocused();
  await expect(sidebar).toHaveCount(0);
  expect((await editor.boundingBox()).width).toBeGreaterThan(expandedEditor.width);

  // A selection can arrive before the queued native toggle event is delivered.
  const disclosure = categories.locator('..');
  await disclosure.evaluate(details => {
    details.querySelector('summary').click();
    details.querySelector('button[aria-current="page"]').click();
  });
  await expect(disclosure).toHaveJSProperty('open', false);
  await expect(main.getByRole('heading', { name: 'Application Settings', level: 1 })).toBeFocused();

  await main.getByRole('searchbox', { name: 'Search settings' }).fill('General Settings');
  await main.getByRole('region', { name: 'Search results' })
    .getByRole('button', { name: /^General Settings/ }).press('Enter');
  await expect(main.getByRole('heading', { name: 'General Settings', level: 1 })).toBeFocused();
  await expect(sidebar).toHaveCount(0);
  await expect(categories).toBeVisible();
  await categories.press('Space');
  await expect(categories).toBeFocused();
  await expect(sidebar).toBeVisible();
  await expect(sidebar.getByRole('heading', { name: 'Application', exact: true })).toBeVisible();
  await expect(sidebar.getByRole('heading', { name: 'Security', exact: true })).toHaveCount(0);
  await sidebar.getByRole('button', { name: 'General Settings', exact: true }).press('Enter');
  await expect(main.getByRole('heading', { name: 'General Settings', exact: true, level: 1 })).toBeFocused();
  await expect(sidebar).toHaveCount(0);
  await categories.press('Enter');
  await expect(sidebar.getByRole('button', { name: 'General Settings', exact: true })).toHaveAttribute('aria-current', 'page');
  await expect(page).toHaveTitle('General Settings | Hilltop repeater');
  await main.getByRole('searchbox', { name: 'Search settings' }).fill('microphone');
  await main.getByRole('region', { name: 'Search results' }).getByRole('button', { name: /^Microphone/ }).press('Enter');
  await expect(main.getByRole('heading', { name: 'Application Settings', level: 1 })).toBeFocused();
  await expect(sidebar).toHaveCount(0);
  await main.getByRole('button', { name: 'Back', exact: true }).press('Enter');
  await expect(homeHeading(page)).toBeFocused();
  await enterPortSettings(page, 'Hilltop port');
  await expect(page).toHaveTitle('General Settings | Hilltop port | Hilltop repeater');
  await expect(main.getByRole('navigation', { name: 'Settings categories' })
    .getByRole('heading', { name: 'Application', exact: true })).toHaveCount(0);
});

for (const count of [1, 2]) {
  test('Home config opens the selected port Interface among ' + count, async ({ page }) => {
    const roster = '/api/v1/configuration/ports/';
    const site = '/api/v1/configuration/site/';
    const profile = '/api/v1/profiles/interface/';
    const schema = '/api/v1/schemas/interface/';
    const available = [
      ['be09725c-7817-4c84-9521-6a70bd882612', 'Repeater'],
      ['ca29efde-b552-4e3f-80a0-b9247ba9df33', 'Hilltop'],
    ].slice(0, count);
    const monitor = 'b60fd011-01d3-4f91-a41f-729e2157f355';
    const link = href => ({ href });
    const resources = {
      [site]: { configuration: {}, _links: { 'rpt:interface': link(site + 'interface/') } },
      [roster]: { _links: { item: [...available.map(([id]) => id), monitor].map(id => link(roster + id + '/')) } },
      [roster + monitor + '/']: { id: monitor, configuration: { name: 'Monitor' }, _links: {} },
      [profile]: { _links: { describedby: link(schema) } },
      [schema]: { type: 'object', properties: { configuration: { type: 'object', properties: {
        device: { type: 'string' },
      } } } },
    };
    for (const [id, name] of available) {
      const port = roster + id + '/';
      resources[port] = { id, configuration: { name }, _links: { 'rpt:interface': link(port + 'interface/') } };
      resources[port + 'interface/'] = { configuration: { device: name }, _links: { profile: link(profile) } };
    }
    const requested = [];
    page.on('request', request => requested.push(new URL(request.url()).pathname));
    await installFixture(page, { resources });
    await page.goto('/');
    const radio = page.getByRole('button', { name: 'Radio', exact: true });
    await expect(radio).toHaveCount(0);
    const [id, name] = available.at(-1);
    await openPortTask(page, name, 'Radio', 'Interface');
    await expect(page).toHaveURL(new RegExp('task=interface&port=' + id + '$'));
    await expect(page.getByRole('heading', { name: 'Radio · Interface', exact: true })).toBeFocused();
    await expect.poll(() => requested).toContain(roster + id + '/interface/');
    expect(requested).not.toContain(site + 'interface/');
  });
}


test('first settings navigation recovers a busy controller without refreshing the page', async ({ page }) => {
  const { rx } = await installNavigationFixture(page);
  let attempts = 0;
  await page.route('**' + rx, route => ++attempts === 1
    ? route.fulfill({ status: 503 }) : route.fallback());
  await page.goto('/?port=' + port);
  await page.evaluate(() => { document.body.dataset.fixtureNavigation = 'original'; });
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  await expect(panel.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true })).toHaveValue('-4');
  await expect(panel.getByText('The controller request failed.', { exact: true })).toHaveCount(0);
  await expect(page.locator('body')).toHaveAttribute('data-fixture-navigation', 'original');
  expect(attempts).toBe(2);
});

test('System Settings opens Security for controller accounts without appliance management', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await installNavigationFixture(page, true);
  await page.goto('/');
  await openNavigationPage(page, 'System Settings');
  const main = page.getByRole('main');
  const sidebar = main.getByRole('navigation', { name: 'Settings categories' });
  await expect(main.getByRole('heading', { name: 'Users and API Keys', level: 1 })).toBeFocused();
  await expect(sidebar.getByRole('heading', { name: 'Security', exact: true })).toBeVisible();
  await expect(sidebar.getByRole('heading', { name: 'Application', exact: true })).toHaveCount(0);
  await expect(sidebar.getByRole('button', { name: 'Users and API Keys', exact: true })).toHaveAttribute('aria-current', 'page');
  for (const name of ['Roles', 'User Groups']) {
    await sidebar.getByRole('button', { name, exact: true }).press('Enter');
    await expect(main.getByRole('heading', { name, exact: true, level: 1 })).toBeFocused();
    await expect(sidebar).toHaveCount(0);
    await main.locator('summary').filter({ hasText: /^Settings categories$/ }).press('Enter');
    await expect(sidebar.getByRole('button', { name, exact: true })).toHaveAttribute('aria-current', 'page');
  }
});
