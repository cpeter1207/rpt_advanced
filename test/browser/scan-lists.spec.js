import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, port } from './fixture.js';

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

async function scanLists(page, localPriority = 2) {
  const openapi = mount + '/openapi.json';
  const calls = [];
  const regional = { selector: 8, members: [1, 2], priority: 2 };
  const defaults = { [inheritedName]: { selector: 7, members: [2, 4], priority: 2 } };
  const siteScans = site + 'scan-lists/';
  const siteEffective = siteScans.replace('/configuration/', '/effective/');
  const meta = { configuration_revision: 'scans-1' };
  const effectiveMeta = { ...meta, sources: {
    '/night~1watch~0plan/members': { kind: 'resource', href: siteScans },
  } };
  let etag = '"scans-draft"';
  await installFixture(page, { resources: {
    [mount + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(mount + '/configuration/ports/'), describedby: link(openapi) } },
    [site]: { _links: { 'rpt:scan-lists': link(siteScans) } },
    [siteScans]: { configuration: defaults, meta, _links: { 'rpt:effective': link(siteEffective) } },
    [siteEffective]: { effective: defaults, meta },
    [portRoute]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' }, _links: {
      self: link(portRoute), 'rpt:scan-lists': link(target), 'rpt:sections': [link(target)],
    } },
    [profile]: { profile: 'scan-lists', _links: { describedby: link(schema) } },
    [schema]: { type: 'object', properties: { configuration: $defs.radio.properties.scan_lists }, $defs: { scanList: $defs.scanList } },
    [effective]: { effective: { [inheritedName]: { ...defaults[inheritedName], priority: localPriority }, regional }, meta: effectiveMeta },
    [openapi]: { servers: [{ url: mount }], paths: { '/configuration/ports/{port}/scan-lists/': { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      const patch = request.postDataJSON();
      calls.push({ etag: request.headers()['if-match'], patch });
      if (request.headers()['if-match'] !== etag) return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
      if (patch.length === 1 && patch[0].op === 'remove' && patch[0].path === '/configuration/regional/priority') {
        delete regional.priority;
        etag = '"scans-next"';
        meta.configuration_revision = 'scans-next';
        effectiveMeta.configuration_revision = 'scans-next';
      }
      return route.fulfill({ status: 202, json: { desired_revision: 'scans-next' } });
    }
    return route.fulfill({ headers: { ETag: etag }, json: {
      configuration: { [inheritedName]: { priority: localPriority }, regional }, meta, _links: {
        self: link(target), profile: link(profile), 'rpt:effective': link(effective),
      },
    } });
  });
  await page.goto('/?view=configuration');
  await page.getByRole('combobox', { name: 'Site or port' }).selectOption(port);
  await openConfigurationTask(page, 'Memories & Scans', 'Scan lists');
  return calls;
}

test('scan lists require explicit memory numbers and preserve inherited map and array boundaries', async ({ page }) => {
  const calls = await scanLists(page);
  const inherited = page.getByRole('group', { name: inheritedName, exact: true });
  const regional = page.getByRole('group', { name: 'regional', exact: true });
  const save = page.getByRole('button', { name: 'Save changes', exact: true });
  const number = (group, row) => group.getByRole('spinbutton', { name: new RegExp('Memory number for row.*' + row) });
  await expect(inherited).toContainText('Inherited from another resource');
  await expect(number(inherited, 1)).toHaveValue('2');
  await expect(number(inherited, 2)).toHaveValue('4');
  await number(inherited, 2).fill('3');
  await inherited.getByRole('button', { name: /Add a row to.*Collection members/ }).click();
  const newReference = number(inherited, 3);
  await expect(newReference).toHaveValue('');
  await save.click();
  await expect(newReference).toHaveAccessibleDescription('Provide a value for this field.');
  expect(calls).toHaveLength(0);
  await newReference.fill('5');
  await number(regional, 2).fill('3');

  const key = page.getByRole('textbox', { name: 'New member key', exact: true });
  const add = page.getByRole('button', { name: 'Add named member', exact: true });
  await key.fill('night watch');
  await expect(add).toBeDisabled();
  await key.fill(inheritedName);
  await expect(add).toBeDisabled();
  const newName = 'backup/day~scan';
  await key.fill(newName);
  await add.press('Enter');
  await expect(key).toBeFocused();
  await expect(key).toHaveValue('');
  const added = page.getByRole('group', { name: newName, exact: true });
  const firstNewReference = number(added, 1);
  await expect(firstNewReference).toHaveValue('');
  await expect(firstNewReference).toHaveAttribute('min', '1');
  await save.click();
  await expect(firstNewReference).toHaveAccessibleDescription('Provide a value for this field.');
  expect(calls).toHaveLength(0);
  await added.getByRole('spinbutton', { name: 'Selector', exact: true }).fill('9');
  await firstNewReference.fill('0');
  await save.click();
  await expect(firstNewReference).toHaveAccessibleDescription('Enter a number within the allowed range.');
  await firstNewReference.fill('1');
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'add', path: '/configuration/backup~1day~0scan', value: { selector: 9, members: [1] } },
    { op: 'add', path: '/configuration/night~1watch~0plan/members', value: [2, 3, 5] },
    { op: 'replace', path: '/configuration/regional/members/1', value: 3 },
  ] }]);
});

test('clearing regional scan priority preserves the list after one port save', async ({ page }) => {
  const calls = await scanLists(page);
  const panel = page.getByRole('tabpanel', { name: 'Memories & Scans', exact: true });
  const regional = panel.getByRole('group', { name: 'regional', exact: true });
  const priority = regional.getByRole('spinbutton', { name: 'Priority', exact: true });
  const save = panel.getByRole('button', { name: 'Save changes', exact: true });
  await expect(priority).toHaveValue('2');
  await priority.fill('0');
  await expect(save).toBeDisabled();
  await priority.fill('');
  await expect(save).toBeEnabled();
  expect(calls).toHaveLength(0);

  const saved = page.waitForResponse(response => response.request().method() === 'GET'
    && new URL(response.url()).pathname === target && response.headers().etag === '"scans-next"');
  await save.press('Enter');
  const response = await saved;
  expect((await response.json()).configuration).toEqual({
    [inheritedName]: { priority: 2 }, regional: { selector: 8, members: [1, 2] },
  });
  await expect(panel.getByRole('group', { name: 'Settings', exact: true })).toBeEnabled();
  await expect(priority).toHaveValue('');
  await expect(save).toBeDisabled();
  await expect(regional.getByRole('spinbutton', { name: /Memory number for row.*2/ })).toHaveValue('2');
  await expect(panel.getByRole('group', { name: inheritedName, exact: true })).toBeVisible();
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'remove', path: '/configuration/regional/priority' },
  ] }]);
});

test('clearing a scan priority override restores the site value on leaving the field', async ({ page }) => {
  const calls = await scanLists(page, 4);
  const inherited = page.getByRole('group', { name: inheritedName, exact: true });
  const priority = inherited.getByRole('spinbutton', { name: 'Priority', exact: true });
  const save = page.getByRole('button', { name: 'Save changes', exact: true });
  await expect(priority).toHaveValue('4');
  await priority.fill('');
  await priority.press('Tab');
  await expect(priority).toHaveValue('2');
  await expect(save).toBeEnabled();
  expect(calls).toHaveLength(0);

  await save.press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'remove', path: '/configuration/night~1watch~0plan/priority' },
  ] }]);
});

test('removing a local named scan list preserves its sibling and saves only the selected list', async ({ page }) => {
  const calls = await scanLists(page);
  const panel = page.getByRole('tabpanel', { name: 'Memories & Scans', exact: true });
  const regional = panel.getByRole('group', { name: 'regional', exact: true });
  const sibling = panel.getByRole('group', { name: inheritedName, exact: true });
  const writes = [];
  page.on('request', request => {
    if (request.method() !== 'GET' && new URL(request.url()).pathname.startsWith(mount + '/')) {
      writes.push([request.method(), new URL(request.url()).pathname]);
    }
  });
  await expect(regional).toBeVisible();
  await panel.getByRole('button', { name: /^Remove .*regional/ }).press('Enter');
  await expect(regional).toHaveCount(0);
  await expect(panel.getByRole('textbox', { name: 'New member key', exact: true })).toBeFocused();
  await expect(sibling.getByRole('spinbutton', { name: /Memory number for row.*2/ })).toHaveValue('4');
  expect(writes).toEqual([]);
  await panel.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'remove', path: '/configuration/regional' },
  ] }]);
  expect(writes).toEqual([['PATCH', target]]);
});

test('removing a named scan-list override restores the inherited list in the draft', async ({ page }) => {
  const calls = await scanLists(page, 4);
  const inherited = page.getByRole('group', { name: inheritedName, exact: true });
  const priority = inherited.getByRole('spinbutton', { name: 'Priority', exact: true });
  const remove = inherited.getByRole('button', { name: /^Remove .*night/ });
  await expect(priority).toHaveValue('4');
  await remove.press('Enter');
  await expect(remove).toHaveCount(0);
  await expect(priority).toHaveValue('2');
  await expect(inherited.getByRole('spinbutton', { name: /Memory number for row.*2/ })).toHaveValue('4');
  await expect(page.getByRole('group', { name: 'regional', exact: true })).toBeVisible();
  await expect(page.getByRole('textbox', { name: 'New member key', exact: true })).toBeFocused();
  expect(calls).toHaveLength(0);

  await page.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'remove', path: '/configuration/night~1watch~0plan' },
  ] }]);
});

test('keyboard scan reordering keeps focus with the moved memory and preserves the reviewed order', async ({ page }) => {
  const calls = await scanLists(page);
  const inherited = page.getByRole('group', { name: inheritedName, exact: true });
  const number = row => inherited.getByRole('spinbutton', { name: new RegExp('Memory number for row.*' + row) });
  const move = (row, direction) => inherited.getByRole('button', { name: new RegExp('Move row.*' + row + '.*' + direction) });
  await expect(number(1)).toHaveValue('2');
  const movedId = await number(1).getAttribute('id');

  await inherited.getByRole('button', { name: /Add a row to.*Collection members/ }).press('Enter');
  await number(3).fill('5');
  await move(1, 'down').press('Enter');
  await expect(number(1)).toHaveValue('4');
  await expect(number(2)).toHaveValue('2');
  await expect(move(2, 'down')).toBeFocused();
  await page.keyboard.press('Space');
  await expect(number(2)).toHaveValue('5');
  await expect(number(3)).toHaveValue('2');
  await expect(number(3)).toHaveAttribute('id', movedId);
  await expect(move(3, 'down')).toBeDisabled();
  await expect(move(3, 'up')).toBeFocused();
  await expect(inherited.getByRole('spinbutton', { name: 'Priority', exact: true })).toHaveValue('2');

  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes', exact: true }).press('Enter');
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'add', path: '/configuration/night~1watch~0plan/members', value: [4, 5, 2] },
  ] }]);
});

test('removing the focused scan member keeps keyboard focus in the row editor', async ({ page }) => {
  const calls = await scanLists(page);
  const regional = page.getByRole('group', { name: 'regional', exact: true });
  const first = regional.getByRole('spinbutton', { name: /Memory number for row.*1/ });
  const second = regional.getByRole('spinbutton', { name: /Memory number for row.*2/ });
  const remove = regional.getByRole('button', { name: /Remove row.*2/ });
  const add = regional.getByRole('button', { name: /Add a row to.*Collection members/ });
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
  await expect(first).toHaveValue('1');
  expect(calls).toHaveLength(0);
});

test('review blocks a duplicate scan member and retains its draft when another row changes', async ({ page }) => {
  const calls = await scanLists(page);
  const inherited = page.getByRole('group', { name: inheritedName, exact: true });
  const first = inherited.getByRole('spinbutton', { name: /Memory number for row.*1/ });
  const second = inherited.getByRole('spinbutton', { name: /Memory number for row.*2/ });
  await expect(first).toHaveValue('2');
  await expect(second).toHaveValue('4');
  await second.fill('2');
  const save = page.getByRole('button', { name: 'Save changes', exact: true });
  await save.click();
  const alert = page.getByRole('alert');
  const error = 'This memory number already appears in an earlier row.';
  await expect(second).toHaveAccessibleDescription(error);
  await expect(second).toHaveAttribute('aria-invalid', 'true');
  await alert.getByRole('link', { name: /Memory number for row.*2/ }).press('Enter');
  await expect(second).toBeFocused();
  await expect(save).toBeEnabled();
  expect(calls).toHaveLength(0);

  await first.fill('3');
  await expect(alert).toHaveCount(0);
  await expect(second).toHaveValue('2');
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'add', path: '/configuration/night~1watch~0plan/members', value: [3, 2] },
  ] }]);
});
