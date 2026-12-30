import { expect, test } from './runner.js';
import { installFixture, openNavigationPage, port } from './fixture.js';

const prefix = '/api/v1';
const site = prefix + '/configuration/site/';
const portPath = prefix + '/configuration/ports/' + port + '/';
const profile = prefix + '/profiles/mailbox/';
const schemaUrl = prefix + '/schemas/mailbox/';
const createUrl = prefix + '/schemas/mailbox-collection-create/';
const openapi = prefix + '/openapi.json';
const memberId = '9edefb01-60d9-42bc-9bcd-fdcd31dad2c1';
const link = href => ({ href });
const configuration = { type: 'object', properties: {
  first_name: { type: 'string', minLength: 1 },
  callsign: { type: 'string', pattern: '^[A-Za-z0-9/-]{1,16}$' },
  pin: { type: 'string', writeOnly: true, minLength: 4, maxLength: 32, pattern: '^[0-9]{4,32}$' },
}, required: ['first_name', 'callsign'] };
const schema = { title: 'mailbox', type: 'object', properties: { configuration }, required: ['configuration'] };
const create = { ...schema, title: 'mailbox-collection-create', properties: {
  ...schema.properties, key: { type: 'string', pattern: '^[0-9]+$' },
}, required: ['key', 'configuration'] };
const conditioned = { parameters: [{ name: 'If-Match', in: 'header', required: true }] };
const memberMetadata = { first_name: 'Pat', callsign: 'N0CALL' };

async function installMailboxes(page, scope = 'site', creationSchema = create) {
  const list = (scope === 'site' ? site : portPath) + 'mailboxes/';
  const url = list + memberId + '/';
  const address = scope === 'site' ? '/configuration/site/mailboxes/' : '/configuration/ports/{port}/mailboxes/';
  let revision = 1;
  let changed = memberMetadata;
  const writes = [];
  await installFixture(page, { resources: {
    [prefix + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(prefix + '/configuration/ports/'), describedby: link(openapi) } },
    [site]: { configuration: { name: 'River County Radio' }, _links: { 'rpt:mailboxes': link(site + 'mailboxes/') } },
    [portPath]: { id: port, key: 'vhf', configuration: { name: '2 m repeater' },
      _links: { 'rpt:mailboxes': link(portPath + 'mailboxes/') } },
    [profile]: { profile: 'mailbox', _links: { describedby: link(schemaUrl) } },
    [schemaUrl]: schema,
    [createUrl]: creationSchema,
    [openapi]: { servers: [{ url: prefix }], paths: {
      [address]: { get: {}, post: { ...conditioned, requestBody: {
        content: { 'application/hal+json': { schema: { $ref: createUrl } } },
      } } },
      [address + '{member}/']: { get: {}, delete: conditioned, patch: { ...conditioned, requestBody: {
        content: { 'application/json-patch+json': { schema: { type: 'array' } } },
      } } },
    } },
  } });
  await page.route('**' + list, route => {
    if (route.request().method() === 'POST') {
      writes.push({ method: 'POST', body: route.request().postDataJSON() });
      return route.fulfill({ status: 201, json: { desired_revision: 'mailbox-' + ++revision } });
    }
    return route.fulfill({ headers: { ETag: '"mailbox-list-' + revision + '"' },
      json: { _links: { self: link(list), item: changed ? [link(url)] : [] } } });
  });
  await page.route('**' + url, route => {
    const method = route.request().method();
    if (method !== 'GET') {
      const body = route.request().postDataJSON();
      writes.push({ method, body });
      if (method === 'DELETE') changed = null;
      for (const { path, value } of Array.isArray(body) ? body : []) {
        if (path === '/configuration/first_name') changed = { ...changed, first_name: value };
      }
      return route.fulfill({ status: 202, json: { desired_revision: 'mailbox-' + ++revision } });
    }
    return route.fulfill({ headers: { ETag: '"mailbox-' + revision + '"' }, json: {
      id: memberId, key: '8421', configuration: changed, meta: { credentials: { pin_configured: true } },
      _links: { self: link(url), profile: link(profile), 'rpt:credentials': link(url + 'credentials/') },
    } });
  });
  return writes;
}

test('site Station uses a mailbox table and a validated write-only password field when adding', async ({ page }) => {
  const writes = await installMailboxes(page);
  await page.goto('/');
  const panel = await openNavigationPage(page, 'Station', 'Mailboxes');
  const table = panel.getByRole('table', { name: 'Mailboxes', exact: true });
  const row = table.getByRole('row', { name: /8421.*N0CALL.*Pat/ });
  await expect(row).toBeVisible();
  await expect(panel.getByText(memberId)).toHaveCount(0);
  const add = panel.getByRole('button', { name: 'Add mailbox', exact: true });
  await add.press('Enter');
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('Mailbox number', { exact: true }).fill('0512');
  await dialog.getByLabel('Callsign', { exact: true }).fill('N0NEW');
  await dialog.getByLabel('First name', { exact: true }).fill('Alex');
  const pin = dialog.getByLabel('PIN', { exact: true });
  await expect(pin).toHaveAttribute('type', 'password');
  await expect(pin).toHaveValue('');
  await expect(dialog.getByText(/PIN hash/)).toHaveCount(0);
  await pin.fill('12A4');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(dialog.getByRole('alert')).toBeVisible();
  expect(writes).toHaveLength(0);
  await pin.fill('0042');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => writes).toEqual([{ method: 'POST', body: {
    key: '0512', configuration: { first_name: 'Alex', callsign: 'N0NEW', pin: '0042' },
  } }]);
});

test('a legacy hash-only mailbox profile explains why a new mailbox cannot be saved', async ({ page }) => {
  const { pin: _pin, ...identity } = configuration.properties;
  // Controller d380b718 accepts a stored PHC hash but does not have a PIN authoring field.
  const pin_hash = { type: 'string', maxLength: 256, pattern: '^\\$argon2id\\$v=19\\$', writeOnly: true };
  const legacy = { ...create, properties: { ...create.properties,
    configuration: { ...configuration, properties: { ...identity, pin_hash } },
  } };
  const writes = await installMailboxes(page, 'site', legacy);
  await page.goto('/');
  const panel = await openNavigationPage(page, 'Station', 'Mailboxes');
  const add = panel.getByRole('button', { name: 'Add mailbox', exact: true });
  await add.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add mailbox', exact: true });
  await expect(dialog.getByRole('alert')).toHaveText('This controller cannot set a mailbox PIN from the console.');
  await expect(dialog.locator('input[type=password]')).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(add).toBeFocused();
  await expect(panel.getByRole('rowheader', { name: '8421', exact: true })).toBeVisible();
  expect(writes).toHaveLength(0);
});

test('port Station can edit and remove a mailbox while dummy, blank, and changed PINs stay distinct', async ({ page }) => {
  const writes = await installMailboxes(page, 'port');
  await page.goto('/?view=configuration&task=mailboxes&port=' + port);
  const table = page.getByRole('table', { name: 'Mailboxes', exact: true });
  const actions = table.getByRole('button', { name: /Actions for .*8421/ });
  const edit = async () => {
    await actions.press('Enter');
    await page.getByRole('menuitem', { name: 'Edit', exact: true }).press('Enter');
    return page.getByRole('dialog');
  };
  const dialog = await edit();
  const pin = dialog.getByLabel('PIN', { exact: true });
  await expect(pin).toHaveValue('\u2022'.repeat(8));
  await expect(dialog.getByText(/PIN hash/)).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  await pin.fill('');
  await dialog.getByLabel('First name', { exact: true }).fill('Patricia');
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await save.press('Enter');
  await expect.poll(() => writes).toEqual([{ method: 'PATCH', body: [
    { op: 'replace', path: '/configuration/first_name', value: 'Patricia' },
  ] }]);
  await expect(pin).toHaveValue('••••••••');
  await pin.fill('0097');
  await save.press('Enter');
  await expect.poll(() => writes.at(-1)).toEqual({ method: 'PATCH', body: [
    { op: 'replace', path: '/configuration/pin', value: '0097' },
  ] });
  await expect(pin).toHaveValue('••••••••');
  const discard = dialog.getByRole('button', { name: 'Discard', exact: true });
  await expect(discard).toBeEnabled();
  await discard.press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(actions).toBeFocused();
  await actions.press('Enter');
  await page.getByRole('menuitem', { name: 'Remove', exact: true }).press('Enter');
  await page.getByRole('dialog').getByRole('button', { name: 'Confirm resource removal', exact: true }).press('Enter');
  await expect.poll(() => writes.at(-1).method).toBe('DELETE');
  await expect(table.getByRole('rowheader', { name: '8421' })).toHaveCount(0);
});

test('mailbox creation enforces callsign length and preserves a pattern-only PIN', async ({ page }) => {
  const writes = await installMailboxes(page);
  const advertised = structuredClone(create);
  const fields = advertised.properties.configuration;
  fields.properties.pin = { type: 'string', writeOnly: true, pattern: '^[0-9]{4,32}$' };
  fields.properties.callsign.minLength = 3;
  fields.required.push('pin');
  await page.route('**' + createUrl, route => route.fulfill({ json: advertised }));
  await page.goto('/');
  const panel = await openNavigationPage(page, 'Station', 'Mailboxes');
  await panel.getByRole('button', { name: 'Add mailbox', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('Mailbox number', { exact: true }).fill('0512');
  const callsign = dialog.getByLabel('Callsign', { exact: true });
  await dialog.getByLabel('First name', { exact: true }).fill('Alex');
  const pin = dialog.getByLabel('PIN', { exact: true });
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await expect(pin).toHaveAttribute('maxlength', '32');
  await expect(pin).toHaveValue('');
  await callsign.pressSequentially('N0');
  await pin.fill('0042');
  await save.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText(/Enter at least .*3.* characters\./);
  expect(writes).toEqual([]);

  await callsign.fill('N0NEW');
  await pin.fill('042');
  await save.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText(/Enter .*4.* to .*32.* digits\./);
  expect(writes).toEqual([]);

  await pin.fill('0042');
  await save.press('Enter');
  await expect.poll(() => writes).toEqual([{ method: 'POST', body: {
    key: '0512', configuration: { first_name: 'Alex', callsign: 'N0NEW', pin: '0042' },
  } }]);
});
