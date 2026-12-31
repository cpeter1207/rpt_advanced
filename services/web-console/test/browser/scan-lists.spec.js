import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { pointer, setField } from '../../src/configuration/authoring.js';
import { installFixture, openConfigurationTask, openPortConfiguration, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const mount = '/api/v1';
const site = mount + '/configuration/site/';
const portRoute = mount + '/configuration/ports/' + port + '/';
const target = portRoute + 'scan-lists/';
const effective = target.replace('/configuration/', '/effective/');
const profile = mount + '/profiles/scan-lists/';
const schema = mount + '/schemas/scan-lists/';
const inheritedName = 'night/watch~plan';
const link = href => ({ href });

async function scanLists(page, { localPriority = 2, name = inheritedName, reservedNames = [] } = {}) {
  const profileSchema = $defs.radio.properties.scan_lists;
  const propertyNames = { ...profileSchema.propertyNames,
    ...(reservedNames.length && { not: { enum: reservedNames } }),
  };
  const openapi = mount + '/openapi.json';
  const calls = [];
  let configuration = {
    [name]: { priority: localPriority }, regional: { selector: 8, members: [1, 2], priority: 2 },
  };
  const defaults = { [name]: { selector: 7, members: [2, 4], priority: 2 } };
  const siteScans = site + 'scan-lists/';
  const siteEffective = siteScans.replace('/configuration/', '/effective/');
  const meta = { configuration_revision: 'scans-1' };
  const effectiveMeta = { ...meta, sources: {
    [pointer([name, 'members'])]: { kind: 'resource', href: siteScans },
  } };
  let etag = '"scans-draft"';
  let revision = 0;
  await installFixture(page, { resources: {
    [mount + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(mount + '/configuration/ports/'), describedby: link(openapi) } },
    [site]: { _links: { 'rpt:scan-lists': link(siteScans) } },
    [siteScans]: { configuration: defaults, meta, _links: { 'rpt:effective': link(siteEffective) } },
    [siteEffective]: { effective: defaults, meta: effectiveMeta },
    [portRoute]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' }, _links: {
      self: link(portRoute), 'rpt:scan-lists': link(target), 'rpt:sections': [link(target)],
    } },
    [profile]: { profile: 'scan-lists', _links: { describedby: link(schema) } },
    [schema]: { type: 'object', properties: { configuration: { ...profileSchema, propertyNames } }, $defs: { scanList: $defs.scanList } },
    [openapi]: { servers: [{ url: mount }], paths: { '/configuration/ports/{port}/scan-lists/': { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  await page.route('**' + effective, route => route.fulfill({ json: {
    effective: { ...configuration, [name]: { ...defaults[name], ...configuration[name] } },
    meta: effectiveMeta,
  } }));
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      const patch = request.postDataJSON();
      calls.push({ etag: request.headers()['if-match'], patch });
      if (request.headers()['if-match'] !== etag) return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
      for (const { op, path, value } of patch) {
        const tokens = path.split('/').slice(2).map(token => token.replaceAll('~1', '/').replaceAll('~0', '~'));
        configuration = setField(configuration, tokens, op === 'remove' ? undefined : value);
      }
      const next = 'scans-' + ++revision;
      etag = '"' + next + '"';
      meta.configuration_revision = next;
      effectiveMeta.configuration_revision = next;
      return route.fulfill({ status: 202, json: { desired_revision: next } });
    }
    return route.fulfill({ headers: { ETag: etag }, json: {
      configuration, meta, _links: {
        self: link(target), profile: link(profile), 'rpt:effective': link(effective),
      },
    } });
  });
  await page.goto('/?view=configuration');
  await openPortConfiguration(page);
  await openConfigurationTask(page, 'Memories & Scans', 'Scanning');
  return calls;
}

const table = page => page.getByRole('table', { name: 'Scan Lists', exact: true });
const number = (dialog, row) => dialog.getByRole('spinbutton', { name: new RegExp('Memory number for row.*' + row) });
const save = dialog => dialog.getByRole('button', { name: 'Save', exact: true });
const row = (page, name) => table(page).getByRole('row').filter({ has: page.getByRole('rowheader', { name, exact: true }) });
const actions = (page, name) => row(page, name).getByRole('button', { name: /^Actions for/ });
const addList = page => page.getByRole('button', { name: 'Add scan list', exact: true });
async function listAction(page, name, action) {
  await actions(page, name).press('Enter');
  await page.getByRole('menuitem', { name: action, exact: true }).press('Enter');
  return page.getByRole('dialog');
}

test('scan lists use a table and require an available name and explicit memory number in the Add dialog', async ({ page }) => {
  const calls = await scanLists(page, { reservedNames: ['controller-reserved'] });
  await expect(table(page)).toBeVisible({ timeout: 2500 });
  await expect(row(page, inheritedName)).toContainText('2, 4');
  await addList(page).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add scan list', exact: true });
  const name = dialog.getByRole('textbox', { name: 'Scan list name', exact: true });
  const member = number(dialog, 1);
  await expect(member).toHaveValue('');
  await expect(member).toHaveAttribute('min', '1');
  await name.fill('night watch');
  await save(dialog).click();
  await expect(name).toHaveAttribute('aria-invalid', 'true');
  await name.fill(inheritedName);
  await save(dialog).click();
  await expect(name).toHaveAccessibleDescription('A scan list already has this name.');
  await name.fill('controller-reserved');
  await save(dialog).click();
  await expect(name).toHaveAccessibleDescription('This key is reserved. Enter a different key.');
  expect(calls).toHaveLength(0);
  await name.fill('backup/day~scan');
  await save(dialog).click();
  await expect(member).toHaveAccessibleDescription('Provide a value for this field.');
  await dialog.getByRole('spinbutton', { name: 'Selector', exact: true }).fill('9');
  await member.fill('0');
  await save(dialog).click();
  await expect(member).toHaveAccessibleDescription('Enter a number within the allowed range.');
  expect(calls).toHaveLength(0);
  await member.fill('1');
  await save(dialog).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(addList(page)).toBeFocused();
  await expect(row(page, 'backup/day~scan')).toContainText('9');
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'add', path: '/configuration/backup~1day~0scan', value: { selector: 9, members: [1] } },
  ] }]);
});

test('clearing regional scan priority updates only that field, then clears it in the table', async ({ page }) => {
  const calls = await scanLists(page);
  const dialog = await listAction(page, 'regional', 'Edit');
  const priority = dialog.getByRole('spinbutton', { name: 'Priority', exact: true });
  await expect(priority).toHaveValue('2');
  await priority.fill('0');
  await save(dialog).click();
  await expect(priority).toHaveAccessibleDescription('Enter a number within the allowed range.');
  await priority.fill('');
  expect(calls).toHaveLength(0);
  await save(dialog).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(actions(page, 'regional')).toBeFocused();
  await expect(row(page, 'regional').getByRole('cell').nth(2)).toHaveText('—');
  await expect(row(page, inheritedName)).toBeVisible();
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'remove', path: '/configuration/regional/priority' },
  ] }]);
});

test('a rejected scan list write keeps the edited priority for an explicit retry', async ({ page }) => {
  const calls = await scanLists(page);
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const rejected = [];
  await page.route('**' + target, async route => {
    const request = route.request();
    if (request.method() !== 'PATCH' || rejected.length) return route.fallback();
    rejected.push({ etag: request.headers()['if-match'], patch: request.postDataJSON() });
    started.resolve();
    await release.promise;
    return route.fulfill({ status: 422, json: { error: 'invalid_configuration' } });
  });
  const dialog = await listAction(page, 'regional', 'Edit');
  const priority = dialog.getByRole('spinbutton', { name: 'Priority', exact: true });
  await priority.fill('1');
  try {
    await save(dialog).press('Enter');
    await started.promise;
    await expect(save(dialog)).toBeDisabled();
    await page.keyboard.press('Escape');
    await expect(dialog).toBeVisible();
  } finally {
    release.resolve();
  }
  await expect(dialog.getByRole('alert')).toContainText('The controller could not accept this request.');
  await expect(priority).toHaveValue('1');
  expect(calls).toHaveLength(0);

  await save(dialog).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(row(page, 'regional').getByRole('cell').nth(2)).toHaveText('1');
  const expected = [{ etag: '"scans-draft"', patch: [
    { op: 'replace', path: '/configuration/regional/priority', value: 1 },
  ] }];
  expect(rejected).toEqual(expected);
  expect(calls).toEqual(expected);
});

test('an accepted scan-list save blocks more changes until its settings can be read', async ({ page }) => {
  const calls = await scanLists(page);
  let readable = false;
  await page.route('**' + target, route => {
    if (route.request().method() !== 'GET' || !calls.length || readable) return route.fallback();
    return route.fulfill({ status: 503, json: { error: 'unavailable' } });
  });
  const dialog = await listAction(page, 'regional', 'Edit');
  await dialog.getByRole('spinbutton', { name: 'Priority', exact: true }).fill('1');
  await save(dialog).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText('The saved settings could not be read. Refresh them before making another change.')).toBeVisible();

  await expect(actions(page, 'regional')).toBeDisabled();
  await expect(addList(page)).toBeDisabled();
  readable = true;
  const refresh = page.getByRole('button', { name: 'Read saved settings', exact: true });
  await refresh.press('Enter');
  await expect(refresh).toHaveCount(0);
  await expect(actions(page, 'regional')).toBeEnabled();
  await expect(row(page, 'regional').getByRole('cell').nth(2)).toHaveText('1');
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'replace', path: '/configuration/regional/priority', value: 1 },
  ] }]);
});

for (const [name, path] of [
  [inheritedName, '/configuration/night~1watch~0plan/priority'],
  ['configuration', '/configuration/configuration/priority'],
]) {
  test('clearing a scan priority override restores the site value for ' + name, async ({ page }) => {
    const calls = await scanLists(page, { localPriority: 4, name });
    const dialog = await listAction(page, name, 'Edit');
    const priority = dialog.getByRole('spinbutton', { name: 'Priority', exact: true });
    await expect(priority).toHaveValue('4');
    await priority.fill('');
    expect(calls).toHaveLength(0);
    await save(dialog).press('Enter');
    await expect(dialog).toHaveCount(0);
    await expect(row(page, name).getByRole('cell').nth(2)).toHaveText('2');
    expect(calls).toEqual([{ etag: '"scans-draft"', patch: [{ op: 'remove', path }] }]);
  });
}

test('restoring an edited scan list to its original values saves without a write', async ({ page }) => {
  const calls = await scanLists(page);
  const dialog = await listAction(page, 'regional', 'Edit');
  const priority = dialog.getByRole('spinbutton', { name: 'Priority', exact: true });
  await expect(priority).toHaveValue('2');
  await priority.fill('1');
  await priority.fill('2');
  await save(dialog).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(row(page, 'regional').getByRole('cell').nth(2)).toHaveText('2');
  await expect(actions(page, 'regional')).toBeFocused();
  expect(calls).toHaveLength(0);
});

test('removing a local named scan list preserves its sibling and saves only the selected list', async ({ page }) => {
  const calls = await scanLists(page);
  const dialog = await listAction(page, 'regional', 'Remove');
  await expect(dialog).toHaveAccessibleName(/^Remove.*regional/);
  expect(calls).toHaveLength(0);
  await dialog.getByRole('button', { name: 'Remove', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(row(page, 'regional')).toHaveCount(0);
  await expect(row(page, inheritedName)).toBeVisible();
  await expect(addList(page)).toBeFocused();
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'remove', path: '/configuration/regional' },
  ] }]);
});

test('removing a named scan-list override restores the inherited list', async ({ page }) => {
  const calls = await scanLists(page, { localPriority: 4 });
  const dialog = await listAction(page, inheritedName, 'Remove');
  expect(calls).toHaveLength(0);
  await dialog.getByRole('button', { name: 'Remove', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(row(page, inheritedName).getByRole('cell').nth(2)).toHaveText('2');
  await expect(row(page, 'regional')).toBeVisible();
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'remove', path: '/configuration/night~1watch~0plan' },
  ] }]);
});

test('keyboard scan reordering keeps focus with the moved memory and preserves the reviewed order', async ({ page }) => {
  const calls = await scanLists(page);
  const dialog = await listAction(page, inheritedName, 'Edit');
  const move = (row, direction) => dialog.getByRole('button', { name: new RegExp('Move row.*' + row + '.*' + direction) });
  await expect(number(dialog, 1)).toHaveValue('2');
  await expect(dialog).toContainText('Inherited from another resource');
  const movedId = await number(dialog, 1).getAttribute('id');
  await dialog.getByRole('button', { name: /Add a row to.*Collection members/ }).press('Enter');
  await number(dialog, 3).fill('5');
  await move(1, 'down').press('Enter');
  await expect(number(dialog, 1)).toHaveValue('4');
  await expect(number(dialog, 2)).toHaveValue('2');
  await expect(move(2, 'down')).toBeFocused();
  await page.keyboard.press('Space');
  await expect(number(dialog, 2)).toHaveValue('5');
  await expect(number(dialog, 3)).toHaveValue('2');
  await expect(number(dialog, 3)).toHaveAttribute('id', movedId);
  await expect(move(3, 'down')).toBeDisabled();
  await expect(move(3, 'up')).toBeFocused();
  await expect(dialog.getByRole('spinbutton', { name: 'Priority', exact: true })).toHaveValue('2');
  expect(calls).toHaveLength(0);
  await save(dialog).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(row(page, inheritedName)).toContainText('4, 5, 2');
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'add', path: '/configuration/night~1watch~0plan/members', value: [4, 5, 2] },
  ] }]);
});

test('removing the focused scan member keeps keyboard focus in the row editor and Discard cancels edits', async ({ page }) => {
  const calls = await scanLists(page);
  const dialog = await listAction(page, 'regional', 'Edit');
  const first = number(dialog, 1);
  const second = number(dialog, 2);
  const remove = dialog.getByRole('button', { name: /Remove row.*2/ });
  const add = dialog.getByRole('button', { name: /Add a row to.*Collection members/ });
  await expect(first).toHaveValue('1');
  await expect(second).toHaveValue('2');

  await remove.press('Enter');
  await expect(second).toHaveCount(0);
  await expect(first).toHaveValue('1');
  await expect(add).toBeFocused();
  await page.keyboard.press('Space');
  await expect(second).toHaveValue('');
  await first.focus();
  await remove.dispatchEvent('click');
  await expect(second).toHaveCount(0);
  await expect(first).toBeFocused();
  await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(row(page, 'regional')).toContainText('1, 2');
  expect(calls).toHaveLength(0);
});

test('review blocks a duplicate scan member and retains its draft when another row changes', async ({ page }) => {
  const calls = await scanLists(page);
  const dialog = await listAction(page, inheritedName, 'Edit');
  const first = number(dialog, 1);
  const second = number(dialog, 2);
  await expect(first).toHaveValue('2');
  await expect(second).toHaveValue('4');
  await second.fill('2');
  await save(dialog).click();
  const alert = dialog.getByRole('alert');
  const error = 'This memory number already appears in an earlier row.';
  await expect(second).toHaveAccessibleDescription(error);
  await expect(second).toHaveAttribute('aria-invalid', 'true');
  await alert.getByRole('button', { name: /Memory number for row.*2/ }).press('Enter');
  await expect(second).toBeFocused();
  expect(calls).toHaveLength(0);

  await first.fill('3');
  await expect(alert).toHaveCount(0);
  await expect(second).toHaveValue('2');
  expect(calls).toHaveLength(0);
  await save(dialog).click();
  await expect(dialog).toHaveCount(0);
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'add', path: '/configuration/night~1watch~0plan/members', value: [3, 2] },
  ] }]);
});
