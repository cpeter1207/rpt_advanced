import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask } from './fixture.js';

test('creating and removing a sibling keeps the original message draft when the roster refresh fails', async ({ page }) => {
  const api = '/api/v1';
  const site = api + '/configuration/site/';
  const collection = site + 'telemetry/messages/';
  const opening = collection + '1b3b26be-300f-4de9-895e-bae6b70300f5/';
  const closing = collection + '7e7c931a-8af5-496f-8447-116859a79007/';
  const retired = collection + '11c55eac-5093-4360-9afd-2db3efab4436/';
  const openapi = api + '/openapi.json';
  const profile = api + '/profiles/message/';
  const schema = api + '/schemas/message/';
  const changes = api + '/changes/';
  const link = href => ({ href });
  const configuration = { type: 'object', properties: { content: { type: 'string' } }, required: ['content'] };
  const document = { type: 'object', properties: { configuration }, required: ['configuration'] };
  const create = { ...document, title: 'message-collection-create',
    properties: { ...document.properties, key: { type: 'string', minLength: 1 } }, required: ['key', 'configuration'] };
  const writes = [];
  const openingReads = [];
  let retiredReads = 0;
  const removalRead = Promise.withResolvers();
  const releaseRemovalRead = Promise.withResolvers();
  const original = { key: 'net-opening', configuration: { content: 'Original opening message' }, etag: '"opening-1"' };
  const messages = new Map([[opening, { ...original }]]);
  let revision = 1;

  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Hilltop station' }, _links: { 'rpt:messages': link(collection) } },
    [profile]: { profile: 'message', _links: { describedby: link(schema) } },
    [schema]: document,
    [openapi]: { servers: [{ url: api }], paths: {
      '/configuration/site/telemetry/messages/': { get: {}, post: { requestBody: {
        content: { 'application/hal+json': { schema: create } },
      } } },
      '/configuration/site/telemetry/messages/{member}/': { get: {}, delete: {}, patch: { requestBody: {
        content: { 'application/json-patch+json': { schema: { type: 'array' } } },
      } } },
    } },
  } });
  await page.route('**' + changes, route => {
    const current = 'messages-' + revision;
    return route.fulfill({ json: { status: { active_revision: current, desired_revision: current, storage: 'ready' } } });
  });
  await page.route('**' + collection + '**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    const method = request.method();
    const etag = request.headers()['if-match'];
    if (method === 'GET') {
      if (path === collection) {
        if (revision === 3) {
          removalRead.resolve();
          await releaseRemovalRead.promise;
          return route.fulfill({ status: 503, json: { error: 'unavailable' } });
        }
        const listed = [...messages.keys()];
        // This member is removed by another operator between collection and member reads.
        if (revision === 2) listed.push(retired);
        return route.fulfill({ headers: { ETag: '"messages-' + revision + '"' }, json: {
          _links: { self: link(collection), item: listed.map(link) },
        } });
      }
      if (path === retired) retiredReads++;
      const current = messages.get(path);
      if (!current) return route.fulfill({ status: 404, json: { error: 'not_found' } });
      if (path === opening) openingReads.push(current.etag);
      return route.fulfill({ headers: { ETag: current.etag }, json: {
        key: current.key, configuration: current.configuration,
        _links: { self: link(path), profile: link(profile) },
      } });
    }
    writes.push({ method, path, etag, body: request.postDataJSON() });
    const receipt = (self) => ({ desired_revision: 'messages-' + revision, _links: {
      self: link(self), up: link(collection), 'rpt:changes': link(changes),
    } });
    if (method === 'POST' && path === collection) {
      const created = request.postDataJSON();
      messages.set(closing, { ...created, etag: '"closing-1"' });
      messages.set(opening, { ...original, configuration: { content: 'Concurrent opening message' }, etag: '"opening-2"' });
      revision++;
      return route.fulfill({ status: 201, headers: { Location: closing }, json: receipt(closing) });
    }
    if (method === 'DELETE' && path === closing) {
      messages.delete(closing);
      revision++;
      return route.fulfill({ status: 202, json: receipt(collection) });
    }
    if (method === 'PATCH' && path === opening) {
      return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    }
    return route.fulfill({ status: 405, json: { error: 'method_not_allowed' } });
  });

  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Messages & Automation', 'Messages');
  const field = panel.getByRole('textbox', { name: 'Content', exact: true });
  const roster = panel.getByRole('combobox', { name: 'Select a member' });
  await expect(field).toHaveValue('Original opening message');
  await field.fill('Unsaved opening draft');
  await panel.getByRole('button', { name: 'Add message', exact: true }).click();
  await panel.getByRole('textbox', { name: 'Key', exact: true }).fill('net-closing');
  await field.fill('Closing message');
  await panel.getByRole('button', { name: 'Review draft', exact: true }).click();
  await panel.getByRole('button', { name: 'Create member', exact: true }).click();

  await expect(roster.getByRole('option', { name: 'net-closing' })).toBeAttached();
  await expect(roster.getByRole('option')).toHaveCount(2);
  await expect(panel.getByRole('alert')).toHaveCount(0);
  expect(retiredReads).toBe(1);
  await expect(field).toHaveValue('Unsaved opening draft');
  await roster.selectOption({ label: 'net-closing' });
  await expect(field).toHaveValue('Closing message');
  await panel.getByRole('button', { name: 'Remove resource', exact: true }).click();
  await panel.getByRole('button', { name: 'Confirm resource removal', exact: true }).click();

  try {
    await removalRead.promise;
    await expect(roster.getByRole('option', { name: 'net-closing' })).toHaveCount(0);
    await expect(field).toHaveValue('Unsaved opening draft');
  } finally {
    releaseRemovalRead.resolve();
  }
  const failed = panel.getByRole('alert').getByText('The controller request failed.', { exact: true });
  await expect(failed).toBeVisible();
  await expect(roster.getByRole('option', { name: 'net-closing' })).toHaveCount(0);
  await expect(field).toHaveValue('Unsaved opening draft');
  await expect(page.getByText(/Desired revision.*messages-3.*was saved/)).toHaveCount(1);
  await expect(page.getByText(/Desired revision.*was saved/)).toHaveCount(1);
  expect(openingReads).toContain('"opening-2"');
  await panel.getByRole('button', { name: 'Review draft', exact: true }).click();
  await panel.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect(panel.getByRole('alert').getByText('The configuration changed after you opened this draft.',
    { exact: true })).toBeVisible();
  await expect(field).toHaveValue('Unsaved opening draft');
  expect(writes.map(({ method, path, etag }) => [method, path, etag])).toEqual([
    ['POST', collection, '"messages-1"'], ['DELETE', closing, '"closing-1"'], ['PATCH', opening, '"opening-1"'],
  ]);
});
