import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { accountMenu, chooseAccountAction, installFixture, openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1/';
const site = api + 'configuration/site/';
const events = site + 'schedule/events/';
const permanentGroups = site + 'permanent-groups/';
const id = 'd7356f32-0596-4a3d-b5b1-9e3274611f01';
const eventPath = events + id + '/';
const link = href => ({ href });
const eveningGroup = permanentGroups + 'e40a7b34-95fb-404c-a8c9-7cd28b3451b9/';
const backupGroup = permanentGroups + '5d73400c-223b-4cef-9990-006d6ba5ab0e/';
const savedGroups = {
  [permanentGroups]: { _links: { item: [link(eveningGroup), link(backupGroup)] } },
  [eveningGroup]: { key: 'evening-links', configuration: { group_name: 'Evening links', remote_node: ['55555'] } },
  [backupGroup]: { key: 'backup-links', configuration: { group_name: 'Backup links', remote_node: ['55556'] } },
};

const eventTitle = 'evening-net';
const eventTable = page => page.getByRole('table', { name: 'Scheduled Events', exact: true });
const eventDialog = page => page.getByRole('dialog', { name: eventTitle, exact: true });
const nestedCreate = (name, configuration) => ({ title: name + '-collection-create',
  type: 'object', required: ['key', 'configuration'],
  properties: { configuration, key: { type: 'string' } }, $defs });

const frequency = group => group.getByRole('combobox', { name: 'Frequency', exact: true }).first();
const startBoundary = scope => scope.getByRole('group', { name: 'Start', exact: true });
const endBoundary = scope => scope.getByRole('group', { name: 'End', exact: true });
const boundaryToggle = (scope, name) => scope.locator('details > summary').filter({ hasText: new RegExp('^' + name + '$') });

async function openEnd(scope) {
  const toggle = boundaryToggle(scope, 'End');
  if (!await toggle.evaluate(element => element.parentElement.open)) await toggle.press('Enter');
  return endBoundary(scope);
}

async function customTime(group, name) {
  await frequency(group).selectOption({ label: 'Custom schedule' });
  return group.getByRole('textbox', { name, exact: true });
}

const enabledStartup = group => frequency(group).locator('option[value="controller_start"]:enabled');

async function discardScheduledDraft(page, calls) {
  await eventDialog(page).getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(eventDialog(page)).toHaveCount(0);
  await expect(accountMenu(eventTable(page), eventTitle)).toBeFocused();
  expect(calls).toHaveLength(0);
  await chooseAccountAction(page, eventTitle, 'Edit', eventTable(page));
}

async function scheduledEvent(page, authored, applyWrite, referenceResources = {}, referenceSchemas = {}) {
  const profile = api + 'profiles/event/';
  const schema = api + 'schemas/event/';
  const effective = api + 'effective/site/schedule/events/' + id + '/';
  const openapi = api + 'openapi.json';
  const calls = [];
  const macros = site + 'command/macros/';
  const messages = site + 'telemetry/messages/';
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: {
      'rpt:sections': [link(events)], 'rpt:events': link(events),
      ...(referenceResources[macros] && { 'rpt:macros': link(macros), 'rpt:messages': link(messages) }),
      ...(referenceResources[permanentGroups] && { 'rpt:permanent-groups': link(permanentGroups) }),
    } },
    ...referenceResources,
    [events]: { configuration: { members: [id] }, _links: { item: [link(eventPath)] } },
    [profile]: { profile: 'event', _links: { describedby: link(schema) } },
    [schema]: { ...$defs.event, $defs: { eventStartBoundary: $defs.eventStartBoundary,
      eventBoundary: $defs.eventBoundary, eventWarning: $defs.eventWarning, hronExpression: $defs.hronExpression,
      replacementGroupKeys: $defs.replacementGroupKeys } },
    [openapi]: { servers: [{ url: api }], paths: {
      ...Object.fromEntries(Object.entries(referenceSchemas).map(([url, schema]) => [
        url.slice(api.length - 1), { get: {}, post: {
          parameters: [{ in: 'header', name: 'If-Match', required: true }],
          requestBody: { content: { 'application/hal+json': { schema } } },
        } },
      ])),
      '/configuration/site/schedule/events/{member}/': { get: {}, patch: {
        parameters: [{ in: 'header', name: 'If-Match', required: true }],
        requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
      } },
    } },
  } });
  for (const url of Object.keys(referenceSchemas)) {
    await page.route('**' + url, route => route.fulfill({
      headers: { ETag: '"nested-draft"' }, json: referenceResources[url],
    }));
  }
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
  const panel = await openConfigurationTask(page, 'Station', 'Scheduled Events');
  const table = panel.getByRole('table', { name: 'Scheduled Events', exact: true });
  await expect(table.getByRole('columnheader')).toHaveText(['Name', 'Start', 'End', 'Actions']);
  const row = table.getByRole('row', { name: /evening-net/ });
  if (authored.start?.at && authored.start.at !== 'controller_start') await expect(row).toContainText(authored.start.at);
  if (authored.end?.at) await expect(row).toContainText(authored.end.at);
  await chooseAccountAction(page, eventTitle, 'Edit', table);
  const dialog = eventDialog(page);
  const named = dialog.getByRole('textbox', { name: 'Name', exact: true });
  await expect(named).toHaveValue(eventTitle);
  await expect(named).toBeEditable();
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toHaveCount(1);
  await expect(dialog.getByRole('button', { name: 'Discard', exact: true })).toHaveCount(1);
  await expect(dialog.getByRole('button', { name: /^(Close|Done|Create member|Discard draft)$/ })).toHaveCount(0);
  return calls;
}

test('a paired event validates the grouped calendar fields and preserves their exact expressions', async ({ page }) => {
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'notice',
      warnings: [{ at: 'every day at 18:55 in Europe/London', macro: 'notice' }] },
    end: { at: 'every day at 20:00 in America/New_York', macro: 'notice' },
  });
  const start = startBoundary(page);
  const end = await openEnd(page);
  const warnings = start.getByRole('group', { name: 'Warnings', exact: true });
  await expect(warnings.getByRole('button', { name: 'Add Warning', exact: true })).toBeVisible();
  const startTime = await customTime(start, 'Start time');
  const endTime = await customTime(end, 'End time');
  const warningTime = await customTime(warnings, 'Start warning time');
  const save = page.getByRole('button', { name: 'Save' });
  const startEdit = 'every weekday at 19:05 in America/Chicago';
  const endEdit = 'every weekday at 20:15 in America/New_York';
  const warningEdit = 'every weekday at 18:50 in Europe/London';

  await expect(enabledStartup(start)).toHaveCount(0);
  await expect(startTime).toHaveAttribute('maxlength', '4096');
  await expect(endTime).toHaveAttribute('maxlength', '4096');
  await expect(endTime).toHaveJSProperty('required', true);
  await expect(warningTime).toHaveAccessibleDescription(/local time zone.*calendar expression/);
  await startTime.fill('');
  await save.click();
  const alert = page.getByRole('alert');
  await expect(alert.getByRole('button', { name: 'Start time' })).toBeVisible();
  await startTime.fill('controller_start');
  await save.click();
  await expect(alert.getByRole('button', { name: 'Start time' })).toBeVisible();
  await expect(boundaryToggle(page, 'End').locator('..')).toHaveJSProperty('open', true);
  await expect(endTime).toHaveValue('every day at 20:00 in America/New_York');
  await startTime.fill(startEdit);
  await endTime.fill('controller_start');
  await warningTime.fill('controller_start');
  await save.click();
  await expect(alert.getByRole('button', { name: 'End time', exact: true })).toBeVisible();
  await alert.getByRole('button', { name: 'Start warning time', exact: true }).click();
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

test('a scheduled event can replace a saved group that is no longer available', async ({ page }) => {
  const original = {
    start: { at: 'every weekday at 19:00 in America/Chicago', macro: 'open' },
    end: { at: 'every weekday at 20:00 in America/Chicago', macro: 'close' },
    replace_permanent: 'retired-group',
  };
  const replacement = ['backup-links'];
  const calls = await scheduledEvent(page, original, previous => ({ ...previous, replace_permanent: replacement }), savedGroups);
  const dialog = eventDialog(page);
  const groups = dialog.getByRole('group', { name: 'Replace permanent', exact: true });
  const retired = groups.getByRole('checkbox', { name: 'retired-group', exact: true });
  await expect(retired).toBeChecked();
  await groups.getByRole('checkbox', { name: 'Backup links', exact: true }).check();
  await retired.press('Space');
  await expect(retired).toHaveCount(0);
  expect(calls).toHaveLength(0);
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'replace', path: '/replace_permanent', value: replacement },
  ] }]);
});

test('a scheduled event edits its display name, recurrence builders and replacement groups', async ({ page }) => {
  const displayName = 'Evening repeater schedule';
  const groupKeys = ['evening-links', 'backup-links'];
  const nextStart = 'every weekday at 19:05 in America/Chicago';
  const nextEnd = 'every weekday at 20:15 in America/New_York';
  const nextWarning = 'every monday, wednesday at 18:50 in Europe/London';
  const source = {
    start: { at: 'every weekday at 19:00 in America/Chicago', macro: 'open',
      warnings: [{ at: 'every monday at 18:55 in Europe/London', macro: 'notice' }] },
    end: { at: 'every weekday at 20:00 in America/New_York', macro: 'close' },
    replace_permanent: 'evening-links',
  };
  const calls = await scheduledEvent(page, source, authored => ({
    ...authored, name: displayName, replace_permanent: groupKeys,
    start: { ...authored.start, at: nextStart, warnings: [{ ...authored.start.warnings[0], at: nextWarning }] },
    end: { ...authored.end, at: nextEnd },
  }), savedGroups);
  const dialog = eventDialog(page);
  const start = startBoundary(dialog);
  const endToggle = boundaryToggle(dialog, 'End');
  await expect(start).toBeVisible();
  await expect(boundaryToggle(dialog, 'Start').locator('..')).toHaveJSProperty('open', true);
  await expect(endToggle.locator('..')).toHaveJSProperty('open', false);
  await expect(endBoundary(dialog)).toHaveCount(0);

  const name = dialog.getByRole('textbox', { name: 'Name', exact: true });
  await expect(name).toHaveCount(1);
  await name.fill(displayName);
  for (const label of ['Daily', 'Weekdays', 'Weekends', 'Selected weekdays', 'Monthly', 'Once', 'Custom schedule']) {
    await expect(frequency(start).getByRole('option', { name: label, exact: true })).toHaveCount(1);
  }
  await expect(frequency(start)).toHaveValue('weekday');
  await expect(start.getByRole('combobox', { name: 'Time zone', exact: true }).first()).toHaveValue('America/Chicago');
  const startTime = start.getByLabel('Start time', { exact: true });
  await expect(startTime).toHaveAttribute('type', 'time');
  await expect(startTime).toHaveValue('19:00');
  await startTime.fill('19:05');

  const warnings = start.getByRole('group', { name: 'Warnings', exact: true });
  await expect(frequency(warnings)).toHaveValue('weekly');
  await expect(warnings.getByRole('checkbox', { name: 'Monday', exact: true })).toBeChecked();
  await warnings.getByRole('checkbox', { name: 'Wednesday', exact: true }).check();
  const warningTime = warnings.getByLabel('Start warning time', { exact: true });
  await expect(warningTime).toHaveAttribute('type', 'time');
  await warningTime.fill('18:50');

  const end = await openEnd(dialog);
  await expect(frequency(end)).toHaveValue('weekday');
  const endTime = end.getByLabel('End time', { exact: true });
  await expect(endTime).toHaveAttribute('type', 'time');
  await endTime.fill('20:15');

  const replacements = dialog.getByRole('group', { name: 'Replace permanent', exact: true });
  await expect(replacements.getByRole('checkbox', { name: 'Evening links', exact: true })).toBeChecked();
  await replacements.getByRole('checkbox', { name: 'Backup links', exact: true }).check();
  await expect(replacements).not.toContainText(eveningGroup.split('/').at(-2));
  await expect(replacements).not.toContainText(backupGroup.split('/').at(-2));
  expect(calls).toHaveLength(0);
  const readback = page.waitForResponse(response => new URL(response.url()).pathname ===
    '/api/v1/effective/site/schedule/events/' + id + '/' && response.ok());
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  const saved = await (await readback).json();
  expect(saved).toMatchObject({ id, key: eventTitle, name: displayName });
  const body = calls[0]?.body;
  expect(calls).toHaveLength(1);
  expect(calls[0].etag).toBe('"event-draft"');
  expect(body).toHaveLength(5);
  expect(body).toEqual(expect.arrayContaining([
    { op: 'add', path: '/name', value: displayName },
    { op: 'replace', path: '/start/at', value: nextStart },
    { op: 'replace', path: '/end/at', value: nextEnd },
    { op: 'replace', path: '/start/warnings/0/at', value: nextWarning },
    { op: 'replace', path: '/replace_permanent', value: expect.arrayContaining(groupKeys) },
  ]));
  expect(body.find(change => change.path === '/replace_permanent').value).toHaveLength(2);
  await page.keyboard.press('Escape');
  const row = eventTable(page).getByRole('row').filter({ has: page.getByRole('rowheader', { name: displayName, exact: true }) });
  await expect(row).toContainText(nextStart);
});

test('an advanced schedule survives an unrelated event edit verbatim', async ({ page }) => {
  const expression = 'every month on the first monday at 10:00 in America/Chicago';
  const calls = await scheduledEvent(page, { start: { at: expression, macro: 'notice' } });
  const dialog = eventDialog(page);
  const start = startBoundary(dialog);
  await expect(frequency(start)).toHaveValue('custom');
  await expect(start.getByRole('textbox', { name: 'Start time', exact: true })).toHaveValue(expression);
  await expect(boundaryToggle(dialog, 'End').locator('..')).toHaveJSProperty('open', false);
  await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill('Morning net');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'add', path: '/name', value: 'Morning net' },
  ] }]);
});

test('the calendar builder preserves recurring intervals and saves the time zone of a one-date warning', async ({ page }) => {
  const calls = await scheduledEvent(page, {
    start: { at: 'every 2 months on the 11th at 09:05 in UTC', macro: 'open', warnings: [
      { at: 'on 2027-01-04 at 08:15', macro: 'notice' },
      { at: 'every 2 weeks on tuesday, thursday at 08:00 in UTC', macro: 'notice' },
    ] },
    end: { at: 'every 2 days at 22:05', macro: 'close' },
  });
  const dialog = eventDialog(page);
  const start = startBoundary(dialog);
  await expect(frequency(start)).toHaveValue('monthly');
  await expect(start.getByRole('spinbutton', { name: 'Months between occurrences', exact: true })).toHaveValue('2');
  const day = start.getByRole('spinbutton', { name: 'Day of the month', exact: true });
  await expect(day).toHaveValue('11');
  await day.fill('31');

  const warnings = start.getByRole('group', { name: 'Warnings', exact: true });
  const once = warnings.getByRole('listitem').nth(0);
  const weekly = warnings.getByRole('listitem').nth(1);
  await expect(frequency(once)).toHaveValue('once');
  const date = once.getByLabel('Date', { exact: true });
  await expect(date).toHaveValue('2027-01-04');
  await date.fill('2027-01-05');
  await once.getByRole('combobox', { name: 'Time zone', exact: true }).selectOption('UTC');
  await expect(frequency(weekly)).toHaveValue('weekly');
  await expect(weekly.getByRole('checkbox', { name: 'Tuesday', exact: true })).toBeChecked();
  await expect(weekly.getByRole('checkbox', { name: 'Thursday', exact: true })).toBeChecked();
  const weeks = weekly.getByRole('spinbutton', { name: 'Weeks between occurrences', exact: true });
  await expect(weeks).toHaveValue('2');
  await weeks.fill('3');

  const end = await openEnd(dialog);
  const days = end.getByRole('spinbutton', { name: 'Days between occurrences', exact: true });
  await expect(days).toHaveValue('2');
  await days.fill('3');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls[0]?.body).toEqual([
    { op: 'replace', path: '/end/at', value: 'every 3 days at 22:05' },
    { op: 'replace', path: '/start/at', value: 'every 2 months on the 31st at 09:05 in UTC' },
    { op: 'replace', path: '/start/warnings/0/at', value: 'on 2027-01-05 at 08:15 in UTC' },
    { op: 'replace', path: '/start/warnings/1/at', value: 'every 3 weeks on tuesday, thursday at 08:00 in UTC' },
  ]);
});

test('calendar inputs reject incomplete recurrences and preserve a zone the browser cannot list', async ({ page }) => {
  await page.addInitScript(() => { Intl.supportedValuesOf = undefined; });
  const calls = await scheduledEvent(page, {
    start: { at: 'every weekday at 8:15 in America/Chicago', macro: 'open',
      warnings: [{ at: 'every 5 minutes', macro: 'notice' }] },
  });
  const dialog = eventDialog(page);
  const start = startBoundary(dialog);
  const startTime = start.getByLabel('Start time', { exact: true });
  const zone = start.getByRole('combobox', { name: 'Time zone', exact: true });
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await expect(startTime).toHaveValue('08:15');
  await expect(zone).toHaveValue('America/Chicago');
  await expect(start.getByRole('textbox', { name: 'Start warning time', exact: true })).toHaveValue('every 5 minutes');

  await frequency(start).selectOption({ label: 'Selected weekdays' });
  await expect(start.getByText('Select at least one day.', { exact: true })).toBeVisible();
  await save.press('Enter');
  expect(calls).toHaveLength(0);
  await frequency(start).selectOption({ label: 'Monthly' });
  const interval = start.getByRole('spinbutton', { name: 'Months between occurrences', exact: true });
  await interval.fill('0');
  await save.press('Enter');
  await expect(interval).toHaveAttribute('aria-invalid', 'true');
  await interval.fill('1');
  const day = start.getByRole('spinbutton', { name: 'Day of the month', exact: true });
  await day.fill('32');
  await save.press('Enter');
  await expect(day).toHaveAttribute('aria-invalid', 'true');
  expect(calls).toHaveLength(0);
  await day.fill('12');

  await save.press('Enter');
  await expect.poll(() => calls[0]?.body).toEqual([
    { op: 'replace', path: '/start/at', value: 'every month on the 12th at 08:15 in America/Chicago' },
  ]);
});

test('event editors select named macros and reuse a configured warning message action', async ({ page }) => {
  const macros = site + 'command/macros/';
  const messages = site + 'telemetry/messages/';
  const refs = {
    [macros]: { _links: { item: [link(macros + 'alternate/'), link(macros + 'warning/')] } },
    [macros + 'alternate/']: { key: 'alternate', configuration: { actions: [{ action: 'pause' }] } },
    [macros + 'warning/']: { key: 'warning', configuration: { actions: [
      { action: 'message', message: '{ net-opening }', destination: 'local' },
    ] } },
    [messages]: { _links: { item: [link(messages + 'net-opening/')] } },
    [messages + 'net-opening/']: { key: 'net-opening', configuration: { content: 'The net is about to begin.' } },
  };
  const intermediate = 'every day at 19:05 in America/Chicago';
  const initial = 'every day at 19:00 in America/Chicago';
  const referenceWrites = [];
  page.on('request', request => {
    if (request.method() === 'POST') referenceWrites.push(new URL(request.url()).pathname);
  });
  const calls = await scheduledEvent(page, {
    start: { at: initial, macro: 'old',
      warnings: [{ at: 'every day at 18:55 in America/Chicago', macro: 'old' }] },
    end: { at: 'every day at 20:00 in America/Chicago', macro: 'alternate' },
  }, undefined, refs, {
    [macros]: nestedCreate('macro', $defs.commandMacro),
    [messages]: nestedCreate('message', $defs.message),
  });
  const dialog = page.getByRole('dialog', { name: 'evening-net' });
  const boundaries = dialog.getByRole('group', { name: /^(Start|End)$/ });
  await expect(boundaries.first()).toHaveAccessibleName('Start');
  const start = boundaries.first();
  const startTime = await customTime(start, 'Start time');
  await startTime.fill(intermediate);
  for (const title of ['Add macro', 'Add message']) {
    const opener = start.getByRole('button', { name: title, exact: true }).first();
    await opener.press('Enter');
    const nested = page.getByRole('dialog', { name: title, exact: true });
    await expect(nested.getByRole('button', { name: 'Save', exact: true })).toHaveCount(1);
    await expect(nested.getByRole('button', { name: /^(Close|Done|Create member|Discard draft)$/ })).toHaveCount(0);
    await nested.getByRole('textbox', { name: 'Name', exact: true }).fill('Discarded item');
    await nested.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
    await expect(nested).toHaveCount(0);
    await expect(opener).toBeFocused();
    await expect(startTime).toHaveValue(intermediate);
  }
  expect(referenceWrites).toHaveLength(0);
  expect(calls).toHaveLength(0);
  await startTime.fill(initial);
  await start.getByRole('combobox', { name: 'Start macro' }).selectOption({ label: 'alternate' });
  await start.getByRole('combobox', { name: 'Warning message' }).selectOption({ label: 'net-opening' });
  const endMacro = (await openEnd(dialog)).getByRole('combobox', { name: 'End macro', exact: true });
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await expect(endMacro).toHaveValue('item:alternate');
  await endMacro.selectOption({ label: 'Choose an option' });
  await expect(endMacro).toHaveValue('');
  await save.press('Enter');
  await expect(endMacro).toHaveAccessibleDescription('Provide a value for this field.');
  await dialog.getByRole('alert').getByRole('button', { name: 'End macro', exact: true }).press('Enter');
  await expect(endMacro).toBeFocused();
  expect(calls).toHaveLength(0);
  await endMacro.selectOption({ label: 'alternate' });
  await save.press('Enter');
  await expect.poll(() => calls[0]?.body).toEqual([
    { op: 'replace', path: '/start/macro', value: 'alternate' },
    { op: 'replace', path: '/start/warnings/0/macro', value: 'warning' },
  ]);
});

test('an event editor without macro creation rights can reuse an existing warning', async ({ page }) => {
  const macros = site + 'command/macros/';
  const messages = site + 'telemetry/messages/';
  const refs = {
    [macros]: { _links: { item: [link(macros + 'existing/'), link(macros + 'warning/')] } },
    [macros + 'existing/']: { key: 'existing', configuration: { actions: [{ action: 'pause' }] } },
    [macros + 'warning/']: { key: 'warning', configuration: { actions: [
      { action: 'message', message: '{ net-opening }', destination: 'local' },
    ] } },
    [messages]: { _links: { item: [link(messages + 'net-opening/'), link(messages + 'unassigned/')] } },
    [messages + 'net-opening/']: { key: 'net-opening', configuration: { content: 'The net is about to begin.' } },
    [messages + 'unassigned/']: { key: 'unassigned', configuration: { content: 'This message has no matching macro.' } },
  };
  const writes = [];
  page.on('request', request => {
    if (request.method() === 'POST') writes.push(new URL(request.url()).pathname);
  });
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'existing',
      warnings: [{ at: 'every day at 18:55 in America/Chicago', macro: 'existing' }] },
  }, undefined, refs, { [messages]: nestedCreate('message', $defs.message) });
  const dialog = eventDialog(page);
  const start = startBoundary(dialog);
  await expect(start.getByRole('button', { name: 'Add macro', exact: true })).toHaveCount(0);
  await expect(start.getByRole('button', { name: 'Add message', exact: true })).toHaveCount(0);
  const warning = start.getByRole('combobox', { name: 'Warning message', exact: true });
  await expect(warning.getByRole('option', { name: 'net-opening', exact: true })).toHaveCount(1);
  await expect(warning.getByRole('option', { name: 'unassigned', exact: true })).toHaveCount(0);
  await warning.selectOption({ label: 'net-opening' });
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'replace', path: '/start/warnings/0/macro', value: 'warning' },
  ] }]);
  expect(writes).toHaveLength(0);
});

test('an empty warning choice leaves the configured warning available for explicit removal', async ({ page }) => {
  const macros = site + 'command/macros/';
  const messages = site + 'telemetry/messages/';
  const creates = [];
  page.on('request', request => {
    if (request.method() === 'POST') creates.push(new URL(request.url()).pathname);
  });
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'begin',
      warnings: [{ at: 'every day at 18:55 in America/Chicago', macro: 'warning' }] },
  }, undefined, {
    [macros]: { _links: { item: [link(macros + 'begin/'), link(macros + 'warning/')] } },
    [macros + 'begin/']: { key: 'begin', configuration: { actions: [{ action: 'pause', timing: { duration_ms: 150 } }] } },
    [macros + 'warning/']: { key: 'warning', configuration: {
      actions: [{ action: 'message', message: '{ net-opening }', destination: 'local' }],
    } },
    [messages]: { _links: { item: [link(messages + 'net-opening/')] } },
    [messages + 'net-opening/']: { key: 'net-opening', configuration: { content: 'The net is about to begin.' } },
  }, { [macros]: nestedCreate('macro', $defs.commandMacro) });
  const dialog = eventDialog(page);
  const warnings = startBoundary(dialog).getByRole('group', { name: 'Warnings', exact: true });
  const message = warnings.getByRole('combobox', { name: 'Warning message', exact: true });
  await expect(message).toHaveValue('item:net-opening');
  await message.selectOption({ label: 'Choose an option' });
  await expect(message).toHaveValue('item:net-opening');
  expect(calls).toHaveLength(0);
  expect(creates).toHaveLength(0);

  await warnings.getByRole('button', { name: /Remove row/ }).press('Enter');
  await expect(message).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'remove', path: '/start/warnings/0' },
  ] }]);
  expect(creates).toHaveLength(0);
});

test('a denied warning macro write leaves the event draft and its prior warning intact', async ({ page }) => {
  const macros = site + 'command/macros/';
  const messages = site + 'telemetry/messages/';
  const refs = {
    [macros]: { _links: { item: [link(macros + 'existing/')] } },
    [macros + 'existing/']: { key: 'existing', configuration: { actions: [{ action: 'pause' }] } },
    [messages]: { _links: { item: [link(messages + 'notice/')] } },
    [messages + 'notice/']: { key: 'notice', configuration: { content: 'The net is about to begin.' } },
  };
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'existing',
      warnings: [{ at: 'every day at 18:55 in America/Chicago', macro: 'existing' }] },
  }, undefined, refs, { [macros]: nestedCreate('macro', $defs.commandMacro) });
  await page.route('**' + macros, route => route.request().method() === 'POST'
    ? route.fulfill({ status: 403, json: { error: 'forbidden' } }) : route.fallback());
  const dialog = eventDialog(page);
  const start = startBoundary(dialog);
  const startTime = start.getByLabel('Start time', { exact: true });
  await startTime.fill('19:05');
  const warning = start.getByRole('combobox', { name: 'Warning message', exact: true });
  await warning.selectOption({ label: 'notice' });
  await expect(start.getByRole('alert')).toHaveText('The event reference could not be updated.');
  await expect(warning.locator('option:checked')).toHaveText(/existing/);
  await expect(startTime).toHaveValue('19:05');
  expect(calls).toHaveLength(0);
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls[0]?.body).toEqual([
    { op: 'replace', path: '/start/at', value: 'every day at 19:05 in America/Chicago' },
  ]);
});

test('discarding an event cancels its pending warning selection and leaves the original warning', async ({ page }) => {
  const macros = site + 'command/macros/';
  const messages = site + 'telemetry/messages/';
  const existing = macros + 'existing/';
  const notice = messages + 'notice/';
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'existing',
      warnings: [{ at: 'every day at 18:55 in America/Chicago', macro: 'existing' }] },
  }, undefined, {
    [macros]: { _links: { item: [link(existing)] } },
    [existing]: { key: 'existing', configuration: { actions: [{ action: 'pause' }] } },
    [messages]: { _links: { item: [link(notice)] } },
    [notice]: { key: 'notice', configuration: { content: 'The net is about to begin.' } },
  }, { [macros]: nestedCreate('macro', $defs.commandMacro) });
  const arrived = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route('**' + macros, async route => {
    if (route.request().method() !== 'POST') return route.fallback();
    arrived.resolve(route.request());
    await release.promise;
    return route.abort();
  });
  const warning = eventDialog(page).getByRole('combobox', { name: 'Warning message', exact: true });

  try {
    await warning.selectOption({ label: 'notice' });
    const request = await arrived.promise;
    const canceled = page.waitForEvent('requestfailed', candidate => candidate === request);
    await expect(warning).toBeDisabled();
    await discardScheduledDraft(page, calls);
    await canceled;
  } finally {
    release.resolve();
  }

  await expect(warning).toBeEnabled();
  await expect(warning.locator('option:checked')).toHaveText(/existing/u);
  await expect(eventDialog(page).getByRole('alert')).toHaveCount(0);
  expect(calls).toHaveLength(0);
});

test('retrying a stale warning selection reuses the matching macro saved by another operator', async ({ page }) => {
  const macros = site + 'command/macros/';
  const messages = site + 'telemetry/messages/';
  const original = macros + 'existing/';
  const notice = messages + 'notice/';
  const concurrent = macros + 'warning-notice/';
  const action = { action: 'message', message: '{ notice }', destination: 'local' };
  const writes = [];
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'existing',
      warnings: [{ at: 'every day at 18:55 in America/Chicago', macro: 'existing' }] },
  }, undefined, {
    [macros]: { _links: { item: [link(original)] } },
    [original]: { key: 'existing', configuration: { actions: [{ action: 'pause' }] } },
    [messages]: { _links: { item: [link(notice)] } },
    [notice]: { key: 'notice', configuration: { content: 'The net is about to begin.' } },
  }, { [macros]: nestedCreate('macro', $defs.commandMacro) });
  await page.route('**' + concurrent, route => route.fulfill({
    json: { key: 'warning-notice', configuration: { actions: [action] } },
  }));
  await page.route('**' + macros, route => {
    const request = route.request();
    if (request.method() === 'POST') {
      writes.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
      return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    }
    if (writes.length) return route.fulfill({ headers: { ETag: '"macro-collection-updated"' },
      json: { _links: { item: [link(original), link(concurrent)] } } });
    return route.fallback();
  });

  const dialog = eventDialog(page);
  const start = startBoundary(dialog);
  const time = start.getByLabel('Start time', { exact: true });
  const warning = start.getByRole('combobox', { name: 'Warning message', exact: true });
  await time.fill('19:05');
  await warning.selectOption('current');
  await expect(warning.locator('option:checked')).toHaveText(/existing/u);
  expect(writes).toHaveLength(0);
  await warning.selectOption({ label: 'notice' });
  await expect(start.getByRole('alert')).toHaveText('The event reference could not be updated.');
  await expect(warning.locator('option:checked')).toHaveText(/existing/u);

  await warning.selectOption({ label: 'notice' });
  await expect(warning).toBeEnabled();
  await expect(start.getByRole('alert')).toHaveCount(0);
  await expect(time).toHaveValue('19:05');
  expect(calls).toHaveLength(0);
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'replace', path: '/start/at', value: 'every day at 19:05 in America/Chicago' },
    { op: 'replace', path: '/start/warnings/0/macro', value: 'warning-notice' },
  ] }]);
  expect(writes).toEqual([{ etag: '"nested-draft"',
    body: { key: 'warning-notice', configuration: { actions: [action] } } }]);
});

for (const existing of [false, true]) {
  test(existing ? 'event warning reuses the macro added since the editor opened'
    : 'event warning creates a separate macro when the proposed name is taken', async ({ page }) => {
    const macros = site + 'command/macros/';
    const messages = site + 'telemetry/messages/';
    const occupied = macros + 'warning-net-opening/';
    const message = messages + 'net-opening/';
    const warningKey = 'warning-net-opening-2';
    const warningUrl = macros + warningKey + '/';
    const action = { action: 'message', message: '{ net-opening }', destination: 'local' };
    const refs = {
      [macros]: { _links: { item: [link(occupied)] } },
      [occupied]: { key: 'warning-net-opening', configuration: { actions: [{ action: 'pause' }] } },
      [messages]: { _links: { item: [link(message)] } },
      [message]: { key: 'net-opening', configuration: { content: 'The net is about to begin.' } },
    };
    const eventWrites = await scheduledEvent(page, {
      start: { at: 'every day at 19:00 in America/Chicago', macro: 'old',
        warnings: [{ at: 'every day at 18:55 in America/Chicago', macro: 'old' }] },
    }, undefined, refs, {
      [macros]: nestedCreate('macro', $defs.commandMacro),
      [messages]: nestedCreate('message', $defs.message),
    });
    const macroWrites = [];
    await page.route('**' + warningUrl, route => route.fulfill({
      json: { key: warningKey, configuration: { actions: [action] } },
    }));
    await page.route('**' + macros, async route => {
      const request = route.request();
      if (request.method() === 'POST') {
        macroWrites.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
        return route.fulfill({ status: 202, json: { desired_revision: 'warning-macro',
          _links: { self: link(warningUrl) } } });
      }
      if (existing || macroWrites.length) {
        return route.fulfill({ headers: { ETag: '"macro-collection-updated"' },
          json: { _links: { item: [link(occupied), link(warningUrl)] } } });
      }
      await route.fallback();
    });

    const dialog = eventDialog(page);
    const warning = dialog.getByRole('combobox', { name: 'Warning message', exact: true });
    await warning.selectOption({ label: 'net-opening' });
    await expect(warning).toBeEnabled();
    await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
    await expect.poll(() => eventWrites[0]?.body).toEqual([
      { op: 'replace', path: '/start/warnings/0/macro', value: warningKey },
    ]);
    expect(macroWrites).toEqual(existing ? [] : [
      { etag: '"nested-draft"', body: { key: warningKey, configuration: { actions: [action] } } },
    ]);
  });
}

test('a warning message added in the event editor is linked through a new macro', async ({ page }) => {
  const macros = site + 'command/macros/';
  const messages = site + 'telemetry/messages/';
  const message = messages + 'fresh-warning/';
  const macro = macros + 'warning-fresh-warning/';
  const name = 'Net opening reminder';
  const content = 'The net is about to begin.';
  const action = { action: 'message', message: '{ fresh-warning }', destination: 'local' };
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'existing',
      warnings: [{ at: 'every day at 18:55 in America/Chicago', macro: 'existing' }] },
  }, undefined, {
    [macros]: { _links: { item: [] } },
    [messages]: { _links: { item: [] } },
  }, { [macros]: nestedCreate('macro', $defs.commandMacro), [messages]: nestedCreate('message', $defs.message) });
  const writes = [];
  for (const [collection, target, key, configuration] of [
    [messages, message, 'fresh-warning', { name, content }],
    [macros, macro, 'warning-fresh-warning', { actions: [action] }],
  ]) {
    let created = false;
    await page.route('**' + target, route => route.fulfill({ json: { key, configuration } }));
    await page.route('**' + collection, route => {
      const request = route.request();
      if (request.method() === 'POST') {
        writes.push({ collection, etag: request.headers()['if-match'], body: request.postDataJSON() });
        created = true;
        return route.fulfill({ status: 202, headers: { Location: target }, json: { desired_revision: key } });
      }
      return route.fulfill({ headers: { ETag: '"reference-roster"' },
        json: { _links: { item: created ? [link(target)] : [] } } });
    });
  }

  const event = eventDialog(page);
  const start = startBoundary(event);
  const time = await customTime(start, 'Start time');
  const editedTime = 'every day at 19:15 in America/Chicago';
  await time.fill(editedTime);
  await start.getByRole('button', { name: 'Add message', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add message', exact: true });
  await dialog.getByRole('textbox', { name: 'Message ID', exact: true }).fill('fresh-warning');
  await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill(name);
  await dialog.getByRole('textbox', { name: 'Message text', exact: true }).fill(content);
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  const warning = start.getByRole('combobox', { name: 'Warning message', exact: true });
  await expect(warning).toHaveValue('item:fresh-warning');
  await expect(time).toHaveValue(editedTime);
  expect(calls).toHaveLength(0);
  expect(writes).toEqual([
    { collection: messages, etag: '"nested-draft"', body: { key: 'fresh-warning', configuration: { name, content } } },
    { collection: macros, etag: '"reference-roster"',
      body: { key: 'warning-fresh-warning', configuration: { actions: [action] } } },
  ]);

  await event.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls[0]?.body).toEqual([
    { op: 'replace', path: '/start/at', value: editedTime },
    { op: 'replace', path: '/start/warnings/0/macro', value: 'warning-fresh-warning' },
  ]);
});

for (const readKey of [true, false]) {
  test(readKey ? 'a macro added in the event editor is selected without losing unsaved timing'
    : 'a missing key in a saved macro leaves the event draft available without replaying creation', async ({ page }) => {
    const macros = site + 'command/macros/';
    const messages = site + 'telemetry/messages/';
    const existing = macros + 'existing/';
    const created = macros + 'fresh-macro/';
    const calls = await scheduledEvent(page, {
      start: { at: 'every day at 19:00 in America/Chicago', macro: 'existing' },
    }, undefined, {
      [macros]: { _links: { item: [link(existing)] } },
      [messages]: { _links: { item: [] } },
      [existing]: { key: 'existing', configuration: { actions: [{ action: 'pause' }] } },
    }, { [macros]: nestedCreate('macro', $defs.commandMacro) });
    const macroWrites = [];
    await page.route('**' + macros, route => {
      const request = route.request();
      if (request.method() === 'POST') {
        macroWrites.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
        return route.fulfill({ status: 202, headers: { Location: created }, json: { desired_revision: 'macro-created' } });
      }
      if (!macroWrites.length) return route.fallback();
      return route.fulfill({ headers: { ETag: '"macro-saved"' },
        json: { _links: { item: [link(existing), link(created)] } } });
    });
    await page.route('**' + created, route => route.fulfill({
      json: { ...(readKey && { key: 'fresh-macro' }), configuration: { actions: [{ action: 'pause' }] } },
    }));

    const boundary = startBoundary(eventDialog(page));
    const editedTime = 'every day at 19:15 in America/Chicago';
    const time = await customTime(boundary, 'Start time');
    await time.fill(editedTime);
    await boundary.getByRole('button', { name: 'Add macro', exact: true }).press('Enter');
    const dialog = page.getByRole('dialog', { name: 'Add macro', exact: true });
    await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill('fresh-macro');
    await dialog.getByRole('button', { name: 'Add Action', exact: true }).click();
    await dialog.getByRole('combobox', { name: 'Action', exact: true }).selectOption('pause');
    await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
    await expect(dialog).toHaveCount(0);
    await expect(boundary.getByRole('combobox', { name: 'Start macro', exact: true }))
      .toHaveValue(readKey ? 'item:fresh-macro' : 'item:existing');
    if (!readKey) await expect(boundary.getByRole('alert')).toContainText('The event reference could not be updated.');
    await expect(time).toHaveValue(editedTime);
    expect(calls).toHaveLength(0);
    expect(macroWrites).toEqual([{ etag: '"nested-draft"',
      body: { key: 'fresh-macro', configuration: { actions: [{ action: 'pause' }] } } }]);

    await eventDialog(page).getByRole('button', { name: 'Save', exact: true }).press('Enter');
    await expect.poll(() => calls[0]?.body).toEqual([
      { op: 'replace', path: '/start/at', value: editedTime },
      ...(readKey ? [{ op: 'replace', path: '/start/macro', value: 'fresh-macro' }] : []),
    ]);
  });
}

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
  const group = await openEnd(page);
  const remove = group.getByRole('button', { name: 'Remove local end', exact: true });
  const endTime = group.getByLabel('End time', { exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const minutes = group.getByRole('spinbutton', { name: 'Politeness minutes', exact: true });
  await minutes.fill('-1');
  await remove.press('Enter');
  await expect(group).toBeFocused();
  await expect(minutes).toHaveValue('');
  await expect(endTime).toHaveValue('');
  await expect(endTime).toHaveJSProperty('required', false);
  await discardScheduledDraft(page, calls);
  await openEnd(page);
  const custom = await customTime(group, 'End time');
  await expect(custom).toHaveValue(end.at);
  await expect(minutes).toHaveValue('5');
  await remove.press('Enter');

  const recovery = page.getByRole('checkbox', { name: 'Restart recovery', exact: true });
  await recovery.check();
  await save.press('Enter');
  await expect(page.getByRole('alert').getByRole('button', { name: 'End time', exact: true })).toBeVisible();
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
  await openEnd(page);
  await expect(remove).toHaveCount(0);
  await expect(endTime).toHaveValue('');
  const actualStart = await customTime(startBoundary(page), 'Start time');
  const warnings = startBoundary(page).getByRole('group', { name: 'Warnings', exact: true });
  const actualWarning = await customTime(warnings, 'Start warning time');
  await expect(actualStart).toHaveValue(start.at);
  await expect(actualWarning).toHaveValue(start.warnings[0].at);
  await expect(page.getByRole('spinbutton', { name: 'Sequence number', exact: true })).toHaveValue('3');
});

test('the controller-start trigger changes only the start occurrence', async ({ page }) => {
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'notice' },
  });
  const start = startBoundary(page);
  const end = await openEnd(page);
  const endTime = end.getByLabel('End time', { exact: true });

  await expect(endTime).toHaveJSProperty('required', false);
  await end.getByRole('textbox', { name: 'End macro', exact: true }).fill('notice');
  await expect(endTime).toHaveJSProperty('required', true);
  await expect(enabledStartup(start)).toHaveCount(0);
  await discardScheduledDraft(page, calls);

  await frequency(start).selectOption({ label: 'When the controller starts' });
  await expect(frequency(start)).toHaveValue('controller_start');
  await expect(boundaryToggle(page, 'End')).toHaveCount(0);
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
  }, undefined, savedGroups);
  const recovery = page.getByRole('checkbox', { name: 'Restart recovery', exact: true });
  const group = page.getByRole('group', { name: 'Replace permanent', exact: true })
    .getByRole('checkbox', { name: 'Evening links', exact: true });
  const start = startBoundary(page);
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const end = endBoundary(page);
  const time = end.getByLabel('End time', { exact: true });
  const macro = end.getByRole('textbox', { name: 'End macro', exact: true });

  await expect(boundaryToggle(page, 'End').locator('..')).toHaveJSProperty('open', false);
  await recovery.check();
  await save.press('Enter');
  const alert = page.getByRole('alert');
  await alert.getByRole('button', { name: 'End time', exact: true }).press('Enter');
  await expect(time).toBeFocused();
  await expect(alert.getByRole('button', { name: 'End macro', exact: true })).toBeVisible();
  await expect(enabledStartup(start)).toHaveCount(0);
  expect(calls).toHaveLength(0);
  await recovery.uncheck();
  await expect(time).toHaveJSProperty('required', false);
  await expect(macro).toHaveJSProperty('required', false);
  await expect(enabledStartup(start)).toHaveCount(1);

  await group.check();
  await save.press('Enter');
  await alert.getByRole('button', { name: 'End macro', exact: true }).press('Enter');
  await expect(macro).toBeFocused();
  await expect(time).toHaveJSProperty('required', true);
  await expect(enabledStartup(start)).toHaveCount(0);
  expect(calls).toHaveLength(0);
  await discardScheduledDraft(page, calls);
  await expect(group).not.toBeChecked();
  await frequency(start).selectOption({ label: 'When the controller starts' });
  await group.check();
  await save.press('Enter');
  await alert.getByRole('button', { name: 'Start time', exact: true }).press('Enter');
  await expect(frequency(start)).toBeFocused();
  expect(calls).toHaveLength(0);
  await discardScheduledDraft(page, calls);
  await frequency(start).selectOption({ label: 'When the controller starts' });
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
      eventWarning: $defs.eventWarning, hronExpression: $defs.hronExpression,
      replacementGroupKeys: $defs.replacementGroupKeys } };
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
  const section = await openConfigurationTask(page, 'Station', 'Scheduled Events');
  await section.getByRole('button', { name: 'Add scheduled event', exact: true }).click();
  const editor = page.getByRole('dialog', { name: 'Add scheduled event', exact: true });
  const draft = editor.getByRole('group', { name: 'Settings', exact: true });
  await expect(draft.getByRole('button', { name: /Override/ })).toHaveCount(0);
  await expect(draft.getByRole('textbox', { name: 'Name', exact: true })).toHaveJSProperty('required', true);
  const end = await openEnd(draft);
  await frequency(end).selectOption({ label: 'Monthly' });
  await expect(end.getByRole('spinbutton', { name: 'Day of the month', exact: true })).toHaveJSProperty('required', false);
  await frequency(end).selectOption({ label: 'Once' });
  await expect(end.getByLabel('Date', { exact: true })).toHaveJSProperty('required', false);
  await frequency(end).selectOption({ label: 'Selected weekdays' });
  await expect(end.getByRole('group', { name: 'Days of the week', exact: true })).toBeVisible();
  await expect(end.getByText('Select at least one day.', { exact: true })).toHaveCount(0);
  expect(calls).toHaveLength(0);

  const endTime = await customTime(end, 'End time');
  const endMacro = end.getByRole('textbox', { name: 'End macro', exact: true });
  await expect(endTime).toHaveValue('');
  await expect(endTime).toHaveJSProperty('required', false);
  await expect(endMacro).toHaveJSProperty('required', false);
  await draft.getByRole('textbox', { name: 'Name', exact: true }).fill('evening-net');
  const at = 'every day at 19:00 in America/Chicago';
  await (await customTime(startBoundary(draft), 'Start time')).fill(at);
  await draft.getByRole('textbox', { name: 'Start macro', exact: true }).fill('notice');

  await endTime.fill('every day at 20:00 in America/Chicago');
  await expect(endMacro).toHaveJSProperty('required', true);
  await endMacro.fill('close-net');
  await endTime.clear();
  await expect(endTime).toHaveValue('');
  await expect(endMacro).toHaveValue('close-net');
  await expect(endTime).toHaveJSProperty('required', true);
  await draft.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await editor.getByRole('alert').getByRole('button', { name: 'End time', exact: true }).press('Enter');
  await expect(endTime).toBeFocused();
  expect(calls).toHaveLength(0);
  await endMacro.clear();
  await expect(endTime).toHaveJSProperty('required', false);
  await expect(endMacro).toHaveJSProperty('required', false);
  expect(calls).toHaveLength(0);
  await draft.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => calls).toEqual([{ key: 'evening-net', start: { at, macro: 'notice' } }]);
});

test('adding an end time requires its end macro before a scheduled event can be saved', async ({ page }) => {
  const calls = await scheduledEvent(page, {
    start: { at: 'every day at 19:00 in America/Chicago', macro: 'notice' },
  });
  const end = await openEnd(page);
  const endTime = await customTime(end, 'End time');
  const endMacro = end.getByRole('textbox', { name: 'End macro', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect(endMacro).toHaveJSProperty('required', false);

  const at = 'every day at 20:00 in America/Chicago';
  await endTime.fill(at);
  await save.click();
  const macroError = page.getByRole('alert').getByRole('button', { name: 'End macro', exact: true });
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

for (const schemaStyle of ['inline', 'linked']) test(`an inherited event posts only the changed boundary with the ${schemaStyle} schema`, async ({ page }) => {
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
  const createSchema = api + 'schemas/event-collection-create/';
  const openapi = api + 'openapi.json';
  const media = 'application/hal+json';
  const event = { ...$defs.event, title: 'event', $defs: { eventStartBoundary: $defs.eventStartBoundary,
    eventBoundary: $defs.eventBoundary, eventWarning: $defs.eventWarning, hronExpression: $defs.hronExpression,
      replacementGroupKeys: $defs.replacementGroupKeys } };
  const create = { ...event, title: 'event-collection-create',
    properties: { ...event.properties, key: { type: 'string' } }, required: ['key'] };
  const { $defs: definitions, ...createProfile } = create;
  const linkedCreate = { title: create.title, $ref: '#/$defs/createEvent',
    $defs: { ...definitions, createEvent: createProfile } };
  const writes = [];
  let created = false;
  const revision = () => created ? 'schedule-2' : 'schedule-1';

  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + 'configuration/ports/'), describedby: link(openapi) } },
    [owner]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' }, _links: { 'rpt:events': link(collection) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:events': link(events) } },
    [profile]: { profile: 'event', _links: { describedby: link(schema) } },
    [schema]: event,
    [createSchema]: linkedCreate,
    [openapi]: { servers: [{ url: api }], paths: {
      '/configuration/ports/{port}/schedule/events/': {
        get: {}, post: { parameters: [{ name: 'If-Match', in: 'header', required: true, schema: { type: 'string' } }],
          requestBody: { content: { [media]: { schema: schemaStyle === 'inline' ? create : { $ref: createSchema } } } } },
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
  const panel = await openConfigurationTask(page, 'Station', 'Scheduled Events');
  const table = panel.getByRole('table', { name: 'Scheduled Events', exact: true });
  const row = table.getByRole('row', { name: /evening-net/ });
  await expect(row).toContainText(at);
  await chooseAccountAction(page, key, 'Edit', table);
  const editor = page.getByRole('dialog', { name: key, exact: true });
  const startTime = await customTime(startBoundary(editor), 'Start time');
  const macro = editor.getByRole('textbox', { name: 'Start macro', exact: true });
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  await expect(startTime).toHaveValue(at);
  await expect(macro).toHaveValue('notice');
  await expect(save).toBeDisabled();
  await startTime.fill(changed);
  await expect(save).toBeEnabled();
  expect(writes).toEqual([]);
  await save.press('Enter');
  await expect.poll(() => writes).toEqual([{ path: collection, method: 'POST', contentType: media,
    etag: '"events-1"', body: { key, start: { at: changed } } }]);
  await expect(row).toHaveCount(1);
  await expect(row).toContainText(changed);
  await chooseAccountAction(page, key, 'Edit', table);
  await customTime(startBoundary(editor), 'Start time');
  await expect(startTime).toHaveValue(changed);
  await expect(macro).toHaveValue('notice');
  expect(new URL(page.url()).searchParams.get('port')).toBe(port);
});
