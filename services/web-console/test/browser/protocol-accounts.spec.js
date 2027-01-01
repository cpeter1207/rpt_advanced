import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { protocolAccountFixture } from './allstarlink-fixture.js';
import { accountMenu, chooseAccountAction, installFixture, openNavigationPage, openPortConfiguration, port } from './fixture.js';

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
      'rpt:peer-audio': link(site + 'peer-audio/'), 'rpt:protocols': link(siteProtocols), 'rpt:allstarlink': link(siteProtocols + 'allstarlink/'),
      'rpt:echolink': link(defaults), 'rpt:phone-patch': link(siteProtocols + 'phone-patch/'),
      'rpt:command': link(site + 'command/settings/'), 'rpt:permanent-groups': link(permanentGroups), 'rpt:sections': [link(siteProtocols), link(permanentGroups)] } },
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
  let passwordConfigured = false;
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
        [member]: configured && { id: account, meta: { credentials: { password_configured: passwordConfigured } },
          ...fields('echolink', member, configured) },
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
      passwordConfigured = Boolean(credentials?.password);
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
  const categories = page.getByRole('navigation', { name: 'Settings categories' });
  await expect(categories.getByRole('heading', { name: 'Station', exact: true })).toBeVisible();
  await expect(categories.getByRole('button').first()).toHaveAccessibleName('General Settings');
  await expect(categories.getByRole('heading', { name: 'Links and Phone Patch', exact: true })).toHaveCount(0);
  await expect(categories.getByRole('button', { name: 'Accounts', exact: true })).toHaveCount(0);
  await expect(categories.getByRole('button', { name: 'DTMF Commands', exact: true })).toBeVisible();

  await page.goto('/?view=configuration&task=permanent-groups');
  const main = page.getByRole('main');
  await expect(main.getByRole('button', { name: 'Add permanent connection' })).toBeEnabled();
  for (const service of ['AllStarLink', 'EchoLink', 'PhonePatch']) {
    await expect(page.getByRole('button', { name: service, exact: true })).toHaveCount(0);
  }
  expect(requested.some(path => path.includes('/site/protocol-defaults/'))).toBe(false);

  await openPortConfiguration(page);
  const accountsPanel = await openNavigationPage(page, 'Links and Phone Patch', 'Accounts');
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
  const creation = page.getByRole('dialog', { name: 'Add EchoLink account' });
  await expect(creation.locator('details[open] > summary')).toHaveText(['Account']);
  await expect(creation.getByRole('button', { name: 'Remove resource', exact: true })).toHaveCount(0);
  await expect(creation.locator('button:visible').filter({ hasText: /^(Save|Reset to Defaults|Discard(?: draft)?)$/ }))
    .toHaveText(['Save', 'Reset to Defaults', /^Discard/]);
  await expect(creation.getByRole('button', { name: /Override/ })).toHaveCount(0);
  const callsign = creation.getByRole('textbox', { name: 'Callsign', exact: true });
  await expect(callsign).toHaveValue('N0CALL-R');
  await callsign.fill('N0CALL');
  await creation.getByRole('spinbutton', { name: 'Node number', exact: true }).fill('5712');
  await creation.locator('summary').filter({ hasText: /^Station$/ }).press('Enter');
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

  await creation.locator('summary').filter({ hasText: /^Announcements$/ }).click();
  const announcement = creation.getByRole('combobox', { name: 'Announcement', exact: true });
  await announcement.selectOption({ label: 'Both' });
  await expect(announcement.locator('option:checked')).toHaveText('Both');
  await announcement.selectOption({ label: 'Node' });

  await creation.getByLabel('Password', { exact: true }).fill(replacement);
  expect((await creation.textContent()).includes(replacement)).toBe(false);
  expect(writes).toHaveLength(0);
  await creation.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  const edit = accountMenu(accountsPanel, 'EchoLink');
  await expect(edit).toBeVisible();
  await expect(add).toHaveCount(0);
  expect(writes[0]).toMatchObject({ method: 'POST', path: accounts, etag: validator(1),
    config: { callsign: 'N0CALL', node_number: 5712, enabled: true, announcement: 'node', transport: 'direct',
      directory_servers: ['nasouth.echolink.org', 'naeast.echolink.org', 'servers.echolink.org', 'backup.echolink.org'],
    },
    passwordMatched: true });
  expect(writes[0].config).not.toHaveProperty('latitude');
  expect(writes[0].config).not.toHaveProperty('location');
  expect(writes[0].config).not.toHaveProperty('tx');
  expect(writes[0].config).not.toHaveProperty('rx');

  await chooseAccountAction(page, 'EchoLink', 'Edit', accountsPanel);
  const edited = page.getByRole('dialog', { name: /Edit.*EchoLink/ });
  await expect(edited.locator('details[open] > summary')).toHaveText(['Account']);
  const password = edited.getByLabel('Password', { exact: true });
  await expect(password).toHaveAttribute('type', 'password');
  await expect(password).not.toHaveValue('');
  await expect(edited.locator('button:visible').filter({ hasText: /^(Save|Reset to Defaults|Remove resource|Discard(?: draft)?)$/i }))
    .toHaveText(['Save', 'Reset to Defaults', /^Remove resource$/i, /^Discard/]);
  await edited.locator('summary').filter({ hasText: /^Station$/ }).click();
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

test('Mailboxes belongs to Station in both site and port scopes', async ({ page }) => {
  await installFixture(page, { resources: {
    [site]: { configuration: { name: 'Site' }, _links: {
      'rpt:mailboxes': link(site + 'mailboxes/'),
      'rpt:protocols': link(siteProtocols),
      'rpt:peer-audio': link(site + 'peer-audio/'),
    } },
    [site + 'mailboxes/']: { _links: { item: [] } },
    [portRoute + 'mailboxes/']: { _links: { item: [] } },
    [portRoute]: { id: port, configuration: { name: '2 m repeater' }, _links: {
      'rpt:mailboxes': link(portRoute + 'mailboxes/'),
      'rpt:protocols': link(portProtocols),
      'rpt:peer-audio': link(portRoute + 'peer-audio/'),
    } },
  } });
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto('/');
  await openNavigationPage(page, 'Station', 'Mailboxes');
  await expect(page.getByRole('heading', { name: 'Station · Mailboxes', exact: true, level: 1 })).toBeFocused();
  await expect(page).toHaveURL(/view=configuration&task=mailboxes$/);

  await openPortConfiguration(page);
  await openNavigationPage(page, 'Station', 'Mailboxes');
  await expect(page.getByRole('heading', { name: 'Station · Mailboxes', exact: true, level: 1 })).toBeFocused();
  await expect(page).toHaveURL(new RegExp('task=mailboxes&port=' + port + '$'));
});

test('site Settings omits port accounts when multiple ports are available', async ({ page }) => {
  const { requested, writes } = await optionalEchoLink(page, '');
  const roster = mount + '/configuration/ports/';
  const hill = roster + 'ca29efde-b552-4e3f-80a0-b9247ba9df33/';
  const monitor = roster + 'b60fd011-01d3-4f91-a41f-729e2157f355/';
  const capabilities = {
    [roster]: { _links: { item: [link(hill), link(portRoute), link(monitor)] } },
    [hill]: { id: hill.split('/').at(-2), configuration: { name: 'Hilltop' },
      _links: { 'rpt:protocols': link(hill + 'protocols/') } },
    [monitor]: { id: monitor.split('/').at(-2), configuration: { name: 'Monitor' }, _links: {} },
  };
  await page.route('**/configuration/ports/**', route => {
    const body = capabilities[new URL(route.request().url()).pathname];
    return body ? route.fulfill({ json: body }) : route.fallback();
  });
  await page.goto('/');
  await expect(page.getByRole('group', { name: 'Hilltop', exact: true })).toBeVisible();
  await openNavigationPage(page, 'Controller Settings');
  const categories = page.getByRole('navigation', { name: 'Settings categories' });
  await expect(categories.getByRole('heading', { name: 'Station', exact: true })).toBeVisible();
  await expect(categories.getByRole('heading', { name: 'Links and Phone Patch', exact: true })).toHaveCount(0);
  await expect(categories.getByRole('button', { name: 'Accounts', exact: true })).toHaveCount(0);
  await expect(page).toHaveURL(/[?&]view=preferences$/);
  expect(requested.some(path => path.includes('/site/protocol-defaults/'))).toBe(false);
  expect(writes).toHaveLength(0);
});

test('keyboard navigation reaches compact site Settings without exposing port accounts', async ({ page }) => {
  await installFixture(page, { resources: { [site]: { configuration: { name: 'Site' }, _links: {
    'rpt:protocols': link(siteProtocols), 'rpt:peer-audio': link(site + 'peer-audio/'),
  } } } });
  await page.setViewportSize({ width: 360, height: 720 });
  await page.goto('/');
  const nav = page.getByRole('banner').getByRole('navigation');
  const settings = nav.getByRole('button', { name: 'Controller Settings', exact: true });
  await settings.press('Enter');
  const categories = page.getByRole('navigation', { name: 'Settings categories' });
  await expect(categories.getByRole('heading', { name: 'Station', exact: true })).toBeVisible();
  await expect(categories.getByRole('heading', { name: 'Links and Phone Patch', exact: true })).toHaveCount(0);
  await expect(categories.getByRole('button', { name: 'Accounts', exact: true })).toHaveCount(0);
  await categories.getByRole('button', { name: 'General Settings', exact: true }).press('Enter');
  await expect(page.getByRole('heading', { name: 'General Settings', exact: true, level: 1 })).toBeFocused();
  await expect(categories).toHaveCount(0);
});

for (const width of [360, 1280]) {
  test('port Settings exposes one Links and Phone Patch category at width ' + width, async ({ page }) => {
    const roster = mount + '/configuration/ports/';
    await installFixture(page, { resources: {
      [mount + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(roster),
        'rpt:access-users': link(mount + '/users/'), 'rpt:api-keys': link(mount + '/api-keys/') } },
      [site]: { configuration: { name: 'Site' }, _links: { 'rpt:peer-audio': link(site + 'peer-audio/') } },
      [portRoute]: { id: port, configuration: { name: '2 m repeater' }, _links: { 'rpt:protocols': link(portProtocols) } },
      [portProtocols]: { _links: {} },
    } });
    await page.setViewportSize({ width, height: 800 });
    await page.goto('/');
    const nav = page.getByRole('banner').getByRole('navigation');
    await expect(nav.getByRole('button', { name: /Links and Phone Patch|Accounts/ })).toHaveCount(0);
    await expect(nav.getByRole('link')).toHaveCount(0);
    await openPortConfiguration(page);

    const categories = page.getByRole('navigation', { name: 'Settings categories' });
    await expect(categories.getByRole('heading', { name: 'Links and Phone Patch', exact: true })).toHaveCount(1);
    await expect(categories.getByRole('button', { name: 'Connections', exact: true })).toHaveCount(0);
    const accountPage = categories.getByRole('button', { name: 'Accounts', exact: true });
    await expect(accountPage).toHaveCount(1);
    await accountPage.press('Enter');
    await expect(page.getByRole('heading', { name: /Accounts$/, level: 1 })).toBeFocused();
    await expect(categories).toHaveCount(0);
    await expect(page).toHaveURL(new RegExp('task=accounts&port=' + port + '$'));
  });
}

test('EchoLink exposes only jitter timing in the final disclosure and preserves stored gains on save and reset', async ({ page }) => {
  const { editor, writes } = await protocolAccountFixture(page, 'echolink', { configuration: {
    callsign: 'N0CALL', node_number: 5712, rx: { gain_db: -7 }, tx: { gain_db: 4 },
    jitter: { timing: { initial_ms: 50 } },
  } });
  await expect(editor.locator('details > summary').last()).toHaveText('Jitter Buffer');
  await expect(editor.locator('summary').filter({ hasText: /^Audio$/ })).toHaveCount(0);
  const jitter = editor.locator('details').filter({ has: page.locator('summary').filter({ hasText: /^Jitter Buffer$/ }) });
  await jitter.locator('summary').press('Enter');
  await expect(jitter.getByRole('spinbutton')).toHaveCount(3);
  await jitter.getByLabel('Initial (ms)', { exact: true }).fill('55');
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  await save.click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0].patch).toEqual([{ op: 'replace', path: '/configuration/jitter/timing/initial_ms', value: 55 }]);
  await expect(save).toBeDisabled();
  await editor.getByRole('button', { name: 'Reset to Defaults', exact: true }).click();
  await save.click();
  await expect.poll(() => writes.length).toBe(2);
  expect(writes[1].patch).toEqual([{ op: 'remove', path: '/configuration/jitter/timing/initial_ms' }]);
});
