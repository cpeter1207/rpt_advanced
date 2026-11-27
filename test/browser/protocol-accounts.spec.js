import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const mount = '/api/v1';
const site = mount + '/configuration/site/';
const portRoute = mount + '/configuration/ports/' + port + '/';
const siteProtocols = site + 'protocol-defaults/';
const portProtocols = portRoute + 'protocols/';
const defaults = siteProtocols + 'echolink/';
const accounts = portProtocols + 'echolink/';
const account = '6dba1699-7a45-4e7c-9c80-55f08bd1da6c';
const member = accounts + account + '/';
const changes = mount + '/changes/';
const effective = path => path.replace('/configuration/', '/effective/');
const link = href => ({ href });
const object = properties => ({ type: 'object', properties, additionalProperties: false });
const validator = revision => '"optional-account-' + revision + '"';
const profile = name => mount + '/profiles/' + name + '/';
const schema = name => mount + '/schemas/' + name + '/';

function methods({ post, remove } = {}) {
  const write = content => ({
    parameters: [{ in: 'header', name: 'If-Match', required: true }],
    ...(content && { requestBody: { content } }),
  });
  const ref = name => ({ schema: { $ref: schema(name) } });
  return {
    get: {},
    patch: write({ 'application/json-patch+json': ref('json-patch') }),
    put: write({ 'application/hal+json': ref(post ? 'echolink-collection' : 'echolink') }),
    ...(post && { post: write({ 'application/hal+json': ref('echolink-collection-create') }) }),
    ...(remove && { delete: write() }),
  };
}

async function optionalEchoLink(page, syntheticPassword) {
  const writes = [];
  const { proxy: _proxy, ...properties } = $defs.echolink.properties;
  const echoDocument = { ...object({ configuration: object(properties) }), required: ['configuration'], $defs };
  const schemas = {
    protocols: { type: 'object', readOnly: true },
    echolink: echoDocument,
    'echolink-collection': object({ configuration: object({ members: { type: 'array', items: { type: 'string' } } }) }),
    'echolink-collection-create': { ...echoDocument, title: 'echolink-collection-create' },
  };
  const fixed = {
    [mount + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(mount + '/configuration/ports/'),
      describedby: link(mount + '/openapi.json') } },
    [site]: { configuration: { name: 'River County Radio' }, _links: { self: link(site),
      'rpt:protocols': link(siteProtocols), 'rpt:sections': [link(siteProtocols)] } },
    [portRoute]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' }, _links: { self: link(portRoute),
      'rpt:protocols': link(portProtocols), 'rpt:echolink': link(accounts), 'rpt:sections': [link(portProtocols), link(accounts)] } },
    [siteProtocols]: { _links: { profile: link(profile('protocols')), self: link(siteProtocols),
      'rpt:echolink': link(defaults), 'rpt:sections': [link(defaults)] } },
    [portProtocols]: { _links: { profile: link(profile('protocols')), self: link(portProtocols),
      'rpt:echolink': link(accounts), 'rpt:sections': [link(accounts)] } },
    [mount + '/openapi.json']: { servers: [{ url: mount }], paths: {
      '/configuration/site/protocol-defaults/': { get: {} },
      '/configuration/site/protocol-defaults/echolink/': methods(),
      '/configuration/ports/{port}/protocols/': { get: {} },
      '/configuration/ports/{port}/protocols/echolink/': methods({ post: true, remove: true }),
      '/configuration/ports/{port}/protocols/echolink/{member}/': methods({ remove: true }),
    } },
  };
  for (const [name, document] of Object.entries(schemas)) {
    fixed[profile(name)] = { profile: name, _links: { describedby: link(schema(name)) } };
    fixed[schema(name)] = document;
  }
  await installFixture(page, { resources: fixed });

  let revision = 1;
  let location = 'County Dispatch';
  let configured;
  const fields = (name, path, values, related) => ({ configuration: values, _links: {
    self: link(path), profile: link(profile(name)), 'rpt:effective': link(effective(path)), ...related,
  } });
  const receipt = (self, up) => ({ desired_revision: 'accounts-' + revision,
    _links: { self: link(self), up: link(up), 'rpt:changes': link(changes) } });
  await page.route('**/api/v1/**', route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const method = request.method();
    if (method === 'GET') {
      const members = configured ? [account] : [];
      const dynamic = {
        [defaults]: fields('echolink', defaults, { location }),
        [effective(defaults)]: { effective: { location } },
        [accounts]: fields('echolink-collection', accounts, { members }, { item: configured ? [link(member)] : [] }),
        [effective(accounts)]: { effective: { members } },
        [member]: configured && { id: account, ...fields('echolink', member, configured) },
        [effective(member)]: configured && { effective: { location, ...configured },
          meta: { sources: { '/location': { kind: 'resource', href: defaults } } } },
        [changes]: { status: { active_revision: 'accounts-' + revision,
          desired_revision: 'accounts-' + revision, storage: 'ready', historical_activation: 'confirmed' } },
      };
      if (!Object.hasOwn(dynamic, pathname)) return route.fallback();
      const value = dynamic[pathname];
      return route.fulfill({ status: value ? 200 : 404, headers: { ETag: validator(revision) }, json: value ?? {} });
    }
    const body = request.postDataJSON();
    const etag = request.headers()['if-match'];
    const record = { method, path: pathname, etag };
    writes.push(record);
    if (etag !== validator(revision)) return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    if (method === 'PATCH' && pathname === defaults) {
      record.patch = body;
      location = body[0].value;
      revision++;
      return route.fulfill({ status: 202, json: receipt(defaults, siteProtocols) });
    }
    if (method === 'POST' && pathname === accounts && !configured) {
      const { credentials, ...publicFields } = body.configuration;
      record.config = publicFields;
      record.passwordMatched = credentials?.password === syntheticPassword;
      configured = publicFields;
      revision++;
      return route.fulfill({ status: 201, headers: { Location: member }, json: receipt(member, accounts) });
    }
    if (method === 'DELETE' && pathname === member && configured) {
      configured = undefined;
      revision++;
      return route.fulfill({ status: 202, json: receipt(accounts, portProtocols) });
    }
    return route.fulfill({ status: 405, json: { error: 'method_not_allowed' } });
  });
  return writes;
}

test('EchoLink defaults stay separate from explicit per-port accounts', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const writes = await optionalEchoLink(page, replacement);
  await page.goto('/?view=configuration');
  await page.getByText('Protocols', { exact: true }).click();
  await page.getByText('EchoLink', { exact: true }).click();
  const location = page.getByRole('textbox', { name: 'Location', exact: true });
  await location.fill('Hilltop Shelter');
  await expect(page.getByText('Add a member', { exact: true })).toHaveCount(0);
  await page.getByRole('button', { name: 'Review draft', exact: true }).press('Enter');
  await page.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect(page.getByText(/Active revision.*accounts-2/)).toBeVisible();
  expect(writes).toEqual([{ method: 'PATCH', path: defaults, etag: validator(1),
    patch: [{ op: 'replace', path: '/configuration/location', value: 'Hilltop Shelter' }] }]);

  await page.getByRole('combobox', { name: 'Site or port' }).selectOption(port);
  const disclosure = page.getByText('EchoLink', { exact: true });
  await disclosure.press('Enter');
  const add = page.getByText('Add a member', { exact: true });
  await expect(add).toBeVisible();
  await expect(page.getByText(account, { exact: true })).toHaveCount(0);
  expect(writes).toHaveLength(1);
  await add.press('Enter');
  const creation = page.getByRole('group', { name: 'New member settings' });
  await creation.getByRole('button', { name: /^Override.*Callsign/ }).press('Enter');
  await creation.getByRole('textbox', { name: 'Callsign', exact: true }).fill('N0CALL');
  await creation.getByRole('button', { name: /^Override.*Node number/ }).press('Enter');
  await creation.getByRole('spinbutton', { name: 'Node number', exact: true }).fill('5712');
  await creation.getByRole('combobox', { name: /Change.*Password/ }).selectOption('replace');
  await creation.getByLabel('Password', { exact: true }).fill(replacement);
  await creation.getByRole('button', { name: 'Review draft', exact: true }).press('Enter');
  await expect(creation.getByRole('heading', { name: 'Draft changes' })).toBeVisible();
  expect((await creation.textContent()).includes(replacement)).toBe(false);
  expect(writes).toHaveLength(1);
  await creation.getByRole('button', { name: 'Create member', exact: true }).press('Enter');
  const accountDisclosure = page.getByText(account, { exact: true });
  await expect(accountDisclosure).toBeVisible();
  await expect(disclosure).toBeFocused();
  expect(writes[1]).toEqual({ method: 'POST', path: accounts, etag: validator(2),
    config: { callsign: 'N0CALL', node_number: 5712 }, passwordMatched: true });

  await accountDisclosure.press('Enter');
  const edited = accountDisclosure.locator('..');
  await expect(edited.getByText(/Effective value.*Hilltop Shelter/)).toBeVisible();
  await expect(edited.getByRole('textbox', { name: 'Location', exact: true })).toHaveCount(0);
  await edited.getByRole('button', { name: 'Remove resource', exact: true }).press('Enter');
  expect(writes).toHaveLength(2);
  await edited.getByRole('button', { name: 'Confirm resource removal', exact: true }).press('Enter');
  await expect(accountDisclosure).toHaveCount(0);
  await expect(disclosure).toBeFocused();
  expect(writes[2]).toEqual({ method: 'DELETE', path: member, etag: validator(3) });
  expect(writes).toHaveLength(3);
});
