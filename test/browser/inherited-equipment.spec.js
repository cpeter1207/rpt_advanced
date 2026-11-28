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
  const portMember = portSensors + override + '/';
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

test('saving an inherited sensor creates a sparse port override and removing it reveals the site settings', async ({ page }) => {
  const { writes } = await installEquipment(page);
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const roster = panel.getByRole('combobox', { name: 'Select a member', exact: true });
  const precision = panel.getByRole('spinbutton', { name: 'Precision', exact: true });
  const remove = panel.getByRole('button', { name: 'Remove resource', exact: true });

  await roster.selectOption({ label: name });
  await expect(panel.getByRole('heading', { name, exact: true })).toBeVisible();
  await expect(precision).toHaveValue('3');
  await expect(remove).toHaveCount(0);
  await precision.fill('2');
  expect(writes).toEqual([]);
  await panel.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  const post = { method: 'POST', pathname: portSensors, match: '"collection-1"',
    contentType: 'application/hal+json', body: { key, configuration: { precision: 2 } } };
  await expect.poll(() => writes).toEqual([post]);
  await expect(roster.locator('option:checked')).toHaveText(name);
  await expect(precision).toHaveValue('2');

  await remove.press('Enter');
  await panel.getByRole('button', { name: 'Confirm resource removal', exact: true }).press('Enter');
  await expect.poll(() => writes).toEqual([post, { method: 'DELETE', pathname: portSensors + override + '/',
    match: '"member-2"', contentType: undefined, body: null }]);
  await expect(roster.locator('option:checked')).toHaveText(name);
  await expect(precision).toHaveValue('3');
  await expect(remove).toHaveCount(0);
  await expect(page.getByRole('combobox', { name: 'Site or port' })).toHaveValue(port);
});

test('saving one inherited sensor preserves the other sensor draft and its reviewed validator', async ({ page }) => {
  const { writes } = await installEquipment(page);
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const roster = panel.getByRole('combobox', { name: 'Select a member', exact: true });
  const precision = panel.getByRole('spinbutton', { name: 'Precision', exact: true });
  const save = panel.getByRole('button', { name: 'Save changes', exact: true });
  await roster.selectOption({ label: 'Outside temperature' });
  await expect(precision).toHaveValue('3');
  await precision.fill('1');
  await roster.selectOption({ label: name });
  await precision.fill('2');
  await save.press('Enter');
  await expect(panel.getByRole('button', { name: 'Remove resource', exact: true })).toBeVisible();
  await roster.selectOption({ label: 'Outside temperature' });
  await expect(precision).toHaveValue('1');
  await expect(save).toBeEnabled();
  expect(writes).toHaveLength(1);

  await save.press('Enter');
  await expect.poll(() => writes.map(({ method, pathname, match, body }) => ({ method, pathname, match, body })))
    .toEqual([
      { method: 'POST', pathname: portSensors, match: '"collection-1"', body: { key, configuration: { precision: 2 } } },
      { method: 'POST', pathname: portSensors, match: '"collection-1"',
        body: { key: 'outside-temperature', configuration: { precision: 1 } } },
    ]);
  await expect(save).toBeDisabled();
  await expect(precision).toHaveValue('1');
});

test('discarding a stale inherited draft rediscovers a concurrent override without replaying the write', async ({ page }) => {
  const { writes, createOverride } = await installEquipment(page);
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const roster = panel.getByRole('combobox', { name: 'Select a member', exact: true });
  const precision = panel.getByRole('spinbutton', { name: 'Precision', exact: true });
  const save = panel.getByRole('button', { name: 'Save changes', exact: true });
  await roster.selectOption({ label: name });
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
  await expect(roster).toHaveValue(new URL(portSensors + override + '/', page.url()).href);
  await expect(precision).toHaveValue('1');
  await expect(panel.getByRole('button', { name: 'Remove resource', exact: true })).toBeVisible();
  await expect(save).toBeDisabled();
  await expect(page.getByRole('combobox', { name: 'Site or port' })).toHaveValue(port);
  expect(writes).toHaveLength(1);
});

test('a failed effective collection read after sibling Save keeps the selected inherited draft through retry', async ({ page }) => {
  const { writes } = await installEquipment(page);
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Equipment', 'Sensors');
  const roster = panel.getByRole('combobox', { name: 'Select a member', exact: true });
  const precision = panel.getByRole('spinbutton', { name: 'Precision', exact: true });
  const retry = panel.getByRole('button', { name: 'Read current settings', exact: true });
  const outsideUrl = new URL(effective(portSensors) + outside + '/', page.url()).href;
  await roster.selectOption({ label: 'Outside temperature' });
  await expect(precision).toHaveValue('3');
  await precision.fill('1');
  await roster.selectOption({ label: name });
  await precision.fill('2');

  const pending = Promise.withResolvers();
  const release = Promise.withResolvers();
  let effectiveReads = 0;
  await page.route('**' + effective(portSensors), async route => {
    effectiveReads++;
    if (effectiveReads !== 1) return route.fallback();
    pending.resolve();
    await release.promise;
    return route.fulfill({ status: 503, json: { error: 'unavailable' } });
  });
  try {
    await panel.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
    await pending.promise;
    await roster.selectOption({ label: 'Outside temperature' });
    await expect(precision).toHaveValue('1');
  } finally {
    release.resolve();
  }

  await expect(retry).toBeVisible();
  await expect(roster).toHaveValue(outsideUrl);
  await expect(precision).toHaveValue('1');
  expect(effectiveReads).toBe(1);
  await retry.press('Enter');
  await expect(panel.getByRole('heading', { name: 'Sensors', exact: true })).toBeFocused();
  // The new authored member URL proves the successful retry updated the roster.
  const authoredUrl = new URL(portSensors + override + '/', page.url()).href;
  await expect(roster.locator('option[value="' + authoredUrl + '"]')).toHaveCount(1);
  await expect(retry).toHaveCount(0);
  await expect(roster).toHaveValue(outsideUrl);
  await expect(precision).toHaveValue('1');
  await expect(page.getByRole('combobox', { name: 'Site or port' })).toHaveValue(port);
  expect(effectiveReads).toBe(2);
  expect(writes).toEqual([{ method: 'POST', pathname: portSensors, match: '"collection-1"',
    contentType: 'application/hal+json', body: { key, configuration: { precision: 2 } } }]);
});
