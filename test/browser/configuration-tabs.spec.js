import { expect, test } from './runner.js';
import { installFixture } from './fixture.js';

async function installNavigationFixture(page) {
  const site = '/api/v1/configuration/site/';
  const rx = site + 'rx/audio/';
  const radio = site + 'radio/';
  const rxProfile = '/api/v1/profiles/rx-audio/';
  const rxSchema = '/api/v1/schemas/rx-audio/';
  const maintenance = '/api/v1/maintenance/';
  const command = site + 'command/settings/';
  const credentials = command + 'credentials/';
  const rig = site + 'control/';
  const device = site + 'interface/';
  const link = href => ({ href });
  const requested = [];
  page.on('request', request => requested.push(new URL(request.url()).pathname));
  await installFixture(page, { resources: {
    '/api/v1/': { _links: { 'rpt:site': link(site), describedby: link('/api/v1/openapi.json') } },
    [site]: { configuration: { name: 'Hilltop repeater' }, _links: {
      'rpt:rx-audio': link(rx), 'rpt:radio': link(radio), 'rpt:maintenance': link(maintenance),
      'rpt:control': link(rig), 'rpt:interface': link(device), 'rpt:command': link(command),
      'rpt:sections': [link(radio), link(rx), link(maintenance), link(rig), link(device), link(command)],
    } },
    [radio]: { configuration: {}, _links: {} },
    [command]: { configuration: {}, _links: { self: link(command), 'rpt:credentials': link(credentials) } },
    [credentials]: { meta: { credentials: {}, secrets_state: 'ready' }, _links: { self: link(credentials) } },
    [rxProfile]: { profile: 'rx-audio', _links: { describedby: link(rxSchema) } },
    [rxSchema]: { type: 'object', properties: { configuration: {
      type: 'object', properties: { input_gain_db: { type: 'number' } },
    } } },
    '/api/v1/openapi.json': { servers: [{ url: '/api/v1/' }], paths: {
      '/configuration/site/rx/audio/': { get: {}, patch: {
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

test('mobile popup navigation leaves the page in place and preserves a lazy settings draft', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  const { requested, rx, maintenance, rig, device } = await installNavigationFixture(page);
  await page.goto('/?view=configuration');

  const main = page.getByRole('main');
  await expect(main.getByRole('heading', { level: 1, name: 'General' })).toBeVisible();
  await expect(main.getByRole('heading', { name: 'Site settings', exact: true, level: 2 })).toBeVisible();
  await expect(main.getByRole('heading', { name: 'Radio mode and timing', exact: true, level: 2 })).toBeVisible();
  await expect(main.getByRole('alert').filter({ hasText: 'This action or resource is unavailable.' })).toHaveCount(2);
  const layout = async () => [await main.boundingBox(), await page.getByRole('banner').boundingBox()];
  const closedLayout = await layout();
  const menuButton = page.getByRole('button', { name: 'Menu', exact: true });
  const popup = page.getByRole('menu');
  const item = name => popup.getByRole('menuitem', { name, exact: true });
  await expect(menuButton).toHaveAttribute('aria-haspopup', 'menu');
  await expect(menuButton).toHaveAttribute('aria-expanded', 'false');
  await expect(popup).toHaveCount(0);
  await menuButton.press('Enter');
  await expect(menuButton).toHaveAttribute('aria-expanded', 'true');
  await expect(popup).toBeVisible();
  await expect(item('Home')).toBeFocused();
  expect(await layout()).toEqual(closedLayout);
  await expect(item('Configuration')).toHaveCount(0);
  await expect(page.getByRole('tablist')).toHaveCount(0);
  await expect(item('RX audio')).toHaveCount(0);
  expect(requested).not.toContain(rx);

  await page.keyboard.press('ArrowDown');
  await expect(item('General')).toBeFocused();
  await expect(item('General')).toHaveAttribute('href', '?view=configuration');
  await page.keyboard.press('ArrowDown');
  await expect(item('Radio')).toBeFocused();
  await expect(item('Radio')).toHaveAttribute('aria-haspopup', 'menu');
  await page.keyboard.press('ArrowRight');
  await expect(item('Receive')).toBeFocused();
  await expect(item('Receive')).toHaveAttribute('aria-haspopup', 'menu');
  await expect(item('RX audio')).toHaveCount(0);
  await page.keyboard.press('ArrowRight');
  await expect(item('RX audio')).toBeFocused();
  await expect(item('Back')).toBeVisible();
  expect(await layout()).toEqual(closedLayout);
  await page.keyboard.press('Escape');
  await expect(item('Receive')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(item('Radio')).toBeFocused();
  await expect(item('RX audio')).toHaveCount(0);
  await item('Radio').press('Space');
  await item('Back').press('Enter');
  await expect(item('Radio')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(menuButton).toBeFocused();
  await expect(popup).toHaveCount(0);
  await menuButton.press('ArrowUp');
  await expect(item('Settings')).toBeFocused();
  await page.keyboard.press('Home');
  await expect(item('Home')).toBeFocused();
  await page.keyboard.press('End');
  await expect(item('Settings')).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(popup).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Sign out', exact: true })).toBeFocused();

  await menuButton.press('ArrowDown');
  await expect(item('Home')).toBeFocused();
  for (const target of [menuButton, item('General'), item('Radio')]) {
    const box = await target.boundingBox();
    expect(box?.width).toBeGreaterThanOrEqual(48);
    expect(box?.height).toBeGreaterThanOrEqual(48);
  }
  await item('Radio').press('Enter');
  await expect(item('Interface')).toHaveCount(0);
  await expect(item('Rig control')).toHaveCount(0);
  await item('Receive').press('Enter');
  await expect(item('RX audio')).toHaveAttribute('href', '?view=configuration&task=rx-audio');
  await item('RX audio').press('Enter');
  await expect(page).toHaveURL(/view=configuration&task=rx-audio$/);
  await expect(popup).toHaveCount(0);
  await expect(menuButton).toHaveAttribute('aria-expanded', 'false');
  await expect(page.getByRole('heading', { level: 1, name: 'Radio · RX audio', exact: true })).toBeFocused();
  const input = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  await expect(input).toHaveValue('-4');
  await input.fill('-12');

  await page.goBack();
  await expect(page).toHaveURL(/view=configuration$/);
  await expect(input).toHaveCount(0);
  await page.goForward();
  await expect(page.getByRole('heading', { level: 1, name: 'Radio · RX audio', exact: true })).toBeFocused();
  await expect(input).toHaveValue('-12');
  expect(requested.filter(path => path === rx)).toHaveLength(1);
  expect(requested).not.toContain(maintenance);
  expect(requested).not.toContain(rig);
  expect(requested).not.toContain(device);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
  expect(await page.locator('meta[name="viewport"]').getAttribute('content')).toContain('viewport-fit=cover');

  await page.goto('/?view=configuration&task=interface&part=credentials');
  await expect(page).toHaveURL(/view=configuration$/);
  await expect(page.getByRole('heading', { level: 1, name: 'General' })).toBeVisible();
});


test('desktop configuration categories open a separate menu without moving the page', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  const { requested, rx } = await installNavigationFixture(page);
  await page.goto('/?view=configuration');
  const main = page.getByRole('main');
  await expect(main.getByRole('heading', { name: 'General', level: 1 })).toBeVisible();
  await expect(main.getByRole('heading', { name: 'Site settings', exact: true, level: 2 })).toBeVisible();
  await expect(main.getByRole('heading', { name: 'Radio mode and timing', exact: true, level: 2 })).toBeVisible();
  await expect(main.getByRole('alert').filter({ hasText: 'This action or resource is unavailable.' })).toHaveCount(2);
  const layout = async () => [await main.boundingBox(), await page.getByRole('banner').boundingBox()];
  const closedLayout = await layout();
  const nav = page.getByRole('navigation', { name: 'Menu', exact: true });
  const radio = nav.getByRole('button', { name: 'Radio', exact: true });
  const popup = page.getByRole('menu');
  const receive = page.getByRole('menu', { name: 'Radio', exact: true }).getByRole('menuitem', { name: 'Receive', exact: true });
  const receiveAudio = page.getByRole('menu', { name: 'Receive', exact: true }).getByRole('menuitem', { name: 'RX audio', exact: true });
  await expect(nav.getByRole('link', { name: 'Home', exact: true })).toBeVisible();
  await expect(radio).toHaveAttribute('aria-haspopup', 'menu');
  await expect(popup).toHaveCount(0);
  await radio.press('ArrowDown');
  await expect(radio).toHaveAttribute('aria-expanded', 'true');
  await expect(receive).toBeFocused();
  await receive.press('ArrowRight');
  await expect(receiveAudio).toBeFocused();
  expect(await layout()).toEqual(closedLayout);
  expect(requested).not.toContain(rx);
  await receiveAudio.press('Escape');
  await expect(receive).toBeFocused();
  await receive.press('Escape');
  await expect(popup).toHaveCount(0);
  await expect(radio).toBeFocused();
  await radio.press('Space');
  await receive.press('Enter');
  await receiveAudio.press('Enter');
  await expect(popup).toHaveCount(0);
  await expect(page).toHaveURL(/view=configuration&task=rx-audio$/);
  await expect(main.getByRole('heading', { name: 'Radio · RX audio', level: 1 })).toBeFocused();

  await radio.press('Enter');
  await receive.press('Enter');
  await expect(receiveAudio).toHaveAttribute('aria-current', 'page');
  await receiveAudio.press('Escape');
  await receive.press('Escape');

  const automation = nav.getByRole('button', { name: 'Messages & Automation', exact: true });
  const automationPopup = page.getByRole('menu', { name: 'Messages & Automation', exact: true });
  const command = automationPopup.getByRole('menuitem', { name: 'DTMF and commands', exact: true });
  await automation.press('Enter');
  await command.press('Enter');
  await expect(main.getByRole('heading', { name: 'Messages & Automation · DTMF and commands', level: 1 })).toBeFocused();

  await expect(main.getByRole('alert')).toHaveText('This action or resource is unavailable.');
  const automationLayout = await layout();
  await automation.press('ArrowDown');
  await expect(command).toBeFocused();
  await expect(command).toHaveAttribute('aria-haspopup', 'menu');
  await command.press('ArrowRight');
  const commandPopup = page.getByRole('menu', { name: 'DTMF and commands', exact: true });
  const settings = commandPopup.getByRole('menuitem', { name: 'Settings', exact: true });
  const credentials = commandPopup.getByRole('menuitem', { name: 'Credentials', exact: true });
  await expect(settings).toBeFocused();
  await expect(automationPopup).toBeVisible();
  expect(await layout()).toEqual(automationLayout);
  await settings.press('Escape');
  await expect(command).toBeFocused();
  await expect(commandPopup).toHaveCount(0);
  await command.press('Escape');
  await expect(automation).toBeFocused();
  await expect(automationPopup).toHaveCount(0);

  await automation.click();
  await command.click();
  await credentials.click();
  await expect(page.getByRole('menu')).toHaveCount(0);
  const location = '?view=configuration&task=command&part=credentials';
  expect(new URL(page.url()).search).toBe(location);
  const credentialsHeading = main.getByRole('heading', {
    name: 'Messages & Automation · DTMF and commands · Credentials', level: 1,
  });
  await expect(credentialsHeading).toBeFocused();
  await page.goto('/' + location);
  await expect(credentialsHeading).toBeVisible();
  expect(new URL(page.url()).search).toBe(location);
});
