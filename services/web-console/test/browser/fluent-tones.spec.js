import { Buffer } from 'node:buffer';
import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { accountMenu, chooseAccountAction, installFixture, openConfigurationTask, port } from './fixture.js';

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
  effectiveStatus, effectiveDocument, otherMembers = [], canCreate = false, afterPatch, language, speechVoices, courtesyLevel }) {
  const openapi = api + 'openapi.json';
  const profile = api + 'profiles/' + name + '/';
  const schemaPath = api + 'schemas/' + name + '/';
  const voiceCatalog = api + 'speech/voices/';
  const telemetry = site + 'telemetry/settings/';
  const effectiveTelemetry = telemetry.replace('/configuration/', '/effective/');
  const section = collection ?? target;
  const effective = target.replace('/configuration/', '/effective/');
  const calls = [];
  let saved = configuration;
  const form = { ...object({ configuration: schema }), $defs: definitions };
  const additional = otherMembers.map(({ id, ...body }) => [collection + id + '/', body]);
  const roster = collection && { _links: { self: link(collection),
    item: [target, ...additional.map(([href]) => href)].map(link) } };
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi),
      ...(speechVoices && { 'rpt:speech-voices': link(voiceCatalog) }) } },
    ...(speechVoices && { [voiceCatalog]: { upload_supported: false, _embedded: { item: speechVoices },
      _links: { self: link(voiceCatalog) } } }),
    [site]: { configuration: { name: 'Fixture station', ...(language && { language }) }, _links: {
      'rpt:sections': [link(section)], [rel]: link(section),
      ...(courtesyLevel !== undefined && { 'rpt:telemetry-settings': link(telemetry) }),
    } },
    ...(courtesyLevel !== undefined && {
      [telemetry]: { configuration: {}, _links: { self: link(telemetry), 'rpt:effective': link(effectiveTelemetry) } },
      [effectiveTelemetry]: { effective: { courtesy_level_db: courtesyLevel } },
    }),
    ...(collection && { [collection]: roster }),
    ...Object.fromEntries(additional),
    [profile]: { profile: name, _links: { describedby: link(schemaPath) } },
    [schemaPath]: form,
    [openapi]: { paths: {
      ...(speechVoices && { [voiceCatalog]: { get: {} } }),
      ...(canCreate && { [collection]: { get: {}, post: {
        parameters: [{ in: 'header', name: 'If-Match', required: true }],
        requestBody: { content: {
          'application/hal+json': { schema: { ...form, title: name + '-create',
            properties: { ...form.properties, key: { type: 'string' } },
            required: ['key', 'configuration'] } },
        } },
      } } }),
      [target]: { get: {}, patch: {
        parameters: [{ in: 'header', name: 'If-Match', required: true }],
        requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
      } },
    } },
  } });
  if (canCreate) {
    await page.route('**' + collection, route => {
      if (route.request().method() === 'POST') calls.push({ body: route.request().postDataJSON() });
      return route.fulfill({ headers: { ETag: '"named-collection"' }, json: roster });
    });
  }
  if (effectiveStatus || effectiveDocument) {
    await page.route('**' + effective, route => route.fulfill({
      status: effectiveStatus ?? 200, json: effectiveDocument ?? { error: 'unavailable' },
    }));
  }
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      const body = request.postDataJSON();
      calls.push({ etag: request.headers()['if-match'], body });
      saved = afterPatch?.(saved, body) ?? saved;
      return route.fulfill({ status: 202, json: { desired_revision: 'next' } });
    }
    return route.fulfill({ headers: { ETag: '"named-draft"' }, json: {
      key, configuration: saved, _links: { profile: link(profile), self: link(target),
        ...((effectiveStatus || effectiveDocument) && { 'rpt:effective': link(effective) }),
      },
    } });
  });
  return calls;
}

async function expectAutomationDialogActions(dialog) {
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toHaveCount(1);
  await expect(dialog.getByRole('button', { name: 'Discard', exact: true })).toHaveCount(1);
  await expect(dialog.getByRole('button', { name: /^(Close|Done|Create member|Discard draft)$/i })).toHaveCount(0);
}

async function editMailbox(page, collection, number) {
  await collection.getByRole('table', { name: 'Mailboxes' }).getByRole('button', { name: new RegExp('Actions for .*' + number) }).press('Enter');
  await page.getByRole('menuitem', { name: 'Edit', exact: true }).press('Enter');
  return page.getByRole('dialog', { name: number, exact: true });
}

async function editMember(page, collection, name) {
  await collection.getByRole('button', { name: /^Edit / }).press('Enter');
  return page.getByRole('dialog', { name, exact: true });
}

const messageSection = (dialog, name) => dialog.locator('details > summary').filter({ hasText: new RegExp('^' + name + '$') });

function shortWav() {
  const sampleRate = 8000;
  const wav = Buffer.alloc(44 + 800);
  wav.write('RIFF', 0);
  wav.writeUInt32LE(wav.length - 8, 4);
  wav.write('WAVEfmt ', 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(sampleRate, 24);
  wav.writeUInt32LE(sampleRate * 2, 28);
  wav.writeUInt16LE(2, 32);
  wav.writeUInt16LE(16, 34);
  wav.write('data', 36);
  wav.writeUInt32LE(wav.length - 44, 40);
  return wav;
}

test('editing an inherited Message Part reloads a concurrent site change before a port-only save', async ({ page }) => {
  const owner = api + 'configuration/ports/' + port + '/';
  const collection = owner + 'telemetry/messages/';
  const effective = collection.replace('/configuration/', '/effective/');
  const siteCollection = site + 'telemetry/messages/';
  const id = '71243aed-cc06-435b-9c90-18a53528de52';
  const key = 'net-notice';
  const source = siteCollection + id + '/';
  const profile = api + 'profiles/message/';
  const schema = api + 'schemas/message/';
  const openapi = api + 'openapi.json';
  const original = { name: 'Net notice', content: 'The net begins soon.', bindings: { operator: 'node.name' } };
  const changed = 'The 2 m net begins soon.';
  const updatedSiteText = 'The site net begins in five minutes.';
  const effectiveMessage = { ...original };
  const meta = { configuration_revision: 'port-message-1' };
  const resource = { id, key, meta, _links: { profile: link(profile), 'rpt:source': link(source) } };
  const form = { ...object({ configuration: $defs.message }), $defs: messageDefinitions };
  const create = { ...form, title: 'message-collection-create', required: ['key', 'configuration'],
    properties: { ...form.properties, key: { type: 'string' } } };
  const writes = [];
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + 'configuration/ports/'), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station', multiport: true }, _links: { 'rpt:messages': link(siteCollection) } },
    [owner]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater', inherit_from: 'site' },
      _links: { 'rpt:messages': link(collection) } },
    [siteCollection]: { meta, _links: { item: [link(source)] } },
    [source]: { ...resource, configuration: effectiveMessage, _links: { profile: link(profile), self: link(source) } },
    [effective]: { meta, _links: { item: [link(effective + id + '/')] } },
    [effective + id + '/']: { ...resource, effective: effectiveMessage },
    [profile]: { profile: 'message', _links: { describedby: link(schema) } },
    [schema]: form,
    [openapi]: { servers: [{ url: api }], paths: { '/configuration/ports/{port}/telemetry/messages/': { get: {}, post: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/hal+json': { schema: create } } },
    } } } },
  } });
  page.on('request', request => {
    if (request.method() !== 'GET' && new URL(request.url()).pathname.startsWith(api)) {
      writes.push({ url: new URL(request.url()).pathname, method: request.method(), etag: request.headers()['if-match'],
        body: request.postDataJSON() });
    }
  });
  await page.route('**' + collection, route => {
    if (route.request().method() === 'POST') {
      if (meta.configuration_revision === 'port-message-1') {
        meta.configuration_revision = 'port-message-2';
        effectiveMessage.content = updatedSiteText;
        return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
      }
      return route.fulfill({ status: 201, json: { desired_revision: 'port-message-3' } });
    }
    return route.fulfill({ headers: { ETag: '"' + meta.configuration_revision + '"' },
      json: { meta, configuration: { members: [] },
        _links: { self: link(collection), 'rpt:effective': link(effective), item: [] } } });
  });

  await page.goto('/?view=configuration&port=' + port);
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  const table = parts.getByRole('table', { name: 'Message Parts', exact: true });
  await expect(table.getByRole('rowheader', { name: original.name, exact: true })).toBeVisible();
  await chooseAccountAction(page, original.name, 'Edit', table);
  const dialog = page.getByRole('dialog', { name: original.name, exact: true });
  const text = dialog.getByRole('textbox', { name: 'Message text', exact: true });
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await expect(dialog.getByText('Saving applies the changes to this port.', { exact: true })).toBeVisible();
  await expect(text).toHaveValue(original.content);
  await expect(save).toBeDisabled();
  await text.fill(changed);
  await text.fill(original.content);
  await expect(save).toBeDisabled();
  await text.fill(changed);
  await save.press('Enter');
  await expect(dialog.getByRole('button', { name: 'Review draft against current values', exact: true })).toBeVisible();
  await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(table.getByRole('row').filter({ hasText: original.name })).toContainText(updatedSiteText);
  expect(writes).toHaveLength(1);

  await chooseAccountAction(page, original.name, 'Edit', table);
  await expect(text).toHaveValue(updatedSiteText);
  await text.fill(changed);
  await save.press('Enter');
  const body = { key, configuration: { content: changed } };
  await expect.poll(() => writes).toEqual([
    { url: collection, method: 'POST', etag: '"port-message-1"', body },
    { url: collection, method: 'POST', etag: '"port-message-2"', body },
  ]);
  await expect(dialog).toHaveCount(0);
});

test('a named Message Part edits its display name and inserts a variable at the text caret', async ({ page }) => {
  const id = '71243aed-cc06-435b-9c90-18a53528de52';
  const collection = site + 'telemetry/messages/';
  const original = 'Welcome, { $operator }.\\nThe net will begin shortly.';
  const draft = 'Good evening, { $operator }.\\nThe net begins at  today.';
  const displayName = 'Evening net welcome';
  const token = '{ $time-with-seconds }';
  const offset = draft.indexOf('  ') + 1;
  const updated = draft.slice(0, offset) + token + draft.slice(offset);
  const configuration = { content: original, bindings: { operator: 'node.name' } };
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection, target: collection + id + '/', key: 'net-welcome',
    schema: $defs.message, definitions: messageDefinitions, configuration,
    effectiveDocument: {
      effective: { ...configuration, playback: { repeat: true } },
      meta: { sources: { '/configuration/playback/repeat': { kind: 'resource',
        href: collection + 'd7356f32-0596-4a3d-b5b1-9e3274611f01/',
      } } },
    },
  });
  await page.goto('/?view=configuration');
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  const table = parts.getByRole('table', { name: 'Message Parts', exact: true });
  await expect(table.getByRole('columnheader')).toHaveText(['Name', 'Content', 'Actions']);
  await expect(table.getByRole('row', { name: /net-welcome/ })).toContainText('Welcome, { $operator }.');
  await expect(table).not.toContainText(id);
  await chooseAccountAction(page, 'net-welcome', 'Edit', table);
  const panel = page.getByRole('dialog', { name: 'net-welcome', exact: true });
  await expectAutomationDialogActions(panel);
  const name = panel.getByRole('textbox', { name: 'Name', exact: true });
  await expect(name).toHaveValue('net-welcome');
  await expect(name).toBeEditable();
  await name.fill(displayName);
  const text = panel.getByRole('textbox', { name: 'Message text', exact: true });
  await expect(text).toHaveValue(original);
  for (const section of ['Sound file', 'Speech', 'Morse', 'Tone']) {
    await expect(messageSection(panel, section).locator('..')).toHaveJSProperty('open', false);
  }
  await messageSection(panel, 'Advanced').press('Enter');
  await expect(panel.getByRole('checkbox', { name: 'Repeat receiver audio during playback', exact: true })).toBeChecked();
  await expect(panel).not.toContainText('Inherited from another resource');
  const variable = panel.getByRole('combobox', { name: 'Insert variable', exact: true });
  const insert = panel.getByRole('button', { name: 'Insert', exact: true });
  await expect(insert).toBeDisabled();
  const limit = Number(await text.getAttribute('maxlength'));
  expect(limit).toBeGreaterThan(token.length);
  const full = 'A'.repeat(limit);
  await text.fill(full);
  await variable.selectOption({ label: 'Time with seconds' });
  await expect(insert).toBeEnabled();
  await insert.press('Enter');
  await expect(text).toBeFocused();
  await expect(text).toHaveValue(full);
  await expect(text).toHaveJSProperty('validationMessage', 'The variable would make the message too long.');
  expect(calls).toHaveLength(0);

  await text.fill(draft);
  await expect(text).toHaveJSProperty('validationMessage', '');
  await text.focus();
  await text.evaluate((element, caret) => element.setSelectionRange(caret, caret), offset);
  await expect(insert).toBeEnabled();
  await insert.press('Enter');
  await expect(insert).toBeDisabled();
  await expect(text).toHaveValue(updated);
  await expect(text).toBeFocused();
  const caret = offset + token.length;
  expect(await text.evaluate(element => [element.selectionStart, element.selectionEnd])).toEqual([caret, caret]);
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/content', value: updated },
    { op: 'add', path: '/configuration/name', value: displayName },
  ] }]);
});

const updatedWarningSpeech = 'The All Nodes Net will conclude in { $time-remaining }.';
for (const edit of [
  { name: 'replaces only the edited form', text: updatedWarningSpeech,
    operation: { op: 'replace', value: updatedWarningSpeech } },
  { name: 'clears the speech override while keeping the text and Morse forms', text: '', operation: { op: 'remove' } },
]) test('a localized Message Part ' + edit.name, async ({ page }) => {
  await page.addInitScript(() => Object.defineProperty(navigator, 'languages', { value: ['fr-FR', 'en-US'] }));
  const collection = site + 'telemetry/messages/';
  const key = 'warn_end_all_nodes_net';
  const forms = {
    text: 'The All Nodes Net will end in { $time-remaining }.',
    tts: 'The All Nodes Net will close in { $time-remaining }.',
    morse: 'ALL NODES NET QRT IN { $time-remaining }',
  };
  const configuration = { locales: { 'fr-FR': { text: 'Fin du reseau dans { $time-remaining }.' }, 'en-US': forms } };
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection,
    target: collection + '171a2ffb-1a4e-43d7-ad2c-155c0bd9150d/', key,
    schema: $defs.message, definitions: messageDefinitions, configuration, language: 'en-US',
    effectiveDocument: { effective: configuration },
  });

  await page.goto('/?view=configuration');
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  await chooseAccountAction(page, key, 'Edit', parts.getByRole('table', { name: 'Message Parts', exact: true }));
  const panel = page.getByRole('dialog', { name: key, exact: true });
  const language = panel.getByRole('combobox', { name: 'Message language', exact: true });
  const text = panel.getByRole('textbox', { name: 'Message text', exact: true });
  await expect(language).toHaveValue('en-US');
  await expect(text).toHaveValue(forms.text);
  await expect(text).toHaveAttribute('lang', 'en-US');
  await language.selectOption('fr-FR');
  await expect(text).toHaveValue(configuration.locales['fr-FR'].text);
  await expect(text).toHaveAttribute('lang', 'fr-FR');
  await language.selectOption('en-US');
  await messageSection(panel, 'Speech').press('Enter');
  await messageSection(panel, 'Morse').press('Enter');
  const speech = panel.getByRole('textbox', { name: 'Speech text', exact: true });
  await expect(speech).toHaveValue(forms.tts);
  await expect(panel.getByRole('textbox', { name: 'Morse text', exact: true })).toHaveValue(forms.morse);
  await speech.fill(edit.text);
  await expect.poll(() => calls.length).toBe(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { ...edit.operation, path: '/configuration/locales/en-US/tts' },
  ] }]);
});

test('Message Parts add a translation without overwriting the station language', async ({ page }) => {
  const collection = site + 'telemetry/messages/';
  const key = 'evening-id';
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection,
    target: collection + '54b0680b-9c41-4375-9652-3d46c5d7ae52/', key,
    schema: $defs.message, definitions: messageDefinitions, language: 'en-US',
    configuration: { locales: { 'en-US': { text: 'Evening repeater identification.' } } },
  });
  await page.goto('/?view=configuration');
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  await chooseAccountAction(page, key, 'Edit', parts.getByRole('table', { name: 'Message Parts', exact: true }));
  const dialog = page.getByRole('dialog', { name: key, exact: true });
  await messageSection(dialog, 'Translations').press('Enter');
  const locale = dialog.getByRole('textbox', { name: 'Locale', exact: true });
  const add = dialog.getByRole('button', { name: 'Add Locale', exact: true });
  await locale.fill('en-US');
  await expect(add).toBeDisabled();
  await locale.fill('a'.repeat(64));
  await expect(add).toBeDisabled();
  await locale.fill('de-DE');
  await add.press('Enter');
  const language = dialog.getByRole('combobox', { name: 'Message language', exact: true });
  const text = dialog.getByRole('textbox', { name: 'Message text', exact: true });
  await expect(language).toHaveValue('de-DE');
  await expect(text).toHaveAttribute('lang', 'de-DE');
  await text.fill('Abendliche Relaiskennung.');
  await language.selectOption('en-US');
  await expect(text).toHaveValue('Evening repeater identification.');
  await language.selectOption('de-DE');
  await expect(text).toHaveValue('Abendliche Relaiskennung.');
  expect(calls).toHaveLength(0);

  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'add', path: '/configuration/locales/de-DE', value: { text: 'Abendliche Relaiskennung.' } },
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
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  const table = parts.getByRole('table', { name: 'Message Parts', exact: true });
  await chooseAccountAction(page, 'net-id', 'Edit', table);
  const panel = page.getByRole('dialog', { name: 'net-id', exact: true });
  const morseSummary = messageSection(panel, 'Morse');
  await morseSummary.press('Enter');
  const morse = morseSummary.locator('..');
  const frequency = morse.getByRole('spinbutton', { name: 'Frequency (Hz)', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(frequency).toHaveValue('700');
  await expect(frequency).toHaveAttribute('max', '23999');
  await frequency.fill('800');
  await frequency.fill('24000');
  await save.press('Enter');
  await panel.getByRole('alert').getByRole('button', { name: 'Frequency (Hz)', exact: true }).press('Enter');
  await expect(frequency).toBeFocused();
  await expect(frequency).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(calls).toHaveLength(0);
  await frequency.fill('23999');
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/morse/frequency_hz', value: 23999 },
  ] }]);
});

test('a Message Part can use the General speech level while keeping its other speech settings', async ({ page }) => {
  const collection = site + 'telemetry/messages/';
  const key = 'net-opening';
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection,
    target: collection + '71243aed-cc06-435b-9c90-18a53528de52/', key,
    schema: $defs.message, definitions: messageDefinitions,
    configuration: { content: 'The net is starting.', speech: { level_db: -6, timing: { speed: 'slow' } } },
  });
  await page.goto('/?view=configuration');
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  await chooseAccountAction(page, key, 'Edit', parts.getByRole('table', { name: 'Message Parts', exact: true }));
  const panel = page.getByRole('dialog', { name: key, exact: true });
  await messageSection(panel, 'Speech').press('Enter');
  const speech = messageSection(panel, 'Speech').locator('..');
  await expect(speech.getByRole('spinbutton', { name: 'Level (dB)', exact: true })).toHaveValue('-6');
  await speech.getByRole('button', { name: /Use .*General Settings.* for .*Level/ }).press('Enter');
  await expect(speech.getByRole('combobox', { name: 'Speech speed', exact: true }).locator('option:checked')).toHaveText('Slow');
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'remove', path: '/configuration/speech/level_db' },
  ] }]);
});

test('a localized Message Part selects an installed model without changing its language forms', async ({ page }) => {
  const collection = site + 'telemetry/messages/';
  const key = 'net-welcome-with-voice';
  const forms = { text: 'The net is starting.', tts: 'The net is starting now.', morse: 'NET START' };
  const speechVoices = [
    { id: 'amy', provider: 'sherpa', name: 'Amy', model: '/voices/amy.onnx', ready: true },
    { id: 'lessac', provider: 'sherpa', name: 'Lessac', model: '/voices/lessac.onnx', ready: true },
  ];
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection,
    target: collection + '71243aed-cc06-435b-9c90-18a53528de52/', key,
    schema: $defs.message, definitions: messageDefinitions, language: 'en-US', speechVoices,
    configuration: { locales: { 'en-US': forms, 'fr-FR': { text: 'Le réseau commence.' } },
      speech: { timing: { speed: 'slow' } } },
  });
  await page.goto('/?view=configuration');
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  await chooseAccountAction(page, key, 'Edit', parts.getByRole('table', { name: 'Message Parts', exact: true }));
  const panel = page.getByRole('dialog', { name: key, exact: true });
  await messageSection(panel, 'Speech').press('Enter');
  await expect(panel.getByRole('textbox', { name: 'Speech text', exact: true })).toHaveValue(forms.tts);
  const provider = panel.getByRole('combobox', { name: 'Text-to-speech provider', exact: true });
  await expect(provider.locator('option:checked')).toHaveText('Use default voice');
  await provider.selectOption({ label: 'Sherpa' });
  const model = panel.getByRole('combobox', { name: 'Model', exact: true });
  await model.selectOption({ label: 'Lessac' });
  await expect(panel.getByRole('button', { name: 'Manage speech models', exact: true })).toHaveCount(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'add', path: '/configuration/speech/model', value: speechVoices[1].model },
  ] }]);
});

for (const rejectPrevious of [false, true]) test('Message Parts keeps its replacement when a stale file read '
  + (rejectPrevious ? 'fails' : 'succeeds'), async ({ page }) => {
  await page.addInitScript(rejectPrevious => {
    const read = File.prototype.arrayBuffer;
    File.prototype.arrayBuffer = function () {
      if (this.name !== 'previous.wav') return read.call(this);
      return new Promise((resolve, reject) => {
        globalThis.finishPreviousSoundRead = async () => {
          if (rejectPrevious) reject(new DOMException('Fixture file is unreadable', 'NotReadableError'));
          else resolve(await read.call(this));
        };
      });
    };
  }, rejectPrevious);
  const collection = site + 'telemetry/messages/';
  const key = 'net-recording';
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection,
    target: collection + '71243aed-cc06-435b-9c90-18a53528de52/', key,
    schema: $defs.message, definitions: messageDefinitions, configuration: { file_contents: 'invalid!' },
  });
  const wav = shortWav();
  await page.goto('/?view=configuration');
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  await chooseAccountAction(page, key, 'Edit', parts.getByRole('table', { name: 'Message Parts', exact: true }));
  const panel = page.getByRole('dialog', { name: key, exact: true });
  await messageSection(panel, 'Sound file').press('Enter');
  const error = panel.getByRole('alert').filter({ hasText: 'Choose a readable sound file.' });
  await expect(error).toBeVisible();
  await expect(panel.getByLabel('Audio preview', { exact: true })).toHaveCount(0);
  const upload = panel.getByLabel('Upload sound file', { exact: true });
  await upload.setInputFiles([]);
  await expect(error).toBeVisible();
  const previous = Buffer.from(wav);
  previous.writeInt16LE(1000, 44);
  await upload.setInputFiles({ name: 'previous.wav', mimeType: 'audio/wav', buffer: previous });
  await page.waitForFunction(() => typeof globalThis.finishPreviousSoundRead === 'function');
  await upload.setInputFiles({ name: 'net.wav', mimeType: 'audio/wav', buffer: wav });
  await expect(panel.getByLabel('Audio preview', { exact: true })).toHaveAttribute('src', /^blob:/);
  await expect(error).toHaveCount(0);
  await page.evaluate(async () => {
    await globalThis.finishPreviousSoundRead();
    await new Promise(resolve => requestAnimationFrame(resolve));
  });
  await expect(error).toHaveCount(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/file_contents', value: wav.toString('base64') },
  ] }]);
});

test('Message Parts previews a selected WAV locally and saves exact bytes in place of the legacy file', async ({ page }) => {
  const collection = site + 'telemetry/messages/';
  const target = collection + '71243aed-cc06-435b-9c90-18a53528de52/';
  const schema = { ...$defs.message, properties: {
    ...$defs.message.properties, file_contents: { ...$defs.message.properties.file_contents, maxLength: 1200 },
  } };
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection, target, key: 'net-recording',
    schema, definitions: messageDefinitions, configuration: { file: 'legacy.wav', morse: { text: 'NET' } },
  });
  const wav = shortWav();

  await page.goto('/?view=configuration');
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  const table = parts.getByRole('table', { name: 'Message Parts', exact: true });
  await chooseAccountAction(page, 'net-recording', 'Edit', table);
  const panel = page.getByRole('dialog', { name: 'net-recording', exact: true });
  const sound = messageSection(panel, 'Sound file');
  await expect(sound.locator('..')).toHaveJSProperty('open', false);
  await sound.press('Enter');
  const upload = panel.getByLabel('Upload sound file', { exact: true });
  const file = buffer => ({ name: 'welcoming.wav', mimeType: 'audio/wav', buffer });
  const alert = sound.locator('..').getByRole('alert');
  await upload.setInputFiles(file(Buffer.alloc(0)));
  await expect(alert).toHaveText('Choose a readable sound file.');
  await upload.setInputFiles(file(Buffer.alloc(2048)));
  await expect(alert).toHaveText('The sound file is too large.');
  await upload.setInputFiles(file(Buffer.from('invalid audio data')));
  await expect(alert).toHaveText('This browser could not play the audio.');
  await upload.setInputFiles(file(wav));
  const audio = panel.getByLabel('Audio preview', { exact: true });
  await expect(audio).toHaveAttribute('src', /^blob:/);
  await expect.poll(() => audio.evaluate(player => player.duration)).toBeCloseTo(0.05);
  await expect(alert).toHaveCount(0);
  expect(calls).toHaveLength(0);

  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'remove', path: '/configuration/file' },
    { op: 'add', path: '/configuration/file_contents', value: wav.toString('base64') },
  ] }]);
});

test('removing saved message audio ignores a replacement read that finishes afterward', async ({ page }) => {
  await page.addInitScript(() => {
    const read = File.prototype.arrayBuffer;
    const continueRead = Promise.withResolvers();
    globalThis.continueFixtureSoundRead = continueRead.resolve;
    File.prototype.arrayBuffer = async function () {
      if (this.name === 'unreadable.wav') throw new DOMException('Fixture file is unreadable', 'NotReadableError');
      const bytes = await read.call(this);
      if (this.name !== 'pending.wav') return bytes;
      globalThis.fixtureSoundReadPending = true;
      await continueRead.promise;
      globalThis.fixtureSoundReadFinished = true;
      return bytes;
    };
  });
  const collection = site + 'telemetry/messages/';
  const target = collection + '71243aed-cc06-435b-9c90-18a53528de52/';
  const wav = shortWav();
  const calls = await editableResource(page, {
    name: 'message', rel: 'rpt:messages', collection, target, key: 'net-recording',
    schema: $defs.message, definitions: messageDefinitions,
    configuration: { file_contents: wav.toString('base64'), morse: { text: 'NET' } },
  });
  await page.goto('/?view=configuration');
  const parts = await openConfigurationTask(page, 'Station', 'Message Parts');
  await chooseAccountAction(page, 'net-recording', 'Edit', parts.getByRole('table', { name: 'Message Parts' }));
  const panel = page.getByRole('dialog', { name: 'net-recording', exact: true });
  await messageSection(panel, 'Sound file').press('Enter');
  const audio = panel.getByLabel('Audio preview', { exact: true });
  await expect(audio).toHaveAttribute('src', /^blob:/);
  const saved = await audio.getAttribute('src');
  const upload = panel.getByLabel('Upload sound file', { exact: true });
  await upload.setInputFiles({ name: 'unreadable.wav', mimeType: 'audio/wav', buffer: wav });
  await expect(panel.getByRole('alert')).toHaveText('Choose a readable sound file.');
  await expect(audio).toHaveAttribute('src', saved);
  expect(calls).toHaveLength(0);

  await upload.setInputFiles({
    name: 'pending.wav', mimeType: 'audio/wav', buffer: wav,
  });
  await expect.poll(() => page.evaluate(() => globalThis.fixtureSoundReadPending)).toBe(true);

  await panel.getByRole('button', { name: 'Remove uploaded audio', exact: true }).press('Enter');
  await expect(audio).toHaveCount(0);
  await page.evaluate(() => globalThis.continueFixtureSoundRead());
  await expect.poll(() => page.evaluate(() => globalThis.fixtureSoundReadFinished)).toBe(true);
  await expect(audio).toHaveCount(0);
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'remove', path: '/configuration/file_contents' },
  ] }]);
});

test('announcement custom variables offer named sources and insert their Fluent reference', async ({ page }) => {
  const collection = site + 'telemetry/announcements/';
  const id = '71243aed-cc06-435b-9c90-18a53528de52';
  const announcement = 'net-notice';
  const calls = await editableResource(page, {
    name: 'announcement', rel: 'rpt:announcements', collection,
    target: collection + id + '/', key: announcement,
    schema: $defs.announcement, canCreate: true, definitions: {
      ...$defs, fluentIdentifier: { ...$defs.fluentIdentifier, not: { enum: ['not a name'] } },
    },
    configuration: { speech: { text: 'Outside temperature:' }, timing: { interval_ms: 900000 } },
  });
  await page.goto('/?view=configuration&task=announcements');
  await page.getByRole('button', { name: 'Add announcement', exact: true }).press('Enter');
  const add = page.getByRole('dialog', { name: 'Add announcement', exact: true });
  await messageSection(add, 'Advanced').press('Enter');
  await expect(add.getByRole('group', { name: 'Custom variables', exact: true })).toBeVisible();
  await add.getByRole('button', { name: 'Discard', exact: true }).press('Enter');

  await chooseAccountAction(page, announcement, 'Edit', page.getByRole('table', { name: 'Periodic Announcements' }));
  const edit = page.getByRole('dialog', { name: announcement, exact: true });
  await messageSection(edit, 'Advanced').press('Enter');
  const bindings = edit.getByRole('group', { name: 'Custom variables', exact: true });
  await expect(bindings).toContainText('{ $temperature }');
  const alias = bindings.getByRole('textbox', { name: 'New variable name', exact: true });
  const addVariable = bindings.getByRole('button', { name: 'Add variable', exact: true });
  await alias.fill('not a name');
  await expect(addVariable).toBeDisabled();
  await expect(alias).toHaveAccessibleDescription('This key is reserved. Enter a different key.');
  await alias.fill('t'.repeat($defs.fluentIdentifier.maxLength + 1));
  await expect(addVariable).toBeDisabled();
  await expect(alias).not.toHaveAttribute('aria-invalid');
  await alias.fill('temperature');
  await addVariable.press('Enter');
  const source = bindings.getByRole('combobox', { name: /Value source for.*temperature/ });
  await expect(source.getByRole('option', { name: 'Node callsign' })).toHaveAttribute('value', 'node.callsign');
  await source.selectOption({ label: 'Digital input state' });
  await expect(bindings.getByRole('textbox', { name: 'Digital input name', exact: true })).toBeVisible();
  await source.selectOption({ label: 'Sensor reading' });
  const sensor = bindings.getByRole('textbox', { name: 'Sensor name', exact: true });
  await sensor.fill('outside:temp');
  await expect(sensor).toHaveValue('outside:temp');
  await expect.poll(() => sensor.evaluate(input => input.validity.valid)).toBe(false);
  await sensor.fill('outside.temp');

  await alias.fill('temperature');
  await expect(addVariable).toBeDisabled();
  await alias.fill('door-open');
  const advanced = messageSection(edit, 'Advanced');
  await advanced.focus();
  await addVariable.evaluate(button => button.click());
  await expect(advanced).toBeFocused();
  await bindings.getByRole('combobox', { name: /Value source for.*door-open/ }).selectOption({ label: 'Digital input state' });
  await bindings.getByRole('textbox', { name: 'Digital input name', exact: true }).fill('repeater-room-door');

  await messageSection(edit, 'Speech').press('Enter');
  const picker = edit.getByRole('combobox', { name: 'Insert variable', exact: true });
  const insert = edit.getByRole('button', { name: 'Insert', exact: true });
  await picker.selectOption({ label: 'temperature' });
  await sensor.clear();
  await expect(picker).toHaveValue('');
  await expect(insert).toBeDisabled();
  await sensor.fill('outside.temp');
  const save = edit.getByRole('button', { name: 'Save', exact: true });
  const content = edit.getByRole('textbox', { name: 'Speech text', exact: true });
  await content.fill('Outside temperature: ');
  await content.press('End');
  await picker.selectOption({ label: 'temperature' });
  await insert.press('Enter');
  await expect(content).toHaveValue('Outside temperature: { $temperature }');
  expect(calls).toHaveLength(0);
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{
    etag: '"named-draft"',
    body: expect.arrayContaining([
      { op: 'replace', path: '/configuration/speech/text', value: 'Outside temperature: { $temperature }' },
      { op: 'add', path: '/configuration/bindings', value: {
        temperature: 'sensor:outside.temp', 'door-open': 'input:repeater-room-door',
      } },
    ]),
  }]);
});

for (const descriptor of [
  {
    task: 'Periodic Announcements', add: 'Add announcement', relation: 'announcements', profile: 'announcement', key: 'net-notice',
    columns: ['Name', 'Content', 'Interval', 'Actions'],
    configuration: { speech: { text: 'The net begins soon.' }, timing: { interval_ms: 900000 } },
    summary: ['The net begins soon.', '15 min'], text: ['Speech text', '/configuration/speech/text'],
    visible: ['spinbutton', 'Interval (ms)'],
  },
  {
    task: 'Station IDs', add: 'Add station ID', relation: 'identifiers', profile: 'identifier', key: 'station-id',
    columns: ['Name', 'Content', 'Interval', 'Actions'],
    configuration: { content: 'N0CALL', timing: { interval_ms: 600000 } },
    summary: ['N0CALL', '10 min'], text: ['Message text', '/configuration/content'],
    visible: ['spinbutton', 'Interval (ms)'],
  },
  {
    task: 'Tail Messages', add: 'Add tail message', relation: 'tails', profile: 'tail', key: 'on-idle',
    columns: ['Name', 'Content', 'Delay', 'Interval', 'Actions'],
    configuration: { content: 'Visit the club.', timing: { delay_ms: 3000, interval_ms: 60000 } },
    summary: ['Visit the club.', '3 sec', '1 min'], text: ['Message text', '/configuration/content'],
    visible: ['spinbutton', 'Delay (ms)'],
  },
  {
    task: 'Courtesy Tones', add: 'Add courtesy tone', relation: 'courtesies', profile: 'courtesy', key: 'local-receiver',
    columns: ['Name', 'Source', 'Tone', 'Actions'],
    configuration: { input: 'receiver', tone: { sequence: '440+660/120' } },
    summary: [/receiver/i, '440+660/120'], text: ['Speech text', '/configuration/speech/text'],
    visible: ['combobox', 'Input'],
  },
]) {
  test(descriptor.task + ' shares the message editor while preserving its table and primary controls', async ({ page }) => {
    const id = '71243aed-cc06-435b-9c90-18a53528de52';
    const collection = site + 'telemetry/' + descriptor.relation + '/';
    const displayName = 'Edited ' + descriptor.key;
    const token = '{ $node-name }';
    const before = 'From  at the repeater.';
    const caret = before.indexOf('  ') + 1;
    const after = before.slice(0, caret) + token + before.slice(caret);
    const [textLabel, textPath] = descriptor.text;
    const speech = textPath.endsWith('/speech/text');
    const disable = descriptor.profile === 'announcement';
    const calls = await editableResource(page, {
      name: descriptor.profile, rel: 'rpt:' + descriptor.relation, collection,
      target: collection + id + '/', key: descriptor.key, schema: $defs[descriptor.profile],
      definitions: $defs, configuration: descriptor.configuration, canCreate: true,
      afterPatch: saved => ({
        ...saved, name: displayName, ...(disable && { enabled: false }),
        ...(speech ? { speech: { ...saved.speech, text: after } } : { content: after }),
      }),
      otherMembers: [
        { id: '01959054-365f-47a4-923c-8bcae6c839a8', key: descriptor.key + ' 10', configuration: descriptor.configuration },
        { id: 'cd422a81-974f-437c-b24c-b96fe9023570', key: descriptor.key + ' 2', configuration: descriptor.configuration },
      ],
    });
    await page.goto('/?view=configuration');
    const panel = await openConfigurationTask(page, 'Station', descriptor.task);
    const table = panel.getByRole('table', { name: descriptor.task, exact: true });
    await expect(table.getByRole('columnheader')).toHaveText(descriptor.columns);
    const add = panel.getByRole('button', { name: descriptor.add, exact: true });
    expect.soft(await add.evaluate(button => Boolean(button.compareDocumentPosition(
      button.closest('section').querySelector('table'),
    ) & Node.DOCUMENT_POSITION_FOLLOWING))).toBe(true);
    await expect.soft(table.getByRole('rowheader')).toHaveText([descriptor.key, descriptor.key + ' 2', descriptor.key + ' 10'], { timeout: 1000 });
    const row = table.getByRole('row').filter({ has: page.getByRole('rowheader', { name: descriptor.key, exact: true }) });
    const cells = row.getByRole('cell');
    for (const [index, expected] of descriptor.summary.entries()) await expect(cells.nth(index)).toHaveText(expected);
    await expect(table).not.toContainText(id);
    await expect(panel.getByRole('combobox', { name: 'Select a member' })).toHaveCount(0);

    const opener = accountMenu(table, descriptor.key);
    await opener.press('Enter');
    const edit = page.getByRole('menuitem', { name: 'Edit', exact: true });
    const remove = page.getByRole('menuitem', { name: 'Remove', exact: true });
    await expect(remove).toBeVisible();
    await expect.soft(edit).not.toHaveAttribute('aria-haspopup', /.*/);
    await expect.soft(remove).not.toHaveAttribute('aria-haspopup', /.*/);
    await edit.press('Enter');
    const dialog = page.getByRole('dialog', { name: descriptor.key, exact: true });
    const name = dialog.getByRole('textbox', { name: 'Name', exact: true });
    await expect(name).toHaveValue(descriptor.key);
    await expect(name).toBeEditable();
    await expect(dialog.getByRole('group', { name: 'Settings', exact: true })).toBeVisible();
    await expectAutomationDialogActions(dialog);
    for (const section of ['Sound file', 'Speech', 'Morse']) {
      await expect(messageSection(dialog, section).locator('..')).toHaveJSProperty('open', false);
    }
    await expect(dialog.getByRole(descriptor.visible[0], { name: descriptor.visible[1], exact: true })).toBeVisible();
    const enabled = dialog.getByRole('checkbox', { name: 'Enabled', exact: true });
    if (descriptor.profile === 'courtesy') {
      await expect(dialog.getByRole('textbox', { name: 'Sequence', exact: true })).toBeVisible();
      await expect(enabled).toHaveCount(0);
    } else {
      await expect(enabled).toBeVisible();
      await expect(enabled).toBeChecked();
    }
    await name.fill('Discarded edit');
    await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
    await expect(dialog).toHaveCount(0);
    await expect(opener).toBeFocused();

    await add.press('Enter');
    const create = page.getByRole('dialog', { name: descriptor.add, exact: true });
    const firstField = create.locator('form :is(input:not([type="hidden"]), select, textarea)').first();
    await expect(firstField).toHaveAccessibleName('Message ID');
    await expect(firstField).toBeEditable();
    const createName = create.getByRole('textbox', { name: 'Name', exact: true });
    await expect(createName).toBeEditable();
    await expect(createName).toHaveJSProperty('required', false);
    await expect(create.getByRole('group', { name: 'Settings', exact: true })).toBeVisible();
    await expectAutomationDialogActions(create);
    await firstField.fill('discarded-draft');
    await createName.fill('Discarded draft');
    await create.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
    await expect(create).toHaveCount(0);
    await expect(add).toBeFocused();
    expect(calls).toHaveLength(0);

    await chooseAccountAction(page, descriptor.key, 'Edit', table);
    await expect(name).toHaveValue(descriptor.key);
    await name.fill(displayName);
    if (speech) await messageSection(dialog, 'Speech').press('Enter');
    const messageText = dialog.getByRole('textbox', { name: textLabel, exact: true });
    await messageText.fill(before);
    await messageText.focus();
    await messageText.evaluate((element, position) => element.setSelectionRange(position, position), caret);
    await dialog.getByRole('combobox', { name: 'Insert variable', exact: true }).selectOption({ label: 'Node name' });
    await dialog.getByRole('button', { name: 'Insert', exact: true }).press('Enter');
    await expect(messageText).toHaveValue(after);
    await expect(messageText).toBeFocused();
    if (disable) await enabled.uncheck();
    expect(calls).toHaveLength(0);
    await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
    await expect.poll(() => calls.length).toBe(1);
    expect(calls[0].etag).toBe('"named-draft"');
    expect(calls[0].body).toHaveLength(disable ? 3 : 2);
    expect(calls[0].body).toEqual(expect.arrayContaining([
      { op: 'add', path: '/configuration/name', value: displayName },
      ...(disable ? [{ op: 'add', path: '/configuration/enabled', value: false }] : []),
      descriptor.profile === 'courtesy'
        ? { op: 'add', path: '/configuration/speech', value: { text: after } }
        : { op: 'replace', path: textPath, value: after },
    ]));
    const savedDialog = page.getByRole('dialog', { name: displayName, exact: true });
    const closeSaved = savedDialog.getByRole('button', { name: 'Discard', exact: true });
    if (descriptor.profile === 'courtesy') {
      await expect(dialog).toHaveCount(0);
      await expect(accountMenu(table, displayName)).toBeFocused();
    } else {
      await expect(closeSaved).toBeEnabled();
      await closeSaved.press('Enter');
    }
    await expect(savedDialog).toHaveCount(0);
    await expect(table.getByRole('rowheader', { name: displayName, exact: true })).toBeVisible();
    if (disable) {
      await chooseAccountAction(page, displayName, 'Edit', table);
      await expect(page.getByRole('dialog', { name: displayName, exact: true })
        .getByRole('checkbox', { name: 'Enabled', exact: true })).not.toBeChecked();
    }
  });
}


test('courtesy presets fill the tone sequence and preview the unsaved draft in the browser', async ({ page }) => {
  const collection = site + 'telemetry/courtesies/';
  const target = collection + '71243aed-cc06-435b-9c90-18a53528de52/';
  const calls = await editableResource(page, {
    name: 'courtesy', rel: 'rpt:courtesies', collection, target, key: 'local-receiver',
    schema: $defs.courtesy, definitions: $defs, canCreate: true,
    configuration: { input: 'receiver', tone: { sequence: '440/100' }, level_db: -14 }, courtesyLevel: -28,
    afterPatch: (saved, [change]) => ({ ...saved, tone: { sequence: change.value } }),
  });
  const telemetryRead = Promise.withResolvers();
  await page.route('**' + site.replace('/configuration/', '/effective/') + 'telemetry/settings/', async route => {
    await telemetryRead.promise;
    await route.fulfill({ json: { effective: { courtesy_level_db: -28 } } });
  });
  await page.addInitScript(() => {
    const RealAudio = window.Audio;
    window.Audio = function (url) {
      const audio = new RealAudio(url);
      window.fixtureTonePreview = audio;
      if (window.fixtureToneFailure) audio.play = () => Promise.reject(new Error('Unable to play audio'));
      return audio;
    };
  });

  const writes = [];
  page.on('request', request => {
    if (new URL(request.url()).pathname.startsWith(api) && request.method() !== 'GET') writes.push(request.method());
  });
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Station', 'Courtesy Tones');
  const table = panel.getByRole('table', { name: 'Courtesy Tones', exact: true });
  await chooseAccountAction(page, 'local-receiver', 'Edit', table);
  const dialog = page.getByRole('dialog', { name: 'local-receiver', exact: true });
  const preset = dialog.getByRole('combobox', { name: 'Tone preset', exact: true });
  const sequence = dialog.getByRole('textbox', { name: 'Sequence', exact: true });
  const play = dialog.getByRole('button', { name: 'Preview tone', exact: true });
  const stop = dialog.getByRole('button', { name: 'Stop preview', exact: true });

  await expect(sequence).toHaveValue('440/100');
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  await expect(preset.locator('optgroup')).toHaveCount(0);
  await expect(preset.getByRole('option', { name: 'Bumble Bee', exact: true })).toHaveCount(1);
  await preset.selectOption({ label: 'Yellow Jacket' });
  await expect(sequence).toHaveValue('330/50, 500/50, 660/50');
  await preset.selectOption({ label: 'Bumble Bee (75 ms notes)' });
  await expect(sequence).toHaveValue('330/75, 495/75, 660/75');
  await preset.selectOption({ label: 'Piano Chord' });
  await expect(sequence).toHaveValue('660+880/100');
  await play.press('Enter');
  await expect.poll(() => page.evaluate(() => window.fixtureTonePreview?.duration)).toBe(0.1);
  await expect(play).toBeVisible();

  await sequence.fill('1000/10000');
  await expect(preset).toHaveValue('');
  await play.press('Enter');
  await expect(stop).toBeFocused();
  await expect.poll(() => page.evaluate(() => window.fixtureTonePreview?.paused)).toBe(false);
  expect(await page.evaluate(async () => {
    const wave = await fetch(window.fixtureTonePreview.src);
    const samples = new DataView(await wave.arrayBuffer());
    return [samples.getUint32(40, true), samples.getInt16(44 + 12 * 2, true)];
  })).toEqual([48000 * 10 * 2, Math.round(32767 * 10 ** (-14 / 20))]);
  await stop.press('Enter');
  await expect(play).toBeFocused();
  await expect.poll(() => page.evaluate(() => window.fixtureTonePreview?.paused)).toBe(true);
  await page.evaluate(() => window.fixtureTonePreview.dispatchEvent(new Event('error')));
  await expect(dialog.getByRole('alert')).toHaveCount(0);

  await play.press('Enter');
  await expect(stop).toBeVisible();
  await page.evaluate(() => window.fixtureTonePreview.dispatchEvent(new Event('error')));
  await expect(dialog.getByRole('alert')).toContainText('This browser could not play the audio.');
  await expect(play).toBeVisible();

  await play.press('Enter');
  await expect(stop).toBeVisible();
  await sequence.fill('invalid tone');
  await expect(play).toBeVisible();
  await expect.poll(() => page.evaluate(() => window.fixtureTonePreview?.paused)).toBe(true);
  await sequence.fill('1000/10000');
  await expect(play).toBeVisible();
  await sequence.fill('invalid tone');
  await play.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('Check the tone sequence');
  await sequence.fill('660+250/120');
  await page.evaluate(() => { window.fixtureToneFailure = true; });
  await play.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('This browser could not play the audio.');
  expect(writes).toEqual([]);
  expect(calls).toEqual([]);

  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{
    etag: '"named-draft"',
    body: [{ op: 'replace', path: '/configuration/tone/sequence', value: '660+250/120' }],
  }]);
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Refresh activation status' })).toBeVisible();
  await expect(table.getByRole('row').filter({ hasText: 'local-receiver' })).toContainText('660+250/120');
  await page.evaluate(() => { window.fixtureToneFailure = false; });

  await panel.getByRole('button', { name: 'Add courtesy tone', exact: true }).press('Enter');
  const create = page.getByRole('dialog', { name: 'Add courtesy tone', exact: true });
  await expect(create.getByRole('button', { name: 'Preview tone', exact: true })).toBeDisabled();
  await create.getByRole('combobox', { name: 'Tone preset', exact: true }).selectOption({ label: 'Link 1' });
  await expect(create.getByRole('textbox', { name: 'Sequence', exact: true })).toHaveValue('660/120');
  const createSequence = create.getByRole('textbox', { name: 'Sequence', exact: true });
  await createSequence.fill('1000/10000');
  const previewDraft = create.getByRole('button', { name: 'Preview tone', exact: true });
  await expect(previewDraft).toBeDisabled();
  telemetryRead.resolve();
  await expect(previewDraft).toBeEnabled();
  await previewDraft.press('Enter');
  expect(await page.evaluate(async () => {
    const wave = await fetch(window.fixtureTonePreview.src);
    return new DataView(await wave.arrayBuffer()).getInt16(44 + 12 * 2, true);
  })).toBe(Math.round(32767 * 10 ** (-28 / 20)));
  await create.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  expect(writes).toEqual(['PATCH']);
});

async function defaultCourtesyFixture(page, { writable = true } = {}) {
  const openapi = api + 'openapi.json';
  const settings = site + 'telemetry/settings/';
  const effective = settings.replace('/configuration/', '/effective/');
  const collection = site + 'telemetry/courtesies/';
  const named = collection + '71243aed-cc06-435b-9c90-18a53528de52/';
  const changes = api + 'changes/';
  const fixture = {
    yellowJacket: '330/50, 500/50, 660/50',
    etag: '"telemetry"',
    authored: { courtesy_level_db: -27 },
    calls: [],
  };
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: {}, _links: {
      'rpt:courtesies': link(collection), 'rpt:telemetry-settings': link(settings),
    } },
    [collection]: { _links: { self: link(collection), item: [link(named)] } },
    [named]: { key: 'beep', configuration: { name: 'A named tone', input: 'receiver', tone: { sequence: '880/100' } } },
    [changes]: { status: { storage: 'ready', active_revision: 'courtesy-removed', desired_revision: 'courtesy-removed' } },
    [openapi]: { paths: { [settings]: { get: {}, ...(writable && { patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } }) } } },
  } });
  await page.route('**' + settings, async route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      const body = request.postDataJSON();
      fixture.calls.push({ etag: request.headers()['if-match'], body });
      await fixture.beforeWrite?.();
      if (fixture.writeStatus) return route.fulfill({ status: fixture.writeStatus, json: {} });
      fixture.authored = { ...fixture.authored, courtesy_tone: { sequence: '' } };
      return route.fulfill({ status: 202, json: {
        desired_revision: 'courtesy-removed', _links: { 'rpt:changes': link(changes) },
      } });
    }
    if (fixture.settingsStatus) return route.fulfill({ status: fixture.settingsStatus, json: {} });
    return route.fulfill({ headers: fixture.etag ? { ETag: fixture.etag } : {}, json: {
      configuration: fixture.authored, _links: { self: link(settings), 'rpt:effective': link(effective) },
    } });
  });
  await page.route('**' + effective, async route => {
    await fixture.beforeEffective?.();
    if (fixture.effectiveStatus) return route.fulfill({ status: fixture.effectiveStatus, json: {} });
    return route.fulfill({ json: { effective: {
      ...fixture.authored, courtesy_tone: fixture.authored?.courtesy_tone ?? { sequence: fixture.yellowJacket },
    } } });
  });

  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Station', 'Courtesy Tones');
  const table = panel.getByRole('table', { name: 'Courtesy Tones', exact: true });
  const name = 'Default courtesy tone';
  const row = table.getByRole('row').filter({ has: page.getByRole('rowheader', { name, exact: true }) });
  const opener = row.getByRole('button', { name: 'Remove default courtesy tone' });
  const dialog = page.getByRole('dialog', { name: 'Remove default courtesy tone', exact: true });
  return { fixture, panel, table, row, opener, dialog };
}

test('the default courtesy tone leads the list and can be removed without removing named tones', async ({ page }) => {
  const { fixture, panel, table, row, opener, dialog } = await defaultCourtesyFixture(page);
  await expect(table.getByRole('rowheader')).toHaveText(['Default courtesy tone', 'A named tone']);
  await expect(row).toContainText('Yellow Jacket');
  await expect(row).toContainText(fixture.yellowJacket);

  await opener.press('Enter');
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).press('Enter');
  await expect(opener).toBeFocused();
  expect(fixture.calls).toEqual([]);

  await opener.press('Enter');
  await dialog.getByRole('button', { name: 'Remove', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(table.getByRole('rowheader')).toHaveText(['A named tone']);
  await expect(panel.getByRole('heading', { name: 'Courtesy Tones', exact: true })).toBeFocused();
  await expect(page.getByRole('button', { name: 'Refresh activation status' })).toBeVisible();
  expect(fixture.calls).toEqual([{
    etag: '"telemetry"',
    body: [{ op: 'add', path: '/configuration/courtesy_tone', value: { sequence: '' } }],
  }]);
  expect(fixture.authored).toEqual({ courtesy_level_db: -27, courtesy_tone: { sequence: '' } });

  await page.reload();
  await expect(table.getByRole('rowheader')).toHaveText(['A named tone']);
  expect(fixture.calls).toHaveLength(1);
});

test('courtesy default falls back to the authored sequence and requires a strong write validator', async ({ page }) => {
  const { fixture, row, opener } = await defaultCourtesyFixture(page);
  await expect(opener).toBeVisible();
  fixture.effectiveStatus = 404;
  fixture.authored.courtesy_tone = { sequence: '1234/75' };
  for (const etag of [undefined, 'W/"telemetry"']) {
    fixture.etag = etag;
    await page.reload();
    await expect(row).toContainText('1234/75');
    await expect(opener).toHaveCount(0);
  }
  expect(fixture.calls).toEqual([]);
});

test('a read-only courtesy default has no remove control', async ({ page }) => {
  const { fixture, row, opener } = await defaultCourtesyFixture(page, { writable: false });
  await expect(row).toContainText(fixture.yellowJacket);
  await expect(opener).toHaveCount(0);
});

test('courtesy removal checks for concurrent edits and reports a rejected write', async ({ page }) => {
  const { fixture, row, opener, dialog } = await defaultCourtesyFixture(page);
  const remove = dialog.getByRole('button', { name: 'Remove', exact: true });
  const cancel = dialog.getByRole('button', { name: 'Cancel', exact: true });
  await opener.press('Enter');
  fixture.effectiveStatus = 404;
  await remove.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('The configuration changed');
  expect(fixture.calls).toEqual([]);

  await cancel.press('Enter');
  await opener.press('Enter');
  fixture.authored.courtesy_tone = { sequence: '1234/75' };
  await remove.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('The configuration changed');
  expect(fixture.calls).toEqual([]);

  await cancel.press('Enter');
  await expect(row).toContainText('1234/75');
  await opener.press('Enter');
  fixture.writeStatus = 403;
  await remove.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('The controller denied this request.');
  expect(fixture.calls).toEqual([{
    etag: '"telemetry"',
    body: [{ op: 'replace', path: '/configuration/courtesy_tone/sequence', value: '' }],
  }]);
});

test('courtesy removal stays open during a write and reports an unavailable readback', async ({ page }) => {
  const { fixture, row, opener, dialog } = await defaultCourtesyFixture(page);
  const writing = Promise.withResolvers();
  const finish = Promise.withResolvers();
  fixture.beforeWrite = async () => {
    writing.resolve();
    await finish.promise;
  };
  await opener.press('Enter');
  fixture.authored = undefined;
  const remove = dialog.getByRole('button', { name: 'Remove', exact: true });
  const cancel = dialog.getByRole('button', { name: 'Cancel', exact: true });
  await remove.evaluate(button => {
    button.click();
    button.click();
  });
  try {
    await writing.promise;
    await expect(remove).toBeDisabled();
    await expect(cancel).toBeDisabled();
    await page.keyboard.press('Escape');
    await expect(dialog).toBeVisible();
    fixture.settingsStatus = 404;
  } finally {
    finish.resolve();
  }
  await expect(dialog.getByRole('alert')).toContainText('The saved settings could not be read');
  await expect(cancel).toBeEnabled();
  await cancel.press('Enter');
  await expect(row).toContainText(fixture.yellowJacket);
  expect(fixture.calls).toEqual([{
    etag: '"telemetry"',
    body: [{ op: 'add', path: '/configuration/courtesy_tone', value: { sequence: '' } }],
  }]);
});

test('leaving Courtesy Tones aborts a pending default courtesy removal', async ({ page }) => {
  const { fixture, opener, dialog } = await defaultCourtesyFixture(page);
  const reading = Promise.withResolvers();
  const finish = Promise.withResolvers();
  await opener.press('Enter');
  fixture.beforeEffective = async () => {
    reading.resolve();
    await finish.promise;
  };
  await dialog.getByRole('button', { name: 'Remove', exact: true }).press('Enter');
  try {
    await reading.promise;
    const aborted = page.waitForEvent('requestfailed', request => request.url().endsWith('/effective/site/telemetry/settings/'));
    await page.goBack();
    await expect(dialog).toHaveCount(0);
    await aborted;
  } finally {
    finish.resolve();
  }
  expect(fixture.calls).toEqual([]);
});

test('Tail Messages previews a selected sound before saving it to the same resource', async ({ page }) => {
  const collection = site + 'telemetry/tails/';
  const target = collection + '71243aed-cc06-435b-9c90-18a53528de52/';
  const calls = await editableResource(page, {
    name: 'tail', rel: 'rpt:tails', collection, target, key: 'tail-recording',
    schema: $defs.tail, definitions: $defs,
    configuration: { content: 'Visit the club.', timing: { delay_ms: 3000 } },
  });
  const wav = shortWav();

  await page.goto('/?view=configuration');
  const parts = await openConfigurationTask(page, 'Station', 'Tail Messages');
  const table = parts.getByRole('table', { name: 'Tail Messages', exact: true });
  await chooseAccountAction(page, 'tail-recording', 'Edit', table);
  const dialog = page.getByRole('dialog', { name: 'tail-recording', exact: true });
  const sound = messageSection(dialog, 'Sound file');
  await expect(sound.locator('..')).toHaveJSProperty('open', false);
  await sound.press('Enter');
  await dialog.getByLabel('Upload sound file', { exact: true }).setInputFiles({
    name: 'tail.wav', mimeType: 'audio/wav', buffer: wav,
  });
  const audio = dialog.getByLabel('Audio preview', { exact: true });
  await expect(audio).toHaveAttribute('src', /^blob:/);
  await expect.poll(() => audio.evaluate(player => player.duration)).toBeCloseTo(0.05);
  expect(calls).toHaveLength(0);

  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'remove', path: '/configuration/content' },
    { op: 'add', path: '/configuration/file_contents', value: wav.toString('base64') },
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
  const mailboxes = await openConfigurationTask(page, 'Station', 'Mailboxes');
  await expect(mailboxes.getByRole('heading', { name: 'Mailboxes', level: 2 })).toBeVisible();
  const panel = await editMailbox(page, mailboxes, '5712');
  await expect(panel.getByRole('heading', { name: '5712', level: 2 })).toBeVisible();
  const callsign = panel.getByRole('textbox', { name: 'Callsign', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  const help = 'Use 1 to 16 letters, digits, slashes, or hyphens. For example, N0CALL/P.';
  await expect(panel.getByText(help, { exact: true })).toBeVisible();
  await expect(callsign).toHaveAccessibleDescription(help);
  await callsign.fill('BAD CALL!');
  await save.press('Enter');
  await expect(callsign).toHaveAccessibleDescription(help + ' Enter a value in the required format.');
  await expect(save).toBeEnabled();
  await panel.getByRole('alert').getByRole('button', { name: 'Callsign', exact: true }).press('Enter');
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
  await page.goto('/?view=configuration&task=permanent-groups');
  const groups = page.getByRole('main').locator('.workspace-page');
  const panel = await editMember(page, groups, 'evening-net');
  const nodes = panel.getByRole('group', { name: 'Remote node number', exact: true }).getByRole('textbox');
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(nodes.first()).toHaveAttribute('inputmode', 'numeric');
  await expect(nodes.first()).toHaveValue('1200');
  await nodes.first().fill('1205');
  await save.press('Enter');
  const alert = panel.getByRole('alert');
  await alert.getByRole('button', { name: /Row.*2/ }).press('Enter');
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
  await page.goto('/?view=configuration&task=permanent-groups');
  const groups = page.getByRole('main').locator('.workspace-page');
  const panel = await editMember(page, groups, 'evening-net');
  const nodes = panel.getByRole('group', { name: 'Remote node number', exact: true }).getByRole('textbox');
  await expect(panel.getByRole('textbox', { name: 'Link group', exact: true })).toHaveValue('Evening net');
  await panel.getByRole('button', { name: 'Reset to Defaults', exact: true }).press('Enter');
  await expect(nodes).toHaveCount(2);
  await expect(nodes.nth(0)).toHaveValue('001205');
  await expect(nodes.nth(1)).toHaveValue('1206');
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'remove', path: '/configuration/group_name' },
  ] }]);
});

const dtmfTarget = site + 'command/settings/';

function commandProfile(document) {
  const definitions = {};
  function visit(node) {
    if (!node || typeof node !== 'object') return;
    const name = node.$ref?.match(/^#\/\$defs\/([^/]+)/)?.[1];
    if (name && !Object.hasOwn(definitions, name) && Object.hasOwn($defs, name)) {
      definitions[name] = $defs[name];
      visit(definitions[name]);
    }
    for (const value of Object.values(node)) visit(value);
  }
  visit(document);
  return { title: 'command', ...document, $defs: definitions };
}

async function installDtmfCommands(page, mappings, {
  concurrentWrite = false, published = false, macro, effectiveUnavailable = false, onPort = false,
  legacyNameSchema, omitBindingDefault = false, identifier,
} = {}) {
  const ports = api + 'configuration/ports/';
  const owner = onPort ? ports + port + '/' : site;
  const target = owner + 'command/settings/';
  const effective = target.replace('/configuration/', '/effective/');
  const profile = api + 'profiles/command/';
  const schema = api + 'schemas/command/';
  const openapi = api + 'openapi.json';
  const changes = api + 'changes/';
  const command = structuredClone($defs.commandSettings);
  delete command.properties.macros;
  const defaults = command.properties.mappings.default;
  const builtins = published ? { radio: defaults.radio, status: defaults.status } : { status: defaults.status };
  if (legacyNameSchema) {
    // The link-status projection from controller d380b718 predates binding labels and enable flags.
    command.properties.mappings = {
      type: 'object', propertyNames: legacyNameSchema,
      additionalProperties: { anyOf: [{
        ...object({ action: { const: 'link_status' },
          command: { type: 'string', pattern: '^[0-9A-D*#]{0,63}$' }, protected: { type: 'boolean' } }),
        additionalProperties: false, 'x-action-schema': '#/$defs/linkCommandAction/oneOf/2',
      }] },
    };
  }
  const document = object({ configuration: command });
  const profileSchema = published ? commandProfile(document) : { ...document, $defs };
  if (omitBindingDefault) {
    const bindingEnabled = { ...profileSchema.$defs.dtmfBindingEnabled };
    delete bindingEnabled.default;
    profileSchema.$defs = { ...profileSchema.$defs, dtmfBindingEnabled: bindingEnabled };
  }
  const macroCollection = site + 'command/macros/';
  const macroPath = macro && macroCollection + macro.id + '/';
  const identifiers = site + 'telemetry/identifiers/';
  const identifierPath = identifier && identifiers + identifier.id + '/';
  const portMacros = owner + 'command/macros/';
  const effectiveMacros = portMacros.replace('/configuration/', '/effective/');
  const effectiveMacro = macro && effectiveMacros + macro.id + '/';
  const configuration = { terminator: '#', inactivity_timeout_ms: 1500, mappings };
  let revision = 1;
  const version = () => 'commands-' + revision;
  const etag = () => '"' + version() + '"';
  const writes = [];
  page.on('request', request => {
    const path = new URL(request.url()).pathname;
    if (path.startsWith(api) && request.method() !== 'GET') {
      writes.push({ method: request.method(), path, etag: request.headers()['if-match'], body: request.postDataJSON() });
    }
  });
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi), ...(onPort && { 'rpt:ports': link(ports) }) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:command': link(dtmfTarget),
      ...(macro && { 'rpt:macros': link(macroCollection) }),
      ...(identifier && { 'rpt:identifiers': link(identifiers) }),
    } },
    ...(macro && {
      [macroCollection]: { configuration: { members: [macro.id] }, _links: { item: [link(macroPath)] } },
      [macroPath]: { ...macro, configuration: { actions: [{ action: 'link_status' }] } },
    }),
    ...(identifier && {
      [identifiers]: { _links: { item: [link(identifierPath)] } },
      [identifierPath]: { id: identifier.id, key: identifier.key, configuration: { name: identifier.name } },
    }),
    ...(onPort && {
      [ports]: { _links: { item: [link(owner)] } },
      [owner]: { id: port, key: 'fixture-port', configuration: { name: 'Fixture port' }, _links: {
        'rpt:command': link(target), ...(macro && { 'rpt:macros': link(portMacros) }),
      } },
      ...(macro && {
        [portMacros]: { configuration: { members: [] }, _links: { 'rpt:effective': link(effectiveMacros) } },
        [effectiveMacros]: { effective: { members: [macro.id] }, _links: { item: [link(effectiveMacro)] } },
        [effectiveMacro]: { ...macro, effective: { actions: [{ action: 'link_status' }] },
          _links: { 'rpt:source': link(macroPath) } },
      }),
    }),
    [profile]: { profile: 'command', _links: { describedby: link(schema) } },
    [schema]: profileSchema,
    [openapi]: { servers: [{ url: api }], paths: { [target.slice(api.length - 1)]: { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  if (onPort) {
    const siteEffective = dtmfTarget.replace('/configuration/', '/effective/');
    await page.route('**' + dtmfTarget, route => route.fulfill({ json: {
      configuration: { terminator: '#', inactivity_timeout_ms: 1500 },
      meta: { configuration_revision: version() }, _links: { 'rpt:effective': link(siteEffective) },
    } }));
    await page.route('**' + siteEffective, route => route.fulfill({ json: {
      effective: { terminator: '#', inactivity_timeout_ms: 1500, mappings: builtins },
      meta: { configuration_revision: version() },
    } }));
  }
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'GET') return route.fulfill({ headers: { ETag: etag() }, json: {
      configuration, meta: { configuration_revision: version() },
      _links: { self: link(target), profile: link(profile), 'rpt:effective': link(effective) },
    } });
    if (request.method() !== 'PATCH') return route.fulfill({ status: 405 });
    if (concurrentWrite && revision === 1) revision++;
    if (request.headers()['if-match'] !== etag()) return route.fulfill({ status: 412 });
    for (const { op, path, value } of request.postDataJSON()) {
      const [root, collection, ...tokens] = path.slice(1).split('/')
        .map(token => token.replaceAll('~1', '/').replaceAll('~0', '~'));
      if (root !== 'configuration' || collection !== 'mappings') return route.fulfill({ status: 422 });
      if (!tokens.length && op === 'add') {
        configuration.mappings = value;
        continue;
      }
      if (!tokens[0]) return route.fulfill({ status: 422 });
      const parent = tokens.slice(0, -1).reduce((value, token) => value?.[token], configuration.mappings);
      if (!parent) return route.fulfill({ status: 422 });
      if (op === 'remove') delete parent[tokens.at(-1)];
      else parent[tokens.at(-1)] = value;
    }
    revision++;
    return route.fulfill({ status: 202, json: { desired_revision: version(),
      _links: { self: link(target), 'rpt:changes': link(changes) } } });
  });
  await page.route('**' + effective, route => {
    if (effectiveUnavailable && revision === 1) return route.fulfill({ status: 503, json: { error: 'unavailable' } });
    return route.fulfill({ headers: { ETag: etag() }, json: {
      effective: { ...configuration, mappings: {
        ...configuration.mappings,
        ...Object.fromEntries(Object.entries(builtins).map(([key, binding]) => [key, { ...binding, ...configuration.mappings?.[key] }])),
      } },
      meta: { configuration_revision: version() },
    } });
  });
  await page.route('**' + changes, route => route.fulfill({ json: { status: {
    desired_revision: version(), active_revision: version(), historical_activation: 'confirmed', storage: 'ready',
  } } }));
  await page.goto('/?view=configuration' + (onPort ? '&port=' + port : ''));
  const panel = await openConfigurationTask(page, 'Station', 'DTMF Commands');
  const table = panel.getByRole('table', { name: 'DTMF Commands', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  const expected = [];
  return {
    panel, table, writes,
    row: name => table.getByRole('row').filter({ has: page.getByText(name, { exact: true }) }),
    async save(body, submit = save, pageHasDraft = false) {
      expect(writes).toEqual(expected);
      expected.push({ method: 'PATCH', path: target, etag: etag(), body });
      const nextTag = '"commands-' + (revision + 1) + '"';
      const readback = page.waitForResponse(response => new URL(response.url()).pathname === effective && response.headers().etag === nextTag);
      await submit.press('Enter');
      await readback;
      if (pageHasDraft) await expect(save).toBeEnabled();
      else await expect(save).toBeDisabled();
      expect(writes).toEqual(expected);
    },
  };
}

async function chooseDtmfAction(page, row, action) {
  await row.getByRole('button', { name: /^Actions for/ }).press('Enter');
  const item = page.getByRole('menuitem', { name: action, exact: true });
  await expect.soft(item).not.toHaveAttribute('aria-haspopup', /.*/);
  await item.press('Enter');
}

test('removing local DTMF definitions preserves a sibling and restores the built-in status mapping', async ({ page }) => {
  const custom = 'local/console~admin';
  const sibling = 'net-check';
  const command = await installDtmfCommands(page, {
    [custom]: { action: 'link_status', command: '*781', protected: true },
    status: { command: '*780', protected: true },
    [sibling]: { action: 'link_status', command: '*782', protected: true },
  });
  const row = command.row;
  await expect(row(custom)).toContainText('*781');
  await chooseDtmfAction(page, row(custom), 'Remove');
  await command.save([{ op: 'remove', path: '/configuration/mappings/local~1console~0admin' }]);
  await expect(row(custom)).toHaveCount(0);
  await expect(row('status')).toContainText('*780');
  await chooseDtmfAction(page, row('status'), 'Remove');
  await command.save([{ op: 'remove', path: '/configuration/mappings/status' }]);
  await expect(row('status')).toContainText('*70');
  await expect(row(sibling)).toContainText('*782');
  await chooseDtmfAction(page, row(sibling), 'Edit');
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  await expect(dialog.getByRole('checkbox', { name: 'Protected', exact: true })).toBeChecked();
});

test('changing a DTMF mapping action preserves its command and lock requirement', async ({ page }) => {
  const key = 'local/console~admin';
  const fixture = await installDtmfCommands(page, { [key]: { action: 'link_status', command: '*79', protected: true } });
  const sibling = fixture.row('status');
  await chooseDtmfAction(page, sibling, 'Disable');
  await expect(sibling).toContainText('Disabled');
  await chooseDtmfAction(page, fixture.row(key), 'Edit');
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  const command = dialog.getByRole('textbox', { name: 'Command', exact: true });
  const protection = dialog.getByRole('checkbox', { name: 'Protected', exact: true });
  const action = dialog.getByRole('combobox', { name: 'Action', exact: true });
  await expect(command).toHaveValue('*79');
  await expect(protection).toBeChecked();
  await expect(action).toHaveValue('link_status');
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await expect(save).toBeDisabled();
  await save.evaluate(button => button.form.requestSubmit());
  expect(fixture.writes).toHaveLength(0);
  await action.selectOption('rx_mute_toggle');
  await expect(command).toHaveValue('*79');
  await expect(protection).toBeChecked();
  const target = dialog.getByRole('combobox', { name: 'Action options', exact: true });
  await target.selectOption({ label: 'Phone patch' });
  await expect(command).toHaveValue('*79');
  await expect(protection).toBeChecked();
  await expect(dialog.getByRole('textbox', { name: 'Parameter', exact: true })).toHaveCount(0);
  await expectAutomationDialogActions(dialog);
  await fixture.save([
    { op: 'replace', path: '/configuration/mappings/local~1console~0admin/action', value: 'rx_mute_toggle' },
    { op: 'add', path: '/configuration/mappings/local~1console~0admin/target', value: 'phone_patch' },
  ], save, true);
  await expect(dialog).toHaveCount(0);
  await expect(sibling).toContainText('Disabled');
  await fixture.save([{ op: 'add', path: '/configuration/mappings/status', value: { binding_enabled: false } }]);
});

test('DTMF command saving accepts only one submission while the controller responds', async ({ page }) => {
  const key = 'net-check';
  const fixture = await installDtmfCommands(page, { [key]: { action: 'link_status', command: '*791', protected: true } });
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route('**' + dtmfTarget, async route => {
    if (route.request().method() === 'PATCH') {
      started.resolve();
      await release.promise;
    }
    return route.fallback();
  });
  await chooseDtmfAction(page, fixture.row(key), 'Edit');
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await dialog.getByRole('textbox', { name: 'Command', exact: true }).fill('*792');
  try {
    await save.press('Enter');
    await started.promise;
    await expect(save).toBeDisabled();
    await save.evaluate(button => button.form.requestSubmit());
    await page.keyboard.press('Escape');
    await expect(dialog).toBeVisible();
  } finally {
    release.resolve();
  }
  await expect(dialog).toHaveCount(0);
  await expect(fixture.row(key)).toContainText('*792');
  expect(fixture.writes).toEqual([{
    method: 'PATCH', path: dtmfTarget, etag: '"commands-1"',
    body: [{ op: 'replace', path: '/configuration/mappings/net-check/command', value: '*792' }],
  }]);
});

test('DTMF command sections collapse and Add and Edit share the command details', async ({ page }) => {
  const fixture = await installDtmfCommands(page, {
    legacy: { action: 'link_status', command: '', protected: false },
  });
  const { panel, table } = fixture;
  const summary = name => panel.locator('details > summary').filter({ hasText: new RegExp('^' + name + '$') });
  for (const section of ['General', 'Administration', 'Regeneration', 'Macro Limits']) {
    const heading = summary(section);
    await expect(heading).toBeVisible();
    await expect(heading.locator('..')).toHaveJSProperty('open', false);
  }
  await expect(table).toBeVisible();
  await summary('Commands').press('Enter');
  await expect(table).toBeHidden();
  await summary('Commands').press('Enter');
  await expect(table).toBeVisible();
  await expect(table.getByRole('columnheader')).toHaveText(['Name', 'DTMF command', 'Actions']);
  await summary('General').press('Enter');
  await expect(panel.getByRole('combobox', { name: 'DTMF command terminator' }).locator('option:checked')).toHaveText('Hash (#)');

  const addButton = panel.getByRole('button', { name: 'Add Command', exact: true });
  await addButton.press('Enter');
  const add = page.getByRole('dialog', { name: 'Add Command', exact: true });
  await expectAutomationDialogActions(add);
  await add.getByRole('textbox', { name: 'Command name', exact: true }).fill('Cancelled command');
  await add.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(add).toHaveCount(0);
  await expect(addButton).toBeFocused();
  expect(fixture.writes).toHaveLength(0);

  await addButton.press('Enter');
  const key = 'net/link~check';
  const addName = add.getByRole('textbox', { name: 'Command name', exact: true });
  await expect(addName).toBeEditable();
  await addName.fill(key);
  await add.getByRole('combobox', { name: 'Action', exact: true }).selectOption('link_status');
  await expect(add.getByRole('checkbox', { name: 'Enabled', exact: true })).toBeChecked();
  await add.getByRole('textbox', { name: 'Command', exact: true }).fill('*791');
  await add.getByRole('checkbox', { name: 'Protected', exact: true }).check();
  const mappingPath = '/configuration/mappings/net~1link~0check';
  await fixture.save([
    { op: 'add', path: mappingPath, value: { action: 'link_status', command: '*791', protected: true } },
  ], add.getByRole('button', { name: 'Save', exact: true }));
  await expect(add).toHaveCount(0);
  await expect(fixture.row(key)).toContainText('*791');

  await chooseDtmfAction(page, fixture.row(key), 'Disable');
  await expect(fixture.row(key)).toContainText('*791');
  await fixture.save([{ op: 'add', path: mappingPath + '/binding_enabled', value: false }]);
  await chooseDtmfAction(page, fixture.row(key), 'Edit');
  const edit = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  const editName = edit.getByRole('textbox', { name: 'Command name', exact: true });
  await expect(editName).toHaveValue(key);
  await expect(editName).toBeEditable();
  await expect(edit.getByRole('textbox', { name: 'Command', exact: true })).toHaveValue('*791');
  await expect(edit.getByRole('combobox', { name: 'Action', exact: true })).toHaveValue('link_status');
  await expect(edit.getByRole('checkbox', { name: 'Protected', exact: true })).toBeChecked();
  const enabled = edit.getByRole('checkbox', { name: 'Enabled', exact: true });
  await expect(enabled).not.toBeChecked();
  await enabled.check();
  await expectAutomationDialogActions(edit);
  await fixture.save([{ op: 'replace', path: mappingPath + '/binding_enabled', value: true }],
    edit.getByRole('button', { name: 'Save', exact: true }));
  await expect(edit).toHaveCount(0);
  await expect(accountMenu(table, key)).toBeFocused();
});

for (const action of ['radio', 'phone_dial']) {
  test('the published *6 ' + action + ' binding can be disabled, renamed, and set to Call Macro', async ({ page }) => {
    const authored = action === 'phone_dial';
    const macro = { id: '9ea06224-44f0-4098-9e74-33ffe2b698c7', key: 'Evening check-in' };
    const fixture = await installDtmfCommands(page, authored ? { radio: { action } } : {}, { published: true, macro });
    const target = '/configuration/mappings/radio';
    const original = fixture.row('radio');
    const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
    const command = dialog.getByRole('textbox', { name: 'Command', exact: true });
    const kinds = dialog.getByRole('combobox', { name: 'Action', exact: true });
    const enabled = dialog.getByRole('checkbox', { name: 'Enabled', exact: true });
    const name = dialog.getByRole('textbox', { name: 'Command name', exact: true });
    const discard = dialog.getByRole('button', { name: 'Discard', exact: true });
    await expect(original).toContainText('*6');
    await chooseDtmfAction(page, original, 'Edit');
    await expect(command).toHaveValue('*6');
    await expect(kinds).toHaveValue(action);
    await expect(enabled).toBeChecked();
    await expect(name).toHaveValue('radio');
    await discard.press('Enter');
    await expect(dialog).toHaveCount(0);
    expect(fixture.writes).toHaveLength(0);

    await chooseDtmfAction(page, original, 'Disable');
    await fixture.save(authored
      ? [{ op: 'add', path: target + '/binding_enabled', value: false }]
      : [{ op: 'add', path: target, value: { binding_enabled: false } }]);
    await page.reload();
    await expect(original).toContainText('*6');
    await expect(original).toContainText('Disabled');

    await chooseDtmfAction(page, original, 'Edit');
    await expect(enabled).not.toBeChecked();
    await expect(name).toBeEditable();
    const displayName = 'Evening net check-in';
    await name.fill(displayName);
    await command.fill('*692');
    await expect(kinds.getByRole('option', { name: /^Call macro$/i })).toHaveCount(1);
    await kinds.selectOption('call_macro');
    await expect(name).toHaveValue(displayName);
    await expect(command).toHaveValue('*692');
    await expect(enabled).not.toBeChecked();
    const targetMacro = dialog.getByRole('combobox', { name: 'Macro', exact: true });
    await targetMacro.selectOption({ label: macro.key });
    await expect(targetMacro).toHaveValue('item:' + macro.key);
    await expect(dialog).not.toContainText(macro.id);
    await fixture.save([
      { op: authored ? 'replace' : 'add', path: target + '/action', value: 'call_macro' },
      { op: 'add', path: target + '/binding_name', value: displayName },
      { op: 'add', path: target + '/command', value: '*692' },
      { op: 'add', path: target + '/macro', value: macro.key },
    ], dialog.getByRole('button', { name: 'Save', exact: true }));
    await expect(dialog).toHaveCount(0);
    await page.reload();
    const renamed = fixture.row(displayName);
    await expect(renamed).toContainText('*692');
    await expect(renamed).toContainText('Disabled');
    await expect(original).toHaveCount(0);
    await chooseDtmfAction(page, renamed, 'Edit');
    await expect(kinds).toHaveValue('call_macro');
    await expect(targetMacro.locator('option:checked')).toHaveText(macro.key);
  });
}

test('a port DTMF command can call a site macro from its effective collection', async ({ page }) => {
  const macro = { id: '9ea06224-44f0-4098-9e74-33ffe2b698c7', key: 'weather-report' };
  const fixture = await installDtmfCommands(page, {}, { published: true, macro, onPort: true });
  const name = 'Local weather report';
  await fixture.panel.getByRole('button', { name: 'Add Command', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add Command', exact: true });
  await dialog.getByRole('textbox', { name: 'Command name', exact: true }).fill(name);
  await dialog.getByRole('combobox', { name: 'Action', exact: true }).selectOption('call_macro');
  await dialog.getByRole('textbox', { name: 'Command', exact: true }).fill('*792');
  await dialog.getByRole('combobox', { name: 'Macro', exact: true }).selectOption({ label: macro.key });
  await expect(dialog).not.toContainText(macro.id);
  await fixture.save([{
    op: 'add', path: '/configuration/mappings/' + name,
    value: { action: 'call_macro', command: '*792', protected: false, macro: macro.key },
  }], dialog.getByRole('button', { name: 'Save', exact: true }));
  await expect(dialog).toHaveCount(0);
  await expect(fixture.row(name)).toContainText('*792');
  await chooseDtmfAction(page, fixture.row(name), 'Edit');
  const edited = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  await expect(edited.getByRole('combobox', { name: 'Macro', exact: true })).toHaveValue('item:' + macro.key);
});

test('a DTMF binding with no advertised default stays enabled until explicitly disabled', async ({ page }) => {
  const key = 'club-status';
  const fixture = await installDtmfCommands(page, {
    [key]: { action: 'link_status', command: '*791', protected: false },
  }, { published: true, omitBindingDefault: true });
  const row = fixture.row(key);
  await chooseDtmfAction(page, row, 'Edit');
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  const enabled = dialog.getByRole('checkbox', { name: 'Enabled', exact: true });
  await expect(enabled).toBeChecked();
  await enabled.uncheck();
  await fixture.save([{ op: 'add', path: '/configuration/mappings/club-status/binding_enabled', value: false }],
    dialog.getByRole('button', { name: 'Save', exact: true }));
  await expect(dialog).toHaveCount(0);
  await expect(row).toContainText('*791');
  await expect(row).toContainText('Disabled');
});

test('a new DTMF telemetry action loads a message only after its type is selected', async ({ page }) => {
  const station = { id: '33aec365-8fb1-4375-8d5f-bf4d02876daa', key: 'evening-id', name: 'Evening station ID' };
  const fixture = await installDtmfCommands(page, {}, { published: true, identifier: station });
  await fixture.panel.getByRole('button', { name: 'Add Command', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add Command', exact: true });
  await dialog.getByRole('textbox', { name: 'Command name', exact: true }).fill('enable-station-id');
  await dialog.getByRole('combobox', { name: 'Action', exact: true }).selectOption('set_telemetry_enabled');
  const type = dialog.getByRole('combobox', { name: 'Message type', exact: true });
  const message = dialog.getByRole('combobox', { name: 'Message', exact: true });
  await expect(type).toHaveValue('');
  await expect(message).toHaveValue('');
  await expect(message.getByRole('option', { name: station.name, exact: true })).toHaveCount(0);
  await type.selectOption({ label: 'Station ID' });
  await message.selectOption({ label: station.name });
  await dialog.getByRole('checkbox', { name: /DTMF command.*Enabled/u }).check();
  await dialog.getByRole('textbox', { name: 'Command', exact: true }).fill('*793');
  await fixture.save([{ op: 'add', path: '/configuration/mappings/enable-station-id', value: {
    action: 'set_telemetry_enabled', kind: 'identifier', name: station.key, enabled: true, command: '*793', protected: false,
  } }], dialog.getByRole('button', { name: 'Save', exact: true }));
  await expect(dialog).toHaveCount(0);
});

test('a stale DTMF modal save retains edited digits until Discard', async ({ page }) => {
  const key = 'local-command';
  const fixture = await installDtmfCommands(page, {
    [key]: { action: 'link_status', command: '*791', protected: false },
  }, { concurrentWrite: true });
  await chooseDtmfAction(page, fixture.row(key), 'Edit');
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  const digits = dialog.getByRole('textbox', { name: 'Command', exact: true });
  await digits.fill('*792');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('The configuration changed after you opened this draft.');
  await expect(digits).toHaveValue('*792');
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  expect(fixture.writes).toEqual([{ method: 'PATCH', path: dtmfTarget, etag: '"commands-1"', body: [
    { op: 'replace', path: '/configuration/mappings/local-command/command', value: '*792' },
  ] }]);
  await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(accountMenu(fixture.table, key)).toBeFocused();
  await expect(fixture.row(key)).toContainText('*791');
  expect(fixture.writes).toHaveLength(1);
});

test('Escape does not dismiss a DTMF editor while its write is pending', async ({ page }) => {
  const key = 'net-report';
  const fixture = await installDtmfCommands(page, {
    [key]: { action: 'link_status', command: '*791', protected: false },
  });
  const row = fixture.row(key);
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  await chooseDtmfAction(page, row, 'Edit');
  await expect(dialog).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  await expect(accountMenu(fixture.table, key)).toBeFocused();
  expect(fixture.writes).toHaveLength(0);

  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route('**' + dtmfTarget, async route => {
    if (route.request().method() === 'PATCH') {
      started.resolve();
      await release.promise;
    }
    return route.fallback();
  });
  await chooseDtmfAction(page, row, 'Edit');
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await dialog.getByRole('textbox', { name: 'Command', exact: true }).fill('*792');
  try {
    await save.press('Enter');
    await started.promise;
    await expect(save).toBeDisabled();
    await page.keyboard.press('Escape');
    await expect(dialog).toBeVisible();
  } finally {
    release.resolve();
  }
  await expect(dialog).toHaveCount(0);
  await expect(row).toContainText('*792');
  await expect(accountMenu(fixture.table, key)).toBeFocused();
  expect(fixture.writes).toEqual([{ method: 'PATCH', path: dtmfTarget, etag: '"commands-1"', body: [
    { op: 'replace', path: '/configuration/mappings/net-report/command', value: '*792' },
  ] }]);
});

test('Add Command precedes DTMF rows ordered by keypad symbols and prefix', async ({ page }) => {
  const ordered = [
    ['key-0', '0'], ['zero-zero', '00'], ['zero-nine', '09'], ['zero-a', '0A'],
    ['zero-star', '0*'], ['zero-hash', '0#'], ['zero-hash-one', '0#1'],
    ...Array.from('123456789ABCD', digit => ['key-' + digit, digit]),
    ['star', '*'], ['star-six', '*6'], ['status', '*70'], ['star-seven-hundred', '*700'],
    ['hash', '#'], ['double-hash', '##'], ['legacy', ''],
  ];
  const mappings = Object.fromEntries(ordered.filter(([name]) => name !== 'status').reverse().map(([name, command]) => [
    name, { command, action: 'link_status', protected: false, ...(name === 'key-3' && { binding_enabled: false }) },
  ]));
  const fixture = await installDtmfCommands(page, mappings);
  const add = fixture.panel.getByRole('button', { name: 'Add Command', exact: true });
  const rows = fixture.table.getByRole('rowheader');
  const names = ordered.map(([name]) => name);
  await expect(fixture.table).toBeVisible();
  expect.soft(await add.evaluate(button => Boolean(button.compareDocumentPosition(
    button.closest('details').querySelector('table'),
  ) & Node.DOCUMENT_POSITION_FOLLOWING))).toBe(true);
  await expect.soft(rows).toHaveText(names, { timeout: 1000 });

  const disabled = fixture.row('key-3');
  await expect(disabled).toContainText('Disabled');
  await chooseDtmfAction(page, disabled, 'Enable');
  await expect(disabled).not.toContainText('Disabled');
  await expect.soft(rows).toHaveText(names, { timeout: 1000 });

  await chooseDtmfAction(page, fixture.row('zero-hash'), 'Remove');
  await expect(fixture.row('zero-hash')).toContainText('The controller will resolve this default when you save.');
  const remaining = names.filter(name => name !== 'zero-hash' && name !== 'legacy');
  const displayed = await rows.allTextContents();
  expect(displayed.slice(0, -2)).toEqual(remaining);
  expect(displayed.slice(-2)).toEqual(expect.arrayContaining(['legacy', 'zero-hash']));
  expect(fixture.writes).toHaveLength(0);
});

test('a legacy mapping without digits requires a binding before it can be enabled', async ({ page }) => {
  const fixture = await installDtmfCommands(page, { legacy: { action: 'link_status', protected: false } });
  await expect(fixture.row('legacy')).toContainText(/Unavailable.*Disabled/);
  await chooseDtmfAction(page, fixture.row('legacy'), 'Enable');
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  const digits = dialog.getByRole('textbox', { name: 'Command', exact: true });
  await expect(digits).toHaveValue('');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(dialog.getByRole('alert')).toHaveText('Enter the DTMF digits for this command.');
  await digits.fill('*123');
  await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(accountMenu(fixture.table, 'legacy')).toBeFocused();
  await expect(fixture.row('legacy')).toContainText('Disabled');
  expect(fixture.writes).toHaveLength(0);
});

test('a previous controller profile edits DTMF digits without requesting unsupported binding flags', async ({ page }) => {
  const fixture = await installDtmfCommands(page, { legacy: { action: 'link_status', command: '*79', protected: false } },
    { legacyNameSchema: { type: 'string', minLength: 1, maxLength: 63 } });
  const row = fixture.row('legacy');
  await accountMenu(row, 'legacy').press('Enter');
  await expect(page.getByRole('menuitem', { name: 'Disable', exact: true })).toBeDisabled();
  await page.keyboard.press('Escape');
  await chooseDtmfAction(page, row, 'Edit');
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  await expect(dialog.getByRole('textbox', { name: 'Command name', exact: true })).not.toBeEditable();
  await dialog.getByRole('textbox', { name: 'Command', exact: true }).fill('*791');
  await fixture.save([{ op: 'replace', path: '/configuration/mappings/legacy/command', value: '*791' }],
    dialog.getByRole('button', { name: 'Save', exact: true }));
  await expect(dialog).toHaveCount(0);
  await expect(row).toContainText('*791');
});

test('DTMF command names keep a safe length limit when the controller omits the maximum', async ({ page }) => {
  const fixture = await installDtmfCommands(page, {}, { legacyNameSchema: { type: 'string', minLength: 1 } });
  await fixture.panel.getByRole('button', { name: 'Add Command', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add Command', exact: true });
  const name = dialog.getByRole('textbox', { name: 'Command name', exact: true });
  const submit = dialog.getByRole('button', { name: 'Save', exact: true });
  const validName = 'Status command '.repeat(4) + 'end';
  await name.fill(validName + 'x');
  await dialog.getByRole('combobox', { name: 'Action', exact: true }).selectOption('link_status');
  await dialog.getByRole('textbox', { name: 'Command', exact: true }).fill('*791');
  await submit.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText(/Use a command name of up to.*63.*characters/);
  expect(fixture.writes).toHaveLength(0);

  await name.fill(validName);
  await fixture.save([{ op: 'add', path: '/configuration/mappings/' + validName,
    value: { action: 'link_status', command: '*791', protected: false } }], submit);
  await expect(dialog).toHaveCount(0);
  await expect(fixture.row(validName)).toContainText('*791');
});

test('adding a DTMF command validates its trimmed name before submitting changes', async ({ page }) => {
  const fixture = await installDtmfCommands(page, { net: { action: 'link_status', command: '*791', protected: false } });
  await fixture.panel.getByRole('button', { name: 'Add Command', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add Command', exact: true });
  const name = dialog.getByRole('textbox', { name: 'Command name', exact: true });
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  const alert = dialog.getByRole('alert');
  await name.fill('  net  ');
  await dialog.getByRole('combobox', { name: 'Action', exact: true }).selectOption('link_status');
  await dialog.getByRole('textbox', { name: 'Command', exact: true }).fill('*792');
  for (const [entered, error] of [
    ['  net  ', 'A command already has this name.'],
    ['n'.repeat(128), 'Use a command name of up to'],
    ['   ', 'Enter a command name.'],
  ]) {
    await name.fill(entered);
    await save.press('Enter');
    await expect(alert).toContainText(error);
  }
  expect(fixture.writes).toHaveLength(0);
  await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(fixture.row('net')).toContainText('*791');
});

test('editing a partial DTMF override waits for an explicit action when effective settings are unavailable', async ({ page }) => {
  const key = 'status';
  const command = { command: '*79', protected: true };
  const fixture = await installDtmfCommands(page, { [key]: command }, { published: true, effectiveUnavailable: true });
  await chooseDtmfAction(page, fixture.row(key), 'Edit');
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  const action = dialog.getByRole('combobox', { name: 'Action', exact: true });
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await expect(action).toHaveValue('');
  await dialog.getByRole('textbox', { name: 'Command name', exact: true }).fill('Net check');
  await save.press('Enter');
  await expect(dialog).toBeVisible();
  await save.evaluate(button => {
    button.form.noValidate = true;
    button.form.requestSubmit();
    button.form.noValidate = false;
  });
  expect(fixture.writes).toHaveLength(0);
  await action.selectOption('link_status');
  await expect(dialog.getByRole('textbox', { name: 'Command', exact: true })).toHaveValue('*79');
  await expect(dialog.getByRole('checkbox', { name: 'Protected', exact: true })).toBeChecked();
  await fixture.save([
    { op: 'add', path: '/configuration/mappings/status/action', value: 'link_status' },
    { op: 'add', path: '/configuration/mappings/status/binding_name', value: 'Net check' },
  ], save);
  await expect(dialog).toHaveCount(0);
});

test('adding the first local DTMF command preserves controller defaults during readback', async ({ page }) => {
  const fixture = await installDtmfCommands(page, undefined, { published: true, effectiveUnavailable: true });
  const add = fixture.panel.getByRole('button', { name: 'Add Command', exact: true });
  await expect(fixture.table.getByRole('rowheader')).toHaveCount(0);
  await add.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add Command', exact: true });
  await dialog.getByRole('textbox', { name: 'Command name', exact: true }).fill('  Net report  ');
  await dialog.getByRole('combobox', { name: 'Action', exact: true }).selectOption('link_status');
  await dialog.getByRole('textbox', { name: 'Command', exact: true }).fill('*792');
  await fixture.save([{
    op: 'add', path: '/configuration/mappings',
    value: { 'Net report': { action: 'link_status', command: '*792', protected: false } },
  }], dialog.getByRole('button', { name: 'Save', exact: true }));
  await expect(dialog).toHaveCount(0);
  await expect(add).toBeFocused();
  await expect(fixture.row('Net report')).toContainText('*792');
  await expect(fixture.row('status')).toContainText('*70');
});

test('editing a pulsed output command uses the selected pin domain and preserves its DTMF binding', async ({ page }) => {
  const key = 'site-output';
  const fixture = await installDtmfCommands(page, { [key]: {
    action: 'interface_control', operation: 'write_pin', pin: { domain: 'parallel', pin: 3 }, state: 'pulse',
    timing: { duration_ms: 300 }, command: '*795', protected: true,
  } }, { published: true });
  await chooseDtmfAction(page, fixture.row(key), 'Edit');
  const dialog = page.getByRole('dialog', { name: 'Edit Command', exact: true });
  await expect(dialog.getByRole('combobox', { name: 'Action options', exact: true })
    .getByRole('option', { selected: true })).toHaveText(/Write pin/);
  const domain = dialog.getByRole('combobox', { name: 'Domain', exact: true });
  await expect(domain).toHaveValue('parallel');
  const pin = dialog.getByRole('spinbutton', { name: 'Pin', exact: true });
  await expect(pin).toHaveAttribute('min', '2');
  await expect(pin).toHaveAttribute('max', '9');
  await expect(pin).toHaveValue('3');
  await expect(dialog.getByRole('spinbutton', { name: 'Duration (ms)', exact: true })).toHaveValue('300');
  await pin.fill('4');
  await expect(dialog.getByRole('textbox', { name: 'Command', exact: true })).toHaveValue('*795');
  await expect(dialog.getByRole('checkbox', { name: 'Protected', exact: true })).toBeChecked();
  await fixture.save([{ op: 'replace', path: '/configuration/mappings/site-output/pin/pin', value: 4 }],
    dialog.getByRole('button', { name: 'Save', exact: true }));
  await expect(dialog).toHaveCount(0);
  await expect(fixture.row(key)).toContainText('*795');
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
  await page.goto('/?view=configuration&task=rx-signaling');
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
  const save = page.getByRole('button', { name: 'Save' });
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
  await page.getByRole('button', { name: 'Save' }).click();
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
  await page.goto('/?view=configuration&task=rx-signaling');
  const code = page.getByRole('textbox', { name: 'Receive DCS code', exact: true });
  await expect(code).toHaveValue('');
  await page.getByRole('spinbutton', { name: 'Receive CTCSS tone (Hz)', exact: true }).fill('108.4');
  await expect(page.getByRole('combobox', { name: 'DCS polarity' })).toBeDisabled();
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"named-draft"', body: [
    { op: 'replace', path: '/configuration/ctcss/frequency_hz', value: 108.4 },
  ] }]);
});

test('a malformed mailbox callsign pattern leaves the draft usable without writing', async ({ page }) => {
  const collection = site + 'mailboxes/';
  const schema = structuredClone($defs.mailbox);
  delete schema.properties.pin;
  schema.properties.callsign.pattern = '[';
  const calls = await editableResource(page, {
    name: 'mailbox', rel: 'rpt:mailboxes', collection,
    target: collection + '71243aed-cc06-435b-9c90-18a53528de52/', key: '5712',
    schema, configuration: { callsign: 'N0CALL', first_name: 'Pat' },
  });
  await page.goto('/?view=configuration');
  const mailboxes = await openConfigurationTask(page, 'Station', 'Mailboxes');
  const panel = await editMailbox(page, mailboxes, '5712');
  await expect(panel.getByText(/PIN hash/)).toHaveCount(0);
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
  await expect(panel.getByRole('button', { name: 'Save', exact: true })).toBeEnabled();
  expect(calls).toHaveLength(0);
});
