import { expect, test } from './runner.js';
import { installFixture, openNavigationPage } from './fixture.js';

const base = '/api/v1';
const users = '/access/users/';
const keys = '/access/api-keys/';
const link = href => ({ href });
const item = (href, fields) => ({ ...fields, _links: { self: link(href) } });
const roster = items => ({ _embedded: { items } });
const acceptsJson = { requestBody: { content: { 'application/hal+json': {} } } };

async function legacyAccess(page, paths, links, permissions) {
  await installFixture(page, { resources: {
    [base + '/']: { permissions, _links: {
      'rpt:site': link(base + '/configuration/site/'),
      'rpt:ports': link(base + '/configuration/ports/'),
      'rpt:status': link(base + '/status/'),
      describedby: link(base + '/openapi.json'),
      ...links,
    } },
    [base + '/openapi.json']: { servers: [{ url: base }], paths },
  } });
}

test('legacy account controls add a user, reset a password, and remove only a managed user', async ({ page }) => {
  const owner = item(base + users + 'owner/', { username: 'owner' });
  const newUser = item(base + users + 'operator/', { username: 'operator', managed: true });
  const requests = [];
  let list = [owner];
  let releasePasswordReset;
  const passwordResetReleased = new Promise(resolve => { releasePasswordReset = resolve; });
  await legacyAccess(page, {
    [users]: { get: {}, post: acceptsJson },
    [users + '{username}/']: { put: acceptsJson, delete: {} },
  }, { 'rpt:access-users': link(base + users) });
  await page.route('**' + base + users, async route => {
    if (route.request().method() === 'GET') return route.fulfill({ json: roster(list) });
    requests.push(['add', route.request().postDataJSON()]);
    list = [...list, newUser];
    return route.fulfill({ status: 201, json: newUser });
  });
  await page.route('**' + base + users + 'operator/', async route => {
    if (route.request().method() === 'PUT') {
      requests.push(['reset', route.request().postDataJSON()]);
      await passwordResetReleased;
    } else {
      requests.push(['remove']);
      list = [owner];
    }
    return route.fulfill({ status: 204 });
  });

  await page.goto('/');
  const settings = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  const protectedUser = settings.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'owner' }) });
  await expect(protectedUser.getByText('Protected account')).toBeVisible();
  await expect(protectedUser.getByRole('button')).toHaveCount(0);
  await settings.getByRole('button', { name: 'Add user', exact: true }).press('Enter');
  const add = page.getByRole('dialog', { name: 'Add user', exact: true });
  await add.getByLabel('Username').fill('operator');
  await add.getByLabel('New password').fill('fixture-initial-password');
  await add.getByRole('button', { name: 'Add user', exact: true }).press('Enter');
  await expect(add).toHaveCount(0);

  const resetPassword = settings.getByRole('button', { name: 'Reset password', exact: true });
  await resetPassword.press('Enter');
  const reset = page.getByRole('dialog', { name: 'Reset password', exact: true });
  await reset.getByLabel('New password').press('Escape');
  await expect(reset).toHaveCount(0);
  await expect(resetPassword).toBeFocused();
  await resetPassword.press('Enter');
  await reset.getByLabel('New password').fill('fixture-updated-password');
  try {
    await reset.getByRole('button', { name: 'Reset password', exact: true }).press('Enter');
    await expect(reset.getByRole('button', { name: 'Cancel', exact: true })).toBeDisabled();
    await expect(reset.getByLabel('New password')).toHaveValue('');
    await expect.poll(() => requests.filter(([method]) => method === 'reset').length).toBe(1);
    await reset.getByLabel('New password').fill('fixture-pending-password');
    await reset.locator('form').evaluate(form => form.requestSubmit());
    expect(requests.filter(([method]) => method === 'reset')).toHaveLength(1);
    await page.keyboard.press('Escape');
    await expect(reset).toBeVisible();
  } finally {
    releasePasswordReset();
  }
  await expect(reset).toHaveCount(0);

  const operator = settings.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'operator' }) });
  await operator.getByRole('button', { name: 'Remove user', exact: true }).press('Enter');
  const remove = page.getByRole('dialog', { name: 'Remove user', exact: true });
  await expect(remove.getByText('operator', { exact: true })).toBeVisible();
  await remove.getByRole('button', { name: 'Remove user', exact: true }).press('Enter');
  await expect(remove).toHaveCount(0);
  await expect(settings.getByRole('rowheader', { name: 'operator' })).toHaveCount(0);
  expect(requests).toEqual([
    ['add', { username: 'operator', password: 'fixture-initial-password' }],
    ['reset', { password: 'fixture-updated-password' }],
    ['remove'],
  ]);
});

test('API key issuance shows the credential once and revocation refreshes the roster', async ({ page }) => {
  const key = item(base + keys + 'receiver/', { name: 'Receiver app' });
  let list = [];
  let issueRequests = 0;
  await legacyAccess(page, {
    [keys]: { get: {}, post: acceptsJson },
    [keys + '{id}/']: { delete: {} },
  }, { 'rpt:api-keys': link(base + keys) });
  await page.route('**' + base + keys, async route => {
    if (route.request().method() === 'GET') return route.fulfill({ json: roster(list) });
    expect(route.request().postDataJSON()).toEqual({ name: 'Receiver app' });
    issueRequests += 1;
    if (issueRequests === 1) return route.fulfill({ status: 201, json: key });
    list = [key];
    return route.fulfill({ status: 201, json: { ...key, token: 'fixture-key-once' } });
  });
  await page.route('**' + base + keys + 'receiver/', async route => {
    expect(route.request().method()).toBe('DELETE');
    list = [];
    return route.fulfill({ status: 204 });
  });

  await page.goto('/');
  const settings = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  await expect(settings.getByText('No API keys', { exact: true })).toBeVisible();
  await settings.getByRole('button', { name: 'Create API key', exact: true }).press('Enter');
  const form = page.getByRole('dialog', { name: 'Create API key', exact: true });
  await form.getByLabel('Name', { exact: true }).fill('Receiver app');
  await form.getByRole('button', { name: 'Create API key', exact: true }).press('Enter');
  await expect(form.getByRole('alert')).toBeVisible();
  await form.getByRole('button', { name: 'Create API key', exact: true }).press('Enter');
  const receipt = page.getByRole('dialog', { name: 'API key created', exact: true });
  await expect(receipt.getByRole('heading')).toBeFocused();
  await expect(receipt.getByRole('textbox')).toHaveValue('fixture-key-once');
  await receipt.getByRole('button', { name: 'Done', exact: true }).press('Enter');
  await expect(receipt).toHaveCount(0);
  await expect(settings.getByText('fixture-key-once')).toHaveCount(0);
  await expect(settings.getByRole('rowheader', { name: 'Receiver app' })).toBeVisible();

  const keyRow = settings.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'Receiver app' }) });
  const revokeKey = keyRow.getByRole('button', { name: 'Revoke API key', exact: true });
  await revokeKey.press('Enter');
  const revoke = page.getByRole('dialog', { name: 'Revoke API key', exact: true });
  const cancel = revoke.getByRole('button', { name: 'Cancel', exact: true });
  const reopen = await revokeKey.elementHandle();
  await cancel.evaluate((button, opener) => {
    // The next activation can arrive before the native queued close event.
    button.click();
    opener.click();
  }, reopen);
  await expect(revoke).toBeVisible();
  await revoke.getByRole('button', { name: 'Cancel', exact: true }).press('Enter');
  await expect(revoke).toHaveCount(0);
  await revokeKey.press('Enter');
  await revoke.getByRole('button', { name: 'Revoke API key', exact: true }).press('Enter');
  await expect(revoke).toHaveCount(0);
  await expect(settings.getByText('No API keys', { exact: true })).toBeVisible();
  expect(issueRequests).toBe(2);
});

test('legacy access lists preserve a read failure and respect account lifecycle permissions', async ({ page }) => {
  const legacyUser = item(base + users + 'operator/', { username: 'operator', managed: true });
  await legacyAccess(page, {}, {
    'rpt:access-users': link(base + users), 'rpt:api-keys': link(base + keys),
  }, { account_edit: true, account_lifecycle: false, issue_api_keys: false });
  await page.route('**' + base + users, route => route.fulfill({ json: roster([legacyUser]) }));
  await page.route('**' + base + keys, route => route.fulfill({ status: 403, json: { error: 'forbidden' } }));

  await page.goto('/');
  const settings = await openNavigationPage(page, 'System Settings', 'Users and API Keys');
  await expect(settings.getByRole('rowheader', { name: 'operator' })).toBeVisible();
  await expect(settings.getByRole('button', { name: 'Reset password', exact: true })).toBeVisible();
  await expect(settings.getByRole('button', { name: 'Add user', exact: true })).toHaveCount(0);
  await expect(settings.getByRole('button', { name: 'Remove user', exact: true })).toHaveCount(0);
  await expect(settings.getByRole('button', { name: 'Create API key', exact: true })).toHaveCount(0);
  await expect(settings.getByRole('alert')).toBeVisible();
});
