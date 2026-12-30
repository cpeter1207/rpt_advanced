import { expect, test } from './runner.js';
import { chooseAccountAction, installFixture, openConfigurationTask } from './fixture.js';

test('message parts retain the remaining rows after a removal and a failed roster refresh', async ({ page }) => {
  const api = '/api/v1';
  const site = api + '/configuration/site/';
  const collection = site + 'telemetry/messages/';
  const projection = collection.replace('/configuration/', '/effective/');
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
  let allowMessageEdit = false;
  const meta = () => ({ configuration_revision: 'messages-' + revision });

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
  await page.route('**' + projection + '**', route => {
    const path = new URL(route.request().url()).pathname;
    if (path === projection) return route.fulfill({ json: { meta: meta(), _links: {
      self: link(projection), item: [...messages.keys()].map(target => link(target.replace('/configuration/', '/effective/'))),
    } } });
    const current = messages.get(path.replace('/effective/', '/configuration/'));
    if (!current) return route.fulfill({ status: 404, json: {} });
    const effective = revision === 1 ? { content: 'Effective opening message' } : current.configuration;
    return route.fulfill({ json: { key: current.key, effective, meta: meta() } });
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
          meta: meta(), _links: { self: link(collection), item: listed.map(link), 'rpt:effective': link(projection) },
        } });
      }
      if (path === retired) retiredReads++;
      const current = messages.get(path);
      if (!current) return route.fulfill({ status: 404, json: { error: 'not_found' } });
      if (path === opening) openingReads.push(current.etag);
      return route.fulfill({ headers: { ETag: current.etag }, json: {
        key: current.key, configuration: current.configuration, meta: meta(),
        _links: { self: link(path), profile: link(profile), 'rpt:effective': link(path.replace('/configuration/', '/effective/')) },
      } });
    }
    const body = request.postDataJSON();
    writes.push({ method, path, etag, body });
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
      if (!allowMessageEdit) return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
      const current = messages.get(opening);
      messages.set(opening, { ...current, etag: '"opening-3"', configuration: { content: body[0].value } });
      revision++;
      return route.fulfill({ status: 202, json: receipt(opening) });
    }
    return route.fulfill({ status: 405, json: { error: 'method_not_allowed' } });
  });

  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Station', 'Message Parts');
  const table = panel.getByRole('table', { name: 'Message Parts', exact: true });
  const first = table.getByRole('row', { name: /net-opening/ });
  const second = table.getByRole('row', { name: /net-closing/ });
  await expect(first).toContainText('Effective opening message');
  const addPart = panel.getByRole('button', { name: 'Add Message Part', exact: true });
  expect.soft(await addPart.evaluate(button => Boolean(button.compareDocumentPosition(
    button.closest('section').querySelector('table'),
  ) & Node.DOCUMENT_POSITION_FOLLOWING))).toBe(true);
  await addPart.press('Enter');
  const createModal = page.getByRole('dialog', { name: 'Add Message Part', exact: true });
  const messageId = createModal.getByRole('textbox', { name: 'Message ID', exact: true });
  await expect(messageId).toBeEditable();
  await messageId.fill('net-closing');
  await createModal.getByRole('textbox', { name: 'Message text', exact: true }).fill('Closing message');
  await createModal.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(second).toContainText('Closing message');
  await expect(first).toContainText('Concurrent opening message');
  await expect(table.getByRole('rowheader')).toHaveText(['net-closing', 'net-opening']);
  expect(retiredReads).toBe(1);

  await chooseAccountAction(page, 'net-closing', 'Remove', table);
  const removeModal = page.getByRole('dialog', { name: /Remove.*net-closing/ });
  await removeModal.getByRole('button', { name: 'Confirm resource removal', exact: true }).press('Enter');
  try {
    await removalRead.promise;
    await expect(second).toHaveCount(0);
    await expect(first).toContainText('Concurrent opening message');
  } finally {
    releaseRemovalRead.resolve();
  }

  await expect(panel.getByRole('alert').getByText('The controller request failed.', { exact: true })).toBeVisible();
  await expect(second).toHaveCount(0);
  await expect(first).toContainText('Concurrent opening message');
  await expect(page.getByText(/Desired revision.*messages-3.*was saved/)).toHaveCount(1);
  await chooseAccountAction(page, 'net-opening', 'Edit', table);
  const editModal = page.getByRole('dialog', { name: 'net-opening', exact: true });
  const existingName = editModal.getByRole('textbox', { name: 'Name', exact: true });
  await expect(existingName).toHaveValue('net-opening');
  await expect(existingName).not.toBeEditable();
  const field = editModal.getByRole('textbox', { name: 'Message text', exact: true });
  await expect(field).toHaveValue('Concurrent opening message');
  expect(openingReads).toContain('"opening-2"');
  await field.fill('Unsaved opening draft');
  await editModal.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(editModal.getByRole('alert').getByText('The configuration changed after you opened this draft.',
    { exact: true })).toBeVisible();
  await expect(field).toHaveValue('Unsaved opening draft');
  expect(writes.map(({ method, path, etag }) => [method, path, etag])).toEqual([
    ['POST', collection, '"messages-1"'], ['DELETE', closing, '"closing-1"'], ['PATCH', opening, '"opening-2"'],
  ]);
  allowMessageEdit = true;
  await editModal.getByRole('button', { name: 'Review draft against current values', exact: true }).click();
  await editModal.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(first).toContainText('Unsaved opening draft');
  expect(writes.at(-1)).toMatchObject({ method: 'PATCH', path: opening, etag: '"opening-2"' });
});
