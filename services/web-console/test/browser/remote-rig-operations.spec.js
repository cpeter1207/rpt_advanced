import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openNavigationPage, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1/';
const ports = api + 'configuration/ports/';
const owner = ports + port + '/';
const status = api + 'status/ports/' + port + '/';
const control = owner + 'control/';
const limits = owner + 'limits/';
const options = api + 'rig-control/options/';
const requests = api + 'operations/2452bb78-32d4-484a-937c-787a20c0671b/';
const link = href => ({ href });

async function rigFixture(page, { enabled = true, advertiseRadio = true } = {}) {
  await installFixture(page, { resources: {
    [api]: { _links: {
      'rpt:site': link(api + 'configuration/site/'), 'rpt:ports': link(ports), describedby: link('openapi.json'),
      'rpt:operations': link(api + 'operations/'), 'rpt:rig-control-options': link(options),
    } },
    [owner]: { id: port, configuration: { name: '2 m repeater' }, _links: {
      'rpt:status': link(status), 'rpt:control': link(control), 'rpt:limits': link(limits),
    } },
    [status]: { status: { active_revision: 'test-1', owner_generation: 3 } },
    [control]: { _links: { 'rpt:effective': link('effective/') } },
    [control + 'effective/']: { effective: { enabled, backend: 'hamlib', hamlib: { model: 'RIG_MODEL_IC7300' } } },
    [limits]: { _links: { 'rpt:effective': link('effective/') } },
    [limits + 'effective/']: { effective: {} },
    [options]: { backends: { hamlib: { model_capabilities: {} } } },
    [api + 'operations/']: { _links: { 'rpt:request': { href: requests + '{request}/', templated: true } } },
    [api + 'openapi.json']: { servers: [{ url: api }], paths: { '/operations/{boot}/{request}/': { get: {}, put: {
      parameters: [{ in: 'header', name: 'If-None-Match' }],
      requestBody: { content: { 'application/hal+json': { schema: {
        type: 'object', properties: { configuration: { type: 'object', properties: {
          action: advertiseRadio ? $defs.radioCommand : {
            type: 'object', properties: { action: { const: 'execute_dtmf' }, digits: { type: 'string' } },
          },
        } } }, $defs: { actionParameter: $defs.actionParameter },
      } } } },
    } } } },
  } });
}

for (const fixture of [
  { name: 'disabled remote rig', enabled: false, read: control + 'effective/' },
  { name: 'remote rig without advertised operations', advertiseRadio: false, read: limits + 'effective/' },
]) {
  test(`${fixture.name} has no tuning controls`, async ({ page }) => {
    await rigFixture(page, fixture);
    const loaded = page.waitForResponse(response => new URL(response.url()).pathname === fixture.read);
    await page.goto('/?port=' + port);
    expect((await loaded).ok()).toBe(true);
    await expect(page.getByRole('region', { name: 'Radio connection', exact: true })).toBeVisible();
    await expect(page.getByRole('spinbutton', { name: 'Frequency (MHz)' })).toHaveCount(0);
    await expect(page.getByRole('combobox', { name: 'Operating mode' })).toHaveCount(0);
  });
}

test('a tuning rejection is announced and a pending receipt cannot submit twice', async ({ page }) => {
  await rigFixture(page);
  const submitted = [];
  const readback = Promise.withResolvers();
  await page.route(url => url.pathname.startsWith(requests), async route => {
    const request = route.request();
    if (request.method() === 'PUT') {
      expect(request.headers()['if-none-match']).toBe('*');
      submitted.push(request.postDataJSON().configuration);
      return route.fulfill({ json: { receipt: { state: 'submitted' } } });
    }
    await readback.promise;
    return route.fulfill({ json: { receipt: { state: 'rejected' } } });
  });
  await page.goto('/?port=' + port);
  const frequency = page.getByRole('spinbutton', { name: 'Frequency (MHz)' });
  const apply = page.getByRole('button', { name: 'Set frequency and offset' });
  await frequency.fill('145.575');
  await expect(page.getByRole('combobox', { name: 'Operating mode' })).toHaveCount(0);
  try {
    await frequency.press('Enter');
    await expect(page.getByText(/Operation state.*Submitted/)).toBeVisible();
    await expect(apply).toHaveAttribute('aria-disabled', 'true');
    await frequency.press('Enter');
    await apply.press('Space');
    expect(submitted).toHaveLength(1);
  } finally {
    readback.resolve();
  }
  await expect(page.getByRole('alert').filter({ hasText: /Operation state.*Rejected/ })).toBeVisible();
  await expect(apply).toHaveAttribute('aria-disabled', 'false');
  expect(submitted).toEqual([{
    action: { action: 'radio', operation: 'set_frequency', frequency_mhz: 145.575, offset_direction: 'simplex' },
    targets: [port], expected_active_revision: 'test-1', submitted: true,
  }]);
});

test('returning Home cancels rig operation readback', async ({ page }) => {
  await rigFixture(page);
  const requested = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route(url => url.pathname.startsWith(requests), async route => {
    if (route.request().method() === 'PUT') return route.fulfill({ json: { receipt: { state: 'submitted' } } });
    requested.resolve(route.request());
    await release.promise;
    await route.abort();
  });
  await page.goto('/?port=' + port);
  const frequency = page.getByRole('spinbutton', { name: 'Frequency (MHz)' });
  await frequency.fill('145.575');
  await frequency.press('Enter');
  try {
    const request = await requested.promise;
    const canceled = page.waitForEvent('requestfailed', candidate => candidate === request);
    await openNavigationPage(page, 'Home');
    await canceled;
  } finally {
    release.resolve();
  }
  await expect(frequency).toHaveCount(0);
  await expect(page.getByRole('alert')).toHaveCount(0);
});
