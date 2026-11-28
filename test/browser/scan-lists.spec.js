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

async function scanLists(page) {
  const openapi = mount + '/openapi.json';
  const calls = [];
  const regional = { selector: 8, members: [1, 2] };
  const defaults = { [inheritedName]: { selector: 7, members: [2, 4], priority: 2 } };
  const siteScans = site + 'scan-lists/';
  const siteEffective = siteScans.replace('/configuration/', '/effective/');
  const meta = { configuration_revision: 'scans-1' };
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
    [effective]: { effective: { ...defaults, regional }, meta: { ...meta, sources: {
      '/night~1watch~0plan/members': { kind: 'resource', href: site + 'scan-lists/' },
    } } },
    [openapi]: { servers: [{ url: mount }], paths: { '/configuration/ports/{port}/scan-lists/': { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      calls.push({ etag: request.headers()['if-match'], patch: request.postDataJSON() });
      return route.fulfill({ status: 202, json: { desired_revision: 'scans-next' } });
    }
    return route.fulfill({ headers: { ETag: '"scans-draft"' }, json: {
      configuration: { [inheritedName]: { priority: 2 }, regional }, meta, _links: {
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
  const review = page.getByRole('button', { name: 'Review draft', exact: true });
  const number = (group, row) => group.getByRole('spinbutton', { name: new RegExp('Memory number for row.*' + row) });
  await expect(inherited).toContainText('Inherited from another resource');
  await expect(number(inherited, 1)).toHaveValue('2');
  await expect(number(inherited, 2)).toHaveValue('4');
  await number(inherited, 2).fill('3');
  await inherited.getByRole('button', { name: /Add a row to.*Collection members/ }).click();
  const newReference = number(inherited, 3);
  await expect(newReference).toHaveValue('');
  await review.click();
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
  await add.click();
  const added = page.getByRole('group', { name: newName, exact: true });
  const firstNewReference = number(added, 1);
  await expect(firstNewReference).toHaveValue('');
  await expect(firstNewReference).toHaveAttribute('min', '1');
  await review.click();
  await expect(firstNewReference).toHaveAccessibleDescription('Provide a value for this field.');
  expect(calls).toHaveLength(0);
  await added.getByRole('spinbutton', { name: 'Selector', exact: true }).fill('9');
  await firstNewReference.fill('0');
  await review.click();
  await expect(firstNewReference).toHaveAccessibleDescription('Enter a number within the allowed range.');
  await firstNewReference.fill('1');
  await review.click();
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'add', path: '/configuration/backup~1day~0scan', value: { selector: 9, members: [1] } },
    { op: 'add', path: '/configuration/night~1watch~0plan/members', value: [2, 3, 5] },
    { op: 'replace', path: '/configuration/regional/members/1', value: 3 },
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

  await page.getByRole('button', { name: 'Review draft', exact: true }).press('Enter');
  await expect(page.getByRole('heading', { name: 'Draft changes', exact: true })).toBeVisible();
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
  const review = page.getByRole('button', { name: 'Review draft', exact: true });
  await review.click();
  const alert = page.getByRole('alert');
  const error = 'This memory number already appears in an earlier row.';
  await expect(second).toHaveAccessibleDescription(error);
  await expect(second).toHaveAttribute('aria-invalid', 'true');
  await alert.getByRole('link', { name: /Memory number for row.*2/ }).press('Enter');
  await expect(second).toBeFocused();
  await expect(page.getByRole('button', { name: 'Save changes', exact: true })).toHaveCount(0);
  expect(calls).toHaveLength(0);

  await first.fill('3');
  await expect(alert).toHaveCount(0);
  await expect(second).toHaveValue('2');
  await review.click();
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"scans-draft"', patch: [
    { op: 'add', path: '/configuration/night~1watch~0plan/members', value: [3, 2] },
  ] }]);
});
