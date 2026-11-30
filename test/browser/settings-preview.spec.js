import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, openNavigationPage, port } from './fixture.js';

const mount = '/api/v1';
const ports = mount + '/configuration/ports/';
const owner = ports + port + '/';
const section = owner + 'rx/audio/';
const preview = section + 'preview/';
const site = mount + '/configuration/site/';
const changes = mount + '/changes/';
const profile = mount + '/profiles/rx-audio/';
const schema = mount + '/schemas/rx-audio/';
const link = href => ({ href });
const gainLabel = { name: 'Receive input gain (dB)', exact: true };
const media = 'application/hal+json';
const parameter = (name, required) => ({ name, in: 'header', required });

async function installPreview(page) {
  let revision = 1;
  let saved = { input_gain_db: -2 };
  let active;
  let previewVersion = 0;
  const sectionEtag = () => '"saved-' + revision + '"';
  const meta = () => ({ configuration_revision: 'saved-' + revision });
  const requests = [];
  const patches = [];
  const paths = {
    '/configuration/ports/{port}/rx/audio/': {
      get: {},
      patch: { parameters: [parameter('If-Match', true)], requestBody: {
        content: { 'application/json-patch+json': {} },
      } },
    },
    '/configuration/ports/{port}/rx/audio/preview/{id}/': {
      get: {},
      put: { parameters: [parameter('If-Match', false), parameter('If-None-Match', false)],
        requestBody: { content: { [media]: {} } } },
      delete: { parameters: [parameter('If-Match', true)] },
    },
  };
  await installFixture(page, { resources: {
    [mount + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(ports),
      'rpt:status': link(mount + '/status/'), describedby: link('openapi.json') } },
    [mount + '/openapi.json']: { servers: [{ url: mount }], paths },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:rx-audio': link('rx/audio/') } },
    [owner]: { id: port, key: 'two-meters', configuration: { name: 'Fixture port' }, _links: {
      'rpt:rx-audio': link('rx/audio/'), 'rpt:status': link(mount + '/status/ports/' + port + '/'),
    } },
    [profile]: { profile: 'rx-audio', _links: { describedby: link(schema) } },
    [schema]: { type: 'object', title: 'rx-audio', properties: { configuration: { type: 'object',
      properties: { input_gain_db: { type: 'number', minimum: -20, maximum: 20 } },
    } } },
  } });
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const method = request.method();
    const pathname = new URL(request.url()).pathname;
    const headers = request.headers();
    if (method === 'GET') {
      if (pathname === section) return route.fulfill({ headers: { ETag: sectionEtag() }, json: {
        configuration: saved, meta: meta(), _links: {
          profile: link(profile), 'rpt:effective': link('effective/'), 'rpt:preview': link('preview/'),
        },
      } });
      if (pathname === section + 'effective/') return route.fulfill({ json: {
        effective: { input_gain_db: 1, ...saved }, meta: meta(),
      } });
      if (pathname === site + 'rx/audio/') return route.fulfill({ json: {
        configuration: { input_gain_db: 1 }, meta: meta(), _links: { 'rpt:effective': link('effective/') },
      } });
      if (pathname === site + 'rx/audio/effective/') return route.fulfill({ json: {
        effective: { input_gain_db: 1 }, meta: meta(),
      } });
      if (pathname === changes) return route.fulfill({ json: { status: {
        active_revision: 'saved-' + revision, desired_revision: 'saved-' + revision,
        historical_activation: 'confirmed', storage: 'ready',
      } } });
    }
    if (pathname.startsWith(preview)) {
      const member = pathname.slice(preview.length);
      expect(member).toMatch(/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\/$/u);
      if (method === 'GET') return active?.member === member
        ? route.fulfill({ headers: { ETag: active.etag }, json: { phase: 'applied' } })
        : route.fulfill({ status: 404, json: { error: 'not_found' } });
      const body = request.postDataJSON();
      requests.push({ method, member, body, match: headers['if-match'], none: headers['if-none-match'] });
      if (method === 'DELETE') {
        expect(active).toMatchObject({ member, etag: headers['if-match'] });
        active = undefined;
        return route.fulfill({ status: 204 });
      }
      expect(method).toBe('PUT');
      expect(body.base_etag).toBe(sectionEtag());
      expect(headers['content-type']).toBe(media);
      if (active) expect(active).toMatchObject({ member, etag: headers['if-match'] });
      else expect(headers['if-none-match']).toBe('*');
      active = { member, etag: '"preview-' + ++previewVersion + '"' };
      return route.fulfill({ headers: { ETag: active.etag }, json: { phase: 'applied', lease_seconds: 60 } });
    }
    if (pathname === section && method === 'PATCH') {
      expect(headers['if-match']).toBe(sectionEtag());
      const body = request.postDataJSON();
      patches.push(body);
      active = undefined;
      for (const { op, path, value } of body) {
        expect(path).toBe('/configuration/input_gain_db');
        saved = op === 'remove' ? {} : { input_gain_db: value };
      }
      revision++;
      return route.fulfill({ status: 202, json: { desired_revision: 'saved-' + revision, _links: {
        'rpt:changes': link(changes),
      } } });
    }
    await route.fallback();
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  return { panel, requests, patches };
}

test('preview applies sparse settings and Reset, while Save makes one durable write', async ({ page }) => {
  const { panel, requests, patches } = await installPreview(page);
  const gain = panel.getByRole('spinbutton', gainLabel);
  const active = panel.getByText('Preview active', { exact: true });
  await expect(gain).toHaveValue('-2');
  await gain.fill('-4');
  await expect(active).toBeVisible();
  await expect(active).not.toHaveAttribute('role', 'status');
  expect(requests).toEqual([{ method: 'PUT', member: requests[0].member,
    body: { base_etag: '"saved-1"', configuration: { input_gain_db: -4 } }, none: '*', match: undefined }]);

  await gain.fill('-8');
  await expect.poll(() => requests.length).toBe(2);
  expect(requests[1]).toMatchObject({ method: 'PUT', member: requests[0].member, match: '"preview-1"',
    body: { base_etag: '"saved-1"', configuration: { input_gain_db: -8 } } });
  await panel.getByRole('button', { name: 'Reset to Defaults', exact: true }).click();
  await expect(gain).toHaveValue('1');
  await expect.poll(() => requests.length).toBe(3);
  expect(requests[2]).toMatchObject({ method: 'PUT', member: requests[0].member, match: '"preview-2"',
    body: { base_etag: '"saved-1"', configuration: {} } });
  expect(patches).toHaveLength(0);

  await panel.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByText(/Active revision.*saved-2/)).toBeVisible();
  await expect(active).toHaveCount(0);
  expect(patches).toEqual([[{ op: 'remove', path: '/configuration/input_gain_db' }]]);
  expect(requests.map(request => request.method)).toEqual(['PUT', 'PUT', 'PUT']);
});

test('discard and settings navigation restore preview, retaining a hidden draft without reapplying it', async ({ page }) => {
  const { panel, requests, patches } = await installPreview(page);
  const gain = panel.getByRole('spinbutton', gainLabel);
  const active = panel.getByText('Preview active', { exact: true });
  await gain.fill('-8');
  await expect(active).toBeVisible();
  await panel.getByRole('button', { name: 'Discard draft', exact: true }).click();
  await expect(gain).toHaveValue('-2');
  await expect(active).toHaveCount(0);
  expect(requests[1]).toMatchObject({ method: 'DELETE', member: requests[0].member, match: '"preview-1"' });

  await gain.fill('-6');
  await expect(active).toBeVisible();
  await openNavigationPage(page, 'General', 'Port settings');
  await expect.poll(() => requests.length).toBe(4);
  expect(requests[3]).toMatchObject({ method: 'DELETE', member: requests[2].member, match: '"preview-2"' });
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  await expect(gain).toHaveValue('-6');
  await expect(active).toHaveCount(0);
  await gain.fill('-5');
  await expect(active).toBeVisible();
  expect(requests).toHaveLength(5);
  expect(requests[4]).toMatchObject({ method: 'PUT', none: '*',
    body: { configuration: { input_gain_db: -5 } } });
  await page.getByRole('link', { name: 'Overview', exact: true }).click();
  await expect.poll(() => requests.length).toBe(6);
  expect(requests[5]).toMatchObject({ method: 'DELETE', member: requests[4].member, match: '"preview-3"' });
  expect(patches).toHaveLength(0);
});
