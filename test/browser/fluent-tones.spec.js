import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1/';
const site = api + 'configuration/site/';
const link = href => ({ href });
const object = properties => ({ type: 'object', properties });

const messageDefinitions = { messageTemplate: $defs.messageTemplate, fluentPattern: $defs.fluentPattern,
  fluentMessageForms: $defs.fluentMessageForms, messageBindings: $defs.messageBindings,
  messageBindingSource: $defs.messageBindingSource, fluentIdentifier: $defs.fluentIdentifier,
  decibels: $defs.decibels, frequency: $defs.frequency };

async function editableResource(page, { name, rel, target, collection, key, schema, definitions, configuration,
  effectiveStatus }) {
  const openapi = api + 'openapi.json';
  const profile = api + 'profiles/' + name + '/';
  const schemaPath = api + 'schemas/' + name + '/';
  const section = collection ?? target;
  const effective = target.replace('/configuration/', '/effective/');
  const calls = [];
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: {
      'rpt:sections': [link(section)], [rel]: link(section),
    } },
    ...(collection && { [collection]: { _links: { item: [link(target)] } } }),
    [profile]: { profile: name, _links: { describedby: link(schemaPath) } },
    [schemaPath]: { ...object({ configuration: schema }), $defs: definitions },
    [openapi]: { paths: { [target]: { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  if (effectiveStatus) {
    await page.route('**' + effective, route => route.fulfill({
      status: effectiveStatus, json: { error: 'unavailable' },
    }));
  }
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      calls.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
      return route.fulfill({ status: 202, json: { desired_revision: 'next' } });
    }
    return route.fulfill({ headers: { ETag: '"named-draft"' }, json: {
      key, configuration, _links: { profile: link(profile), self: link(target),
        ...(effectiveStatus && { 'rpt:effective': link(effective) }),
      },
    } });
  });
  return calls;
}

test('a named message preserves multiline Fluent text through review and save', async ({ page }) => {
  const id = '71243aed-cc06-435b-9c90-18a53528de52';
  const collection = site + 'telemetry/messages/';
  const original = 'Welcome, { $operator }.\nThe net will begin shortly.';
  const updated = 'Good evening, { $operator }.\nThe net will begin shortly.';
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection, target: collection + id + '/', key: 'net-welcome',
    schema: $defs.message,
    definitions: messageDefinitions,
    configuration: { content: original, bindings: { operator: 'node.name' } },
  });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Messages & Automation', 'Messages');
  await expect(page.getByRole('heading', { name: 'net-welcome', exact: true })).toBeVisible();
  const content = page.getByRole('textbox', { name: 'Content', exact: true });
  await expect(content).toHaveValue(original);
  await content.fill(updated);
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/content', value: updated },
  ] }]);
});

test('a named Morse message rejects 24000 Hz and saves the highest valid frequency', async ({ page }) => {
  const collection = site + 'telemetry/messages/';
  const target = collection + '71243aed-cc06-435b-9c90-18a53528de52/';
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection, target, key: 'net-id',
    schema: $defs.message, definitions: messageDefinitions, configuration: { morse: { text: 'NET', frequency_hz: 700 } },
  });
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Messages & Automation', 'Messages');
  const morse = panel.getByRole('group', { name: 'Morse', exact: true });
  const frequency = morse.getByRole('spinbutton', { name: 'Frequency (Hz)', exact: true });
  const save = panel.getByRole('button', { name: 'Save changes', exact: true });
  await expect(frequency).toHaveValue('700');
  await expect(frequency).toHaveAttribute('max', '23999');
  await frequency.fill('800');
  await frequency.fill('24000');
  await save.press('Enter');
  await panel.getByRole('alert').getByRole('link', { name: 'Frequency (Hz)', exact: true }).press('Enter');
  await expect(frequency).toBeFocused();
  await expect(frequency).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(calls).toHaveLength(0);
  await frequency.fill('23999');
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/morse/frequency_hz', value: 23999 },
  ] }]);
});

test('mailbox callsign review links the format error and accepts a portable callsign unchanged', async ({ page }) => {
  const collection = site + 'mailboxes/';
  const target = collection + '71243aed-cc06-435b-9c90-18a53528de52/';
  const calls = await editableResource(page, {
    name: 'mailbox', rel: 'rpt:mailboxes', collection, target, key: '5712',
    schema: $defs.mailbox, configuration: { callsign: 'N0CALL' },
  });
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Messages & Automation', 'Mailboxes');
  await expect(panel.getByRole('heading', { name: 'Mailboxes', level: 2 })).toBeVisible();
  await expect(panel.getByRole('heading', { name: 'N0CALL', level: 3 })).toBeVisible();
  const callsign = panel.getByRole('textbox', { name: 'Callsign', exact: true });
  const save = panel.getByRole('button', { name: 'Save changes', exact: true });
  const help = 'Use 1 to 16 letters, digits, slashes, or hyphens. For example, N0CALL/P.';
  await expect(panel.getByText(help, { exact: true })).toBeVisible();
  await expect(callsign).toHaveAccessibleDescription(help);
  await callsign.fill('BAD CALL!');
  await save.press('Enter');
  await expect(callsign).toHaveAccessibleDescription(help + ' Enter a value in the required format.');
  await expect(save).toBeEnabled();
  await panel.getByRole('alert').getByRole('link', { name: 'Callsign', exact: true }).press('Enter');
  await expect(callsign).toBeFocused();
  await callsign.fill('N0CALL/P-1');
  await expect(panel.getByRole('alert')).toHaveCount(0);
  expect(calls).toHaveLength(0);
  await save.press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls[0]).toEqual({ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/callsign', value: 'N0CALL/P-1' },
  ] });
});

test('a permanent group rejects duplicate remote nodes and preserves leading zeros', async ({ page }) => {
  const collection = site + 'permanent-groups/';
  const calls = await editableResource(page, {
    name: 'permanent-group', rel: 'rpt:permanent-groups', collection,
    target: collection + '71243aed-cc06-435b-9c90-18a53528de52/', key: 'evening-net',
    schema: $defs.permanentLink, definitions: { nodeId: $defs.nodeId },
    configuration: { remote_node: ['1200', '1205'] },
  });
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Messages & Automation', 'Permanent groups');
  const nodes = panel.getByRole('group', { name: 'Remote node number', exact: true }).getByRole('textbox');
  const save = panel.getByRole('button', { name: 'Save changes', exact: true });
  await expect(nodes.first()).toHaveAttribute('inputmode', 'numeric');
  await expect(nodes.first()).toHaveValue('1200');
  await nodes.first().fill('1205');
  await save.press('Enter');
  const alert = panel.getByRole('alert');
  await alert.getByRole('link', { name: /Row.*2/ }).press('Enter');
  await expect(nodes.nth(1)).toBeFocused();
  await expect(nodes.nth(1)).toHaveAccessibleDescription('This value already appears in an earlier row.');
  expect(calls).toHaveLength(0);

  await nodes.first().fill('001205');
  await expect(alert).toHaveCount(0);
  await expect(nodes.nth(1)).toHaveValue('1205');
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/remote_node/0', value: '001205' },
  ] }]);
});

test('resetting a site permanent group preserves its destinations in priority order', async ({ page }) => {
  const collection = site + 'permanent-groups/';
  const calls = await editableResource(page, {
    name: 'permanent-group', rel: 'rpt:permanent-groups', collection,
    target: collection + '71243aed-cc06-435b-9c90-18a53528de52/', key: 'evening-net',
    schema: $defs.permanentLink, definitions: { nodeId: $defs.nodeId },
    configuration: { remote_node: ['001205', '1206'], group_name: 'Evening net' },
  });
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Messages & Automation', 'Permanent groups');
  const nodes = panel.getByRole('group', { name: 'Remote node number', exact: true }).getByRole('textbox');
  await expect(panel.getByRole('textbox', { name: 'Link group', exact: true })).toHaveValue('Evening net');
  await panel.getByRole('button', { name: 'Reset to Defaults', exact: true }).press('Enter');
  await expect(nodes).toHaveCount(2);
  await expect(nodes.nth(0)).toHaveValue('001205');
  await expect(nodes.nth(1)).toHaveValue('1206');
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'remove', path: '/configuration/group_name' },
  ] }]);
});

test('removing local DTMF definitions preserves a sibling and restores the built-in status mapping', async ({ page }) => {
  const target = site + 'command/settings/';
  const effective = target.replace('/configuration/', '/effective/');
  const profile = api + 'profiles/command/';
  const schema = api + 'schemas/command/';
  const openapi = api + 'openapi.json';
  const changes = api + 'changes/';
  const custom = 'local/console~admin';
  const sibling = 'net-check';
  const mappings = {
    [custom]: { action: 'link_status', command: '*781', protected: true },
    status: { command: '*780', protected: true },
    [sibling]: { action: 'link_status', command: '*782', protected: true },
  };
  const command = structuredClone($defs.commandSettings);
  delete command.properties.macros;
  const builtin = command.properties.mappings.default.status;
  let revision = 1;
  const etag = () => '"commands-' + revision + '"';
  const version = () => 'commands-' + revision;
  const writes = [];
  page.on('request', request => {
    const path = new URL(request.url()).pathname;
    if (path.startsWith(api) && request.method() !== 'GET') {
      writes.push({ method: request.method(), path, etag: request.headers()['if-match'], body: request.postDataJSON() });
    }
  });
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:command': link(target) } },
    [profile]: { profile: 'command', _links: { describedby: link(schema) } },
    [schema]: { ...object({ configuration: command }), $defs },
    [openapi]: { servers: [{ url: api }], paths: { '/configuration/site/command/settings/': { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'GET') return route.fulfill({ headers: { ETag: etag() }, json: {
      configuration: { mappings }, meta: { configuration_revision: version() },
      _links: { self: link(target), profile: link(profile), 'rpt:effective': link(effective) },
    } });
    if (request.method() !== 'PATCH') return route.fulfill({ status: 405 });
    if (request.headers()['if-match'] !== etag()) return route.fulfill({ status: 412 });
    const patch = request.postDataJSON();
    const key = new Map([['/configuration/mappings/local~1console~0admin', custom], ['/configuration/mappings/status', 'status']]).get(patch[0]?.path);
    if (patch.length !== 1 || patch[0].op !== 'remove' || !Object.hasOwn(mappings, key)) return route.fulfill({ status: 422 });
    delete mappings[key];
    revision++;
    return route.fulfill({ status: 202, json: { desired_revision: version(), _links: { self: link(target), 'rpt:changes': link(changes) } } });
  });
  await page.route('**' + effective, route => route.fulfill({ headers: { ETag: etag() }, json: {
    effective: { mappings: { ...mappings, status: { ...builtin, ...mappings.status } } }, meta: { configuration_revision: version() },
  } }));
  await page.route('**' + changes, route => route.fulfill({ json: { status: {
    desired_revision: version(), active_revision: version(), historical_activation: 'confirmed', storage: 'ready',
  } } }));

  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Messages & Automation', 'DTMF and commands');
  const editor = panel.getByRole('group', { name: 'Mappings', exact: true });
  const row = name => editor.getByRole('group', { name, exact: true });
  const remove = name => editor.getByRole('button', { name: new RegExp('^Remove local definition.*' + name) });
  const digits = name => row(name).getByRole('textbox', { name: 'Command', exact: true });
  const protectedField = name => row(name).getByRole('checkbox', { name: 'Protected', exact: true });
  const pending = editor.getByText('The controller will resolve this default when you save.', { exact: true });
  const save = panel.getByRole('button', { name: 'Save changes', exact: true });
  const expected = [];
  async function removeAndSave(name, path) {
    await remove(name).press('Enter');
    await expect(editor.getByRole('textbox', { name: 'New member key', exact: true })).toBeFocused();
    await expect(pending).toBeVisible();
    await expect(digits(sibling)).toHaveValue('*782');
    await expect(protectedField(sibling)).toBeChecked();
    expect(writes).toEqual(expected);
    expected.push({ method: 'PATCH', path: target, etag: etag(), body: [{ op: 'remove', path }] });
    const nextTag = '"commands-' + (revision + 1) + '"';
    const readback = page.waitForResponse(response => new URL(response.url()).pathname === effective && response.headers().etag === nextTag);
    await save.press('Enter');
    await readback;
    await expect(pending).toHaveCount(0);
    await expect(save).toBeDisabled();
    expect(writes).toEqual(expected);
  }
  await expect(digits(custom)).toHaveValue('*781');
  await removeAndSave(custom, '/configuration/mappings/local~1console~0admin');
  await expect(row(custom)).toHaveCount(0);
  await expect(digits('status')).toHaveValue('*780');
  await expect(protectedField('status')).toBeChecked();
  await removeAndSave('status', '/configuration/mappings/status');
  await expect(digits('status')).toHaveValue('*70');
  await expect(protectedField('status')).not.toBeChecked();
  await expect(remove('status')).toHaveCount(0);
  await expect(digits(sibling)).toHaveValue('*782');
  await expect(protectedField(sibling)).toBeChecked();
});

test('changing a DTMF mapping action preserves its command and lock requirement', async ({ page }) => {
  const key = 'local/console~admin';
  const calls = await editableResource(page, {
    name: 'command', rel: 'rpt:command', target: site + 'command/',
    schema: $defs.publicCommandSettings, definitions: $defs,
    configuration: { terminator: '#', inactivity_timeout_ms: 1500,
      mappings: { [key]: { action: 'link_status', command: '*79', protected: true } } },
  });
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Messages & Automation', 'DTMF and commands');
  const command = panel.getByRole('textbox', { name: 'Command', exact: true });
  const protection = panel.getByRole('checkbox', { name: 'Protected', exact: true });
  const action = panel.getByRole('combobox', { name: 'Action', exact: true });
  await expect(command).toHaveValue('*79');
  await expect(protection).toBeChecked();
  await expect(action).toHaveValue('link_status');
  await action.selectOption('rx_mute_toggle');
  await expect(command).toHaveValue('*79');
  await expect(protection).toBeChecked();
  const target = panel.getByRole('combobox', { name: 'Action options', exact: true });
  await target.selectOption({ label: 'Phone patch' });
  await expect(command).toHaveValue('*79');
  await expect(protection).toBeChecked();
  await expect(panel.getByRole('textbox', { name: 'Parameter', exact: true })).toHaveCount(0);
  await expect(panel.getByRole('combobox', { name: 'DTMF command terminator' }).locator('option:checked')).toHaveText('Hash (#)');
  expect(calls).toHaveLength(0);

  await panel.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/mappings/local~1console~0admin/action', value: 'rx_mute_toggle' },
    { op: 'add', path: '/configuration/mappings/local~1console~0admin/target', value: 'phone_patch' },
  ] }]);
});

test('CTCSS presets respect the active profile while custom tones and DCS keep their wire values', async ({ page }) => {
  const ctcss = $defs.rxCtcss;
  const frequency = ctcss.properties.frequency_hz;
  const calls = await editableResource(page, {
    name: 'rx-signaling', rel: 'rpt:rx-signaling', target: site + 'rx/signaling/',
    schema: object({ ctcss: { $ref: '#/$defs/rxCtcss' }, dcs: { $ref: '#/$defs/rxDcs' } }),
    definitions: { rxCtcss: { ...ctcss, properties: { ...ctcss.properties,
      frequency_hz: { ...frequency, minimum: 80, maximum: 120 },
    } }, rxDcs: $defs.rxDcs, ctcssTone: $defs.ctcssTone, ctcssTones: $defs.ctcssTones,
    dcsCode: $defs.dcsCode, serialInputPin: $defs.serialInputPin },
    configuration: { ctcss: { tones_hz: [100], frequency_hz: 108.3 }, dcs: { code: '023N' } },
  });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Radio & Audio', 'RX signaling');
  const label = 'Receive CTCSS tone (Hz)';
  const presets = page.getByRole('combobox', { name: /Presets for.*Receive CTCSS tone/ });
  const exact = page.getByRole('spinbutton', { name: label, exact: true });
  const finite = page.getByRole('combobox', { name: /^Row.*1/ });
  await expect(exact).toHaveValue('108.3');
  await expect(presets.locator('option:not([disabled])')).toHaveText($defs.ctcssTone.enum
    .filter(value => value >= 80 && value <= 120).map(String));
  await expect(finite.locator('option')).toHaveText($defs.ctcssTone.enum.map(String));
  await presets.selectOption({ label: '100' });
  await expect(exact).toHaveValue('100');
  await exact.fill('108.4');

  const code = page.getByRole('textbox', { name: 'Receive DCS code', exact: true });
  const save = page.getByRole('button', { name: 'Save changes' });
  const dcsPresets = page.getByRole('combobox', { name: /Presets for.*Receive DCS code/ });
  await expect(code).toHaveValue('023');
  await expect(dcsPresets).toHaveValue('023');
  await code.clear();
  await save.click();
  await expect(code).toHaveAccessibleDescription('Provide a value for this field.');
  for (const invalid of ['02', '028']) {
    await code.fill(invalid);
    await save.click();
    await expect(code).toHaveAccessibleDescription('Enter a value in the required format.');
  }
  await dcsPresets.selectOption('023');
  await expect(code).toHaveValue('023');
  await expect(code).not.toHaveAttribute('aria-invalid', 'true');
  await page.getByRole('combobox', { name: 'DCS polarity' }).selectOption('I');
  await expect(dcsPresets.locator('option:not([disabled])')).toHaveCount(104);
  await dcsPresets.selectOption('025');
  await expect(code).toHaveValue('025');
  await expect(page.getByRole('combobox', { name: 'DCS polarity' })).toHaveValue('I');
  await code.fill('007');
  await expect(dcsPresets).toHaveValue('');
  await expect(code).toHaveValue('007');
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/ctcss/frequency_hz', value: 108.4 },
    { op: 'replace', path: '/configuration/dcs/code', value: '007I' },
  ] }]);
});

test('an omitted DCS code does not block a CTCSS edit when effective signaling is unavailable', async ({ page }) => {
  const calls = await editableResource(page, {
    name: 'rx-signaling', rel: 'rpt:rx-signaling', target: site + 'rx/signaling/',
    schema: $defs.receive.properties.signaling, definitions: $defs,
    configuration: { ctcss: { frequency_hz: 108.3 } }, effectiveStatus: 503,
  });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Radio & Audio', 'RX signaling');
  const code = page.getByRole('textbox', { name: 'Receive DCS code', exact: true });
  await expect(code).toHaveValue('');
  await page.getByRole('spinbutton', { name: 'Receive CTCSS tone (Hz)', exact: true }).fill('108.4');
  await expect(page.getByRole('combobox', { name: 'DCS polarity' })).toBeDisabled();
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/ctcss/frequency_hz', value: 108.4 },
  ] }]);
});

test('a malformed mailbox callsign pattern leaves the draft usable without writing', async ({ page }) => {
  const collection = site + 'mailboxes/';
  const schema = structuredClone($defs.mailbox);
  schema.properties.callsign.pattern = '[';
  const calls = await editableResource(page, {
    name: 'mailbox', rel: 'rpt:mailboxes', collection,
    target: collection + '71243aed-cc06-435b-9c90-18a53528de52/', key: '5712',
    schema, configuration: { callsign: 'N0CALL', first_name: 'Pat' },
  });
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Messages & Automation', 'Mailboxes');
  const callsign = panel.getByRole('textbox', { name: 'Callsign', exact: true });
  const firstName = panel.getByRole('textbox', { name: 'First name', exact: true });
  await expect(callsign).toHaveValue('N0CALL');
  expect(await callsign.getAttribute('pattern')).toBeNull();
  await expect(firstName).toHaveAttribute('maxlength', '64');
  await callsign.fill('N0CALL/P');
  await callsign.press('Tab');
  await expect(callsign).toHaveValue('N0CALL/P');
  expect(await callsign.evaluate(input => input.validity.valid)).toBe(true);
  await expect(firstName).toHaveValue('Pat');
  await expect(panel.getByRole('button', { name: 'Save changes', exact: true })).toBeEnabled();
  expect(calls).toHaveLength(0);
});
