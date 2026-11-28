import { expect, test } from './runner.js';
import { installFixture } from './fixture.js';

test('configuration tabs select on Enter, load on demand and keep an edited draft', async ({ page }) => {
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

  const tabs = page.getByRole('tablist', { name: 'Configuration tasks' });
  const general = tabs.getByRole('tab', { name: 'General', exact: true });
  const radio = tabs.getByRole('tab', { name: 'Radio & Audio', exact: true });
  await expect(tabs.getByRole('tab')).toHaveCount(2);
  await expect(general).toHaveAttribute('aria-selected', 'true');
  await general.focus();
  for (const [key, focused, other] of [
    ['ArrowLeft', radio, general],
    ['ArrowRight', general, radio],
    ['ArrowRight', radio, general],
    ['ArrowLeft', general, radio],
  ]) {
    await page.keyboard.press(key);
    await expect(focused).toBeFocused();
    await expect(focused).toHaveAttribute('tabindex', '0');
    await expect(other).toHaveAttribute('tabindex', '-1');
    await expect(general).toHaveAttribute('aria-selected', 'true');
    await expect(radio).toHaveAttribute('aria-selected', 'false');
  }
  await expect(page.getByRole('tabpanel', { name: 'General' })).toBeVisible();
  expect(requested).not.toContain(rx);
  await page.keyboard.press('End');
  await expect(radio).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(radio).toHaveAttribute('aria-selected', 'true');
  const radioPanel = page.getByRole('tabpanel', { name: 'Radio & Audio' });
  await expect(radioPanel.getByRole('option', { name: /^(Interface|Rig control)$/ })).toHaveCount(0);
  await radio.press('Tab');
  await expect(radioPanel).toBeFocused();
  const input = radioPanel.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  await expect(input).toHaveValue('-4');
  await input.fill('-12');

  await radio.focus();
  await page.keyboard.press('Home');
  await expect(general).toBeFocused();
  await expect(radio).toHaveAttribute('aria-selected', 'true');
  await expect(input).toHaveValue('-12');
  await page.keyboard.press('Space');
  await expect(general).toHaveAttribute('aria-selected', 'true');
  await expect(radioPanel).toHaveCount(0);
  await expect(page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true })).toHaveCount(0);
  await page.keyboard.press('End');
  await expect(radio).toBeFocused();
  await expect(general).toHaveAttribute('aria-selected', 'true');
  await page.keyboard.press('Space');
  await expect(radio).toHaveAttribute('aria-selected', 'true');
  await expect(input).toHaveValue('-12');
  await expect(page.getByRole('tabpanel')).toHaveCount(1);
  expect(requested.filter(path => path === rx)).toHaveLength(1);
  expect(requested).not.toContain(maintenance);
  expect(requested).not.toContain(rig);
  expect(requested).not.toContain(device);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
  const overview = page.getByRole('navigation').getByRole('link', { name: 'Overview' });
  const scope = page.getByRole('combobox', { name: 'Site or port' });
  for (const target of [overview, scope, general, radio, input]) {
    const box = await target.boundingBox();
    expect(box.width).toBeGreaterThanOrEqual(48);
    expect(box.height).toBeGreaterThanOrEqual(48);
  }
  expect(await page.locator('meta[name="viewport"]').getAttribute('content')).toContain('viewport-fit=cover');
});
