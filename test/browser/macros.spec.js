import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1/';
const site = api + 'configuration/site/';
const collection = site + 'command/macros/';
const id = '41bd7260-a62a-4b5c-8f2c-1c62a20126a4';
const member = collection + id + '/';
const link = href => ({ href });

function collectDefinitions(node, definitions) {
  if (!node || typeof node !== 'object') return;
  if (node.$ref?.startsWith('#/$defs/')) {
    const name = node.$ref.slice('#/$defs/'.length);
    if (!Object.hasOwn(definitions, name)) {
      definitions[name] = $defs[name];
      collectDefinitions(definitions[name], definitions);
    }
  }
  for (const child of Object.values(node)) collectDefinitions(child, definitions);
}

async function macroFixture(page, actions, { siteActions } = {}) {
  const onPort = siteActions !== undefined;
  const ports = api + 'configuration/ports/';
  const portPath = ports + port + '/';
  const portCollection = portPath + 'command/macros/';
  const memberId = onPort ? '731432dc-789f-45c4-95aa-4f9378b874a1' : id;
  const target = onPort ? portCollection + memberId + '/' : member;
  const effective = target.replace('/configuration/', '/effective/');
  const siteEffective = member.replace('/configuration/', '/effective/');
  const key = 'ordered-macro';
  const path = onPort ? '/configuration/ports/{port}/command/macros/{member}/'
    : '/configuration/site/command/macros/{member}/';
  let revision = 1;
  const meta = () => ({ configuration_revision: 'macro-revision-' + revision });
  const profile = api + 'profiles/macro/';
  const schema = api + 'schemas/macro/';
  const openapi = api + 'openapi.json';
  const definitions = {};
  collectDefinitions($defs.commandMacro, definitions);
  const calls = [];
  const writes = [];
  page.on('request', request => {
    const { pathname } = new URL(request.url());
    if (pathname.startsWith(api) && request.method() !== 'GET') writes.push([request.method(), pathname]);
  });
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi),
      ...(onPort && { 'rpt:ports': link(ports) }),
    } },
    [site]: { configuration: { name: 'Fixture station' }, _links: {
      'rpt:sections': [link(collection)], 'rpt:macros': link(collection),
    } },
    [collection]: { configuration: { members: [id] }, _links: { item: [link(member)] } },
    ...(onPort && {
      [portPath]: { id: port, key: 'fixture-port', configuration: { name: 'Fixture port' }, _links: {
        'rpt:macros': link(portCollection),
      } },
      [portCollection]: { configuration: { members: [memberId] }, _links: { item: [link(target)] } },
      [member]: { id, key, meta: meta(), configuration: { actions: siteActions }, _links: {
        profile: link(profile), self: link(member), 'rpt:effective': link(siteEffective),
      } },
      [siteEffective]: { id, key, meta: meta(), effective: { actions: siteActions } },
    }),
    [profile]: { profile: 'macro', _links: { describedby: link(schema) } },
    [schema]: { type: 'object', properties: { configuration: $defs.commandMacro }, $defs: definitions },
    [openapi]: { servers: [{ url: api }], paths: { [path]: { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  if (onPort) {
    await page.route('**' + collection, route => route.fulfill({
      json: { configuration: { members: revision === 1 ? [id] : [] },
        _links: { item: revision === 1 ? [link(member)] : [] } },
    }));
    await page.route('**' + effective, route => route.fulfill({
      json: { id: memberId, key, meta: meta(), effective: { actions } },
    }));
  }
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      calls.push({ etag: request.headers()['if-match'], patch: request.postDataJSON() });
      if (onPort) {
        revision = 2;
        return route.fulfill({ status: 412, contentType: 'application/hal+json', json: {
          error: 'precondition_failed', _links: {
            self: link(target), profile: link(profile),
            curies: [{ name: 'rpt', href: api + 'rels/{rel}/', templated: true }],
          },
        } });
      }
      return route.fulfill({ status: 202, json: { desired_revision: 'next' } });
    }
    const validator = revision === 1 ? '"macro-draft"' : '"macro-current"';
    return route.fulfill({ headers: { ETag: validator }, json: {
      id: memberId, key, meta: meta(), configuration: { actions }, _links: {
        profile: link(profile), self: link(target), ...(onPort && { 'rpt:effective': link(effective) }),
      },
    } });
  });
  await page.goto('/?view=configuration' + (onPort ? '&port=' + port : ''));
  await openConfigurationTask(page, 'Messages & Automation', 'Macros');
  await expect(page.getByRole('heading', { name: 'ordered-macro', exact: true })).toBeVisible();
  return { calls, writes };
}

test('reviewing a stale port macro reset preserves its actions when the site macro is removed', async ({ page }) => {
  const { calls } = await macroFixture(page, [{ action: 'pause', timing: { duration_ms: 150 } }], {
    siteActions: [{ action: 'pause', timing: { duration_ms: 75 } }],
  });
  const reset = page.getByRole('button', { name: 'Reset to Defaults', exact: true });
  const duration = page.getByRole('spinbutton', { name: 'Duration (ms)', exact: true });
  const save = page.getByRole('button', { name: 'Save changes', exact: true });
  await expect(duration).toHaveValue('150');
  await reset.click();
  await expect(duration).toHaveValue('75');
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect(page.getByRole('alert')).toContainText('The configuration changed after you opened this draft.');

  await page.getByRole('button', { name: 'Review draft against current values', exact: true }).click();
  await expect(page.getByRole('group', { name: 'Settings', exact: true })).toBeFocused();
  await expect(duration).toHaveValue('150');
  await expect(reset).toBeDisabled();
  await expect(save).toBeDisabled();
  expect(calls).toEqual([{ etag: '"macro-draft"', patch: [
    { op: 'remove', path: '/configuration/actions' },
  ] }]);
});

test('a site macro saves an explicit false receive CTCSS operand', async ({ page }) => {
  const { calls, writes } = await macroFixture(page, [{ action: 'pause', timing: { duration_ms: 150 } }]);
  const actions = page.getByRole('group', { name: 'Actions', exact: true });
  await actions.getByRole('button', { name: /Add a row to.*Actions/ }).press('Enter');
  const row = actions.getByRole('listitem').nth(1);
  await row.getByRole('combobox', { name: 'Action', exact: true }).selectOption('interface_control');
  await row.getByRole('combobox', { name: 'Action options', exact: true }).selectOption({ label: 'Set receive CTCSS' });
  await expect(row.getByRole('checkbox', { name: 'Enabled', exact: true })).not.toBeChecked();
  expect(writes).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"macro-draft"', patch: [
    { op: 'add', path: '/configuration/actions/1', value: { action: 'interface_control', operation: 'set_receive_ctcss', enabled: false } },
  ] }]);
  expect(writes).toEqual([['PATCH', member]]);
});

test('a versioned macro edits typed operands and reorders actions from the keyboard', async ({ page }) => {
  const { calls, writes } = await macroFixture(page, [
    { action: 'pause', timing: { duration_ms: 150 } },
    { action: 'interface_control', operation: 'write_pin', pin: { domain: 'sound_gpio', pin: 1 }, state: 'off' },
  ]);
  const actions = page.getByRole('group', { name: 'Actions', exact: true });
  const rows = actions.getByRole('listitem');
  const pause = rows.nth(0).getByRole('spinbutton', { name: 'Duration (ms)' });
  await expect(pause).toHaveValue('150');
  await pause.fill('275');
  const pinRow = rows.nth(1);
  await expect(pinRow.getByRole('combobox', { name: 'Action options' }).locator('option:checked')).toHaveText('Write pin');
  const domain = pinRow.getByRole('combobox', { name: 'Domain', exact: true });
  const pin = pinRow.getByRole('spinbutton', { name: 'Pin', exact: true });
  await expect(domain.locator('option:checked')).toHaveText('Sound GPIO');
  await expect(pin).toHaveValue('1');
  await expect(pin).toHaveAttribute('max', '8');
  await domain.selectOption({ label: 'Parallel' });
  await expect(pin).toHaveAttribute('min', '2');
  await expect(pin).toHaveAttribute('max', '9');
  await expect(pin).toHaveValue('1');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(pin).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(writes).toHaveLength(0);
  await pin.fill('4');
  const state = pinRow.getByRole('combobox', { name: 'State', exact: true });
  const duration = pinRow.getByRole('spinbutton', { name: 'Duration (ms)' });
  await expect(duration).toHaveCount(0);
  await state.selectOption({ label: 'Pulse' });
  await expect(duration).toHaveAttribute('step', '100');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(duration).toHaveAccessibleDescription('Provide a value for this field.');
  await duration.fill('150');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(duration).toHaveAccessibleDescription(/Enter a number in increments of .*100/);
  await page.getByRole('alert').getByRole('link', { name: 'Duration (ms)', exact: true }).press('Enter');
  await expect(duration).toBeFocused();
  expect(writes).toHaveLength(0);
  await duration.fill('200');
  await expect(duration).toHaveValue('200');
  await expect(duration).not.toHaveAttribute('aria-invalid', 'true');
  await state.selectOption({ label: 'Off' });
  const timing = pinRow.getByRole('combobox', { name: 'Timing', exact: true });
  await expect(timing.locator('option:checked')).toHaveText(/Timing.*unavailable for this action setting/);
  await timing.selectOption('remove');
  await expect(timing).toHaveCount(0);
  await expect(duration).toHaveCount(0);
  const pinID = await pin.getAttribute('id');
  const moveUp = pinRow.getByRole('button', { name: /Move row.*2.*up/ });
  await moveUp.focus();
  await moveUp.press('Enter');
  await expect(rows.nth(0).getByRole('spinbutton', { name: 'Pin', exact: true })).toHaveAttribute('id', pinID);
  await expect(rows.nth(0).getByRole('spinbutton', { name: 'Pin', exact: true })).toHaveValue('4');
  await expect(rows.nth(1).getByRole('spinbutton', { name: 'Duration (ms)' })).toHaveValue('275');

  const add = actions.getByRole('button', { name: /Add a row to.*Actions/ });
  await add.click();
  const third = rows.nth(2);
  const action = third.getByRole('combobox', { name: 'Action', exact: true });
  await expect(action.locator('option[value="unlock_administration"]')).toHaveCount(0);
  await action.selectOption('execute_dtmf');
  await third.getByRole('textbox', { name: 'Digits', exact: true }).fill('001#');
  await third.getByRole('textbox', { name: 'Parameter', exact: true }).fill('007');
  await add.click();
  const fourth = rows.nth(3);
  await fourth.getByRole('combobox', { name: 'Action', exact: true }).selectOption('interface_control');
  await fourth.getByRole('combobox', { name: 'Action options' }).selectOption({ label: 'Write pin' });
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect(page.getByRole('alert').getByRole('link', { name: 'Domain', exact: true })).toBeVisible();
  await fourth.getByRole('button', { name: /Remove row.*4/ }).click();
  await expect(rows).toHaveCount(3);
  await expect(page.getByRole('alert')).toHaveCount(0);

  expect(writes).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(writes).toEqual([['PATCH', member]]);
  const path = '/configuration/actions/';
  expect(calls).toEqual([{ etag: '"macro-draft"', patch: [
    { op: 'replace', path: path + '0/action', value: 'interface_control' },
    { op: 'add', path: path + '0/operation', value: 'write_pin' },
    { op: 'add', path: path + '0/pin', value: { domain: 'parallel', pin: 4 } },
    { op: 'add', path: path + '0/state', value: 'off' },
    { op: 'remove', path: path + '0/timing' },
    { op: 'replace', path: path + '1/action', value: 'pause' },
    { op: 'remove', path: path + '1/operation' },
    { op: 'remove', path: path + '1/pin' },
    { op: 'remove', path: path + '1/state' },
    { op: 'add', path: path + '1/timing', value: { duration_ms: 275 } },
    { op: 'add', path: path + '2', value: { action: 'execute_dtmf', digits: '001#', parameter: '007' } },
  ] }]);
});

test('Reset keeps the actions of a site macro that has no default definition', async ({ page }) => {
  const { writes } = await macroFixture(page, [{ action: 'pause', timing: { duration_ms: 150 } }]);
  const reset = page.getByRole('button', { name: 'Reset to Defaults', exact: true });
  const duration = page.getByRole('spinbutton', { name: 'Duration (ms)', exact: true });
  await expect(duration).toHaveValue('150');
  await expect(reset).toBeDisabled();

  await duration.fill('225');
  await reset.click();
  await expect(duration).toHaveValue('150');
  await expect(page.getByRole('button', { name: 'Save changes', exact: true })).toBeDisabled();
  expect(writes).toEqual([]);
});
