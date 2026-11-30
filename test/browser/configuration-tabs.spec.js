import { expect, test } from './runner.js';
import { installFixture } from './fixture.js';

test('mobile navigation uses disclosures, loads only the selected settings and restores a draft', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  const site = '/api/v1/configuration/site/';
  const rx = site + 'rx/audio/';
  const rxProfile = '/api/v1/profiles/rx-audio/';
  const rxSchema = '/api/v1/schemas/rx-audio/';
  const maintenance = '/api/v1/maintenance/';
  const rig = site + 'control/';
  const device = site + 'interface/';
  const link = href => ({ href });
  const requested = [];
  page.on('request', request => requested.push(new URL(request.url()).pathname));
  await installFixture(page, { resources: {
    '/api/v1/': { _links: { 'rpt:site': link(site), describedby: link('/api/v1/openapi.json') } },
    [site]: { configuration: { name: 'Hilltop repeater' }, _links: {
      'rpt:rx-audio': link(rx), 'rpt:maintenance': link(maintenance),
      'rpt:control': link(rig), 'rpt:interface': link(device),
      'rpt:sections': [link(rx), link(maintenance), link(rig), link(device)],
    } },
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
  await page.goto('/?view=configuration');

  const nav = page.getByRole('navigation', { name: 'Menu', exact: true });
  const menu = nav.getByRole('button', { name: 'Menu', exact: true });
  await expect(menu).toHaveAttribute('aria-expanded', 'false');
  await menu.press('Enter');
  await expect(menu).toHaveAttribute('aria-expanded', 'true');
  const general = nav.getByRole('button', { name: 'General', exact: true });
  const radio = nav.getByRole('button', { name: 'Radio', exact: true });
  const receiveAudio = nav.getByRole('link', { name: 'RX audio', exact: true });
  await expect(general).toBeVisible();
  await expect(nav.getByRole('link', { name: 'Configuration', exact: true })).toHaveCount(0);
  await expect(page.getByRole('tablist')).toHaveCount(0);
  await expect(radio).toHaveAttribute('aria-expanded', 'false');
  await expect(receiveAudio).toHaveCount(0);
  expect(requested).not.toContain(rx);

  await radio.press('Enter');
  await expect(radio).toHaveAttribute('aria-expanded', 'true');
  await expect(radio).toBeFocused();
  await expect(receiveAudio).toBeVisible();
  await receiveAudio.press('Escape');
  await expect(radio).toHaveAttribute('aria-expanded', 'false');
  await expect(radio).toBeFocused();
  await expect(receiveAudio).toHaveCount(0);
  await radio.press('Space');
  await expect(nav.getByRole('link', { name: /^(Interface|Rig control)$/ })).toHaveCount(0);
  for (const target of [menu, general, radio, receiveAudio]) {
    const box = await target.boundingBox();
    expect(box?.width).toBeGreaterThanOrEqual(48);
    expect(box?.height).toBeGreaterThanOrEqual(48);
  }
  await receiveAudio.press('Enter');
  await expect(page).toHaveURL(/view=configuration&task=rx-audio$/);
  await expect(menu).toHaveAttribute('aria-expanded', 'false');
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
  await expect(page.getByRole('heading', { level: 1, name: 'General · Site settings' })).toBeVisible();
});
