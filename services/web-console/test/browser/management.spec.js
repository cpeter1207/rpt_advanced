import { test, expect } from './runner.js';
import { installFixture, homeHeading } from './fixture.js';
import AxeBuilder from '@axe-core/playwright';

const root = '/api/v1/management/';
const boot = '596b7de1-951b-49f5-a6d1-d201a3cd4625';
const backup = '59713887-f6e5-4e24-87c9-bf673cd8a39c';
const destination = '596dd6b0-6b6b-41db-af84-ec4dbae417ff';
const csrf = 'ab9eeb6c36f2497f98ec81fe67e60ca2';
const link = path => ({ href: root + path });
const command = name => ({ action: name });
const entry = { _links: Object.fromEntries(['health', 'operations', 'packages', 'backup-schedule', 'backups', 'backup-destination']
  .map(name => ['rpt:' + name, link(name + '/')]).concat([['describedby', link('openapi.json')]])) };
const api = { paths: Object.fromEntries(['operations/{boot_id}/{request_id}/', 'backup-schedule/', 'backup-destination/']
  .map(path => [root + path, { put: {
    parameters: ['If-Match', 'If-None-Match'].map(name => ({ in: 'header', name })),
    requestBody: { content: { 'application/hal+json': {} } },
  } }])) };

const button = (page, name) => page.getByRole('button', { name, exact: true });
async function management(page, options = {}) {
  await installFixture(page);
  if (options.down) await page.route('**/api/v1/', route => route.fulfill({ status: 502 }));
  await page.addInitScript(token => {
    const meta = document.createElement('meta');
    document.addEventListener('DOMContentLoaded', () => {
      meta.name = 'rpt-csrf-token';
      meta.content = token;
      document.head.append(meta);
    });
  }, csrf);
  const state = { requests: [], receipts: {}, writes: [], ...options };
  const records = {
    'backup-destination/': { configuration: { kind: 'local' },
      status: { ready: true, active_destination_id: destination, requested_destination_id: destination,
        profiles: [{ kind: 'smb', profile: 'media' }, { kind: 'onedrive', profile: 'office' }] } },
    'backup-schedule/': { configuration: { enabled: false, at: '' }, status: {} },
    'health/': { status: { ready: true, worker: true } },
    'packages/': { _embedded: { item: [
      { package_id: 'radio:arm64', installed_version: '1.2', candidate_version: '1.3', eligible: true, index_updated_at: 1710000000,
        _links: { 'rpt:upgrade': link('operations/') } },
      { package_id: 'held:all', installed_version: '2.1', candidate_version: null, eligible: false, held: true },
    ] }, _links: { next: link('packages/?page=revision.2') } },
    'packages/?page=revision.2': { _embedded: { item: [{ package_id: 'last:arm64', installed_version: '3.0' }] } },
    'backups/': { _embedded: { item: [{ backup_id: backup, destination_id: destination, trigger: 'manual',
      size: 12200, created_at: 1710000000, revision: boot, _links: { 'rpt:restore': link('operations/') } }] } },
    ...options.records,
  };
  await page.route('**/api/v1/management/**', async route => {
    const req = route.request();
    const url = new URL(req.url());
    const path = url.pathname.slice(root.length) + url.search;
    const headers = { ETag: '"observed"' };
    const send = (json, status = 200) => route.fulfill({ status, json, headers });
    state.requests.push(path);
    if (path === '') return send(state.entry ?? entry, state.authority);
    if (state.faults?.[path]) return send({}, state.faults[path]);
    if (state.faults?.receipt && req.method() === 'GET' && path.startsWith('operations/' + boot + '/')) {
      return send({}, state.faults.receipt);
    }
    if (path === 'openapi.json') return send(api);
    if (path === 'operations/') return send({ boot_id: boot, _links: {
      item: Object.keys(state.receipts).reverse().map(link),
      'rpt:request': { ...link('operations/' + boot + '/{request}/'), templated: true },
    } });
    if (req.method() === 'PUT') {
      const { configuration } = req.postDataJSON();
      state.writes.push({ path, configuration });
      expect(req.headers()['x-csrf-token']).toBe(csrf);
      expect(req.headers()['content-type']).toBe('application/hal+json');
      if (state.reject) return send({ error: { code: 'error' } }, state.reject);
      if (path.startsWith('operations/')) {
        expect(req.headers()['if-none-match']).toBe('*');
        expect(configuration.submitted).toBe(true);
        const response = { configuration, receipt: { state: 'queued' } };
        state.receipts[path] = response;
        if (state.lost) return route.abort();
        return send(response, 202);
      }
      expect(req.headers()['if-match']).toBe('"observed"');
      if (path === 'backup-schedule/') {
        records[path] = { configuration, status: { timezone: 'UTC', next_occurrence: 1831000000 } };
        return send(records[path]);
      }
      if (state.switchResponse) await state.switchResponse;
      const receipt = 'operations/' + boot + '/' + crypto.randomUUID() + '/';
      state.receipts[receipt] = { configuration, receipt: { state: 'succeeded' } };
      records[path].configuration = configuration;
      return send({ ...records[path], _links: { 'rpt:switch': link(receipt) } }, 202);
    }
    if (state.unavailable === path) return send({}, 503);
    if (state.receipts[path]) {
      const { configuration } = state.receipts[path];
      return send({ configuration, receipt: state.outcome ?? { state: 'succeeded' } });
    }
    return records[path] ? send(records[path]) : send({}, 404);
  });
  return state;
}
async function open(page) {
  await page.goto('/');
  await button(page, 'System Management').click();
  await expect(page.getByRole('heading', { level: 1, name: 'System Management' })).toBeFocused();
}
async function confirm(page, name) {
  await button(page, name).click();
  await button(page.getByRole('dialog'), 'Confirm').click();
}

test('independent discovery and a single boot-scoped operation across controller and management downtime', async ({ page }) => {
  const state = await management(page, { down: true, lost: true, outcome: { state: 'running' } });
  await open(page);
  await button(page, 'Restart controller').click();
  await page.keyboard.press('Escape');
  await expect(button(page, 'Restart controller')).toBeFocused();
  expect(state.writes).toHaveLength(0);
  await confirm(page, 'Restart controller');
  await expect(page.getByText('Running', { exact: true })).toBeVisible();
  const [{ path, configuration }] = state.writes;
  expect(configuration.action).toEqual(command('restart_controller'));
  expect(path).toMatch(new RegExp('^operations/' + boot + '/[0-9a-f-]{36}/$'));
  state.unavailable = path;
  await expect(page.getByText(/Checking the same receipt/)).toBeVisible({ timeout: 8000 });
  await button(page, 'Home').click();
  await button(page, 'System Management').click();
  state.unavailable = null;
  state.outcome = { state: 'succeeded' };
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
  expect(state.writes).toHaveLength(1);
  expect(state.requests.filter(url => url === path).length).toBeGreaterThan(1);
});

test('ordinary users and pre-management installations keep the existing home page', async ({ page }) => {
  for (const authority of [403, 404]) {
    await management(page, { authority });
    const response = page.waitForResponse('**/api/v1/management/');
    await page.goto('/');
    await response;
    await expect(homeHeading(page)).toHaveText('River County Radio');
    await expect(button(page, 'System Management')).toHaveCount(0);
  }
});

test('inventory pages, observed versions and disruption prompts are visible on a narrow screen', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 730 });
  const state = await management(page, { outcome: { state: 'succeeded', result: {
    held: ['held:all'], skipped: ['held-back:all'], reboot_required: true,
  } } });
  await open(page);
  await button(page, 'Packages').click();
  await expect(page.getByText('radio:arm64', { exact: true })).toBeVisible();
  await expect(page.getByText('On hold', { exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: /Upgrade held/ })).toHaveCount(0);
  await button(page, 'Next page').click();
  await expect(page.getByText('last:arm64')).toBeVisible();
  await button(page, 'First page').click();
  await confirm(page, /Upgrade .*radio:arm64/);
  await expect(page.getByText('Reboot required')).toBeVisible();
  await expect(page.getByText(/Skipped.*held-back:all/)).toBeVisible();
  await expect(page.getByText(/Held.*held:all/)).toBeVisible();
  expect(state.writes[0].configuration.action)
    .toEqual({ action: 'upgrade_package', package_id: 'radio:arm64', candidate_version: '1.3' });
  await button(page, 'Upgrade all packages').click();
  await button(page.getByRole('dialog'), 'Cancel').click();
  expect(state.writes).toHaveLength(1);
  await confirm(page, 'Upgrade all packages');
  await expect.poll(() => state.writes[1]?.configuration.action).toEqual(command('upgrade_all_packages'));
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
  await button(page, 'System').click();
  await confirm(page, 'Reboot appliance');
  await expect.poll(() => state.writes[2]?.configuration.action).toEqual(command('reboot_host'));
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
  await button(page, 'Backup destination').click();
  await expect(page.getByText('Ready', { exact: true })).toBeVisible();
  const audit = await new AxeBuilder({ page }).analyze();
  expect(audit.violations).toEqual([]);
  await page.locator('html').evaluate(element => { element.dir = 'rtl'; element.style.fontSize = '125%'; });
  expect(await page.evaluate(() => document.body.scrollWidth)).toBeLessThanOrEqual(320);
});

test('restore pins both IDs, waits for boot recovery and reports rollback without resubmitting', async ({ page }) => {
  const state = await management(page);
  await open(page);
  await button(page, 'Backups').click();
  await button(page, 'Create backup').click();
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
  expect(state.writes[0].configuration.action).toEqual(command('create_backup'));
  state.outcome = { state: 'running', detail: 'recovery_pending' };
  await button(page, 'Restore backup').click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toContainText(backup);
  await button(dialog, 'Confirm').click();
  const pending = page.getByRole('status').filter({ hasText: /Recovery can finish the next time the appliance starts/ });
  await expect(pending).toContainText('Do not submit the restore again.');
  await expect(button(page, 'Restore backup')).toBeDisabled();
  await expect(button(page, 'Create backup')).toBeDisabled();
  state.outcome = { state: 'failed', error: 'activation_failed', result: { rolled_back: true } };
  await expect(page.getByText(/previous configuration was restored/)).toBeVisible();
  await expect(pending).toHaveCount(0);
  expect(state.writes).toHaveLength(2);
  expect(state.writes[1].configuration.action).toEqual({ action: 'restore_backup', backup_id: backup, destination_id: destination });
  await page.reload();
  await expect(page.getByText('Failed', { exact: true })).toBeVisible();
  await button(page, /Previous operation.*2/).click();
  await expect.poll(() => state.requests.at(-1)).toBe(state.writes[0].path);
});

test('schedule editing and destination switches use conditional writes and provider-specific public fields', async ({ page }) => {
  const state = await management(page);
  await open(page);
  await button(page, 'Backups').click();
  await page.getByLabel('Scheduled backups').check();
  await page.getByLabel('Backup time', { exact: true }).fill('18:30');
  await button(page, 'Save schedule').click();
  await expect(page.getByText(/Next backup/)).toBeVisible();
  expect(state.writes[0].configuration).toEqual({ enabled: true, at: 'every day at 18:30' });
  await button(page, 'Backup destination').click();
  const type = page.getByLabel('Storage type');
  await type.selectOption('smb');
  await page.getByLabel('Server').fill('backup.local');
  await page.getByLabel('Share name').fill('station');
  await expect(page.getByLabel('Approved profile')).toContainText('media');
  await expect(page.getByLabel('Approved profile')).not.toContainText('office');
  await page.getByLabel('Approved profile').selectOption('media');
  await button(page, 'Save destination').click();
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
  expect(state.writes[1].configuration).toEqual({ kind: 'smb', server: 'backup.local', share: 'station', profile: 'media' });
  await type.selectOption('onedrive');
  await page.getByLabel('Approved profile').selectOption('office');
  await page.getByLabel('Folder').fill('backups/site');
  const response = Promise.withResolvers();
  state.switchResponse = response.promise;
  state.outcome = { state: 'running' };
  await button(page, 'Save destination').click();
  await expect.poll(() => state.writes[2]?.configuration).toEqual({ kind: 'onedrive', profile: 'office', path: 'backups/site' });
  await expect(type).toBeDisabled();
  await expect(page.getByLabel('Folder')).toBeDisabled();
  response.resolve();
  await expect(page.getByText('Running', { exact: true })).toBeVisible();
  await expect(page.getByText(/Requested storage.*OneDrive/)).toBeVisible();
  await expect(type).toBeDisabled();
  state.outcome = { state: 'succeeded' };
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
  await expect(type).toBeEnabled();
  await type.selectOption('nfs');
  await page.getByLabel('Server').fill('archive.local');
  await page.getByLabel('Export path').fill('/exports');
  state.reject = 412;
  await button(page, 'Save destination').click();
  await expect(page.getByText(/changed since/)).toBeVisible();
  expect(state.writes[3].configuration).toEqual({ kind: 'nfs', server: 'archive.local', path: '/exports' });
  await expect(page.getByLabel('Server')).toHaveValue('archive.local');
  state.reject = 409;
  await type.selectOption('local');
  await button(page, 'Save destination').click();
  await expect(page.getByText(/operation is already/)).toBeVisible();
  expect(state.writes[4].configuration).toEqual({ kind: 'local' });
});

test('incomplete discovery is recoverable and withdrawn access removes active controls', async ({ page }) => {
  const state = await management(page, { entry: {}, faults: { 'operations/': 422, 'health/': 404 } });
  await page.goto('/?view=management');
  await expect(page.getByText(/requires system administrator/)).toBeVisible();
  state.entry = entry;
  await button(page, 'Try again').click();
  await expect(page.getByText(/Check the entered values/)).toBeVisible();
  await expect(page.getByText(/Could not verify/)).toBeVisible();
  await expect(button(page, 'Reboot appliance')).toBeDisabled();
  state.faults = { 'packages/': 412 };
  await button(page, 'Refresh').click();
  await button(page, 'Packages').click();
  await expect(page.getByText(/changed since/)).toBeVisible();
  state.faults = { 'backups/': 403 };
  await button(page, 'Backups').click();
  await expect(page.getByText(/requires system administrator/)).toBeVisible();
  await expect(button(page, 'System Management')).toHaveCount(0);
});

test('a pending switch, detached storage and the latest scheduled receipt are independent', async ({ page }) => {
  const scheduled = 'operations/' + boot + '/' + backup + '/';
  const state = await management(page, {
    records: {
      'health/': { status: { worker: false } },
      'backup-destination/': { configuration: { kind: 'dropbox' }, status: {
        pending: true, ready: false, active_destination_id: null, requested_destination_id: destination, error: 'switch_failed',
      } },
      'backups/': { _embedded: { item: [] } },
      'backup-schedule/': { configuration: { enabled: true, at: 'every day at 08:00' },
        status: {}, _links: { 'rpt:latest': link(scheduled) } },
    },
  });
  await open(page);
  await expect(page.getByText(/System jobs are unavailable/)).toBeVisible();
  await button(page, 'Backup destination').click();
  await expect(page.getByText('No storage mounted')).toBeVisible();
  await expect(page.getByText(/Changing backup destination/)).toBeVisible();
  await expect(page.getByText(/storage change failed/)).toBeVisible();
  await expect(button(page, 'Save destination')).toHaveCount(0);
  await button(page, 'Backups').click();
  await expect(page.getByText(/No verified backups/)).toBeVisible();
  state.receipts[scheduled] = { configuration: { action: command('create_backup') } };
  state.outcome = { state: 'queued' };
  await button(page, 'Latest scheduled backup receipt').click();
  await expect(page.getByText('Queued')).toBeVisible();
  await expect(button(page, 'Create backup')).toBeDisabled();
  state.outcome = { state: 'succeeded' };
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
  state.reject = 403;
  await button(page, 'Save schedule').click();
  await expect(page.getByText(/requires system administrator/)).toBeVisible();
});

test('expired operations do not silently resubmit and an absent receipt remains indeterminate', async ({ page }) => {
  const state = await management(page, { reject: 410 });
  await open(page);
  await confirm(page, 'Restart controller');
  await expect(page.getByText(/service restarted/)).toBeVisible();
  await button(page, 'Refresh').click();
  state.reject = null;
  state.faults = { receipt: 404 };
  await confirm(page, 'Restart controller');
  await expect(page.getByText(/Outcome unknown/)).toBeVisible();
  state.faults.receipt = 403;
  await confirm(page, 'Restart controller');
  await expect(page.getByText(/requires system administrator/)).toBeVisible();
  expect(state.writes).toHaveLength(3);
});

test('account revocation at dispatch removes an authorized page', async ({ page }) => {
  await management(page, { reject: 403 });
  await open(page);
  await confirm(page, 'Reboot appliance');
  await expect(page.getByText(/requires system administrator/)).toBeVisible();
});

test('navigating away cancels a receipt read, never the accepted action', async ({ page }) => {
  const state = await management(page);
  await open(page);
  let unblock;
  const barrier = new Promise(resolve => { unblock = resolve; });
  await page.route('**/api/v1/management/operations/*/*/', async route => {
    if (route.request().method() === 'GET') await barrier;
    await route.fallback();
  });
  const pending = page.waitForRequest(req => req.method() === 'GET' && req.url().includes('/operations/' + boot));
  await confirm(page, 'Restart controller');
  await pending;
  await button(page, 'Home').click();
  unblock();
  await expect(homeHeading(page)).toHaveText('River County Radio');
  await button(page, 'System Management').click();
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
  expect(state.writes).toHaveLength(1);
});
