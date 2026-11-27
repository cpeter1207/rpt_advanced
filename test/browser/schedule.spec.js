import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1/';
const site = api + 'configuration/site/';
const events = site + 'schedule/events/';
const id = 'd7356f32-0596-4a3d-b5b1-9e3274611f01';
const eventPath = events + id + '/';
const link = href => ({ href });

async function scheduledEvent(page, authored) {
  const profile = api + 'profiles/event/';
  const schema = api + 'schemas/event/';
  const effective = api + 'effective/site/schedule/events/' + id + '/';
  const openapi = api + 'openapi.json';
  const calls = [];
  await installFixture(page, { resources: {
    [api]: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: {
      'rpt:sections': [link(events)], 'rpt:events': link(events),
    } },
    [events]: { configuration: { members: [id] }, _links: { item: [link(eventPath)] } },
    [profile]: { profile: 'event', _links: { describedby: link(schema) } },
    [schema]: { ...$defs.event, $defs: { eventStartBoundary: $defs.eventStartBoundary,
      eventBoundary: $defs.eventBoundary, eventWarning: $defs.eventWarning, hronExpression: $defs.hronExpression } },
    [effective]: { id, key: 'evening-net', ...authored },
    [openapi]: { servers: [{ url: api }], paths: { '/configuration/site/schedule/events/{member}/': { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  await page.route('**' + eventPath, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      calls.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
      return route.fulfill({ status: 202, json: { desired_revision: 'next' } });
    }
    return route.fulfill({ headers: { ETag: '"event-draft"' }, json: {
      id, key: 'evening-net', ...authored, _links: { profile: link(profile), self: link(eventPath), 'rpt:effective': link(effective) },
    } });
  });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Messages & Automation', 'Events');
  await expect(page.getByRole('heading', { name: 'evening-net', exact: true })).toBeVisible();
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
  const review = page.getByRole('button', { name: 'Review draft' });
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
  await review.click();
  const alert = page.getByRole('alert');
  await expect(alert.getByRole('link', { name: 'Start time' })).toBeVisible();
  await startTime.fill('controller_start');
  await review.click();
  await expect(alert.getByRole('link', { name: 'Start time' })).toBeVisible();
  await startTime.fill(startEdit);
  await expect(endTime).toHaveValue('every day at 20:00 in America/New_York');
  await endTime.fill('controller_start');
  await warningTime.fill('controller_start');
  await review.click();
  await expect(alert.getByRole('link', { name: 'End time', exact: true })).toBeVisible();
  await alert.getByRole('link', { name: 'Start warning time', exact: true }).click();
  await expect(warningTime).toBeFocused();
  await expect(warningTime).toHaveAttribute('aria-invalid', 'true');
  expect(calls).toHaveLength(0);

  await endTime.fill(endEdit);
  await warningTime.fill(warningEdit);
  await review.click();
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'replace', path: '/end/at', value: endEdit },
    { op: 'replace', path: '/start/at', value: startEdit },
    { op: 'replace', path: '/start/warnings/0/at', value: warningEdit },
  ] }]);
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
  await page.getByRole('button', { name: 'Review draft' }).click();
  await page.getByRole('button', { name: 'Save changes' }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"event-draft"', body: [
    { op: 'replace', path: '/start/at', value: 'controller_start' },
  ] }]);
});
