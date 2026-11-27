import { expect, test } from './runner.js';
import { openConfigurationTask, port } from './fixture.js';

const mount = '/api/v1';
const sitePath = mount + '/configuration/site/';
const portsPath = mount + '/configuration/ports/';
const portPath = portsPath + port + '/';
const siteAudio = sitePath + 'rx/audio/';
const portAudio = portPath + 'rx/audio/';
const effective = path => path.replace('/configuration/', '/effective/');
const profile = mount + '/profiles/rx-audio/';
const schema = mount + '/schemas/rx-audio/';
const changes = mount + '/changes/';
const link = href => ({ href });
const audio = { 'rpt:rx-audio': link('rx/audio/'), 'rpt:sections': [link('rx/audio/')] };
const tag = revision => '"settings-' + revision + '"';

async function installAudio(page, { stale = false } = {}) {
  const calls = [];
  let revision = 1;
  const local = { input_gain_db: 4, output_gain_db: 2 };
  const site = { enabled: false, input_gain_db: -4.25, output_gain_db: 0 };
  const current = body => ({ ...body, meta: { configuration_revision: 'settings-' + revision } });
  const section = (path, configuration) => current({ configuration, _links: {
    self: link(path), profile: link(profile), 'rpt:effective': link(effective(path)),
  } });
  const gain = { type: 'number', minimum: -30, maximum: 30 };
  const responses = {
    [mount + '/']: () => ({ _links: { 'rpt:site': link(sitePath), 'rpt:ports': link(portsPath), describedby: link('openapi.json') } }),
    [mount + '/openapi.json']: () => ({ servers: [{ url: mount }], paths: {
      '/configuration/ports/{port}/rx/audio/': { get: {}, patch: {
        parameters: [{ in: 'header', name: 'If-Match', required: true }],
        requestBody: { content: { 'application/json-patch+json': {} } },
      } },
    } }),
    [sitePath]: () => current({ configuration: { name: 'Site' }, _links: { self: link(sitePath), ...audio } }),
    [portsPath]: () => current({ _links: { item: [link(portPath)] } }),
    [portPath]: () => current({ id: port, configuration: { name: 'Radio port' }, _links: { self: link(portPath), ...audio } }),
    [siteAudio]: () => section(siteAudio, site),
    [portAudio]: () => section(portAudio, local),
    [effective(siteAudio)]: () => current({ effective: site }),
    [effective(portAudio)]: () => current({ effective: { ...site, ...local } }),
    [profile]: () => ({ profile: 'rx-audio', _links: { describedby: link(schema) } }),
    [schema]: () => ({ title: 'rx-audio', type: 'object', required: ['configuration'],
      properties: { configuration: { type: 'object', properties: {
        enabled: { type: 'boolean' }, input_gain_db: gain, output_gain_db: gain,
      } } },
    }),
    [changes]: () => ({ status: { active_revision: 'settings-' + revision,
      desired_revision: 'settings-' + revision, storage: 'ready', historical_activation: 'confirmed',
    } }),
  };
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (request.method() === 'GET') {
      const body = responses[path]?.();
      return route.fulfill({ status: body ? 200 : 404, headers: { ETag: tag(revision) }, json: body ?? {} });
    }
    if (request.method() !== 'PATCH' || path !== portAudio) return route.fulfill({ status: 405, json: {} });
    const etag = request.headers()['if-match'];
    const body = request.postDataJSON();
    calls.push({ etag, body });
    if (stale && revision === 1) {
      site.input_gain_db = -6.5;
      revision++;
    }
    if (etag !== tag(revision)) {
      return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    }
    for (const change of body) {
      const key = change.path.split('/').at(-1);
      if (change.op === 'remove') delete local[key];
      else local[key] = change.value;
    }
    revision++;
    return route.fulfill({ status: 202, json: { desired_revision: 'settings-' + revision,
      _links: { self: link(portAudio), 'rpt:changes': link(changes) },
    } });
  });
  return calls;
}

async function openAudio(page) {
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
}

async function reviewAndSave(page) {
  await page.getByRole('button', { name: 'Review draft', exact: true }).click();
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
}

test('port controls edit inherited values directly and Reset stages sparse removals', async ({ page }) => {
  const calls = await installAudio(page);
  await openAudio(page);
  const enabled = page.getByRole('checkbox', { name: 'Enable receive audio' });
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  await expect(enabled).toBeEnabled();
  await expect(enabled).not.toBeChecked();
  await expect(gain).toHaveValue('4');
  await expect(page.getByRole('button', { name: /Override/ })).toHaveCount(0);
  await enabled.check();
  await gain.fill('-31');
  await page.getByRole('button', { name: 'Review draft', exact: true }).click();
  await expect(gain).toHaveAccessibleDescription('Enter a number within the allowed range.');
  await gain.fill('-4.25');
  expect(calls).toHaveLength(0);
  await reviewAndSave(page);
  await expect(page.getByText(/Active revision.*settings-2/)).toBeVisible();
  expect(calls).toEqual([{ etag: tag(1), body: [
    { op: 'add', path: '/configuration/enabled', value: true },
    { op: 'remove', path: '/configuration/input_gain_db' },
  ] }]);

  await page.getByRole('button', { name: 'Reset to Defaults', exact: true }).click();
  await expect(enabled).not.toBeChecked();
  await expect(gain).toHaveValue('-4.25');
  expect(calls).toHaveLength(1);
  await reviewAndSave(page);
  await expect(page.getByText(/Active revision.*settings-3/)).toBeVisible();
  expect(calls[1]).toEqual({ etag: tag(2), body: [
    { op: 'remove', path: '/configuration/enabled' },
    { op: 'remove', path: '/configuration/output_gain_db' },
  ] });
});

test('a stale site value is compared again against the preserved typed edit', async ({ page }) => {
  const calls = await installAudio(page, { stale: true });
  await openAudio(page);
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  await gain.fill('-4.25');
  await reviewAndSave(page);
  await expect(page.getByRole('heading', { name: 'Current site defaults' })).toBeVisible();
  await page.getByRole('button', { name: 'Review draft against current values' }).click();
  await expect(gain).toHaveValue('-4.25');
  expect(calls).toHaveLength(1);
  await reviewAndSave(page);
  await expect(page.getByText(/Active revision.*settings-3/)).toBeVisible();
  expect(calls).toEqual([
    { etag: tag(1), body: [{ op: 'remove', path: '/configuration/input_gain_db' }] },
    { etag: tag(2), body: [{ op: 'replace', path: '/configuration/input_gain_db', value: -4.25 }] },
  ]);
});
