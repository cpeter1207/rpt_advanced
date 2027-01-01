import { expect, test } from './runner.js';
import { installFixture, openNavigationPage, port, selectPortSetting } from './fixture.js';

const site = '/api/v1/configuration/site/';
const owner = '/api/v1/configuration/ports/' + port + '/';
const link = href => ({ href });
const portProfile = '/api/v1/profiles/port/';
const portSchema = '/api/v1/schemas/port/';
const radio = owner + 'radio/';
const protocols = owner + 'protocols/';
const portStation = {
  announcements: owner + 'announcements/',
  alarms: owner + 'alarms/',
  'tx-hangtimes': owner + 'radio/tx/signaling/',
  'telemetry-settings': owner + 'telemetry-settings/',
};

async function stationFixture(page, multiport) {
  const requested = [];
  page.on('request', request => requested.push(new URL(request.url()).pathname));
  await installFixture(page, { resources: {
    [site]: { configuration: { name: 'Hilltop site', multiport }, _links: {
      'rpt:announcements': link(site + 'announcements/'),
      'rpt:alarms': link(site + 'alarms/'),
    } },
    [owner]: { id: port, key: 'hilltop', configuration: {
      name: '2 m repeater', callsign: 'N0CALL', language: 'en-GB', enabled: true,
    }, _links: {
      profile: link(portProfile),
      'rpt:announcements': link(portStation.announcements), 'rpt:alarms': link(portStation.alarms),
      'rpt:tx-signaling': link(portStation['tx-hangtimes']),
      'rpt:telemetry-settings': link(portStation['telemetry-settings']),
      'rpt:radio': link(radio), 'rpt:protocols': link(protocols),
    } },
    [site + 'announcements/']: { _links: { item: [] } },
    [portStation.announcements]: { _links: { item: [] } },
    [radio]: { configuration: { duplex_mode: 'half', parrot: false }, _links: {} },
    [protocols]: { _links: {} },
    [portProfile]: { profile: 'port', _links: { describedby: link(portSchema) } },
    [portSchema]: { title: 'port', type: 'object', properties: { configuration: {
      type: 'object', properties: {
        name: { type: 'string' }, callsign: { type: 'string' }, language: { type: 'string' }, enabled: { type: 'boolean' },
      },
    } } },
  } });
  return requested;
}

test('single-port Settings hides port Station editors from navigation, search and direct URLs', async ({ page }) => {
  const requested = await stationFixture(page, false);
  await page.goto('/');
  await openNavigationPage(page, 'Controller Settings');
  const categories = page.getByRole('navigation', { name: 'Settings categories', exact: true });
  await expect(categories.getByRole('heading', { name: 'Station', exact: true })).toBeVisible();
  await expect(categories.getByRole('heading', { name: 'Port Station Settings', exact: true })).toHaveCount(0);
  await expect(categories.getByRole('button', { name: 'Port settings', exact: true })).toBeVisible();
  for (const category of ['Equipment', 'Radio', 'Links and Phone Patch']) {
    await expect(categories.getByRole('heading', { name: category, exact: true })).toBeVisible();
  }

  await page.getByRole('searchbox', { name: 'Search settings' }).fill('Periodic Announcements');
  const results = page.getByRole('region', { name: 'Search results' });
  const announcements = results.getByRole('button', { name: /^Periodic Announcements/ });
  await expect(results).not.toHaveAttribute('aria-busy', 'true');
  await expect(announcements).toHaveCount(1);
  const stationResources = [portStation.announcements, portStation.alarms, portStation['telemetry-settings']];
  expect(requested.filter(path => stationResources.includes(path))).toEqual([]);
  await announcements.press('Enter');
  await expect(page).toHaveURL(/task=announcements$/);
  await expect.poll(() => requested).toContain(site + 'announcements/');

  // Search may read TX signaling to discover radio controls. The blocked hangtime URL must not read it.
  const beforeDirectLinks = requested.length;
  for (const task of Object.keys(portStation)) {
    await page.goto(`/?view=configuration&task=${task}&port=${port}`);
    await expect(page.getByRole('heading', { level: 1, name: 'Port settings', exact: true })).toBeVisible();
    await expect(page).toHaveURL(new RegExp('view=configuration&port=' + port + '$'));
  }
  await expect.poll(() => requested).toContain(radio);
  expect(requested.slice(beforeDirectLinks).filter(path => Object.values(portStation).includes(path))).toEqual([]);
  await selectPortSetting(page, 'Accounts');
  await expect.poll(() => requested).toContain(protocols);
});

test('multiport Settings still opens the port Station editor from its URL', async ({ page }) => {
  const requested = await stationFixture(page, true);
  await page.goto(`/?view=configuration&task=announcements&port=${port}`);
  await expect(page.getByRole('heading', { level: 1, name: 'Station · Periodic Announcements', exact: true })).toBeVisible();
  await expect.poll(() => requested).toContain(portStation.announcements);
});

test('single-port Radio settings show port name and enable without Station metadata overrides', async ({ page }) => {
  await stationFixture(page, false);
  await page.goto(`/?view=configuration&port=${port}`);
  const settings = page.getByRole('region', { name: 'Port settings', exact: true });
  await expect(settings.getByText('2 m repeater', { exact: true })).toBeVisible();
  await expect(settings.getByText('N0CALL', { exact: true })).toHaveCount(0);
  await expect(settings.getByText('en-GB', { exact: true })).toHaveCount(0);
  await expect(settings.getByText('On', { exact: true })).toBeVisible();
  await page.getByRole('searchbox', { name: 'Search settings' }).fill('Callsign');
  await expect(page.getByRole('region', { name: 'Search results' })).toContainText('No settings match your search.');
});
