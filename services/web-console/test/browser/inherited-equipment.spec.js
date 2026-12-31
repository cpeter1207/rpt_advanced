import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1';
const site = api + '/configuration/site/';
const selectedPort = api + '/configuration/ports/' + port + '/';
const siteSensors = site + 'sensors/';
const portSensors = selectedPort + 'sensors/';
const outside = 'd4788370-9be1-4e61-8b1a-defe01490123';
const shared = 'd4788370-9be1-4e61-8b1a-defe01490124';
const override = 'd4788370-9be1-4e61-8b1a-defe01490125';
const portMember = portSensors + override + '/';
const key = 'cabinet-temperature';
const name = 'Cabinet temperature';
const profile = api + '/profiles/sensor/';
const collectionProfile = api + '/profiles/sensor-collection/';
const schema = api + '/schemas/sensor/';
const createSchema = api + '/schemas/sensor-collection-create/';
const changes = api + '/changes/';
const openapi = api + '/openapi.json';
const link = href => ({ href });
const effective = href => href.replace('/configuration/', '/effective/');
const etag = (kind, revision) => '"' + kind + '-' + revision + '"';

test('a fan blocks duplicate PTT port keys and preserves their exact spelling after correction', async ({ page }) => {
  const fans = site + 'fans/';
  const member = fans + shared + '/';
  const ports = api + '/configuration/ports/';
  const fanProfile = api + '/profiles/fan/';
  const fanSchema = api + '/schemas/fan/';
  const upper = 'Hill /~North';
  const lower = 'hill /~North';
  const east = 'East';
  const registered = [[port, upper], [outside, lower], [override, east]];
  const writes = [];
  let settings = { ptt_nodes: [upper, lower, east], timing: { run_on_ms: 3000 } };
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(ports), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:fans': link(fans) } },
    [ports]: { configuration: { members: registered.map(([id]) => id) },
      _links: { item: registered.map(([id]) => link(ports + id + '/')) } },
    ...Object.fromEntries(registered.map(([id, key]) => [ports + id + '/', { id, key,
      configuration: { name: key }, _links: { self: link(ports + id + '/') } }])),
    [fans]: { configuration: { members: [shared] }, _links: { self: link(fans), item: [link(member)] } },
    [fanProfile]: { profile: 'fan', _links: { describedby: link(fanSchema) } },
    [fanSchema]: { type: 'object', title: 'fan', additionalProperties: false, required: ['configuration'],
      properties: { configuration: $defs.fan }, $defs: { nodeName: $defs.nodeName } },
    [openapi]: { servers: [{ url: api }], paths: {
      '/configuration/site/fans/': { get: {} },
      '/configuration/site/fans/{member}/': { get: {}, patch: {
        parameters: [{ in: 'header', name: 'If-Match', required: true, schema: { type: 'string' } }],
        requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
      } },
    } },
  } });
  await page.route('**' + effective(member), route => route.fulfill({ json: {
    id: shared, key: 'standby', effective: { ptt_nodes: [], ...settings }, _links: { self: link(effective(member)) },
  } }));
  await page.route('**' + member, route => {
    const request = route.request();
    if (request.method() === 'GET') return route.fulfill({ headers: { ETag: etag('fan', writes.length) }, json: {
      id: shared, key: 'standby', configuration: settings,
      _links: { self: link(member), profile: link(fanProfile), 'rpt:effective': link(effective(member)) },
    } });
    if (request.method() !== 'PATCH') return route.fulfill({ status: 405 });
    const patch = request.postDataJSON();
    writes.push({ patch, match: request.headers()['if-match'] });
    const requested = [...settings.ptt_nodes];
    for (const { path, value } of patch) requested[Number(path.split('/').at(-1))] = value;
    if (new Set(requested).size === requested.length) settings = { ...settings, ptt_nodes: requested };
    else delete settings.ptt_nodes;
    return route.fulfill({ status: 202, json: { desired_revision: 'fan-' + writes.length } });
  });

  await page.goto('/?view=configuration');
  const list = await openConfigurationTask(page, 'Equipment', 'Fans');
  await list.getByRole('button', { name: /^Edit.*standby/ }).press('Enter');
  const panel = page.getByRole('dialog', { name: 'standby', exact: true });
  const nodes = panel.getByRole('group', { name: 'PTT nodes', exact: true });
  const first = nodes.getByRole('textbox').nth(0);
  const second = nodes.getByRole('textbox').nth(1);
  const third = nodes.getByRole('textbox').nth(2);
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(first).toHaveValue(upper);
  await expect(second).toHaveValue(lower);
  await second.fill(upper);
  await third.fill(upper);
  await save.click();
  const alert = panel.getByRole('alert');
  await alert.getByRole('button', { name: /Row.*2/ }).press('Enter');
  await expect(alert.getByRole('button', { name: /Row.*3/ })).toBeVisible();
  await expect(second).toBeFocused();
  await expect(second).toHaveAttribute('aria-invalid', 'true');
  expect(writes).toHaveLength(0);

  await third.fill(east);
  await expect(alert.getByRole('button', { name: /Row.*3/ })).toHaveCount(0);
  await expect(alert.getByRole('button', { name: /Row.*2/ })).toBeVisible();
  expect(writes).toHaveLength(0);
  await first.fill(lower);
  await expect(alert).toHaveCount(0);
  await expect(second).toHaveValue(upper);
  expect(writes).toHaveLength(0);
  await save.click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes).toEqual([{ match: etag('fan', 0), patch: [
    { op: 'replace', path: '/configuration/ptt_nodes/0', value: lower },
    { op: 'replace', path: '/configuration/ptt_nodes/1', value: upper },
  ] }]);
});

async function installEquipment(page) {
  const sources = { sensorSource: $defs.sensorSource, nodeName: $defs.nodeName, messageTemplate: $defs.messageTemplate };
  const settings = { $schema: 'https://json-schema.org/draft/2020-12/schema', type: 'object',
    title: 'sensor', properties: { configuration: $defs.sensor }, required: ['configuration'],
    additionalProperties: false, $defs: sources };
  const validator = { name: 'If-Match', in: 'header', required: true, schema: { type: 'string' } };
  const edit = { parameters: [validator] };
  const media = 'application/hal+json';
  const sensor = { enabled: true, label: name, precision: 3,
    source: { type: 'hwmon', device: 'board', channel: 'temp1' } };
  const weather = { ...sensor, label: 'Outside temperature', source: { ...sensor.source, channel: 'temp2' } };
  const siteMember = siteSensors + shared + '/';
  const outsideMember = siteSensors + outside + '/';
  const writes = [];
  let revision = 1;
  let local;
  function createOverride(configuration) {
    local = configuration;
    revision++;
  }

  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + '/configuration/ports/'),
      describedby: link(openapi) } },
    [site]: { configuration: { name: 'River County Radio' }, _links: { self: link(site), 'rpt:sensors': link(siteSensors) } },
    [selectedPort]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' },
      _links: { self: link(selectedPort), 'rpt:sensors': link(portSensors) } },
    [profile]: { profile: 'sensor', _links: { describedby: link(schema) } },
    [collectionProfile]: { profile: 'sensor-collection', _links: {
      describedby: link(api + '/schemas/sensor-collection/'),
    } },
    [schema]: settings,
    [createSchema]: { ...settings, title: 'sensor-collection-create',
      properties: { ...settings.properties, key: { type: 'string' } }, required: ['key', 'configuration'] },
    [openapi]: { servers: [{ url: api }], paths: {
      '/configuration/ports/{port}/sensors/': { get: {}, post: { ...edit, requestBody: {
        content: { [media]: { schema: { $ref: createSchema } } },
      } } },
      '/configuration/ports/{port}/sensors/{member}/': { get: {}, delete: edit, patch: { ...edit, requestBody: {
        content: { 'application/json-patch+json': { schema: { $ref: api + '/schemas/json-patch/' } } },
      } } },
      '/configuration/site/sensors/': { get: {} },
      '/configuration/site/sensors/{member}/': { get: {} },
      '/effective/site/sensors/{member}/': { get: {} },
      '/effective/ports/{port}/sensors/': { get: {} },
      '/effective/ports/{port}/sensors/{member}/': { get: {} },
    } },
  } });

  const member = (href, id, memberKey, configuration) => ({ id, key: memberKey, configuration,
    _links: { self: link(href), profile: link(profile), 'rpt:effective': link(effective(href)) } });
  const values = (href, id, memberKey, configuration, source) => ({
    id, key: memberKey, effective: configuration,
    meta: { sources: {
      '/label': { kind: 'resource', href: source },
      '/precision': { kind: 'resource', href: id === override ? portMember : source },
      '/source/channel': { kind: 'resource', href: source },
    } },
    _links: { self: link(href), profile: link(profile), 'rpt:source': link(id === override ? portMember : source) },
  });
  const collection = (href, itemIDs, projected = false) => ({
    [projected ? 'effective' : 'configuration']: { members: itemIDs },
    _links: { self: link(href), profile: link(collectionProfile), item: itemIDs.map(id => link(href + id + '/')),
      ...(!projected && { 'rpt:effective': link(effective(href)) }) },
  });
  const current = () => 'equipment-' + revision;
  const receipt = self => ({ desired_revision: current(),
    _links: { self: link(self), up: link(portSensors), 'rpt:changes': link(changes) } });

  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const method = request.method();
    if (method === 'GET') {
      if (pathname === changes) return route.fulfill({ json: {
        status: { active_revision: current(), desired_revision: current(), storage: 'ready' },
      } });
      const portView = effective(portSensors);
      const data = {
        [siteSensors]: collection(siteSensors, [outside, shared]),
        [portSensors]: collection(portSensors, local ? [override] : []),
        [portView]: collection(portView, [outside, local ? override : shared], true),
        [siteMember]: member(siteMember, shared, key, sensor),
        [outsideMember]: member(outsideMember, outside, 'outside-temperature', weather),
        [portMember]: local && member(portMember, override, key, local),
        [effective(siteMember)]: values(effective(siteMember), shared, key, sensor, siteMember),
        [effective(outsideMember)]: values(effective(outsideMember), outside, 'outside-temperature', weather, outsideMember),
        [portView + outside + '/']: values(portView + outside + '/', outside, 'outside-temperature', weather, outsideMember),
        [portView + shared + '/']: !local && values(portView + shared + '/', shared, key, sensor, siteMember),
        [effective(portMember)]: local && values(effective(portMember), override, key, { ...sensor, ...local }, siteMember),
      };
      if (!Object.hasOwn(data, pathname)) return route.fallback();
      const body = data[pathname];
      if (!body) return route.fulfill({ status: 404, json: { error: 'not_found' } });
      return route.fulfill({ headers: { ETag: etag(pathname === portMember ? 'member' : 'collection', revision) },
        json: { ...body, meta: { ...body.meta, configuration_revision: current() } } });
    }

    const match = request.headers()['if-match'];
    const contentType = request.headers()['content-type'];
    const body = request.postDataJSON();
    writes.push({ method, pathname, match, contentType, body });
    if (method === 'POST' && pathname === portSensors) {
      if (match !== etag('collection', revision)) return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
      if (local && body?.key === key) return route.fulfill({ status: 409, json: { error: 'conflict' } });
      if (contentType !== media || body?.key !== key) return route.fulfill({ status: 422, json: { error: 'invalid' } });
      createOverride(body.configuration);
      return route.fulfill({ status: 201, headers: { Location: portMember },
        json: { ...receipt(portMember), created: override } });
    }
    if (method === 'DELETE' && pathname === portMember && local) {
      if (match !== etag('member', revision)) return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
      local = undefined;
      revision++;
      return route.fulfill({ status: 202, json: receipt(portSensors) });
    }
    return route.fulfill({ status: 405, json: { error: 'method_not_allowed' } });
  });
  return { writes, createOverride };
}

const outsideName = 'Outside temperature';
async function openSensor(page, list, label) {
  await list.getByRole('combobox', { name: 'Select a member', exact: true }).selectOption({ label });
  await list.getByRole('button', { name: new RegExp('^Edit.*' + label) }).press('Enter');
  const editor = page.getByRole('dialog');
  await expect(editor).toHaveAccessibleName(label);
  return editor;
}

test('a read-only site sensor can be selected and viewed without write controls', async ({ page }) => {
  const { writes } = await installEquipment(page);
  await page.goto('/?view=configuration');
  const list = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const roster = list.getByRole('combobox', { name: 'Select a member', exact: true });
  const editor = await openSensor(page, list, outsideName);
  await expect(roster.locator('option:checked')).toHaveText(outsideName);
  await expect(editor.getByText('Precision', { exact: true })).toBeVisible();
  await expect(editor.getByRole('spinbutton', { name: 'Precision', exact: true })).toHaveCount(0);
  await expect(editor.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await expect(editor.getByRole('button', { name: 'Remove resource', exact: true })).toHaveCount(0);
  await editor.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  await expect(editor).toHaveCount(0);
  await expect(list.getByRole('button', { name: /Edit.*Outside temperature/ })).toBeFocused();
  expect(writes).toEqual([]);
});

test('saving an inherited sensor creates a sparse port override and removing it reveals the site settings', async ({ page }) => {
  const { writes } = await installEquipment(page);
  await page.goto('/?view=configuration&port=' + port);
  const list = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const roster = list.getByRole('combobox', { name: 'Select a member', exact: true });
  const editor = await openSensor(page, list, name);
  const precision = editor.getByRole('spinbutton', { name: 'Precision', exact: true });
  const remove = editor.getByRole('button', { name: 'Remove resource', exact: true });
  await expect(precision).toHaveValue('3');
  await expect(remove).toHaveCount(0);
  await precision.fill('2');
  expect(writes).toEqual([]);
  await editor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  const post = { method: 'POST', pathname: portSensors, match: '"collection-1"',
    contentType: 'application/hal+json', body: { key, configuration: { precision: 2 } } };
  await expect.poll(() => writes).toEqual([post]);
  await expect(editor).toHaveCount(0);
  await expect(roster.locator('option:checked')).toHaveText(name);
  await expect(roster).toHaveValue(new URL(portMember, page.url()).href);
  await openSensor(page, list, name);
  await expect(precision).toHaveValue('2');

  await remove.press('Enter');
  await editor.getByRole('button', { name: 'Confirm resource removal', exact: true }).press('Enter');
  await expect.poll(() => writes).toEqual([post, { method: 'DELETE', pathname: portMember,
    match: '"member-2"', contentType: undefined, body: null }]);
  await expect(editor).toHaveCount(0);
  await expect(roster.locator('option:checked')).toHaveText(name);
  await expect(roster).toHaveValue(new URL(effective(portSensors) + shared + '/', page.url()).href);
  await openSensor(page, list, name);
  await expect(precision).toHaveValue('3');
  await expect(remove).toHaveCount(0);
  expect(new URL(page.url()).searchParams.get('port')).toBe(port);
});

test('a port can remove its own sensor when inherited projections are forbidden', async ({ page }) => {
  const { writes, createOverride } = await installEquipment(page);
  createOverride({ label: name, precision: 2 });
  await page.route('**' + effective(portSensors), route =>
    route.fulfill({ status: 403, json: { error: 'forbidden' } }));
  await page.goto('/?view=configuration&port=' + port);
  const list = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const roster = list.getByRole('combobox', { name: 'Select a member', exact: true });
  await expect(roster.getByRole('option')).toHaveText([name]);
  await expect(list.getByText('Inherited settings could not be refreshed.')).toHaveCount(0);

  const dialog = await openSensor(page, list, name);
  await expect(dialog.getByRole('spinbutton', { name: 'Precision', exact: true })).toHaveValue('2');
  await dialog.getByRole('button', { name: 'Remove resource', exact: true }).press('Enter');
  await dialog.getByRole('button', { name: 'Confirm resource removal', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(roster).toHaveCount(0);
  expect(writes).toEqual([{ method: 'DELETE', pathname: portMember, match: '"member-2"',
    contentType: undefined, body: null }]);
  expect(new URL(page.url()).searchParams.get('port')).toBe(port);
});

test('closing an inherited sensor editor writes nothing and a sibling save refreshes the validator', async ({ page }) => {
  const { writes } = await installEquipment(page);
  await page.goto('/?view=configuration&port=' + port);
  const list = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const editor = await openSensor(page, list, outsideName);
  const precision = editor.getByRole('spinbutton', { name: 'Precision', exact: true });
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  await expect(precision).toHaveValue('3');
  await precision.fill('1');
  await editor.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  await expect(editor).toHaveCount(0);
  expect(writes).toEqual([]);

  await openSensor(page, list, name);
  await precision.fill('2');
  await save.press('Enter');
  await expect(editor).toHaveCount(0);
  await expect(list.getByRole('combobox', { name: 'Select a member' }).getByRole('option', { name }))
    .toHaveAttribute('value', new URL(portMember, page.url()).href);
  await openSensor(page, list, outsideName);
  await expect(precision).toHaveValue('3');
  await precision.fill('1');
  await save.press('Enter');
  // This fixture accepts writes for Cabinet temperature only. The rejection must leave this draft open.
  await expect.poll(() => writes.map(({ method, pathname, match, body }) => ({ method, pathname, match, body })))
    .toEqual([
      { method: 'POST', pathname: portSensors, match: '"collection-1"', body: { key, configuration: { precision: 2 } } },
      { method: 'POST', pathname: portSensors, match: '"collection-2"',
        body: { key: 'outside-temperature', configuration: { precision: 1 } } },
    ]);
  await expect(precision).toHaveValue('1');
});

for (const [race, target] of [
  ['changes revision before the effective collection is read', effective(portSensors)],
  ['replaces a member between collection and member reads', effective(portSensors) + shared + '/'],
]) test('reading the sensor list recovers when a concurrent override ' + race, async ({ page }) => {
  const { writes, createOverride } = await installEquipment(page);
  await page.route('**' + target, route => {
    createOverride({ precision: 2 });
    return route.fallback();
  }, { times: 1 });
  await page.goto('/?view=configuration&port=' + port);
  const list = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const roster = list.getByRole('combobox', { name: 'Select a member', exact: true });
  const warning = list.getByRole('alert').filter({ hasText: 'Inherited settings could not be refreshed.' });
  await expect(warning).toBeVisible();
  await expect(roster).toHaveCount(0);
  await list.getByRole('button', { name: 'Read current settings', exact: true }).press('Enter');
  await expect(list.getByRole('heading', { name: 'Sensors', exact: true })).toBeFocused();
  await expect(roster).toHaveValue(new URL(portSensors + override + '/', page.url()).href);
  await expect(roster.getByRole('option', { name: 'Outside temperature', exact: true })).toHaveCount(1);
  await expect(warning).toHaveCount(0);
  const panel = await openSensor(page, list, name);
  await expect(panel.getByRole('spinbutton', { name: 'Precision', exact: true })).toHaveValue('2');
  expect(writes).toEqual([]);
});

test('an inherited sensor draft survives a denied read of its current value after a conflict', async ({ page }) => {
  const { writes, createOverride } = await installEquipment(page);
  await page.goto('/?view=configuration&port=' + port);
  const list = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const panel = await openSensor(page, list, outsideName);
  const precision = panel.getByRole('spinbutton', { name: 'Precision', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(precision).toHaveValue('3');
  await precision.fill('1');
  createOverride({ precision: 2 });
  await page.route('**' + effective(portSensors) + outside + '/', route =>
    route.fulfill({ status: 403, json: { error: 'forbidden' } }), { times: 1 });
  await save.press('Enter');
  const problem = panel.getByRole('alert').getByText('The configuration changed and the current values could not be read. Read them before updating this draft.');
  await expect(problem).toBeFocused();
  await expect(save).toBeDisabled();
  await expect(precision).toHaveValue('1');
  await panel.getByRole('button', { name: 'Read current settings', exact: true }).press('Enter');
  await panel.getByRole('button', { name: 'Review draft against current values', exact: true }).press('Enter');
  await expect(panel.getByRole('group', { name: 'Settings', exact: true })).toBeFocused();
  await expect(problem).toHaveCount(0);
  await expect(precision).toHaveValue('1');
  await expect(save).toBeEnabled();
  expect(writes).toEqual([{ method: 'POST', pathname: portSensors, match: '"collection-1"',
    contentType: 'application/hal+json', body: { key: 'outside-temperature', configuration: { precision: 1 } } }]);
});

test('discarding a stale inherited draft rediscovers a concurrent override without replaying the write', async ({ page }) => {
  const { writes, createOverride } = await installEquipment(page);
  await page.goto('/?view=configuration&port=' + port);
  const list = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const panel = await openSensor(page, list, name);
  const precision = panel.getByRole('spinbutton', { name: 'Precision', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(precision).toHaveValue('3');
  await precision.fill('2');
  createOverride({ precision: 1 });
  await save.press('Enter');
  await expect.poll(() => writes).toEqual([{ method: 'POST', pathname: portSensors, match: '"collection-1"',
    contentType: 'application/hal+json', body: { key, configuration: { precision: 2 } } }]);
  await expect(save).toBeDisabled();
  await expect(precision).toHaveValue('2');
  const discard = panel.getByRole('button', { name: 'Discard draft', exact: true });
  await expect(discard).toBeEnabled();
  await discard.press('Enter');
  await expect(list.locator('select')).toHaveValue(new URL(portMember, page.url()).href);
  await expect(precision).toHaveValue('1');
  await expect(panel.getByRole('button', { name: 'Remove resource', exact: true })).toBeVisible();
  await expect(save).toBeDisabled();
  expect(new URL(page.url()).searchParams.get('port')).toBe(port);
  expect(writes).toHaveLength(1);
});

test('a failed effective collection read after sibling Save leaves the open sensor draft intact', async ({ page }) => {
  const { writes } = await installEquipment(page);
  await page.goto('/?view=configuration&port=' + port);
  const list = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const roster = list.getByRole('combobox', { name: 'Select a member', exact: true });
  const panel = await openSensor(page, list, name);
  const precision = panel.getByRole('spinbutton', { name: 'Precision', exact: true });
  await precision.fill('2');

  const pending = Promise.withResolvers();
  const release = Promise.withResolvers();
  let effectiveReads = 0;
  let unavailable = true;
  await page.route('**' + effective(portSensors), async route => {
    effectiveReads++;
    if (!unavailable) return route.fallback();
    pending.resolve();
    await release.promise;
    return route.fulfill({ status: 503, json: { error: 'unavailable' } });
  });
  try {
    await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
    await pending.promise;
    await openSensor(page, list, outsideName);
    await expect(precision).toHaveValue('3');
    await precision.fill('1');
  } finally {
    release.resolve();
  }

  await expect(list.locator('[role="alert"]').filter({ hasText: 'Inherited settings could not be refreshed.' })).toBeAttached();
  await expect(precision).toHaveValue('1');
  await panel.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  const retry = list.getByRole('button', { name: 'Read current settings', exact: true });
  const readsBeforeRetry = effectiveReads;
  unavailable = false;
  await retry.press('Enter');
  await expect(list.getByRole('heading', { name: 'Sensors', exact: true })).toBeFocused();
  await expect(roster.locator('option[value="' + new URL(portMember, page.url()).href + '"]')).toHaveCount(1);
  await expect(retry).toHaveCount(0);
  await expect(roster.locator('option:checked')).toHaveText(outsideName);
  expect(new URL(page.url()).searchParams.get('port')).toBe(port);
  expect(effectiveReads).toBe(readsBeforeRetry + 1);
  expect(writes).toEqual([{ method: 'POST', pathname: portSensors, match: '"collection-1"',
    contentType: 'application/hal+json', body: { key, configuration: { precision: 2 } } }]);
});

test('an optional fan temperature curve preserves the draft when a single point is corrected or removed', async ({ page }) => {
  const fans = site + 'fans/';
  const createSchema = { $schema: 'https://json-schema.org/draft/2020-12/schema', title: 'fan-collection-create',
    type: 'object', additionalProperties: false, required: ['key', 'configuration'],
    properties: { key: { type: 'string' }, configuration: $defs.fan }, $defs: { nodeName: $defs.nodeName } };
  const calls = [];
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:fans': link(fans) } },
    [api + '/schemas/fan-collection-create/']: createSchema,
    [openapi]: { servers: [{ url: api }], paths: { '/configuration/site/fans/': { get: {}, post: {
      parameters: [{ in: 'header', name: 'If-Match', required: true, schema: { type: 'string' } }],
      requestBody: { content: { 'application/hal+json': { schema: { $ref: api + '/schemas/fan-collection-create/' } } } },
    } } } },
  } });
  const memberUrls = [fans + shared + '/', fans + outside + '/'];
  await page.route('**' + fans + '**', route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    if (request.method() === 'POST' && pathname === fans) {
      const location = memberUrls[calls.length];
      calls.push({ match: request.headers()['if-match'], body: request.postDataJSON() });
      return route.fulfill({ status: 201, headers: { Location: location },
        json: { desired_revision: 'fans-' + calls.length, _links: { self: link(location), up: link(fans) } } });
    }
    if (request.method() !== 'GET') return route.fulfill({ status: 405 });
    if (pathname === fans) return route.fulfill({ headers: { ETag: etag('fans', calls.length) }, json: {
      configuration: { members: [shared, outside].slice(0, calls.length) },
      _links: { self: link(fans), item: memberUrls.slice(0, calls.length).map(link) },
    } });
    const member = calls[memberUrls.indexOf(pathname)];
    return member ? route.fulfill({ json: { ...member.body, _links: { self: link(pathname) } } }) : route.fallback();
  });

  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Equipment', 'Fans');
  const addFan = panel.getByRole('button', { name: 'Add fan', exact: true });
  await addFan.click();
  const dialog = page.getByRole('dialog', { name: 'Add fan', exact: true });
  const draft = dialog.getByRole('group', { name: 'New member settings', exact: true });
  const keyField = draft.getByRole('textbox', { name: 'Key', exact: true });
  const runOn = draft.getByRole('spinbutton', { name: 'Run on (ms)', exact: true });
  const curve = draft.getByRole('group', { name: 'Temperature curve', exact: true });
  const addPoint = curve.getByRole('button', { name: /Add a row to.*Temperature curve/ });
  const create = draft.getByRole('button', { name: 'Create member', exact: true });
  await keyField.fill('standby');
  await runOn.fill('3000');
  await addPoint.click();
  await curve.getByRole('spinbutton', { name: 'Temperature', exact: true }).fill('30');
  await curve.getByRole('spinbutton', { name: 'Duty', exact: true }).fill('0.25');
  await create.click();
  const error = dialog.getByRole('alert').getByRole('button');
  await expect(error).toHaveCount(1);
  await error.click();
  await expect.poll(() => curve.evaluate(group => group.contains(group.ownerDocument.activeElement))).toBe(true);
  expect(calls).toHaveLength(0);

  await curve.getByRole('button', { name: /Remove row.*1/ }).click();
  await expect(curve.getByRole('listitem')).toHaveCount(0);
  await expect(error).toHaveCount(0);
  await expect(keyField).toHaveValue('standby');
  await expect(runOn).toHaveValue('3000');
  await create.click();
  await expect.poll(() => calls.slice()).toEqual([{ match: etag('fans', 0),
    body: { key: 'standby', configuration: { timing: { run_on_ms: 3000 } } } }]);

  await expect(draft).toBeHidden();
  await expect(panel.getByRole('option', { name: 'standby', exact: true })).toBeAttached();
  await addFan.click();
  await keyField.fill('cabinet');
  await runOn.fill('4500');
  for (const [index, temperature, duty] of [[1, '30', '0.25'], [2, '50', '0.8']]) {
    await addPoint.click();
    const point = curve.getByRole('listitem').nth(index - 1);
    await point.getByRole('spinbutton', { name: 'Temperature', exact: true }).fill(temperature);
    await point.getByRole('spinbutton', { name: 'Duty', exact: true }).fill(duty);
  }
  expect(calls).toHaveLength(1);
  await create.click();
  await expect.poll(() => calls.length).toBe(2);
  expect(calls[1]).toEqual({ match: etag('fans', 1), body: { key: 'cabinet',
    configuration: { timing: { run_on_ms: 4500 },
      temperature_curve: [{ temperature: 30, duty: 0.25 }, { temperature: 50, duty: 0.8 }] } } });
});
