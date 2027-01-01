import { Buffer } from 'node:buffer';
import { expect, test } from './runner.js';
import { installFixture, openNavigationPage, port } from './fixture.js';

const mount = '/api/v1';
const openapi = mount + '/openapi.json';
const link = href => ({ href });
const hal = (href, fields = {}) => ({ ...fields, _links: { self: link(href), ...fields._links } });
const list = (href, items) => hal(href, { _embedded: { items } });
const create = { requestBody: { content: { 'application/hal+json': { schema: { type: 'object' } } } } };
const conditional = { parameters: [{ name: 'If-Match', in: 'header', required: true }] };
const patch = { ...conditional, requestBody: {
  content: { 'application/json-patch+json': { schema: { type: 'array' } } },
} };

async function installAccessFixture(page, extraLinks, paths, resources, permissions) {
  await installFixture(page, { resources: {
    [mount + '/']: { permissions, _links: {
      'rpt:site': link(mount + '/configuration/site/'),
      'rpt:ports': link(mount + '/configuration/ports/'),
      'rpt:status': link(mount + '/status/'),
      describedby: link(openapi),
      ...extraLinks,
    } },
    [openapi]: { servers: [{ url: mount }], paths },
    ...resources,
  } });
}

async function profileAction(page, panel, name, direct = false) {
  const row = panel.getByRole('row').filter({ has: page.getByRole('rowheader', { name, exact: true }) });
  if (direct) {
    await expect(row.getByRole('button', { name: /Remove/ })).toHaveCount(0);
    await row.getByRole('button', { name: /Edit/ }).press('Enter');
  } else {
    await row.getByRole('button', { name: /^Actions for/ }).press('Enter');
    await page.getByRole('menuitem', { name: 'Edit', exact: true }).press('Enter');
  }
  return page.getByRole('dialog', { name: 'Edit', exact: true });
}

test('user, role, and role-group editors use names and preserve untouched credentials', async ({ page }) => {
  const users = '/access/users/';
  const roles = '/access/roles/';
  const groups = '/access/role-groups/';
  const keys = '/access/api-keys/';
  const roleId = '3f786d33-57d4-482d-9d53-13b218161839';
  const groupId = '943948d4-2849-4685-b127-8a1ca97c807d';
  const userHref = mount + users + 'operator/';
  const roleHref = mount + roles + roleId + '/';
  const groupHref = mount + groups + groupId + '/';
  const user = hal(userHref, { username: 'operator', managed: true, enabled: true, password_configured: true,
    roles: [roleId], role_groups: [], mailbox: { number: '0419', callsign: 'N0CALL', pin_configured: true } });
  const role = hal(roleHref, { id: roleId, name: 'Net operator', grants: [{ permission: 'radio_listen', port }] });
  const group = hal(groupHref, { id: groupId, name: 'Evening crew', roles: [roleId] });
  await installAccessFixture(page, {
    'rpt:access-users': link(mount + users), 'rpt:access-roles': link(mount + roles),
    'rpt:access-role-groups': link(mount + groups), 'rpt:api-keys': link(mount + keys),
  }, {
    [users + '{username}/']: { get: {}, patch },
    [roles + '{id}/']: { get: {}, patch },
    [groups + '{id}/']: { get: {}, patch },
  }, {
    [mount + users]: list(mount + users, [user]), [mount + roles]: list(mount + roles, [role]),
    [mount + groups]: list(mount + groups, [group]), [mount + keys]: list(mount + keys, []),
  });
  const writes = [];
  for (const [record, href, etag] of [
    [user, userHref, '"user-revision"'], [role, roleHref, '"role-revision"'], [group, groupHref, '"group-revision"'],
  ]) {
    await page.route('**' + href, route => {
      const request = route.request();
      if (request.method() === 'GET') return route.fulfill({ headers: { ETag: etag }, json: record });
      writes.push({ href, body: request.postDataJSON(), etag: request.headers()['if-match'] });
      return route.fulfill({ headers: { ETag: etag }, json: record });
    });
  }

  await page.goto('/');
  const panel = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  const userEditor = await profileAction(page, panel, 'operator', true);
  await expect(userEditor.getByLabel('New password')).toHaveAttribute('type', 'password');
  await expect(userEditor.getByLabel('New password')).toHaveValue('');
  await expect(userEditor.getByLabel('Mailbox PIN')).toHaveAttribute('type', 'password');
  await expect(userEditor.getByLabel('Mailbox PIN')).toHaveValue('••••••••');
  await expect(userEditor.getByLabel('Mailbox number')).toHaveValue('0419');
  await expect(userEditor.getByRole('checkbox', { name: 'Net operator' })).toBeChecked();
  await userEditor.getByRole('checkbox', { name: 'Evening crew' }).check();
  await userEditor.getByRole('checkbox', { name: 'Announce on selected ports', exact: true }).check();
  const announcements = userEditor.getByRole('group', { name: 'Unread announcements', exact: true });
  await announcements.getByRole('checkbox', { name: '2 m repeater', exact: true }).check();
  const enabled = userEditor.getByRole('checkbox', { name: 'Account enabled' });
  await expect(enabled).toBeChecked();
  await enabled.uncheck();
  await userEditor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(userEditor).toHaveCount(0);
  expect(writes).toEqual([{ href: userHref, etag: '"user-revision"', body: [
    { op: 'add', path: '/roles', value: [roleId] },
    { op: 'add', path: '/role_groups', value: [groupId] },
    { op: 'add', path: '/enabled', value: false },
    { op: 'add', path: '/mailbox', value: { number: '0419', callsign: 'N0CALL', announcement_ports: [port] } },
  ] }]);

  await expect(panel.getByRole('table', { name: 'Linux users', exact: true })).toBeVisible();
  for (const name of ['Roles', 'User groups']) {
    await expect(panel.getByRole('table', { name, exact: true })).toHaveCount(0);
  }

  const rolesPanel = await openNavigationPage(page, 'System Settings', 'Roles');
  await expect(rolesPanel.getByRole('table', { name: 'Roles', exact: true })).toBeVisible();
  for (const name of ['Linux users', 'User groups']) {
    await expect(rolesPanel.getByRole('table', { name, exact: true })).toHaveCount(0);
  }
  const roleEditor = await profileAction(page, rolesPanel, 'Net operator');
  const station = roleEditor.getByRole('group', { name: '2 m repeater', exact: true });
  await expect(station.getByRole('checkbox', { name: 'Listen', exact: true })).toBeChecked();
  await station.getByRole('checkbox', { name: 'Push to talk', exact: true }).check();
  await roleEditor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(roleEditor).toHaveCount(0);
  expect(writes[1]).toEqual({ href: roleHref, etag: '"role-revision"', body: [
    { op: 'add', path: '/name', value: 'Net operator' },
    { op: 'add', path: '/grants', value: [{ permission: 'radio_listen', port }, { permission: 'radio_ptt', port }] },
  ] });

  const groupsPanel = await openNavigationPage(page, 'System Settings', 'User Groups');
  await expect(groupsPanel.getByRole('table', { name: 'User groups', exact: true })).toBeVisible();
  for (const name of ['Linux users', 'Roles']) {
    await expect(groupsPanel.getByRole('table', { name, exact: true })).toHaveCount(0);
  }
  const groupEditor = await profileAction(page, groupsPanel, 'Evening crew');
  await expect(groupEditor.getByRole('checkbox', { name: 'Net operator' })).toBeChecked();
  await groupEditor.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(groupEditor).toHaveCount(0);
  expect(writes).toHaveLength(2);
  for (const id of [roleId, groupId, port]) await expect(panel.getByText(id, { exact: true })).toHaveCount(0);
});

test('protected and last accounts can be edited and duplicate usernames have actionable feedback', async ({ page }) => {
  const users = '/access/users/';
  const roles = '/access/roles/';
  const groups = '/access/role-groups/';
  const keys = '/access/api-keys/';
  const roleId = 'a0887cd9-4e7f-43cf-a523-b82235882855';
  const groupId = '176b7903-85f0-4167-9a77-6dfd34235687';
  const href = mount + users + 'owner/';
  const user = hal(href, { username: 'owner', managed: false, enabled: true, first_name: 'Alex',
    etag: '"managed-account"', roles: [], role_groups: [], mailbox: { number: '8421', callsign: 'N0CALL', pin_configured: true } });
  await installAccessFixture(page, {
    'rpt:access-users': link(mount + users), 'rpt:access-roles': link(mount + roles),
    'rpt:access-role-groups': link(mount + groups), 'rpt:api-keys': link(mount + keys),
  }, {
    [users]: { get: {}, post: create },
    [users + '{username}/']: { get: {}, patch, delete: conditional },
  }, {
    [mount + roles]: list(mount + roles, [hal(mount + roles + roleId + '/', { id: roleId, name: 'Operator' })]),
    [mount + groups]: list(mount + groups, [hal(mount + groups + groupId + '/', { id: groupId, name: 'Net crew' })]),
    [mount + keys]: list(mount + keys, []),
  });
  const reads = [];
  const writes = [];
  const finishEdit = Promise.withResolvers();
  await page.route('**' + mount + users, route => {
    if (route.request().method() === 'GET') return route.fulfill({ json: list(mount + users, [user]) });
    const body = route.request().postDataJSON();
    writes.push(body);
    if (body.username === 'owner') return route.fulfill({ status: 409, json: { error: 'account_exists' } });
    return route.fulfill({ status: 201, json: hal(mount + users + body.username + '/') });
  });
  await page.route('**' + href, async route => {
    const etag = '"managed-account"';
    if (route.request().method() === 'GET') {
      reads.push(href);
      return route.fulfill({ headers: { ETag: etag }, json: user });
    }
    expect(route.request().headers()['if-match']).toBe(etag);
    writes.push(route.request().postDataJSON());
    await finishEdit.promise;
    return route.fulfill({ headers: { ETag: etag }, json: user });
  });

  await page.goto('/');
  const panel = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  const roster = panel.getByRole('table', { name: 'Linux users', exact: true });
  await expect(roster.getByRole('cell', { name: 'Alex', exact: true })).toBeVisible();
  const edit = roster.getByRole('button', { name: /Edit.*owner/ });
  await edit.press('Enter');
  const editor = page.getByRole('dialog', { name: 'Edit', exact: true });
  await expect(editor.getByLabel('Username', { exact: true })).toHaveJSProperty('readOnly', true);
  expect(reads).toEqual([]);
  await editor.getByLabel('First name', { exact: true }).fill('Chris');
  const mailbox = editor.getByRole('group', { name: 'Mailbox', exact: true });
  await expect(mailbox.getByLabel('Mailbox number', { exact: true })).toHaveValue('8421');
  await expect(mailbox.getByLabel('Callsign', { exact: true })).toHaveValue('N0CALL');
  await expect(mailbox.getByLabel('Mailbox PIN', { exact: true })).toHaveAttribute('type', 'password');
  await expect(mailbox.getByLabel('Mailbox PIN', { exact: true })).toHaveValue('••••••••');
  await mailbox.getByLabel('Mailbox number', { exact: true }).fill('02742');
  await mailbox.getByLabel('Callsign', { exact: true }).fill('N0TEST');
  await mailbox.getByLabel('Mailbox PIN', { exact: true }).fill('7654');
  await editor.getByRole('checkbox', { name: 'Operator', exact: true }).check();
  await editor.getByRole('checkbox', { name: 'Net crew', exact: true }).check();
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  try {
    await save.press('Enter');
    await expect(save).toBeDisabled();
    await expect.poll(() => writes.length).toBe(1);
    await editor.locator('form').evaluate(form => form.requestSubmit());
  } finally {
    finishEdit.resolve();
  }
  await expect(editor).toHaveCount(0);
  expect(writes).toHaveLength(1);
  expect(writes[0]).toEqual(expect.arrayContaining([
    { op: 'add', path: '/first_name', value: 'Chris' },
    { op: 'add', path: '/roles', value: [roleId] },
    { op: 'add', path: '/role_groups', value: [groupId] },
    { op: 'add', path: '/mailbox', value: { number: '02742', callsign: 'N0TEST', pin: '7654' } },
  ]));
  expect(writes[0].some(edit => edit.path === '/username' || edit.path === '/password')).toBe(false);

  await panel.getByRole('button', { name: 'Add user', exact: true }).press('Enter');
  const addUser = page.getByRole('dialog', { name: 'Add user', exact: true });
  await addUser.getByLabel('Username', { exact: true }).fill('owner');
  await addUser.getByLabel('First name', { exact: true }).fill('Pat');
  await addUser.getByLabel('New password', { exact: true }).fill('fixture-password');
  await addUser.getByRole('checkbox', { name: 'Operator', exact: true }).check();
  await addUser.getByRole('checkbox', { name: 'Net crew', exact: true }).check();
  await addUser.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(addUser.getByRole('alert')).toHaveText('That username already exists.');
  await expect(addUser.getByLabel('First name', { exact: true })).toHaveValue('Pat');
  await expect(addUser.getByRole('checkbox', { name: 'Net crew', exact: true })).toBeChecked();
  await addUser.getByLabel('Username', { exact: true }).fill('pat');
  await addUser.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(addUser).toHaveCount(0);
  expect(writes.slice(1)).toEqual(['owner', 'pat'].map(username => ({
    username, first_name: 'Pat', password: 'fixture-password', role_groups: [groupId], roles: [roleId], enabled: true,
  })));

  await page.route('**' + mount + roles, route => route.fulfill({ json: list(mount + roles, []) }));
  await page.route('**' + mount + groups, route => route.fulfill({ json: list(mount + groups, []) }));
  await page.reload();
  await panel.getByRole('button', { name: 'Add user', exact: true }).press('Enter');
  await expect(addUser.getByRole('group', { name: 'Roles', exact: true })).toContainText('Add a role before assigning');
  await expect(addUser.getByRole('group', { name: 'User groups', exact: true })).toContainText('Add a user group before assigning');
});

test('Cancel closes the account dialog and aborts an outstanding fallback read', async ({ page }) => {
  const users = '/access/users/';
  const roles = '/access/roles/';
  const groups = '/access/role-groups/';
  const keys = '/access/api-keys/';
  const href = mount + users + 'owner/';
  const user = hal(href, { username: 'owner', managed: false, enabled: true });
  await installAccessFixture(page, {
    'rpt:access-users': link(mount + users), 'rpt:access-roles': link(mount + roles),
    'rpt:access-role-groups': link(mount + groups), 'rpt:api-keys': link(mount + keys),
  }, {}, {
    [mount + users]: list(mount + users, [user]), [mount + roles]: list(mount + roles, []),
    [mount + groups]: list(mount + groups, []), [mount + keys]: list(mount + keys, []),
  });
  await page.addInitScript(path => {
    const fetch = window.fetch.bind(window);
    window.accountRead = { started: 0, aborted: 0, unavailable: false };
    window.fetch = (target, options) => {
      if (new URL(target, window.location.href).pathname !== path || options?.method !== 'GET') {
        return fetch(target, options);
      }
      window.accountRead.started++;
      if (window.accountRead.unavailable) return Promise.resolve(Response.json({ error: 'unavailable' }, { status: 404 }));
      return new Promise((_, reject) => {
        options.signal.addEventListener('abort', () => {
          window.accountRead.aborted++;
          reject(options.signal.reason);
        }, { once: true });
      });
    };
  }, href);

  await page.goto('/');
  const panel = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  const edit = panel.getByRole('button', { name: /Edit.*owner/ });
  await edit.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Edit', exact: true });
  await expect(dialog.getByText('Loading', { exact: true })).toBeVisible();
  await expect.poll(() => page.evaluate(() => window.accountRead.started)).toBe(1);
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(edit).toBeFocused();
  await expect.poll(() => page.evaluate(() => window.accountRead.aborted)).toBe(1);
  await page.evaluate(() => { window.accountRead.unavailable = true; });
  await edit.press('Enter');
  await expect(dialog.getByRole('alert')).toHaveText('This resource is no longer available.');
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).press('Enter');
  await expect(edit).toBeFocused();
});

test('user groups edit several roles and users, and users can join several groups', async ({ page }) => {
  const usersPath = '/access/users/';
  const rolesPath = '/access/roles/';
  const groupsPath = '/access/role-groups/';
  const keys = '/access/api-keys/';
  const users = [
    ['riley', '82d78049-d619-4bdf-a0ad-05f83ba45a7e'],
    ['alex', 'a02ae455-2edd-4765-b556-08d6b48899b5'],
  ].map(([username, account_id]) => hal(mount + usersPath + username + '/', {
    username, account_id, managed: true, enabled: true, roles: [], role_groups: [],
  }));
  const roles = [
    ['Net operator', 'e8f613a6-81b6-49e6-b418-362f39284ad7'],
    ['Scheduler', 'bee5885e-8414-49e6-a93b-b40d28ab4c16'],
  ].map(([name, id]) => hal(mount + rolesPath + id + '/', { name, id }));
  const groups = [
    ['Evening crew', '85696a2b-1141-42ef-b62f-96a4cd9ad74f'],
    ['Event crew', 'd282732e-8098-4a54-851c-922330e1f9f2'],
  ].map(([name, id]) => hal(mount + groupsPath + id + '/', { name, id, roles: [], users: [] }));
  groups[0].roles = [roles[0].id];
  groups[0].users = [users[0].account_id];
  users[0].role_groups = [groups[0].id];
  const [editedGroup] = groups;
  const [editedUser] = users;
  await installAccessFixture(page, {
    'rpt:access-users': link(mount + usersPath), 'rpt:access-roles': link(mount + rolesPath),
    'rpt:access-role-groups': link(mount + groupsPath), 'rpt:api-keys': link(mount + keys),
  }, {
    [usersPath + '{username}/']: { get: {}, patch },
    [groupsPath]: { get: {}, post: create },
    [groupsPath + '{id}/']: { get: {}, patch },
  }, {
    [mount + usersPath]: list(mount + usersPath, users),
    [mount + rolesPath]: list(mount + rolesPath, roles),
    [mount + groupsPath]: list(mount + groupsPath, groups),
    [mount + keys]: list(mount + keys, []),
  });
  const writes = [];
  for (const record of [editedGroup, editedUser]) {
    const href = record._links.self.href;
    await page.route('**' + href, route => {
      if (route.request().method() === 'GET') return route.fulfill({ headers: { ETag: '"profile-revision"' }, json: record });
      writes.push({ href, body: route.request().postDataJSON(), etag: route.request().headers()['if-match'] });
      return route.fulfill({ headers: { ETag: '"new-revision"' }, json: record });
    });
  }
  await page.route('**' + mount + groupsPath, route => {
    if (route.request().method() === 'GET') return route.fulfill({ json: list(mount + groupsPath, groups) });
    writes.push({ href: mount + groupsPath, body: route.request().postDataJSON() });
    return route.fulfill({ status: 201, json: hal(mount + groupsPath) });
  });

  await page.goto('/');
  const groupsPanel = await openNavigationPage(page, 'System Settings', 'User Groups');
  await expect(groupsPanel.getByRole('table', { name: 'User groups', exact: true })).toBeVisible();

  const editGroup = await profileAction(page, groupsPanel, 'Evening crew');
  await expect(editGroup.getByRole('checkbox', { name: 'Net operator', exact: true })).toBeChecked();
  await expect(editGroup.getByRole('checkbox', { name: 'riley', exact: true })).toBeChecked();
  await editGroup.getByRole('checkbox', { name: 'Scheduler', exact: true }).check();
  await editGroup.getByRole('checkbox', { name: 'alex', exact: true }).check();
  await editGroup.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(editGroup).toHaveCount(0);
  expect(writes[0]).toEqual({ href: editedGroup._links.self.href, etag: '"profile-revision"', body: [
    { op: 'add', path: '/name', value: 'Evening crew' },
    { op: 'add', path: '/roles', value: roles.map(role => role.id) },
    { op: 'add', path: '/users', value: users.map(user => user.account_id) },
  ] });

  const usersPanel = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  const editUser = await profileAction(page, usersPanel, 'riley');
  const memberships = editUser.getByRole('group', { name: 'User groups', exact: true });
  await expect(memberships.getByRole('checkbox', { name: 'Evening crew', exact: true })).toBeChecked();
  await memberships.getByRole('checkbox', { name: 'Event crew', exact: true }).check();
  await editUser.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(editUser).toHaveCount(0);
  expect(writes[1].body).toContainEqual({ op: 'add', path: '/role_groups', value: groups.map(group => group.id) });

  await openNavigationPage(page, 'System Settings', 'User Groups');
  await groupsPanel.getByRole('button', { name: 'Add user group', exact: true }).press('Enter');
  const addGroup = page.getByRole('dialog', { name: 'Add user group', exact: true });
  await addGroup.getByLabel('Name', { exact: true }).fill('Temporary crew');
  for (const name of ['Net operator', 'Scheduler', 'riley', 'alex']) {
    await addGroup.getByRole('checkbox', { name, exact: true }).check();
  }
  for (const id of [...roles, ...groups].map(item => item.id).concat(users.map(user => user.account_id))) {
    await expect(addGroup.getByText(id, { exact: true })).toHaveCount(0);
  }
  await addGroup.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(addGroup).toHaveCount(0);
  expect(writes[2]).toEqual({ href: mount + groupsPath, body: {
    name: 'Temporary crew', roles: roles.map(role => role.id), users: users.map(user => user.account_id),
  } });

  const removeMembers = await profileAction(page, groupsPanel, 'Evening crew');
  await removeMembers.getByRole('checkbox', { name: 'riley', exact: true }).uncheck();
  await removeMembers.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(removeMembers).toHaveCount(0);
  expect(writes[3].body).toContainEqual({ op: 'add', path: '/users', value: [] });
});

function wav(seconds) {
  const bytes = seconds * 8000 * 2;
  const audio = Buffer.alloc(44 + bytes);
  audio.write('RIFF', 0);
  audio.writeUInt32LE(audio.length - 8, 4);
  audio.write('WAVEfmt ', 8);
  audio.writeUInt32LE(16, 16);
  audio.writeUInt16LE(1, 20);
  audio.writeUInt16LE(1, 22);
  audio.writeUInt32LE(8000, 24);
  audio.writeUInt32LE(16000, 28);
  audio.writeUInt16LE(2, 32);
  audio.writeUInt16LE(16, 34);
  audio.write('data', 36);
  audio.writeUInt32LE(bytes, 40);
  return audio;
}

async function installVoiceFixture(page, { withBadge = false, legacyPin = false } = {}) {
  const collection = '/voice-messaging/sessions/';
  const sessionId = '39b54fe7-885d-4a8e-bf6e-67167f35dec5';
  const session = mount + collection + sessionId + '/';
  const deposits = session + 'deposits/';
  const messages = [0, 1].map(index => {
    const id = '9570769' + index + '-e172-42d6-a095-7c089a3571d5';
    const target = session + 'messages/' + id + '/';
    return hal(target, { unread: true, saved: false, received_at_ms: Date.UTC(2026, 11, 2, 12, index),
      duration_ms: index ? 250 : 8000, _links: { 'rpt:voice-audio': link(target + 'audio/') } });
  });
  const requests = { opened: [], closed: [], edits: [], deleted: [], deposits: [], counts: 0 };
  const sessionCreate = { requestBody: { content: { 'application/hal+json': { schema: legacyPin
    ? { type: 'object', required: ['pin'], properties: { pin: { type: 'string', writeOnly: true } } }
    : { type: 'object', additionalProperties: false } } } } };
  await installAccessFixture(page, { 'rpt:voice-messaging': link(mount + collection) }, {
    [collection]: { get: {}, post: sessionCreate },
    [collection + '{session}/']: { get: {}, delete: {} },
    [collection + '{session}/messages/{message}/']: { get: {}, patch, delete: conditional },
    [collection + '{session}/deposits/']: { get: {}, post: create },
  }, {});
  await page.route('**' + mount + collection, route => {
    const request = route.request();
    if (request.method() !== 'POST') {
      requests.counts++;
      const fields = withBadge ? { unread_count: messages.filter(item => item.unread).length } : {};
      return route.fulfill({ json: hal(mount + collection, fields) });
    }
    requests.opened.push(request.postDataJSON());
    return route.fulfill({ status: 201, json: hal(session) });
  });
  await page.route('**' + session, route => {
    if (route.request().method() === 'DELETE') {
      requests.closed.push(session);
      return route.fulfill({ status: 204 });
    }
    return route.fulfill({ json: hal(session, { number: '0419',
      _embedded: { items: messages }, _links: { 'rpt:voice-deposits': link(deposits) } }) });
  });
  await page.route('**' + deposits, route => {
    requests.deposits.push(route.request().postDataJSON());
    return route.fulfill({ status: 201, json: hal(deposits) });
  });
  for (const message of messages) {
    const href = message._links.self.href;
    await page.route('**' + message._links['rpt:voice-audio'].href, route =>
      route.fulfill({ contentType: 'audio/wav', body: wav(message.duration_ms / 1000) }));
    await page.route('**' + href, route => {
      const request = route.request();
      const etag = '"message-revision"';
      if (request.method() === 'GET') return route.fulfill({ headers: { ETag: etag }, json: message });
      if (request.method() === 'DELETE') {
        requests.deleted.push({ href, etag: request.headers()['if-match'] });
        messages.splice(messages.indexOf(message), 1);
        return route.fulfill({ status: 204 });
      }
      const body = request.postDataJSON();
      requests.edits.push({ href, etag: request.headers()['if-match'], body });
      if (body[0].path === '/saved') message.saved = body[0].value;
      else message.unread = body[0].value;
      return route.fulfill({ headers: { ETag: etag }, json: message });
    });
  }
  return { requests, messages };
}

async function openMailbox(page) {
  await page.goto('/');
  const panel = await openNavigationPage(page, 'Messages');
  await expect(panel.getByRole('button', { name: 'Close mailbox', exact: true })).toBeVisible();
  await expect(panel.getByLabel('Mailbox PIN', { exact: true })).toHaveCount(0);
  return panel;
}

test('Messages displays the signed-in unread count without asking for a PIN', async ({ page }) => {
  const { requests, messages } = await installVoiceFixture(page, { withBadge: true });
  await page.setViewportSize({ width: 320, height: 800 });
  await page.clock.install();
  await page.goto('/');
  const navigation = page.getByRole('navigation', { name: 'Menu' });
  await expect(navigation).toHaveAttribute('aria-busy', 'false');
  const unread = navigation.getByRole('button', { name: /Messages.*2.*unread messages/u });
  await expect(unread.getByText('2', { exact: true })).toBeVisible();
  expect(requests.opened).toEqual([]);

  messages[0].unread = false;
  await page.clock.fastForward(31_000);
  await expect(navigation.getByRole('button', { name: /Messages.*1.*unread message/u })).toBeVisible();

  const setVisibility = state => page.evaluate(value => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, value });
    document.dispatchEvent(new Event('visibilitychange'));
  }, state);
  await setVisibility('hidden');
  const before = requests.counts;
  messages[1].unread = false;
  await page.clock.fastForward(61_000);
  expect(requests.counts).toBe(before);
  await setVisibility('visible');
  await expect(navigation.getByRole('button', { name: 'Messages', exact: true })).toBeVisible();
  expect(requests.opened).toEqual([]);
});

test('The unread badge survives a server error and clears when mailbox access is removed', async ({ page }) => {
  const { requests } = await installVoiceFixture(page, { withBadge: true });
  const collection = mount + '/voice-messaging/sessions/';
  let status = 200;
  await page.route('**' + collection, route => {
    if (route.request().method() !== 'GET' || status === 200) return route.fallback();
    return route.fulfill({ status, json: { error: 'request_failed' } });
  });
  const refresh = async code => {
    status = code;
    const received = page.waitForResponse(response => new URL(response.url()).pathname === collection
      && response.request().method() === 'GET' && response.status() === code);
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await received;
  };

  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto('/');
  const menu = page.getByRole('navigation', { name: 'Menu' });
  const unread = menu.getByRole('button', { name: /Messages.*2.*unread messages/u });
  await expect(unread).toBeVisible();
  await refresh(500);
  await expect(unread).toBeVisible();
  await refresh(403);
  await expect(menu.getByRole('button', { name: 'Messages', exact: true })).toBeVisible();
  await refresh(200);
  await expect(unread).toBeVisible();
  expect(requests.opened).toEqual([]);
});

test('hiding the console cancels a pending unread count and viewing it again refreshes the badge', async ({ page }) => {
  const { requests, messages } = await installVoiceFixture(page, { withBadge: true });
  const collection = mount + '/voice-messaging/sessions/';
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const finished = Promise.withResolvers();
  const setVisibility = state => page.evaluate(value => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, value });
    document.dispatchEvent(new Event('visibilitychange'));
  }, state);
  await page.goto('/');
  const menu = page.getByRole('navigation', { name: 'Menu' });
  const unread = menu.getByRole('button', { name: /Messages.*2.*unread messages/u });
  await expect(unread).toBeVisible();
  await page.route('**' + collection, async route => {
    started.resolve();
    await release.promise;
    try {
      await route.fulfill({ json: { unread_count: 99 } });
    } finally {
      finished.resolve();
    }
  }, { times: 1 });
  try {
    await setVisibility('visible');
    await started.promise;
    await setVisibility('hidden');
    release.resolve();
    await finished.promise;
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(resolve)));
    await expect(unread).toBeVisible();
    messages.forEach(message => { message.unread = false; });
    await setVisibility('visible');
    await expect(menu.getByRole('button', { name: 'Messages', exact: true })).toBeVisible();
    expect(requests.opened).toEqual([]);
  } finally {
    release.resolve();
  }
});

test('Messages stops unread polling when the signed-in session expires', async ({ page }) => {
  const { requests } = await installVoiceFixture(page, { withBadge: true });
  const collection = mount + '/voice-messaging/sessions/';
  await page.clock.install();
  await page.goto('/');
  const menu = page.getByRole('navigation', { name: 'Menu' });
  await expect(menu.getByRole('button', { name: /Messages.*2.*unread messages/u })).toBeVisible();
  let denied = 0;
  await page.route('**' + collection, route => {
    if (route.request().method() !== 'GET') return route.fallback();
    denied++;
    return route.fulfill({ status: 401, json: { error: 'unauthorized' } });
  });
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await expect(menu.getByRole('button', { name: 'Sign in', exact: true })).toBeVisible();
  await expect(menu.getByRole('button', { name: /Messages/ })).toHaveCount(0);
  await page.clock.fastForward(61_000);
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  expect(denied).toBe(1);
  expect(requests.opened).toEqual([]);
});

test('Messages marks a message read only after completed playback and closes the private session', async ({ page }) => {
  const { requests, messages } = await installVoiceFixture(page);
  const panel = await openMailbox(page);
  expect(requests.opened).toEqual([{}]);
  const inbox = panel.getByRole('table', { name: 'Inbox', exact: true });
  const pending = inbox.getByRole('cell', { name: 'Unread', exact: true });
  await expect(pending).toHaveCount(2);
  const actions = inbox.getByRole('button', { name: /^Actions for message received/ }).first();
  await expect(actions).toContainText('Actions');
  await actions.press('Enter');
  const menu = page.getByRole('menu', { name: /^Actions for message received/ });
  const play = menu.getByRole('menuitem', { name: 'Play', exact: true });
  const remove = menu.getByRole('menuitem', { name: 'Delete message', exact: true });
  await expect(play).not.toHaveAttribute('aria-haspopup');
  await expect(remove).not.toHaveAttribute('aria-haspopup');
  await play.press('Enter');
  const player = page.getByRole('dialog', { name: 'Play', exact: true });
  const audio = player.locator('audio');
  await expect.poll(() => audio.evaluate(element => element.currentTime)).toBeGreaterThan(0);
  await audio.evaluate(element => {
    Object.defineProperty(element, 'error', { configurable: true, value: { code: MediaError.MEDIA_ERR_ABORTED } });
    element.dispatchEvent(new Event('error'));
    delete element.error;
  });
  await expect(player.getByRole('alert')).toHaveCount(0);
  await audio.evaluate(element => element.pause());
  expect(requests.edits).toEqual([]);
  await player.getByRole('button', { name: 'Skip', exact: true }).press('Enter');
  await expect(audio).toHaveAttribute('src', new RegExp(messages[1]._links['rpt:voice-audio'].href + '$'));
  await expect.poll(() => requests.edits).toEqual([{
    href: messages[1]._links.self.href, etag: '"message-revision"',
    body: [{ op: 'replace', path: '/unread', value: false }],
  }]);
  await player.getByRole('button', { name: 'Skip', exact: true }).press('Enter');
  await expect(player).toHaveCount(0);
  await expect(pending).toHaveCount(1);
  await expect(inbox.getByRole('cell', { name: 'Read', exact: true })).toHaveCount(1);
  await panel.getByRole('button', { name: 'Close mailbox', exact: true }).press('Enter');
  await expect.poll(() => requests.closed).toHaveLength(1);
  await expect(panel.getByLabel('Mailbox PIN', { exact: true })).toHaveCount(0);
  expect(requests.opened).toEqual([{}]);
  await panel.getByRole('button', { name: 'Open mailbox', exact: true }).press('Enter');
  await expect.poll(() => requests.opened).toEqual([{}, {}]);
  await panel.getByRole('button', { name: 'Close mailbox', exact: true }).press('Enter');
  await expect.poll(() => requests.closed).toHaveLength(2);
});

test('Messages skips unavailable recordings and leaves them unread', async ({ page }) => {
  const { requests, messages } = await installVoiceFixture(page);
  const [first, last] = messages;
  const missing = new URL('../1470d083-a753-4374-b12b-49271934bf17/', 'https://fixture.invalid' + first._links.self.href).pathname;
  const between = { unread: true, saved: false, received_at_ms: first.received_at_ms + 1000 };
  messages.splice(1, 0, hal(missing, between), { ...between, received_at_ms: first.received_at_ms + 2000 });
  const trailing = new URL('../019ca424-f7f7-4585-9a61-6eda4c252dae/', 'https://fixture.invalid' + last._links.self.href).pathname;
  messages.push(hal(trailing, { ...between, saved: true, received_at_ms: last.received_at_ms + 1000 }));
  const panel = await openMailbox(page);
  const inbox = panel.getByRole('table', { name: 'Inbox', exact: true });
  const actions = inbox.getByRole('button', { name: /^Actions for message received/ });
  await expect(actions).toHaveCount(3);
  await actions.nth(1).press('Enter');
  await expect(page.getByRole('menuitem', { name: 'Play', exact: true })).toBeDisabled();
  await page.keyboard.press('Escape');
  await actions.first().press('Enter');
  await page.getByRole('menuitem', { name: 'Play', exact: true }).press('Enter');
  const player = page.getByRole('dialog', { name: 'Play', exact: true });
  await expect(player.locator('audio')).toHaveAttribute('src', new RegExp(first._links['rpt:voice-audio'].href + '$'));
  await player.getByRole('button', { name: 'Skip', exact: true }).press('Enter');
  await expect(player.locator('audio')).toHaveAttribute('src', new RegExp(last._links['rpt:voice-audio'].href + '$'));
  await expect.poll(() => requests.edits).toEqual([{ href: last._links.self.href, etag: '"message-revision"',
    body: [{ op: 'replace', path: '/unread', value: false }] }]);
  await expect(inbox.getByRole('cell', { name: 'Unread', exact: true })).toHaveCount(2);
  await player.getByRole('button', { name: 'Skip', exact: true }).press('Enter');
  await expect(player).toHaveCount(0);
});

test('Messages uses a PIN only when the controller advertises a required PIN', async ({ page }) => {
  const { requests } = await installVoiceFixture(page, { legacyPin: true });
  const collection = mount + '/voice-messaging/sessions/';
  await page.route('**' + collection, route => {
    const request = route.request();
    if (request.method() === 'POST' && request.postDataJSON().pin === '9999') {
      return route.fulfill({ status: 403, json: { error: 'forbidden' } });
    }
    return route.fallback();
  });
  await page.goto('/');
  const panel = await openNavigationPage(page, 'Messages');
  const pin = panel.getByLabel('Mailbox PIN', { exact: true });
  await expect(pin).toHaveAttribute('type', 'password');
  expect(requests.opened).toEqual([]);
  await pin.fill('9999');
  await panel.getByRole('button', { name: 'Open mailbox', exact: true }).press('Enter');
  const refused = panel.getByRole('alert');
  await expect(refused).toBeVisible();
  await expect(pin).toHaveValue('');
  await expect(panel).not.toContainText('9999');
  await pin.fill('0123');
  await panel.getByRole('button', { name: 'Open mailbox', exact: true }).press('Enter');
  await expect(panel.getByRole('button', { name: 'Close mailbox', exact: true })).toBeVisible();
  await expect(refused).toHaveCount(0);
  expect(requests.opened).toEqual([{ pin: '0123' }]);
  await panel.getByRole('button', { name: 'Close mailbox', exact: true }).press('Enter');
  await expect.poll(() => requests.closed).toHaveLength(1);
});

test('Messages moves saved audio without marking it read and confirms deletion', async ({ page }) => {
  const { requests, messages } = await installVoiceFixture(page);
  const [first, second] = messages.map(message => message._links.self.href);
  let rejectSave = true;
  await page.route('**' + first, route => {
    if (route.request().method() === 'PATCH' && rejectSave) {
      rejectSave = false;
      return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    }
    return route.fallback();
  });
  const panel = await openMailbox(page);
  const inbox = panel.getByRole('table', { name: 'Inbox', exact: true });
  const saved = panel.getByRole('table', { name: 'Saved messages', exact: true });
  const actions = table => table.getByRole('button', { name: /^Actions for message received/ });
  const menu = page.getByRole('menu', { name: /^Actions for message received/ });
  await actions(inbox).first().press('Enter');
  await menu.getByRole('menuitem', { name: 'Save message', exact: true }).press('Enter');
  await expect(panel.getByRole('alert')).toBeVisible();
  await expect(inbox.getByRole('cell', { name: 'Unread', exact: true })).toHaveCount(2);
  await expect(saved).toHaveCount(0);
  expect(requests.edits).toHaveLength(0);
  await actions(inbox).first().press('Enter');
  await menu.getByRole('menuitem', { name: 'Save message', exact: true }).press('Enter');
  await expect(saved.getByRole('cell', { name: 'Unread', exact: true })).toHaveCount(1);
  await expect(panel.getByRole('alert')).toHaveCount(0);
  expect(requests.edits).toEqual([{ href: first, etag: '"message-revision"',
    body: [{ op: 'replace', path: '/saved', value: true }] }]);

  const dialog = page.getByRole('dialog', { name: 'Delete message', exact: true });
  async function remove(table, choices) {
    for (const choice of choices) {
      await actions(table).first().press('Enter');
      await expect(menu.getByRole('menuitem', { name: 'Save message', exact: true })).toHaveCount(table === saved ? 0 : 1);
      await menu.getByRole('menuitem', { name: 'Delete message', exact: true }).press('Enter');
      if (choice === 'Escape') await dialog.getByRole('button', { name: 'Cancel', exact: true }).press('Escape');
      else await dialog.getByRole('button', { name: choice, exact: true }).press('Enter');
      await expect(dialog).toHaveCount(0);
    }
  }
  await remove(saved, ['Escape', 'Cancel']);
  expect(requests.deleted).toEqual([]);
  await remove(saved, ['Delete message']);
  await expect(saved).toHaveCount(0);
  await remove(inbox, ['Delete message']);
  await expect(inbox).toHaveCount(0);
  await expect(panel.getByText('No voice messages', { exact: true })).toBeVisible();
  expect(requests.deleted).toEqual([
    { href: first, etag: '"message-revision"' }, { href: second, etag: '"message-revision"' },
  ]);
});

test('Messages explains mailbox setup on denied session creation and retries without a PIN', async ({ page }) => {
  const { requests } = await installVoiceFixture(page);
  let deny = true;
  await page.route('**' + mount + '/voice-messaging/sessions/', route => {
    if (!deny || route.request().method() !== 'POST') return route.fallback();
    deny = false;
    return route.fulfill({ status: 403, json: { error: 'forbidden' } });
  });
  await page.goto('/');
  const panel = await openNavigationPage(page, 'Messages');
  const alert = panel.getByRole('alert');
  await expect(alert).toContainText('Voice messaging permission');
  await expect(alert).toContainText('Users and API Keys');
  await expect(alert).toContainText('mailbox number, callsign and mailbox PIN');
  await expect(panel.getByLabel('Mailbox PIN', { exact: true })).toHaveCount(0);
  expect(requests.opened).toEqual([]);
  await panel.getByRole('button', { name: 'Try again', exact: true }).press('Enter');
  await expect(panel.getByRole('table', { name: 'Inbox', exact: true })).toBeVisible();
  expect(requests.opened).toEqual([{}]);
});

test('Messages can retry when a successful server reply lacks a session link', async ({ page }) => {
  const { requests } = await installVoiceFixture(page);
  let invalid = true;
  await page.route('**' + mount + '/voice-messaging/sessions/', route => {
    if (route.request().method() !== 'POST' || !invalid) return route.fallback();
    invalid = false;
    return route.fulfill({ status: 201, json: {} });
  });
  await page.goto('/');
  const panel = await openNavigationPage(page, 'Messages');
  await expect(panel.getByRole('alert')).toBeVisible();
  expect(requests.opened).toEqual([]);
  await panel.getByRole('button', { name: 'Try again', exact: true }).press('Enter');
  await expect(panel.getByRole('button', { name: 'Close mailbox', exact: true })).toBeVisible();
  await expect(panel.getByRole('table', { name: 'Inbox', exact: true })).toBeVisible();
  expect(requests.opened).toEqual([{}]);
});

test('leaving Messages during session creation closes the late session', async ({ page }) => {
  const { requests } = await installVoiceFixture(page);
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route('**' + mount + '/voice-messaging/sessions/', async route => {
    if (route.request().method() === 'POST') {
      started.resolve();
      await release.promise;
    }
    return route.fallback();
  });
  try {
    await page.goto('/');
    const panel = await openNavigationPage(page, 'Messages');
    await expect(panel.getByText('Loading', { exact: true })).toBeVisible();
    await started.promise;
    await page.getByRole('main').getByRole('button', { name: 'Back', exact: true }).press('Enter');
    await expect(page.getByRole('banner')).toBeVisible();
    release.resolve();
    await expect.poll(() => requests.closed).toHaveLength(1);
    expect(requests.opened).toEqual([{}]);
  } finally {
    release.resolve();
  }
});

test('a late mailbox session rejection does not interrupt a newly opened inbox', async ({ page }) => {
  const { requests } = await installVoiceFixture(page);
  const collection = mount + '/voice-messaging/sessions/';
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  let first = true;
  await page.route('**' + collection, async route => {
    if (!first || route.request().method() !== 'POST') return route.fallback();
    first = false;
    started.resolve();
    await release.promise;
    return route.fulfill({ status: 403, json: { error: 'forbidden' } });
  });
  try {
    await page.goto('/');
    await openNavigationPage(page, 'Messages');
    await started.promise;
    await page.getByRole('main').getByRole('button', { name: 'Back', exact: true }).press('Enter');
    await expect(page.getByRole('banner')).toBeVisible();
    const inbox = await openNavigationPage(page, 'Messages');
    await expect(inbox.getByRole('table', { name: 'Inbox', exact: true })).toBeVisible();
    const denied = page.waitForResponse(response => response.status() === 403 &&
      new URL(response.url()).pathname === collection && response.request().method() === 'POST');
    release.resolve();
    await (await denied).finished();
    await expect(inbox.getByRole('table', { name: 'Inbox', exact: true })).toBeVisible();
    await expect(inbox.getByRole('alert')).toHaveCount(0);
    expect(requests.opened).toEqual([{}]);
    expect(requests.closed).toEqual([]);
  } finally {
    release.resolve();
  }
});

test('Messages clears a genuine audio failure when the same player can play again', async ({ page }) => {
  const { messages } = await installVoiceFixture(page);
  let unavailable = true;
  const source = messages[0]._links['rpt:voice-audio'].href;
  await page.route('**' + source, route => unavailable ? route.fulfill({ status: 503 }) : route.fallback());
  const panel = await openMailbox(page);
  const openPlayer = async () => {
    await panel.getByRole('button', { name: /^Actions for message received/ }).first().press('Enter');
    await page.getByRole('menuitem', { name: 'Play', exact: true }).press('Enter');
  };
  await openPlayer();
  const player = page.getByRole('dialog', { name: 'Play', exact: true });
  const audio = player.locator('audio');
  const failure = player.getByRole('alert').filter({ hasText: /^Unable to play media\.$/ });
  await expect(failure).toBeVisible();
  await expect(audio).toHaveAttribute('controls', '');
  unavailable = false;
  await audio.evaluate(element => { element.load(); });
  await expect.poll(() => audio.evaluate(element => element.currentTime)).toBeGreaterThan(0);
  await expect(failure).toHaveCount(0);
  await audio.evaluate(element => element.pause());
  await player.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  await expect(player).toHaveCount(0);
  await openPlayer();
  const heading = player.getByRole('heading', { name: 'Play', exact: true });
  await expect(heading).toBeFocused();
  await heading.press('Escape');
  await expect(player).toHaveCount(0);
  await panel.getByRole('button', { name: 'Close mailbox', exact: true }).press('Enter');
});

async function installVoiceCapture(page, denyFirst = false, input = {}) {
  await page.addInitScript(({ denyFirst, input }) => {
    const capture = { requests: [], sampleRates: [], recordings: [] };
    window.voiceFixtureCapture = capture;
    const Context = window.AudioContext;
    window.AudioContext = class extends Context {
      constructor(options) {
        super(options);
        capture.sampleRates.push(this.sampleRate);
      }
    };
    const Worklet = window.AudioWorkletNode;
    window.AudioWorkletNode = class extends Worklet {
      constructor(...options) {
        super(...options);
        const recording = { chunks: 0, signalChunks: 0 };
        capture.recordings.push(recording);
        this.port.addEventListener('message', event => {
          recording.chunks++;
          if (event.data.some(sample => Math.abs(sample) > 0.01)) recording.signalChunks++;
          if (input.dropFrames) event.stopImmediatePropagation();
        });
        this.port.start();
      }
    };
    Object.defineProperty(navigator.mediaDevices, 'getUserMedia', { value: async options => {
      capture.requests.push(options);
      if (denyFirst && capture.requests.length === 1) throw new DOMException('Fixture microphone denied', 'NotAllowedError');
      const context = new Context(input.sampleRate ? { sampleRate: input.sampleRate } : undefined);
      await context.resume();
      const source = context.createOscillator();
      if (input.tone) source.frequency.value = input.tone;
      const level = context.createGain();
      const sink = context.createMediaStreamDestination();
      level.gain.value = 0.1;
      source.connect(level).connect(sink);
      source.start();
      capture.track = sink.stream.getAudioTracks()[0];
      return sink.stream;
    } });
  }, { denyFirst, input });
}

test('Messages requests microphone access only on Record and sends completed private audio', async ({ page }) => {
  const { requests } = await installVoiceFixture(page);
  await installVoiceCapture(page, true);
  const attempts = [];
  await page.route('**/voice-messaging/sessions/*/deposits/', route => {
    if (route.request().method() !== 'POST') return route.fallback();
    attempts.push(route.request().postDataJSON());
    if (attempts.length === 1) return route.fulfill({ status: 422, json: { code: 'invalid_value' } });
    return route.fallback();
  });

  const panel = await openMailbox(page);
  await panel.getByRole('button', { name: 'Leave a message', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Leave a message', exact: true });
  const send = dialog.getByRole('button', { name: 'Send', exact: true });
  await dialog.getByLabel('Destination mailbox number').fill('0052');
  await expect(send).toBeDisabled();
  expect(await page.evaluate(() => window.voiceFixtureCapture.requests)).toEqual([]);
  await dialog.getByRole('button', { name: 'Record', exact: true }).press('Enter');
  await expect(dialog.getByRole('alert')).toHaveText('The microphone could not start recording.');
  await expect(send).toBeDisabled();
  await dialog.getByRole('button', { name: 'Record', exact: true }).press('Enter');
  await expect.poll(() => page.evaluate(() => window.voiceFixtureCapture.recordings[0]?.chunks ?? 0))
    .toBeGreaterThan(3);
  await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  expect(await page.evaluate(() => window.voiceFixtureCapture.track.readyState)).toBe('ended');
  expect(attempts).toHaveLength(0);
  await expect(panel.getByRole('status')).toHaveCount(0);

  await panel.getByRole('button', { name: 'Leave a message', exact: true }).press('Enter');
  await dialog.getByLabel('Destination mailbox number').fill('0052');
  await dialog.getByRole('button', { name: 'Record', exact: true }).press('Enter');
  await expect.poll(() => page.evaluate(() => window.voiceFixtureCapture.recordings[1]?.signalChunks ?? 0))
    .toBeGreaterThan(1);
  await dialog.getByRole('button', { name: 'Stop recording', exact: true }).press('Enter');
  expect(await page.evaluate(() => window.voiceFixtureCapture.track.readyState)).toBe('ended');
  await expect(send).toBeEnabled();
  expect(requests.deposits).toEqual([]);
  await send.press('Enter');
  await expect(dialog.getByRole('alert')).toBeVisible();
  await expect(send).toBeEnabled();
  expect(requests.deposits).toEqual([]);
  await send.press('Enter');
  await expect(panel.getByRole('status')).toHaveText('Message sent');
  expect(requests.deposits).toHaveLength(1);
  const [deposit] = requests.deposits;
  expect(attempts).toEqual([deposit, deposit]);
  expect(Object.keys(deposit).sort()).toEqual(['number', 'pcm_s16le_8000']);
  expect(deposit.number).toBe('0052');
  const samples = Buffer.from(deposit.pcm_s16le_8000, 'base64');
  expect(samples.length).toBeGreaterThan(0);
  expect(samples.length % 2).toBe(0);
  expect(samples.some(sample => sample !== 0)).toBe(true);
});

test('Messages leaves Send disabled if the audio capture produces no frames', async ({ page }) => {
  const { requests } = await installVoiceFixture(page);
  await installVoiceCapture(page, false, { dropFrames: true });
  const panel = await openMailbox(page);
  await panel.getByRole('button', { name: 'Leave a message', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Leave a message', exact: true });
  const record = dialog.getByRole('button', { name: 'Record', exact: true });
  const send = dialog.getByRole('button', { name: 'Send', exact: true });
  await dialog.getByLabel('Destination mailbox number').fill('0052');
  await record.press('Enter');
  await expect.poll(() => page.evaluate(() => window.voiceFixtureCapture.recordings[0]?.chunks ?? 0))
    .toBeGreaterThan(3);
  await dialog.getByRole('button', { name: 'Stop recording', exact: true }).press('Enter');
  await expect(record).toBeEnabled();
  await expect(send).toBeDisabled();
  expect(await page.evaluate(() => window.voiceFixtureCapture.track.readyState)).toBe('ended');
  await dialog.locator('form').evaluate(form => form.requestSubmit());
  await expect(dialog).toBeVisible();
  expect(requests.deposits).toEqual([]);
});

for (const [scope, sampleRate] of [['site', 48000], ['port', 8000]]) {
  test('Periodic Announcements records and saves only to the selected ' + scope, async ({ page }) => {
    const site = mount + '/configuration/site/';
    const selected = mount + '/configuration/ports/' + port + '/';
    const owner = scope === 'site' ? site : selected;
    const collection = owner + 'telemetry/announcements/';
    const routePath = '/voice-messaging/announcements/';
    const createHref = mount + routePath;
    const id = '0e59091a-8634-4ae4-9ed9-48dfe7dfeafb';
    const member = collection + id + '/';
    const other = scope === 'site' ? selected : site;
    const otherCollection = other + 'telemetry/announcements/';
    const otherId = 'c7bf1776-eb52-4553-b96c-e616e2393f95';
    const otherMember = otherCollection + otherId + '/';
    const roll = {
      [owner]: hal(owner, { id: scope === 'port' ? port : undefined, configuration: { name: 'Fixture radio' },
        _links: { 'rpt:announcements': link(collection) } }),
      [other]: hal(other, { id: scope === 'site' ? port : undefined, configuration: { name: 'Other radio' },
        _links: { 'rpt:announcements': link(otherCollection) } }),
      [collection]: hal(collection, { _links: { item: link(member) } }),
      [otherCollection]: hal(otherCollection, { _links: { item: link(otherMember) } }),
      [member]: hal(member, { id, key: 'net-notice', configuration: { name: 'Net notice', timing: { interval_ms: 300_000 } } }),
      [otherMember]: hal(otherMember, { id: otherId, key: 'other-notice', configuration: { name: 'Other notice' } }),
    };
    const saves = [];
    const upload = scope === 'site';
    const wideband = sampleRate === 48000;
    const configurationWrites = [];
    const announcementCreate = { requestBody: { content: { 'application/hal+json': { schema: {
      type: 'object', title: 'announcement', properties: { key: { type: 'string' }, configuration: { type: 'object', properties: {
        file_contents: { type: 'string', maxLength: 4096 },
      } } },
    } } } } };
    const captureCreate = wideband ? { requestBody: { content: { 'application/hal+json': { schema: {
      type: 'object', properties: { pcm_s16le_8000: { type: 'string' }, pcm_s16le_48000: { type: 'string' } },
    } } } } } : create;
    await installAccessFixture(page, { 'rpt:recorded-announcements': link(createHref) }, {
      [routePath]: { get: {}, post: captureCreate },
      [collection.slice(mount.length)]: { get: {}, ...(upload && { post: announcementCreate }) },
    }, roll);
    await page.route('**' + collection, route => {
      if (route.request().method() === 'GET') return route.fulfill({ headers: { ETag: '"announcement-list"' }, json: roll[collection] });
      configurationWrites.push(route.request().postDataJSON());
      return route.fulfill({ status: 400 });
    });
    await installVoiceCapture(page, false, wideband ? { sampleRate: 44100, tone: 6000 } : {});
    await page.route('**' + createHref, route => {
      const request = route.request();
      expect(request.method()).toBe('POST');
      saves.push(request.postDataJSON());
      return route.fulfill({ status: 201, json: hal(createHref, { _links: { 'rpt:announcement': link(member) } }) });
    });

    await page.goto('/?view=configuration&task=announcements' + (scope === 'port' ? '&port=' + port : ''));
    await expect(page.getByRole('button', { name: 'Record Announcement', exact: true })).toHaveCount(0);
    const open = page.getByRole('button', { name: 'Add announcement', exact: true });
    await open.press('Enter');
    const dialog = page.getByRole('dialog', { name: 'Add announcement', exact: true });
    const choice = dialog.getByRole('combobox', { name: 'Announcement', exact: true });
    const minutes = dialog.getByLabel('Repeat interval (minutes)', { exact: true });
    const save = dialog.getByRole('button', { name: 'Save', exact: true });
    const soundFile = dialog.getByRole('button', { name: 'Sound file', exact: true });
    if (upload) {
      await expect(soundFile).toHaveAttribute('aria-pressed', 'true');
      await expect(dialog.getByRole('group', { name: 'Sound file', exact: true })
        .getByRole('button', { name: 'Record', exact: true })).toBeVisible();
      await dialog.locator('summary').filter({ hasText: /^Sound file$/ }).press('Enter');
      await dialog.getByLabel('Upload sound file').setInputFiles({ name: 'fixture.wav', mimeType: 'audio/wav', buffer: wav(0.05) });
      await expect(dialog.locator('audio[aria-label="Audio preview"]')).toBeVisible();
    } else await expect(soundFile).toHaveCount(0);
    expect(await page.evaluate(() => window.voiceFixtureCapture.requests)).toEqual([]);
    const record = async (switchToFile = false) => {
      const recording = await page.evaluate(() => window.voiceFixtureCapture.recordings.length);
      await dialog.getByRole('button', { name: 'Record', exact: true }).press('Enter');
      await expect(choice.locator('option')).toHaveText(['New announcement', 'Net notice']);
      await expect(save).toBeDisabled();
      await expect.poll(() => page.evaluate(index => window.voiceFixtureCapture.recordings[index]?.signalChunks ?? 0, recording))
        .toBeGreaterThan(3);
      if (switchToFile) {
        await soundFile.press('Enter');
        await expect(dialog.locator('audio[aria-label="Audio preview"]')).toBeVisible();
        expect(await page.evaluate(() => window.voiceFixtureCapture.track.readyState)).toBe('ended');
        await dialog.getByRole('button', { name: 'Record', exact: true }).press('Enter');
        await expect(dialog.getByRole('button', { name: 'Record again', exact: true })).toBeVisible();
      } else await dialog.getByRole('button', { name: 'Stop recording', exact: true }).press('Enter');
      await expect(save).toBeEnabled();
      expect(await page.evaluate(() => window.voiceFixtureCapture.track.readyState)).toBe('ended');
    };

    await record(upload);
    if (upload) {
      const requests = await page.evaluate(() => window.voiceFixtureCapture.requests.length);
      await soundFile.press('Enter');
      await expect(dialog.locator('audio[aria-label="Audio preview"]')).toBeVisible();
      await dialog.getByRole('button', { name: 'Record', exact: true }).press('Enter');
      await expect(dialog.getByRole('button', { name: 'Record again', exact: true })).toBeVisible();
      expect(await page.evaluate(() => window.voiceFixtureCapture.requests.length)).toBe(requests);
    }
    await dialog.getByRole('button', { name: 'Discard', exact: true }).press('Enter');
    await expect(dialog).toHaveCount(0);
    await expect(open).toBeFocused();
    expect(saves).toEqual([]);

    await open.press('Enter');
    await record();
    if (scope === 'port') await choice.selectOption({ label: 'Net notice' });
    await minutes.fill('17');
    await expect(save).toHaveCount(1);
    await expect(dialog.getByRole('button', { name: 'Discard', exact: true })).toHaveCount(1);
    await save.press('Enter');
    await expect(dialog).toHaveCount(0);
    expect(saves).toHaveLength(1);
    expect(configurationWrites).toEqual([]);
    const captureField = 'pcm_s16le_' + sampleRate;
    expect(Object.keys(saves[0]).filter(key => key.startsWith('pcm_s16le_'))).toEqual([captureField]);
    const { [captureField]: pcm, ...fields } = saves[0];
    expect(fields).toEqual(scope === 'port' ? { port, member: id, minutes: 17 } : { minutes: 17 });
    expect(await page.evaluate(() => window.voiceFixtureCapture.requests)).toEqual(Array(2).fill({
      audio: { channelCount: 1, autoGainControl: false, echoCancellation: false, noiseSuppression: false, voiceIsolation: false },
    }));
    const samples = Buffer.from(pcm, 'base64');
    expect(samples.length).toBeGreaterThan(100);
    expect(samples.length % 2).toBe(0);
    expect(samples.some(value => value !== 0)).toBe(true);
    if (wideband) {
      expect(await page.evaluate(() => window.voiceFixtureCapture.sampleRates)).toEqual([48000, 48000]);
      const signal = Array.from({ length: samples.length / 2 }, (_, index) => samples.readInt16LE(index * 2));
      const blockSize = 128;
      let strongest = [];
      let energy = 0;
      // Check the tone in a steady block without counting silent capture gaps as low pitch.
      for (let start = 0; start + blockSize <= signal.length; start += blockSize) {
        const block = signal.slice(start, start + blockSize);
        const power = block.reduce((sum, sample) => sum + sample ** 2, 0);
        if (power > energy) { strongest = block; energy = power; }
      }
      const phase = 2 * Math.PI * 6000 / sampleRate;
      const sine = strongest.reduce((sum, sample, index) => sum + sample * Math.sin(index * phase), 0);
      const cosine = strongest.reduce((sum, sample, index) => sum + sample * Math.cos(index * phase), 0);
      expect(2 * (sine ** 2 + cosine ** 2) / (blockSize * energy)).toBeGreaterThan(0.8);
    }
    await expect(page.getByText(id, { exact: true })).toHaveCount(0);
  });
}

test('limited administrators can edit users without account or port lifecycle controls', async ({ page }) => {
  const users = '/access/users/';
  const keys = '/access/api-keys/';
  const userHref = mount + users + 'operator/';
  const usersList = list(mount + users, [
    hal(userHref, { username: 'operator', managed: true, enabled: true, etag: '"user-revision"' }),
    hal(mount + users + 'second/', { username: 'second', managed: true, enabled: true }),
  ]);
  await installAccessFixture(page, {
    'rpt:access-users': link(mount + users), 'rpt:api-keys': link(mount + keys),
    'rpt:access-roles': link(mount + '/access/roles/'),
    'rpt:access-role-groups': link(mount + '/access/role-groups/'),
  }, {}, {
    [mount + users]: usersList,
    [mount + keys]: list(mount + keys, []),
    [mount + '/access/roles/']: list(mount + '/access/roles/', []),
    [mount + '/access/role-groups/']: list(mount + '/access/role-groups/', []),
  }, { account_lifecycle: false, port_management: false, system_administration: false, issue_api_keys: false });

  await page.goto('/');
  const card = page.getByRole('group', { name: '2 m repeater', exact: true });
  await expect(card).toBeVisible();
  await expect(page.getByRole('button', { name: 'Add Port', exact: true })).toHaveCount(0);
  await card.getByRole('button', { name: /Actions for/ }).press('Enter');
  await expect(card.getByRole('menuitem', { name: /Remove/ })).toHaveCount(0);
  await card.getByRole('button', { name: /Actions for/ }).press('Escape');
  await openNavigationPage(page, 'Controller Settings');
  const categories = page.getByRole('navigation', { name: 'Settings categories', exact: true });
  await categories.getByRole('button', { name: 'Ports', exact: true }).press('Enter');
  await expect(categories.getByRole('button', { name: '2 m repeater', exact: true })).toBeVisible();
  await expect(categories.getByRole('button', { name: 'Add Port', exact: true })).toHaveCount(0);
  const panel = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  await expect(panel.getByRole('rowheader', { name: 'operator', exact: true })).toBeVisible();
  await expect(panel.getByRole('button', { name: 'Add user', exact: true })).toHaveCount(0);
  await expect(panel.getByRole('button', { name: 'Create API key', exact: true })).toHaveCount(0);
  const editor = await profileAction(page, panel, 'operator', true);
  await expect(editor.getByLabel('New password')).toHaveAttribute('type', 'password');
});

test('removing a managed login confirms its identity and preserves the last account', async ({ page }) => {
  const users = '/access/users/';
  const roles = '/access/roles/';
  const groups = '/access/role-groups/';
  const member = mount + users + 'netoperator/';
  const owner = hal(mount + users + 'owner/', { username: 'owner', managed: false, etag: '"owner"' });
  const allowed = hal(member, { username: 'netoperator', managed: true, etag: '"operator-v1"' });
  const removals = [];
  await installAccessFixture(page, {
    'rpt:access-users': link(mount + users), 'rpt:access-roles': link(mount + roles),
    'rpt:access-role-groups': link(mount + groups),
  }, { [users + '{username}/']: { get: {}, delete: conditional } }, {
    [mount + roles]: list(mount + roles, []), [mount + groups]: list(mount + groups, []),
  }, { account_administration: true, account_lifecycle: true });
  await page.route('**' + mount + users, route => route.fulfill({
    json: list(mount + users, removals.length ? [owner] : [owner, allowed, { username: 'missing-member-link' }]),
  }));
  await page.route('**' + member, route => {
    expect(route.request().method()).toBe('DELETE');
    removals.push(route.request().headers()['if-match']);
    return route.fulfill({ status: 204 });
  });
  await page.goto('/');
  const panel = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  await expect(panel.getByRole('rowheader', { name: 'missing-member-link' })).toHaveCount(0);
  const actions = panel.getByRole('button', { name: /Actions for.*netoperator/ });
  const confirm = page.getByRole('dialog', { name: 'Remove', exact: true });
  for (const choice of ['Cancel', 'Remove']) {
    await actions.press('Enter');
    await page.getByRole('menuitem', { name: 'Remove', exact: true }).press('Enter');
    await expect(confirm.getByText('netoperator', { exact: true })).toBeVisible();
    await expect(confirm.getByText('This removes the Linux login and keeps the user’s files.')).toBeVisible();
    await confirm.getByRole('button', { name: choice, exact: true }).press('Enter');
    await expect(confirm).toHaveCount(0);
    if (choice === 'Cancel') expect(removals).toEqual([]);
  }
  expect(removals).toEqual(['"operator-v1"']);
  await expect(panel.getByRole('table', { name: 'Linux users' }).getByRole('rowheader')).toHaveText(['owner']);
});

test('editing a role preserves system grants the signed-in administrator cannot change', async ({ page }) => {
  const roles = '/access/roles/';
  const member = mount + roles + 'test-role/';
  const grants = [{ permission: 'sudo' }, { permission: 'system_administration' }];
  const role = hal(member, { id: 'test-role', name: 'Technical lead', etag: '"role-v1"', grants });
  const updates = [];
  await installAccessFixture(page, { 'rpt:access-roles': link(mount + roles) }, {
    [roles + '{id}/']: { get: {}, patch },
  }, { [mount + roles]: list(mount + roles, [role]) }, {
    account_administration: true, system_administration: false,
  });
  await page.route('**' + member, route => {
    expect(route.request().method()).toBe('PATCH');
    expect(route.request().headers()['if-match']).toBe('"role-v1"');
    updates.push(route.request().postDataJSON());
    return route.fulfill({ json: role });
  });
  await page.goto('/');
  const panel = await openNavigationPage(page, 'System Settings', 'Roles');
  const editor = await profileAction(page, panel, 'Technical lead');
  for (const name of ['Full sudo access', 'Manage the appliance and delegate system administration']) {
    const grant = editor.getByRole('checkbox', { name, exact: true });
    await expect(grant).toBeDisabled();
    await expect(grant).toBeChecked();
  }
  await editor.getByRole('group', { name: '2 m repeater', exact: true }).getByRole('checkbox', { name: 'Listen', exact: true }).check();
  await editor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(editor).toHaveCount(0);
  expect(updates).toEqual([[
    { op: 'add', path: '/name', value: 'Technical lead' },
    { op: 'add', path: '/grants', value: [{ permission: 'radio_listen', port }, ...grants] },
  ]]);
});

const unnamedPortHref = mount + '/configuration/ports/' + port + '/';
const unnamedPort = hal(unnamedPortHref, { id: port, key: port, configuration: { name: port } });

test('removing a mailbox keeps role assignments and waits for its conditional save', async ({ page }) => {
  const users = '/access/users/';
  const roles = '/access/roles/';
  const groups = '/access/role-groups/';
  const member = mount + users + 'operator/';
  const roleId = '20598305-a86b-4e20-840c-0cb22a5c9c1b';
  const record = { username: 'operator', enabled: true, roles: [roleId], role_groups: [] };
  let user = hal(member, { ...record, etag: '"user-v1"', mailbox: {
    number: '0419', callsign: 'N0CALL', pin_configured: true, announcement_ports: [port],
  } });
  await installAccessFixture(page, {
    'rpt:access-users': link(mount + users), 'rpt:access-roles': link(mount + roles),
    'rpt:access-role-groups': link(mount + groups),
  }, { [users + '{username}/']: { get: {}, patch } }, {
    [mount + roles]: list(mount + roles, [hal(mount + roles + roleId + '/', { id: roleId, name: 'Operator' })]),
    [mount + groups]: list(mount + groups, []),
    [unnamedPortHref]: unnamedPort,
  }, { account_administration: true, account_lifecycle: false });
  await page.route('**' + mount + users, route => route.fulfill({ json: list(mount + users, [user]) }));
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const updates = [];
  await page.route('**' + member, async route => {
    expect(route.request().method()).toBe('PATCH');
    updates.push({ etag: route.request().headers()['if-match'], body: route.request().postDataJSON() });
    started.resolve();
    await release.promise;
    user = hal(member, { ...record, etag: '"user-v2"' });
    return route.fulfill({ json: user });
  });

  await page.goto('/');
  const panel = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  const opener = panel.getByRole('button', { name: /Edit.*operator/ });
  const editor = await profileAction(page, panel, 'operator', true);
  await page.keyboard.press('Escape');
  await expect(editor).toHaveCount(0);
  await expect(opener).toBeFocused();
  await profileAction(page, panel, 'operator', true);
  await expect(editor.getByRole('group', { name: 'Unread announcements', exact: true })
    .getByRole('checkbox', { name: 'Unnamed port', exact: true })).toBeChecked();
  await editor.getByLabel('Mailbox number', { exact: true }).clear();
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  try {
    await save.press('Enter');
    await started.promise;
    await expect(save).toBeDisabled();
    await page.keyboard.press('Escape');
    await expect(editor).toBeVisible();
  } finally {
    release.resolve();
  }
  await expect(editor).toHaveCount(0);
  await expect(panel.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'operator', exact: true }) })
    .getByRole('cell', { name: 'None', exact: true })).toBeVisible();
  expect(updates).toEqual([{ etag: '"user-v1"', body: [
    { op: 'add', path: '/roles', value: [roleId] },
    { op: 'add', path: '/role_groups', value: [] },
    { op: 'add', path: '/enabled', value: true },
    { op: 'add', path: '/mailbox', value: null },
  ] }]);
});

test('a failed role roster can be reopened and a new role grants only the selected port permission', async ({ page }) => {
  const roles = '/access/roles/';
  const collection = mount + roles;
  const roleId = '20598305-a86b-4e20-840c-0cb22a5c9c1b';
  const grants = [{ permission: 'radio_listen', port }];
  const created = hal(collection + roleId + '/', { id: roleId, name: 'Local listener', grants, etag: '"role-v1"' });
  let available = false;
  const writes = [];
  await installAccessFixture(page, { 'rpt:access-roles': link(collection) }, {
    [roles]: { get: {}, post: create },
  }, { [unnamedPortHref]: unnamedPort }, { account_administration: true, system_administration: false });
  await page.route('**' + collection, route => {
    if (route.request().method() === 'POST') {
      writes.push(route.request().postDataJSON());
      return route.fulfill({ status: 201, json: created });
    }
    if (!available) return route.fulfill({ status: 503, json: { error: 'unavailable' } });
    return route.fulfill({ json: list(collection, writes.length ? [created] : []) });
  });

  await page.goto('/');
  const panel = await openNavigationPage(page, 'System Settings', 'Roles');
  const notice = panel.getByRole('alert').getByText('The controller request failed.', { exact: true });
  await expect(notice).toBeFocused();
  await expect(panel.getByRole('button', { name: 'Add role', exact: true })).toHaveCount(0);
  expect(writes).toEqual([]);
  await openNavigationPage(page, 'Home');
  available = true;
  await openNavigationPage(page, 'System Settings', 'Roles');
  await panel.getByRole('button', { name: 'Add role', exact: true }).press('Enter');
  const editor = page.getByRole('dialog', { name: 'Add role', exact: true });
  await editor.getByLabel('Name', { exact: true }).fill('Local listener');
  for (const name of ['Full sudo access', 'Manage the appliance and delegate system administration']) {
    const option = editor.getByRole('checkbox', { name, exact: true });
    await expect(option).toBeDisabled();
    await expect(option).not.toBeChecked();
  }
  await editor.getByRole('group', { name: 'Unnamed port', exact: true })
    .getByRole('checkbox', { name: 'Listen', exact: true }).check();
  await editor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(editor).toHaveCount(0);
  await expect(panel.getByRole('rowheader', { name: 'Local listener', exact: true })).toBeVisible();
  expect(writes).toEqual([{ name: 'Local listener', grants }]);
});
