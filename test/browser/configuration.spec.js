import { expect, test } from '@playwright/test';

const mount = '/api/v1';
const sitePath = mount + '/configuration/site/';
const audioPath = sitePath + 'rx/audio/';
const portsPath = mount + '/configuration/ports/';
const portId = '23c18c72-3313-453c-a51b-c1ff0591cdb7';
const portPath = portsPath + portId + '/';
const changesPath = mount + '/changes/';
const profilePath = name => mount + '/profiles/' + name + '/';
const schemaPath = name => mount + '/schemas/' + name + '/';
const link = href => ({ href });
const object = properties => ({ type: 'object', properties, additionalProperties: false });
const configuration = (schema) => ({ ...object({ configuration: schema }), required: ['configuration'] });
const validator = revision => '"fixture-' + revision + '"';
const write = (type, schema) => ({
  parameters: [{ in: 'header', name: 'If-Match', required: true }],
  ...(type && { requestBody: { content: { [type]: schema ? { schema: { $ref: schemaPath(schema) } } : {} } } }),
});

async function installAuthoring(page, { stale = false } = {}) {
  const calls = [];
  let revision = 1;
  let audio = { enabled: true, input_gain_db: 1 };
  let port = null;
  const portBody = configuration({
    ...object({ name: { type: 'string', minLength: 1 }, inherit_from: { const: 'site' } }),
    required: ['name', 'inherit_from'],
  });
  const schemas = {
    'rx-audio': configuration(object({
      enabled: { type: 'boolean' },
      input_gain_db: { type: 'number', minimum: -20, maximum: 20 },
    })),
    'port-collection': configuration(object({ members: { type: 'array', items: { type: 'string', format: 'uuid' } } })),
    'port-collection-create': { ...portBody, properties: { ...portBody.properties, key: { type: 'string', minLength: 1 } },
      required: ['key', 'configuration'] },
    port: portBody,
  };
  const media = 'application/hal+json';
  const paths = {
    '/configuration/site/rx/audio/': { get: {}, patch: write('application/json-patch+json') },
    '/configuration/ports/': { get: {}, post: write(media, 'port-collection-create') },
    '/configuration/ports/{port}/': { get: {}, delete: write() },
  };
  function receipt(self, up) {
    return { desired_revision: 'fixture-' + revision,
      _links: { self: link(self), up: link(up), 'rpt:changes': link(changesPath) } };
  }
  const resources = {
    [mount + '/']: () => ({ _links: { 'rpt:site': link(sitePath), 'rpt:ports': link(portsPath), describedby: link('openapi.json') } }),
    [mount + '/openapi.json']: () => ({ servers: [{ url: mount }], paths }),
    [sitePath]: () => ({ configuration: { name: 'Fixture station' }, _links: {
      self: link(sitePath), 'rpt:sections': [link('rx/audio/')], 'rpt:rx-audio': link('rx/audio/'),
    } }),
    [audioPath]: () => ({ configuration: audio, _links: {
      self: link(audioPath), profile: link(profilePath('rx-audio')),
      'rpt:effective': link(mount + '/effective/site/rx/audio/'),
    } }),
    [mount + '/effective/site/rx/audio/']: () => ({ effective: { enabled: false, input_gain_db: 0, ...audio },
      meta: { sources: { '/configuration/enabled': { kind: 'resource', href: audioPath } } }, _links: {} }),
    [portsPath]: () => ({ configuration: { members: port ? [portId] : [] }, _links: {
      self: link(portsPath), profile: link(profilePath('port-collection')),
      item: port ? [link(portPath)] : [],
    } }),
    [portPath]: () => port && ({ ...port, id: portId, _links: { self: link(portPath), profile: link(profilePath('port')) } }),
    [changesPath]: () => ({ status: { active_revision: 'fixture-' + revision,
      desired_revision: 'fixture-' + revision, historical_activation: 'confirmed' } }),
  };
  for (const [profile, schema] of Object.entries(schemas)) {
    resources[schemaPath(profile)] = () => ({ ...schema, title: profile });
    resources[profilePath(profile)] = () => ({ profile, _links: { describedby: link(schemaPath(profile)) } });
  }
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const method = request.method();
    if (method === 'GET') {
      const body = resources[pathname]?.();
      return route.fulfill({ status: body ? 200 : 404, headers: { ETag: validator(revision) }, json: body ?? {} });
    }
    const body = request.postDataJSON();
    const etag = request.headers()['if-match'];
    calls.push({ method, pathname, body, etag });
    if (stale && revision === 1) {
      audio = { ...audio, input_gain_db: 2 };
      revision++;
      return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    }
    if (etag !== validator(revision)) return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    if (method === 'PATCH' && pathname === audioPath) {
      for (const { op, path, value } of body) {
        const key = path.split('/').at(-1);
        if (op === 'remove') delete audio[key];
        else audio[key] = value;
      }
      revision++;
      return route.fulfill({ status: 202, json: receipt(audioPath, sitePath) });
    }
    if (method === 'POST' && pathname === portsPath) {
      port = body;
      revision++;
      return route.fulfill({ status: 201, headers: { Location: portPath }, json: receipt(portPath, portsPath) });
    }
    if (method === 'DELETE' && pathname === portPath) {
      port = null;
      revision++;
      return route.fulfill({ status: 202, json: receipt(portsPath, mount + '/') });
    }
    return route.fulfill({ status: 405, json: { error: 'method_not_allowed' } });
  });
  return calls;
}

test('sparse patch survives stale ETag and needs deliberate review against current values', async ({ page }) => {
  const calls = await installAuthoring(page, { stale: true });
  await page.goto('/?view=configuration');
  await page.getByText('RX audio', { exact: true }).click();
  await page.getByRole('checkbox', { name: 'Enable receive audio' }).uncheck();
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Review draft' }).click();
  await expect(page.getByRole('heading', { name: 'Draft changes' })).toBeVisible();
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(page.getByRole('alert')).toContainText('changed after you opened');
  await expect(page.getByText('/configuration/input_gain_db')).toBeVisible();
  await page.getByRole('button', { name: 'Review draft against current values' }).click();
  await expect(page.getByRole('checkbox', { name: 'Enable receive audio' })).not.toBeChecked();
  await expect(page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true })).toHaveValue('2');
  expect(calls).toHaveLength(1);
  await page.getByRole('button', { name: 'Review draft' }).click();
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(page.getByText(/Active revision.*fixture-3/)).toBeVisible();
  expect(calls.map(({ body, etag }) => ({ body, etag }))).toEqual(['"fixture-1"', '"fixture-2"'].map(etag => ({
    etag, body: [{ op: 'replace', path: '/configuration/enabled', value: false }],
  })));
  await page.getByRole('button', { name: /Use inherited value for.*Enable receive audio/ }).click();
  await page.getByRole('button', { name: 'Review draft' }).click();
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(page.getByText(/Active revision.*fixture-4/)).toBeVisible();
  expect(calls[2].body).toEqual([{ op: 'remove', path: '/configuration/enabled' }]);
});

test('create and remove a port through the advertised collection and member', async ({ page }) => {
  const calls = await installAuthoring(page);
  await page.goto('/?view=configuration');
  await page.getByText('Controller ports', { exact: true }).click();
  await page.getByText('Add a member', { exact: true }).click();
  await page.getByRole('textbox', { name: 'Key', exact: true }).fill('two meters');
  await page.getByRole('textbox', { name: 'Port display name', exact: true }).fill('Two meter repeater');
  await page.getByRole('button', { name: 'Review draft' }).click();
  await page.getByRole('button', { name: 'Create member' }).click();
  await expect(page.getByText(/Desired revision.*fixture-2/)).toBeVisible();
  expect(calls).toEqual([{ method: 'POST', pathname: portsPath, etag: '"fixture-1"',
    body: { key: 'two meters', configuration: { name: 'Two meter repeater', inherit_from: 'site' } } }]);
  await page.getByText(portId, { exact: true }).click();
  await page.getByRole('button', { name: 'Remove resource' }).click();
  expect(calls).toHaveLength(1);
  await page.getByRole('button', { name: 'Confirm resource removal' }).click();
  await expect(page.getByText(/Desired revision.*fixture-3/)).toBeVisible();
  expect(calls[1]).toMatchObject({ method: 'DELETE', pathname: portPath, etag: '"fixture-2"' });
});
