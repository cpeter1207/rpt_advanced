import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const mount = '/api/v1';
const site = mount + '/configuration/site/';
const portRoute = mount + '/configuration/ports/' + port + '/';
const siteProtocols = site + 'protocol-defaults/';
const portProtocols = portRoute + 'protocols/';
const defaults = siteProtocols + 'echolink/';
const accounts = portProtocols + 'echolink/';
const allstarlink = portProtocols + 'allstarlink/';
const phonePatch = portProtocols + 'phone-patch/';
const permanentGroups = site + 'permanent-groups/';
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
  const requested = [];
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
      'rpt:protocols': link(siteProtocols), 'rpt:allstarlink': link(siteProtocols + 'allstarlink/'),
      'rpt:echolink': link(defaults), 'rpt:phone-patch': link(siteProtocols + 'phone-patch/'),
      'rpt:permanent-groups': link(permanentGroups), 'rpt:sections': [link(siteProtocols), link(permanentGroups)] } },
    [portRoute]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater', callsign: 'N0CALL/R' }, _links: { self: link(portRoute),
      'rpt:protocols': link(portProtocols), 'rpt:echolink': link(accounts), 'rpt:phone-patch': link(phonePatch),
      'rpt:sections': [link(portProtocols), link(accounts), link(phonePatch)] } },
    [siteProtocols]: { _links: { profile: link(profile('protocols')), self: link(siteProtocols),
      'rpt:echolink': link(defaults), 'rpt:sections': [link(defaults)] } },
    [portProtocols]: { _links: { profile: link(profile('protocols')), self: link(portProtocols),
      'rpt:allstarlink': link(allstarlink), 'rpt:echolink': link(accounts), 'rpt:phone-patch': link(phonePatch) } },
    [allstarlink]: { configuration: { members: [] }, _links: { self: link(allstarlink), item: [] } },
    [phonePatch]: { configuration: { members: [] }, _links: { self: link(phonePatch), item: [] } },
    [permanentGroups]: { configuration: { members: [] }, _links: { self: link(permanentGroups), item: [] } },
    [mount + '/openapi.json']: { servers: [{ url: mount }], paths: {
      '/configuration/site/protocol-defaults/': { get: {} },
      '/configuration/site/protocol-defaults/echolink/': methods(),
      '/configuration/site/permanent-groups/': { get: {}, post: {} },
      '/configuration/ports/{port}/protocols/': { get: {} },
      '/configuration/ports/{port}/protocols/allstarlink/': { get: {}, post: {} },
      '/configuration/ports/{port}/protocols/phone-patch/': { get: {}, post: {} },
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
  const location = 'County Dispatch';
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
    requested.push(pathname);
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
  return { writes, requested };
}

test('service account setup is port-only and site permanent links remain available', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { writes, requested } = await optionalEchoLink(page, replacement);
  await page.goto('/?view=configuration');
  await expect(page.getByRole('tab', { name: 'General' })).toBeVisible();
  await expect(page.getByRole('tab', { name: 'Links and Phone Patch' })).toHaveCount(0);
  const automation = await openConfigurationTask(page, 'Messages & Automation', 'Permanent Connections');
  await expect(automation.getByRole('button', { name: 'Add permanent connection' })).toBeEnabled();
  for (const service of ['AllStarLink', 'EchoLink', 'PhonePatch']) {
    await expect(page.getByRole('option', { name: service, exact: true })).toHaveCount(0);
  }
  expect(requested.some(path => path.includes('/site/protocol-defaults/'))).toBe(false);

  await page.getByRole('combobox', { name: 'Site or port' }).selectOption(port);
  const accountTab = page.getByRole('tab', { name: 'Links and Phone Patch', exact: true });
  await accountTab.click();
  const accountsPanel = page.getByRole('tabpanel', { name: 'Links and Phone Patch', exact: true });
  const table = accountsPanel.getByRole('table');
  await expect(table.getByRole('rowheader')).toHaveText(['AllStarLink', 'EchoLink', 'Phone patch']);
  for (const service of ['AllStarLink', 'PhonePatch']) {
    await expect(table.getByRole('button', { name: 'Add ' + service + ' account' })).toBeEnabled();
  }
  const add = page.getByRole('button', { name: 'Add EchoLink account', exact: true });
  await expect(add).toBeVisible();
  await expect(page.getByText(account, { exact: true })).toHaveCount(0);
  expect(writes).toHaveLength(0);
  await add.press('Enter');
  const creation = page.getByRole('group', { name: 'New member settings' });
  await expect(creation.getByRole('button', { name: /Override/ })).toHaveCount(0);
  const callsign = creation.getByRole('textbox', { name: 'Callsign', exact: true });
  await expect(callsign).toHaveValue('N0CALL-R');
  await callsign.fill('N0CALL');
  await creation.getByRole('spinbutton', { name: 'Node number', exact: true }).fill('5712');
  const latitude = creation.getByRole('spinbutton', { name: 'Latitude', exact: true });
  await latitude.fill('0');
  await expect(latitude).toHaveValue('0');
  await latitude.clear();
  await expect(latitude).toHaveValue('');

  const location = creation.getByRole('textbox', { name: 'Location', exact: true });
  await location.fill('Temporary club location');
  await expect(location).toHaveValue('Temporary club location');
  await location.clear();
  await expect(location).toHaveValue('');

  const announcement = creation.getByRole('combobox', { name: 'Announcement', exact: true });
  await announcement.selectOption({ label: 'Both' });
  await expect(announcement.locator('option:checked')).toHaveText('Both');
  await announcement.selectOption('');
  await expect(announcement).toHaveValue('');

  await creation.getByRole('combobox', { name: /Change.*Password/ }).selectOption('replace');
  await creation.getByLabel('Password', { exact: true }).fill(replacement);
  expect((await creation.textContent()).includes(replacement)).toBe(false);
  expect(writes).toHaveLength(0);
  await creation.getByRole('button', { name: 'Create member', exact: true }).press('Enter');
  const edit = accountsPanel.getByRole('button', { name: /Edit.*EchoLink/ });
  await expect(edit).toBeVisible();
  await expect(add).toHaveCount(0);
  expect(writes[0]).toEqual({ method: 'POST', path: accounts, etag: validator(1),
    config: { callsign: 'N0CALL', node_number: 5712 }, passwordMatched: true });

  await edit.click();
  const edited = page.getByRole('dialog', { name: /Edit.*EchoLink/ });
  await expect(edited.getByRole('textbox', { name: 'Location', exact: true })).toHaveValue('County Dispatch');
  expect(requested.some(path => path.includes('/site/protocol-defaults/'))).toBe(false);
  const remove = edited.getByRole('button', { name: 'Remove resource', exact: true });
  const confirm = edited.getByRole('button', { name: 'Confirm resource removal', exact: true });
  await remove.focus();
  await page.keyboard.down('Enter');
  try {
    await expect(confirm).toBeFocused();
    await page.keyboard.down('Enter'); // A held key repeats before its first keyup.
  } finally {
    await page.keyboard.up('Enter');
  }
  await expect(confirm).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(edited.getByRole('button', { name: 'Cancel', exact: true })).toBeFocused();
  await page.keyboard.press('Space');
  await expect(remove).toBeFocused();
  await expect(confirm).toHaveCount(0);
  expect(writes).toHaveLength(1);

  await page.keyboard.press('Enter');
  await expect(confirm).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(edit).toHaveCount(0);
  await expect(accountsPanel.getByRole('table')).toBeFocused();
  expect(writes[1]).toEqual({ method: 'DELETE', path: member, etag: validator(2) });
  expect(writes).toHaveLength(2);
});
