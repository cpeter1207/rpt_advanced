import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1/';
const site = api + 'configuration/site/';
const events = site + 'schedule/events/';
const id = 'd7356f32-0596-4a3d-b5b1-9e3274611f01';
const eventPath = events + id + '/';
const link = href => ({ href });

async function scheduledEvent(page, authored, applyWrite, referenceResources = {}) {
  const profile = api + 'profiles/event/';
  const schema = api + 'schemas/event/';
  const effective = api + 'effective/site/schedule/events/' + id + '/';
  const openapi = api + 'openapi.json';
  const calls = [];
  const macros = site + 'command/macros/';
  const messages = site + 'messages/';
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: {
      'rpt:sections': [link(events)], 'rpt:events': link(events),
      ...(referenceResources[macros] && { 'rpt:macros': link(macros), 'rpt:messages': link(messages) }),
    } },
    ...referenceResources,
    [events]: { configuration: { members: [id] }, _links: { item: [link(eventPath)] } },
    [profile]: { profile: 'event', _links: { describedby: link(schema) } },
    [schema]: { ...$defs.event, $defs: { eventStartBoundary: $defs.eventStartBoundary,
      eventBoundary: $defs.eventBoundary, eventWarning: $defs.eventWarning, hronExpression: $defs.hronExpression } },
    [openapi]: { servers: [{ url: api }], paths: { '/configuration/site/schedule/events/{member}/': { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  await page.route('**' + effective, route => route.fulfill({ json: { id, key: 'evening-net', ...authored } }));
  await page.route('**' + eventPath, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      const body = request.postDataJSON();
      calls.push({ etag: request.headers()['if-match'], body });
      if (applyWrite) authored = applyWrite(authored, body);
      return route.fulfill({ status: 202, json: { desired_revision: 'next' } });
    }
    return route.fulfill({ headers: { ETag: calls.length ? '"event-saved"' : '"event-draft"' }, json: {
      id, key: 'evening-net', ...authored, _links: { profile: link(profile), self: link(eventPath), 'rpt:effective': link(effective) },
    } });
  });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Messages & Automation', 'Events');
  await page.getByRole('button', { name: /Edit.*evening-net/ }).click();
  await expect(page.getByRole('dialog', { name: 'evening-net', exact: true })).toBeVisible();
  return calls;
}

test('a paired event validates the grouped calendar fields and preserves their exact expressions', async ({ page }) => {
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'notice',
      warnings: [{ at: 'every day at 18:55 in Europe/London', macro: 'notice' }] },
    end: { at: 'every day at 20:00 in America/New_York', macro: 'notice' },
  });
  const start = page.getByRole('group', { name: 'Start', exact: true });
  const end = page.getByRole('group', { name: 'End', exact: true });
  const warnings = start.getByRole('group', { name: 'Warnings', exact: true });
  const startTime = start.getByRole('textbox', { name: 'Start time', exact: true });
  const endTime = end.getByRole('textbox', { name: 'End time', exact: true });
  const warningTime = warnings.getByRole('textbox', { name: 'Start warning time', exact: true });
  const save = page.getByRole('button', { name: 'Save' });
  const trigger = page.getByRole('button', { name: 'When the controller starts' });
  const startEdit = 'every weekday at 19:05 in America/Chicago';
  const endEdit = 'every weekday at 20:15 in America/New_York';
  const warningEdit = 'every weekday at 18:50 in Europe/London';

  await expect(trigger).toBeDisabled();
  await expect(startTime).toHaveAttribute('maxlength', '4096');
  await expect(endTime).toHaveAttribute('maxlength', '4096');
  await expect(endTime).toHaveJSProperty('required', true);
  await expect(warningTime).toHaveAccessibleDescription(/local time zone.*calendar expression/);
  await startTime.fill('');
  await save.click();
  const alert = page.getByRole('alert');
  await expect(alert.getByRole('link', { name: 'Start time' })).toBeVisible();
  await startTime.fill('controller_start');
  await save.click();
  await expect(alert.getByRole('link', { name: 'Start time' })).toBeVisible();
  await startTime.fill(startEdit);
  await expect(endTime).toHaveValue('every day at 20:00 in America/New_York');
  await endTime.fill('controller_start');
  await warningTime.fill('controller_start');
  await save.click();
  await expect(alert.getByRole('link', { name: 'End time', exact: true })).toBeVisible();
  await alert.getByRole('link', { name: 'Start warning time', exact: true }).click();
  await expect(warningTime).toBeFocused();
  await expect(warningTime).toHaveAttribute('aria-invalid', 'true');
  expect(calls).toHaveLength(0);

  await endTime.fill(endEdit);
  await warningTime.fill(warningEdit);
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'replace', path: '/end/at', value: endEdit },
    { op: 'replace', path: '/start/at', value: startEdit },
    { op: 'replace', path: '/start/warnings/0/at', value: warningEdit },
  ] }]);
});

test('event editors select named macros and reuse a configured warning message action', async ({ page }) => {
  const macros = site + 'command/macros/';
  const messages = site + 'messages/';
  const refs = {
    [macros]: { _links: { item: [link(macros + 'alternate/'), link(macros + 'warning/')] } },
    [macros + 'alternate/']: { key: 'alternate', configuration: { actions: [{ action: 'pause' }] } },
    [macros + 'warning/']: { key: 'warning', configuration: { actions: [
      { action: 'message', message: '{ net-opening }', destination: 'local' },
    ] } },
    [messages]: { _links: { item: [link(messages + 'net-opening/')] } },
    [messages + 'net-opening/']: { key: 'net-opening', configuration: { content: 'The net is about to begin.' } },
  };
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'old',
      warnings: [{ at: 'every day at 18:55 in America/Chicago', macro: 'old' }] },
    end: { at: 'every day at 20:00 in America/Chicago', macro: 'old' },
  }, undefined, refs);
  const dialog = page.getByRole('dialog', { name: 'evening-net' });
  const boundaries = dialog.getByRole('group', { name: /^(Start|End)$/ });
  await expect(boundaries.first()).toHaveAccessibleName('Start');
  const start = boundaries.first();
  await start.getByRole('combobox', { name: 'Start macro' }).selectOption({ label: 'alternate' });
  await start.getByRole('combobox', { name: 'Warning message' }).selectOption({ label: 'net-opening' });
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => calls[0]?.body).toEqual([
    { op: 'replace', path: '/start/macro', value: 'alternate' },
    { op: 'replace', path: '/start/warnings/0/macro', value: 'warning' },
  ]);
});

test('removing a saved scheduled end preserves the start and submits one conditional change', async ({ page }) => {
  const start = { at: 'every day at 19:00 in America/Chicago', macro: 'notice',
    warnings: [{ at: 'every day at 18:50 in America/Chicago', macro: 'warning' }] };
  const end = { at: 'every day at 20:00 in America/Chicago', macro: 'close', politeness_minutes: 5 };
  const patch = [{ op: 'remove', path: '/end' }];
  const calls = await scheduledEvent(page, { start, end, sequence_number: 3, restart_recovery: false }, (saved, operations) => {
    expect(operations).toEqual(patch);
    const next = { ...saved };
    delete next.end;
    return next;
  });
  const group = page.getByRole('group', { name: 'End', exact: true });
  const remove = group.getByRole('button', { name: 'Remove local end', exact: true });
  const endTime = group.getByRole('textbox', { name: 'End time', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const minutes = group.getByRole('spinbutton', { name: 'Politeness minutes', exact: true });
  await minutes.fill('-1');
  await remove.press('Enter');
  await expect(group).toBeFocused();
  await expect(minutes).toHaveValue('');
  await expect(endTime).toHaveValue('');
  await expect(endTime).toHaveJSProperty('required', false);
  await page.getByRole('button', { name: 'Discard draft', exact: true }).press('Enter');
  await expect(endTime).toHaveValue(end.at);
  await expect(minutes).toHaveValue('5');
  await remove.press('Enter');

  const recovery = page.getByRole('checkbox', { name: 'Restart recovery', exact: true });
  await recovery.check();
  await save.press('Enter');
  await expect(page.getByRole('alert').getByRole('link', { name: 'End time', exact: true })).toBeVisible();
  await recovery.uncheck();
  expect(calls).toHaveLength(0);
  const readback = page.waitForResponse(response => new URL(response.url()).pathname ===
    '/api/v1/effective/site/schedule/events/' + id + '/' && response.ok());
  await save.press('Enter');
  const applied = await (await readback).json();
  expect(applied).toMatchObject({ start, sequence_number: 3 });
  expect(applied).not.toHaveProperty('end');
  await expect.poll(() => calls).toEqual([{ etag: '"event-draft"', body: patch }]);
  await expect(save).toBeDisabled();
  await expect(remove).toHaveCount(0);
  await expect(endTime).toHaveValue('');
  await expect(page.getByRole('textbox', { name: 'Start time', exact: true })).toHaveValue(start.at);
  await expect(page.getByRole('textbox', { name: 'Start warning time', exact: true })).toHaveValue(start.warnings[0].at);
  await expect(page.getByRole('spinbutton', { name: 'Sequence number', exact: true })).toHaveValue('3');
});

test('the controller-start trigger changes only the start occurrence', async ({ page }) => {
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'notice' },
  });
  const start = page.getByRole('group', { name: 'Start', exact: true });
  const startTime = start.getByRole('textbox', { name: 'Start time', exact: true });
  const end = page.getByRole('group', { name: 'End', exact: true });
  const endTime = end.getByRole('textbox', { name: 'End time', exact: true });
  const trigger = start.getByRole('button', { name: 'When the controller starts' });

  await expect(endTime).toHaveJSProperty('required', false);
  await end.getByRole('textbox', { name: 'End macro', exact: true }).fill('notice');
  await expect(endTime).toHaveJSProperty('required', true);
  await expect(trigger).toBeDisabled();
  await page.getByRole('button', { name: 'Discard draft' }).click();

  await trigger.click();
  await expect(startTime).toHaveValue('controller_start');
  await expect(end).toHaveCount(0);
  await expect(startTime).toHaveAccessibleDescription(/start-only event with restart recovery off/);
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'replace', path: '/start/at', value: 'controller_start' },
  ] }]);
});

test('restart recovery and permanent group replacement require a scheduled end', async ({ page }) => {
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'notice' },
  });
  const recovery = page.getByRole('checkbox', { name: 'Restart recovery', exact: true });
  const group = page.getByRole('textbox', { name: 'Replace permanent', exact: true });
  const startup = page.getByRole('button', { name: 'When the controller starts' });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const end = page.getByRole('group', { name: 'End', exact: true });
  const time = end.getByRole('textbox', { name: 'End time', exact: true });
  const macro = end.getByRole('textbox', { name: 'End macro', exact: true });

  await recovery.check();
  await save.press('Enter');
  const alert = page.getByRole('alert');
  await alert.getByRole('link', { name: 'End time', exact: true }).press('Enter');
  await expect(time).toBeFocused();
  await expect(alert.getByRole('link', { name: 'End macro', exact: true })).toBeVisible();
  await expect(startup).toBeDisabled();
  expect(calls).toHaveLength(0);
  await recovery.uncheck();
  await expect(time).toHaveJSProperty('required', false);
  await expect(macro).toHaveJSProperty('required', false);
  await expect(startup).toBeEnabled();

  await group.fill('evening-links');
  await save.press('Enter');
  await alert.getByRole('link', { name: 'End macro', exact: true }).press('Enter');
  await expect(macro).toBeFocused();
  await expect(time).toHaveJSProperty('required', true);
  await expect(startup).toBeDisabled();
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Discard draft', exact: true }).press('Enter');
  await expect(group).toHaveValue('');
  await startup.press('Enter');
  await group.fill('evening-links');
  await save.press('Enter');
  await alert.getByRole('link', { name: 'Start time', exact: true }).press('Enter');
  await expect(page.getByRole('textbox', { name: 'Start time', exact: true })).toBeFocused();
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Discard draft', exact: true }).press('Enter');
  await startup.press('Enter');
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'replace', path: '/start/at', value: 'controller_start' },
  ] }]);
});

test('clearing the optional end time keeps a new schedule start-only', async ({ page }) => {
  const openapi = api + 'openapi.json';
  const event = $defs.event;
  const create = { ...event, title: 'event-collection-create',
    properties: { ...event.properties, key: { type: 'string' } }, required: ['key'],
    $defs: { eventStartBoundary: $defs.eventStartBoundary, eventBoundary: $defs.eventBoundary,
      eventWarning: $defs.eventWarning, hronExpression: $defs.hronExpression } };
  const calls = [];
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:events': link(events) } },
    [openapi]: { servers: [{ url: api }], paths: { '/configuration/site/schedule/events/': {
      get: {}, post: { requestBody: { content: { 'application/hal+json': { schema: create } } } },
    } } },
  } });
  await page.route('**' + events, route => {
    const request = route.request();
    if (request.method() === 'GET') return route.fulfill({ headers: { ETag: '"event-collection"' }, json: {
      configuration: { members: [] }, _links: { self: link(events), item: [] },
    } });
    calls.push(request.postDataJSON());
    return route.fulfill({ status: 201, json: { desired_revision: 'new-event', _links: { up: link(events) } } });
  });
  await page.goto('/?view=configuration');
  const section = await openConfigurationTask(page, 'Messages & Automation', 'Events');
  await section.getByRole('button', { name: 'Add scheduled event', exact: true }).click();
  const draft = section.getByRole('group', { name: 'New member settings' });
  await expect(draft.getByRole('button', { name: /Override/ })).toHaveCount(0);
  await expect(draft.getByRole('textbox', { name: 'Key', exact: true })).toHaveJSProperty('required', true);
  const end = draft.getByRole('group', { name: 'End', exact: true });
  const endTime = end.getByRole('textbox', { name: 'End time', exact: true });
  const endMacro = end.getByRole('textbox', { name: 'End macro', exact: true });
  await expect(endTime).toHaveValue('');
  await expect(endTime).toHaveJSProperty('required', false);
  await expect(endMacro).toHaveJSProperty('required', false);
  await draft.getByRole('textbox', { name: 'Key', exact: true }).fill('evening-net');
  const at = 'every day at 19:00 in America/Chicago';
  await draft.getByRole('textbox', { name: 'Start time', exact: true }).fill(at);
  await draft.getByRole('textbox', { name: 'Start macro', exact: true }).fill('notice');

  await endTime.fill('every day at 20:00 in America/Chicago');
  await expect(endMacro).toHaveJSProperty('required', true);
  await endMacro.fill('close-net');
  await endTime.clear();
  await expect(endTime).toHaveValue('');
  await expect(endMacro).toHaveValue('close-net');
  await expect(endTime).toHaveJSProperty('required', true);
  await draft.getByRole('button', { name: 'Create member', exact: true }).press('Enter');
  await section.getByRole('alert').getByRole('link', { name: 'End time', exact: true }).press('Enter');
  await expect(endTime).toBeFocused();
  expect(calls).toHaveLength(0);
  await endMacro.clear();
  await expect(endTime).toHaveJSProperty('required', false);
  await expect(endMacro).toHaveJSProperty('required', false);
  expect(calls).toHaveLength(0);
  await draft.getByRole('button', { name: 'Create member', exact: true }).click();
  await expect.poll(() => calls).toEqual([{ key: 'evening-net', start: { at, macro: 'notice' } }]);
});

test('adding an end time requires its end macro before a scheduled event can be saved', async ({ page }) => {
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'notice' },
  });
  const end = page.getByRole('group', { name: 'End', exact: true });
  const endTime = end.getByRole('textbox', { name: 'End time', exact: true });
  const endMacro = end.getByRole('textbox', { name: 'End macro', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect(endMacro).toHaveJSProperty('required', false);

  const at = 'every day at 20:00 in America/Chicago';
  await endTime.fill(at);
  await save.click();
  const macroError = page.getByRole('alert').getByRole('link', { name: 'End macro', exact: true });
  await expect(macroError).toBeVisible();
  await macroError.click();
  await expect(endMacro).toBeFocused();
  await expect(endMacro).toHaveAccessibleDescription('Provide a value for this field.');
  await expect(endTime).toHaveValue(at);
  expect(calls).toHaveLength(0);

  await endMacro.fill('notice');
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'add', path: '/end', value: { at, macro: 'notice' } },
  ] }]);
});

test('saving an inherited schedule event posts only the changed root-level boundary on the port', async ({ page }) => {
  const owner = api + 'configuration/ports/' + port + '/';
  const collection = owner + 'schedule/events/';
  const effective = url => url.replace('/configuration/', '/effective/');
  const localId = 'd7356f32-0596-4a3d-b5b1-9e3274611f02';
  const localEvent = collection + localId + '/';
  const inheritedEvent = effective(collection) + id + '/';
  const key = 'evening-net';
  const at = 'every day at 19:00 in America/Chicago';
  const changed = 'every day at 19:05 in America/Chicago';
  const start = { at, macro: 'notice' };
  const profile = api + 'profiles/event/';
  const schema = api + 'schemas/event/';
  const openapi = api + 'openapi.json';
  const media = 'application/hal+json';
  const event = { ...$defs.event, title: 'event', $defs: { eventStartBoundary: $defs.eventStartBoundary,
    eventBoundary: $defs.eventBoundary, eventWarning: $defs.eventWarning, hronExpression: $defs.hronExpression } };
  const create = { ...event, title: 'event-collection-create',
    properties: { ...event.properties, key: { type: 'string' } }, required: ['key'] };
  const writes = [];
  let created = false;
  const revision = () => created ? 'schedule-2' : 'schedule-1';

  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + 'configuration/ports/'), describedby: link(openapi) } },
    [owner]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' }, _links: { 'rpt:events': link(collection) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:events': link(events) } },
    [profile]: { profile: 'event', _links: { describedby: link(schema) } },
    [schema]: event,
    [openapi]: { servers: [{ url: api }], paths: {
      '/configuration/ports/{port}/schedule/events/': {
        get: {}, post: { parameters: [{ name: 'If-Match', in: 'header', required: true, schema: { type: 'string' } }],
          requestBody: { content: { [media]: { schema: create } } } },
      },
      '/configuration/ports/{port}/schedule/events/{member}/': { get: {}, patch: {
        parameters: [{ name: 'If-Match', in: 'header', required: true, schema: { type: 'string' } }],
        requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
      } },
    } },
  } });
  await page.route('**/api/v1/**', route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (request.method() !== 'GET') {
      writes.push({ path, method: request.method(), contentType: request.headers()['content-type'],
        etag: request.headers()['if-match'], body: request.postDataJSON() });
      if (path !== collection || request.method() !== 'POST') return route.fulfill({ status: 405 });
      if (request.headers()['if-match'] !== '"events-1"') return route.fulfill({ status: 412 });
      created = true;
      return route.fulfill({ status: 201, headers: { Location: localEvent }, json: {
        created: localId, desired_revision: revision(), _links: { self: link(localEvent), up: link(collection) },
      } });
    }
    const members = (url, ids, field) => ({ [field]: { members: ids },
      _links: { self: link(url), item: ids.map(member => link(url + member + '/')),
        ...(field === 'configuration' && { 'rpt:effective': link(effective(url)) }) } });
    const flat = (member, fields, relations) => ({ id: member, key, ...fields, _links: { profile: link(profile), ...relations } });
    const data = {
      [events]: members(events, [id], 'configuration'),
      [collection]: members(collection, created ? [localId] : [], 'configuration'),
      [effective(collection)]: members(effective(collection), [created ? localId : id], 'effective'),
      [eventPath]: flat(id, { start }, { 'rpt:effective': link(effective(eventPath)) }),
      [effective(eventPath)]: flat(id, { start }, { 'rpt:source': link(eventPath) }),
      [inheritedEvent]: !created && flat(id, { start }, { 'rpt:source': link(eventPath) }),
      [localEvent]: created && flat(localId, { start: { at: changed } }, { 'rpt:effective': link(effective(localEvent)) }),
      [effective(localEvent)]: created && flat(localId, { start: { ...start, at: changed } }, { 'rpt:source': link(localEvent) }),
    };
    if (!Object.hasOwn(data, path)) return route.fallback();
    if (!data[path]) return route.fulfill({ status: 404 });
    const etag = path === collection ? (created ? '"events-2"' : '"events-1"') : '"event-resource"';
    return route.fulfill({ headers: { ETag: etag }, json: { ...data[path], meta: { configuration_revision: revision() } } });
  });

  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Messages & Automation', 'Events');
  const startTime = panel.getByRole('textbox', { name: 'Start time', exact: true });
  const macro = panel.getByRole('textbox', { name: 'Start macro', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(startTime).toHaveValue(at);
  await expect(macro).toHaveValue('notice');
  await expect(save).toBeDisabled();
  await startTime.fill(changed);
  await expect(save).toBeEnabled();
  expect(writes).toEqual([]);
  await save.press('Enter');
  await expect.poll(() => writes).toEqual([{ path: collection, method: 'POST', contentType: media,
    etag: '"events-1"', body: { key, start: { at: changed } } }]);
  await expect(panel.getByRole('combobox', { name: 'Select a member', exact: true }))
    .toHaveValue(new URL(localEvent, page.url()).href);
  await expect(startTime).toHaveValue(changed);
  await expect(macro).toHaveValue('notice');
  await expect(page.getByRole('combobox', { name: 'Site or port' })).toHaveValue(port);
});
