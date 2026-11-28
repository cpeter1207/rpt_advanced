import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1/';
const site = api + 'configuration/site/';
const link = href => ({ href });
const object = properties => ({ type: 'object', properties });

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
    definitions: { messageTemplate: $defs.messageTemplate, fluentPattern: $defs.fluentPattern,
      fluentMessageForms: $defs.fluentMessageForms, messageBindings: $defs.messageBindings,
      messageBindingSource: $defs.messageBindingSource, fluentIdentifier: $defs.fluentIdentifier,
      decibels: $defs.decibels, frequency: $defs.frequency },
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
  await callsign.fill('BAD CALL!');
  await save.press('Enter');
  await expect(callsign).toHaveAccessibleDescription('Enter a value in the required format.');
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
