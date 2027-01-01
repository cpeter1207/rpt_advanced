import { expect, test } from './runner.js';
import { enterPortSettings, installFixture, openNavigationPage, port } from './fixture.js';

async function installSearchFixture(page, singlePort) {
  const prefix = '/api/v1';
  const owner = prefix + '/configuration/ports/' + port + '/';
  const tx = owner + 'radio/tx/audio/';
  const protocols = owner + 'protocols/';
  const accounts = protocols + 'echolink/';
  const rx = owner + 'radio/rx/audio/';
  const openapi = prefix + '/openapi.json';
  const output = prefix + '/schemas/tx-audio-settings/';
  const input = prefix + '/schemas/rx-audio-settings/';
  const profile = prefix + '/profiles/tx-audio/';
  const effective = prefix + '/effective/ports/' + port + '/radio/tx/audio/';
  const link = href => ({ href });
  const schema = (key, field = { type: 'number', minimum: -20, maximum: 20 }) => ({ type: 'object', properties: {
    configuration: { type: 'object', properties: { [key]: field } },
  } });
  const write = reference => ({ requestBody: { content: {
    'application/hal+json': { schema: { $ref: reference } },
  } } });
  await installFixture(page, { resources: {
    [prefix + '/']: { _links: {
      'rpt:site': link(prefix + '/configuration/site/'), 'rpt:ports': link(prefix + '/configuration/ports/'),
      'rpt:status': link(prefix + '/status/'), describedby: link(openapi),
    } },
    ...(singlePort && { [prefix + '/configuration/site/']: {
      configuration: { name: 'River County Radio', multiport: false }, _links: {},
    } }),
    [owner]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' }, _links: {
      self: link(owner), 'rpt:status': link(prefix + '/status/ports/' + port + '/'),
      'rpt:tx-audio': link(tx), 'rpt:rx-audio': link(rx), 'rpt:protocols': link(protocols),
    } },
    [protocols]: { _links: { self: link(protocols), 'rpt:echolink': link(accounts) } },
    [accounts]: { configuration: { members: [] }, _links: { self: link(accounts), item: [] } },
    [openapi]: { servers: [{ url: prefix }], paths: {
      [tx.slice(prefix.length)]: { get: {}, put: write(output) },
      [rx.slice(prefix.length)]: { get: {}, put: write(input) },
      [accounts.slice(prefix.length)]: { get: {}, post: {
        requestBody: { content: { 'application/hal+json': { schema: schema('callsign', { type: 'string' }) } } },
      } },
    } },
    [tx]: { _links: { self: link(tx), profile: link(profile), 'rpt:effective': link(effective) },
      configuration: { output_gain_db: 0 } },
    [profile]: { profile: 'tx-audio', _links: { describedby: link(output) } },
    [effective]: { effective: { output_gain_db: 0 } },
    [output]: schema('output_gain_db'),
    [input]: schema('input_gain_db'),
  } });
  return { protocols, input, output };
}

async function checkSettingsSearch(page, singlePort) {
  const { protocols, input, output } = await installSearchFixture(page, singlePort);
  let schemaReads = 0;
  page.on('request', request => {
    if ([output, input].includes(new URL(request.url()).pathname)) schemaReads += 1;
  });
  await page.setViewportSize({ width: 1440, height: 800 });
  await page.goto('/');
  if (singlePort) await openNavigationPage(page, 'Controller Settings');
  else await enterPortSettings(page);
  const sidebar = page.getByRole('navigation', { name: 'Settings categories' });
  await expect(sidebar.getByRole('heading', { level: 2 }).first()).toHaveText('Station');
  await expect(sidebar.getByRole('button').first()).toHaveAccessibleName('General Settings');
  if (singlePort) {
    await expect(sidebar.getByRole('heading', { name: 'Application', exact: true })).toBeVisible();
    await expect(sidebar.getByRole('heading', { name: 'Radio', exact: true })).toBeVisible();
    await expect(sidebar.getByRole('heading', { name: 'Links and Phone Patch', exact: true })).toBeVisible();
  }
  const search = page.getByRole('searchbox', { name: 'Search settings' });
  const results = page.getByRole('region', { name: 'Search results' });
  await search.press('Space');
  await expect(search).toHaveValue(' ');
  await expect(results).toHaveCount(0);
  expect(schemaReads).toBe(0);

  await search.fill('gain');
  const foundOutput = results.getByRole('button', { name: /output gain/i });
  const foundInput = results.getByRole('button', { name: /input gain/i });
  await expect(foundOutput).toBeVisible();
  await expect(foundInput).toBeVisible();
  await expect(foundOutput).toContainText(/Radio.*Transmit.*TX audio/i);
  await expect(search).toBeFocused();
  const loaded = schemaReads;
  await search.fill('input gain');
  await expect(foundOutput).toHaveCount(0);
  await expect(foundInput).toBeVisible();
  expect(schemaReads).toBe(loaded);
  await search.fill('no such field');
  await expect(results).toContainText('No settings match your search.');
  const priorPage = page.url();
  await page.getByRole('button', { name: 'Back', exact: true }).press('Enter');
  await expect(search).toHaveValue('');
  await expect(search).toBeFocused();
  await expect(results).toHaveCount(0);
  expect(page.url()).toBe(priorPage);

  await search.fill('output gain');
  await expect(foundOutput).toBeVisible();
  expect(schemaReads).toBe(loaded);
  await foundOutput.press('Enter');
  await expect(search).toHaveValue('');
  await expect(sidebar).toHaveCount(0);
  const disclosure = page.locator('summary').filter({ hasText: /^Settings categories$/ });
  await disclosure.press('Enter');
  await expect(sidebar.getByRole('button', { name: 'TX audio', exact: true })).toHaveAttribute('aria-current', 'page');
  await expect(results).toHaveCount(0);
  expect(new URL(page.url()).searchParams.get('port')).toBe(port);
  if (singlePort) {
    const accountRead = page.waitForRequest(request => new URL(request.url()).pathname === protocols);
    await sidebar.getByRole('button', { name: 'Accounts', exact: true }).click();
    await accountRead;
    await expect(page.getByRole('heading', { name: /Accounts$/, level: 1 })).toBeVisible();
    expect(new URL(page.url()).searchParams.get('port')).toBe(port);
    await expect(sidebar).toHaveCount(0);
    await disclosure.press('Enter');
    await expect(sidebar.getByRole('heading', { name: 'Application', exact: true })).toBeVisible();
  }
}

test('port settings search updates as you type and identifies each page',
  ({ page }) => checkSettingsSearch(page, false));

test('single-port Site Settings searches and opens the real radio and link editors',
  ({ page }) => checkSettingsSearch(page, true));

test('settings search keeps working when account discovery and one radio schema are unavailable', async ({ page }) => {
  const { protocols, input } = await installSearchFixture(page, false);
  const search = page.getByRole('searchbox', { name: 'Search settings', exact: true });
  const results = page.getByRole('region', { name: 'Search results', exact: true });
  const echoCallsign = results.getByRole('button', { name: /Callsign.*Accounts.*EchoLink/ });
  const openSearch = async query => {
    await page.goto('/');
    await enterPortSettings(page);
    await search.fill(query);
  };

  await openSearch('callsign');
  await expect(echoCallsign).toBeVisible();

  const unavailable = route => route.fulfill({ status: 503, json: { error: 'unavailable' } });
  await page.route('**' + protocols, unavailable);
  await openSearch('callsign');
  await expect(results.getByRole('alert')).toHaveText('Some settings could not be checked.');
  await expect(echoCallsign).toHaveCount(0);
  await search.fill('gain');
  await expect(results.getByRole('button', { name: /output gain/i })).toBeVisible();
  await expect(results.getByRole('button', { name: /input gain/i })).toBeVisible();

  await page.route('**' + input, unavailable);
  await openSearch('gain');
  await expect(results.getByRole('alert')).toHaveText('Some settings could not be checked.');
  await expect(results.getByRole('button', { name: /output gain/i })).toBeVisible();
  await expect(results.getByRole('button', { name: /input gain/i })).toHaveCount(0);
  await search.fill('callsign');
  await expect(echoCallsign).toHaveCount(0);
  await search.fill('accounts');
  await expect(results.getByRole('button', { name: /^Accounts/ })).toBeVisible();
});

test('Application Settings remain searchable when the controller advertises no settings resources', async ({ page }) => {
  await installFixture(page, { resources: { '/api/v1/': { _links: {} } } });
  await page.goto('/');
  await openNavigationPage(page, 'Controller Settings');
  const categories = page.getByRole('navigation', { name: 'Settings categories', exact: true });
  await expect(categories.getByRole('heading', { level: 2 })).toHaveText(['Application']);
  await expect(categories.getByRole('button', { name: 'Application Settings', exact: true })).toHaveAttribute('aria-current', 'page');
  const search = page.getByRole('searchbox', { name: 'Search settings', exact: true });
  await search.fill('Receive speaker volume');
  const results = page.getByRole('region', { name: 'Search results', exact: true });
  const volume = results.getByRole('button', { name: /Receive speaker volume/ });
  await expect(volume).toContainText(/Application.*Application Settings/);
  await volume.press('Enter');
  await expect(search).toHaveValue('');
  await expect(categories).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'Application Settings', level: 1 })).toBeFocused();
  await expect(page.getByRole('alert')).toHaveCount(0);
});
