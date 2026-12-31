import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { enterPortSettings, homeHeading, homeActionName, installFixture, openHomePortActions, openNavigationPage, port, selectPortSetting } from './fixture.js';
import { installRadio } from './radio-fixture.js';

test('the site header sticks while scrolling Home and hides in Settings', async ({ page }) => {
  await installFixture(page);
  await page.setViewportSize({ width: 320, height: 600 });
  await page.goto('/');
  const banner = page.getByRole('banner');
  await page.getByRole('button', { name: '2 m repeater', exact: true }).click();
  await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
  await expect.poll(() => page.evaluate(() => window.scrollY)).toBeGreaterThan(30);
  await expect.poll(async () => (await banner.boundingBox()).y).toBe(0);
  await openNavigationPage(page, 'Settings');
  const heading = page.getByRole('heading', { name: 'Application Settings', level: 1 });
  await expect(heading).toBeFocused();
  await expect(banner).toHaveCount(0);
  await expect(page.getByRole('region', { name: 'Radio connection' })).toHaveCount(0);
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(homeHeading(page)).toBeFocused();
  await expect(banner).toBeVisible();
});

test('Settings hides the docked radio without disconnecting its audio', async ({ page }) => {
  await installRadio(page);
  await page.goto('/');
  const card = await openHomePortActions(page);
  await card.getByRole('menuitem', { name: homeActionName('2 m repeater', 'Connect to') }).press('Enter');
  const dock = page.getByRole('region', { name: 'Radio connection' });
  await expect(dock.getByText(/^Connected to /)).toBeVisible();
  const audio = page.locator('.workspace-radio audio');
  const stream = await audio.evaluateHandle(element => element.srcObject);
  try {
    await openNavigationPage(page, 'Settings');
    await expect(page.getByRole('heading', { name: 'Application Settings', level: 1 })).toBeVisible();
    await expect(page.getByRole('banner')).toHaveCount(0);
    await expect(dock).toHaveCount(0);
    expect(await audio.evaluate((element, source) => source != null && element.srcObject === source, stream)).toBe(true);
    await page.getByRole('button', { name: 'Back', exact: true }).click();
    await expect(dock.getByText(/^Connected to /)).toBeVisible();

    const settings = page.getByRole('button', { name: homeActionName('2 m repeater', 'Settings for') });
    await settings.click();
    await expect(page.getByRole('heading', { name: 'General Settings', level: 1 })).toBeVisible();
    await expect(page.getByRole('banner')).toHaveCount(0);
    await expect(dock).toHaveCount(0);
    expect(await audio.evaluate((element, source) => source != null && element.srcObject === source, stream)).toBe(true);
    await page.getByRole('button', { name: 'Back', exact: true }).click();
    await expect(dock.getByText(/^Connected to /)).toBeVisible();
    const disconnect = page.getByRole('button', { name: homeActionName('2 m repeater', 'Disconnect from') });
    await disconnect.press('Enter');
    await expect(dock.getByText(/^Connected to /)).toHaveCount(0);
    await page.unrouteAll({ behavior: 'wait' });
  } finally {
    await stream.dispose();
  }
});

test('Messages is a standalone screen with a Back button', async ({ page }) => {
  await installFixture(page);
  await page.goto('/?view=voice-messaging');
  const main = page.getByRole('main');
  await expect(main.getByRole('heading', { name: 'Messages', level: 1 })).toBeVisible();
  await expect(page.getByRole('banner')).toHaveCount(0);
  await expect(page.getByRole('region', { name: 'Radio connection' })).toHaveCount(0);
  await main.getByRole('button', { name: 'Back', exact: true }).press('Enter');
  await expect(homeHeading(page)).toBeFocused();
  await expect(page.getByRole('banner')).toBeVisible();
});

for (const multiport of [false, true]) {
  test((multiport ? 'Multiport' : 'Single-port') + ' Site Settings puts a General-only Station first', async ({ page }) => {
    await installFixture(page, { resources: {
      '/api/v1/configuration/site/': { configuration: { name: 'River County Radio', multiport }, _links: {} },
    } });
    await page.goto('/');
    await openNavigationPage(page, 'Settings');
    const categories = page.getByRole('navigation', { name: 'Settings categories', exact: true });
    const first = categories.getByRole('heading', { level: 2 }).first();
    await expect(first).toHaveText('Station');
    const station = first.locator('..');
    await expect(station.getByRole('button')).toHaveText(['General Settings']);
    await expect(categories.getByRole('heading', { name: 'Radio', exact: true })).toHaveCount(multiport ? 0 : 1);
    await station.getByRole('button', { name: 'General Settings', exact: true }).press('Enter');
    await expect(page.getByRole('main').getByRole('heading', { name: 'General Settings', level: 1 })).toBeVisible();
    await expect(page).not.toHaveURL(/port=/);
  });
}

test('Ports in Settings starts collapsed and opens each configured port with a way back', async ({ page }) => {
  const roster = '/api/v1/configuration/ports/';
  const second = '39c2c1c3-ce02-4078-9c72-46c87f643d70';
  await installFixture(page, { resources: {
    '/api/v1/configuration/site/': { configuration: { name: 'River County Radio', multiport: true }, _links: {} },
    [roster]: { _links: { item: [port, second].map(id => ({ href: roster + id + '/' })) } },
    [roster + second + '/']: { id: second, key: 'uhf', configuration: { name: 'UHF link', enabled: false }, _links: {} },
  } });
  await page.goto('/');
  await openNavigationPage(page, 'Settings');
  await selectPortSetting(page, 'General Settings');
  const main = page.getByRole('main');
  await expect(main.getByRole('heading', { level: 1, name: 'General Settings' })).toBeVisible();
  const origin = page.url();
  const categories = main.getByRole('navigation', { name: 'Settings categories', exact: true });
  if (!await categories.isVisible()) await main.locator('summary').filter({ hasText: /^Settings categories$/ }).press('Enter');
  const heading = categories.getByRole('heading', { name: 'Ports', level: 2, exact: true });
  const toggle = heading.getByRole('button', { name: 'Ports', exact: true });
  const section = heading.locator('..');
  const entries = [['2 m repeater', port], ['UHF link', second]];
  await expect(toggle).toHaveAttribute('aria-expanded', 'false');
  for (const name of ['Add Port', ...entries.map(([name]) => name)]) {
    await expect(section.getByRole('button', { name, exact: true })).toHaveCount(0);
  }
  await toggle.press('Enter');
  await expect(toggle).toHaveAttribute('aria-expanded', 'true');
  await expect(section.getByRole('button').nth(1)).toHaveAccessibleName('Add Port');
  for (const [name, id] of entries) {
    const entry = section.getByRole('button', { name, exact: true });
    await entry.press('Enter');
    await expect.poll(() => new URL(page.url()).searchParams.get('port')).toBe(id);
    await expect(main.getByRole('heading', { level: 1, name: 'General Settings' })).toBeVisible();
    await main.getByRole('button', { name: 'Back', exact: true }).press('Enter');
    await expect(page).toHaveURL(origin);
    await expect(toggle).toHaveAttribute('aria-expanded', 'true');
    await expect(entry).toBeFocused();
  }
});

test('site DTMF Credentials remain available after visiting port settings', async ({ page }) => {
  const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const api = '/api/v1';
  const site = api + '/configuration/site/';
  const command = site + 'command/settings/';
  const credentials = command + 'credentials/';
  const openapi = api + '/openapi.json';
  const link = href => ({ href });
  const definition = (profile, node, definitions = {}) => {
    const profileUrl = api + '/profiles/' + profile + '/';
    const schema = api + '/schemas/' + profile + '/';
    return {
      [profileUrl]: { profile, _links: { describedby: link(schema) } },
      [schema]: { type: 'object', properties: { configuration: node }, $defs: definitions },
    };
  };
  const options = { type: 'object', properties: { terminator: $defs.commandSettings.properties.terminator } };
  const { lock_hash } = $defs.commandSettings.properties.admin.properties;
  const admin = { type: 'object', properties: { admin: { type: 'object', properties: { lock_hash } } } };
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + '/configuration/ports/'),
      'rpt:status': link(api + '/status/'), describedby: link(openapi) } },
    [openapi]: { servers: [{ url: api }], paths: {
      [credentials.slice(api.length)]: { get: {}, patch: {
        parameters: [{ name: 'If-Match', in: 'header', required: true }],
        requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
      } },
    } },
    [site]: { configuration: { name: 'River County Radio' }, _links: { 'rpt:command': link(command) } },
    [command]: { configuration: { terminator: '#' }, _links: {
      self: link(command), profile: link(api + '/profiles/command/'), 'rpt:credentials': link(credentials),
    } },
    ...definition('command', options, { dtmfTerminator: $defs.dtmfTerminator }),
    ...definition('command-credentials', admin),
  } });
  await page.route('**' + credentials, route => {
    expect(route.request().method()).toBe('GET');
    return route.fulfill({ headers: { ETag: '"command-credentials-1"' }, json: {
      meta: { credentials: { lock_configured: true }, secrets_state: 'ready' },
      _links: { self: link(credentials), profile: link(api + '/profiles/command-credentials/') },
    } });
  });
  const heading = page.getByRole('main').getByRole('heading', { level: 1 });
  const lock = page.getByRole('combobox', { name: /Change.*DTMF lock credential hash/ });
  const categories = page.getByRole('navigation', { name: 'Settings categories', exact: true });
  const credentialsButton = categories.getByRole('button', { name: 'Credentials', exact: true });
  const checkSiteCredentials = async () => {
    await openNavigationPage(page, 'Settings', 'DTMF Commands');
    await openNavigationPage(page, 'Station', 'DTMF Commands', 'Credentials');
    await expect(heading).toHaveText(/DTMF Commands.*Credentials/);
    await expect(lock).toHaveValue('omit');
    await expect(page).not.toHaveURL(/port=/);
    await page.locator('summary').filter({ hasText: /^Settings categories$/ }).press('Enter');
    await expect(credentialsButton).toHaveAttribute('aria-current', 'page');
  };

  await page.goto('/');
  await checkSiteCredentials();
  await openNavigationPage(page, 'Home');
  await enterPortSettings(page);
  await expect(heading).toHaveText('General Settings');
  await expect(lock).toHaveCount(0);
  await expect(credentialsButton).toHaveCount(0);
  await openNavigationPage(page, 'Home');
  await checkSiteCredentials();
});
