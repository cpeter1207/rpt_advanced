import { readFile } from "node:fs/promises";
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
const entry = { _links: Object.fromEntries(['health', 'logs', 'operations', 'packages', 'backup-schedule', 'backups', 'backup-destination']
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
      return send({ configuration, receipt: state.receipts[path].receipt?.state === 'succeeded' ? state.receipts[path].receipt : state.outcome ?? { state: 'succeeded' } });
    }
    const resource = records[path] ?? records[path.split('?updates')[0]];
    return resource ? send(resource) : send({}, 404);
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
  await button(page, 'Back').click();
  await button(page, 'System Management').click();
  state.unavailable = null;
  state.outcome = { state: 'succeeded' };
  await expect(page.getByText('Completed', { exact: true }).first()).toBeVisible();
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
  await expect(page.getByRole('rowheader', { name: 'radio:arm64' })).toBeVisible();
  await expect(page.getByText('On hold', { exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: /Upgrade held/ })).toHaveCount(0);
  await expect(page.getByText('last:arm64')).toBeVisible();
  const menu = page.getByRole('button', { name: /Actions for .*radio:arm64/ });
  await expect(menu).toHaveAttribute('aria-haspopup', 'menu');
  await menu.press('ArrowDown');
  const upgrade = page.getByRole('menuitem', { name: /Upgrade .*radio:arm64/ });
  await expect(upgrade).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(menu).toBeFocused();
  await menu.click();
  await upgrade.click();
  await button(page.getByRole('dialog'), 'Confirm').click();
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
  await page.locator('.port-settings-disclosure > summary').click();
  await expect(page.getByText('Completed', { exact: true }).first()).toBeVisible();
  await button(page, 'System').click();
  await confirm(page, 'Reboot appliance');
  await expect.poll(() => state.writes[2]?.configuration.action).toEqual(command('reboot_host'));
  await expect(page.getByText('Completed', { exact: true }).first()).toBeVisible();
  await expect(button(page, 'Backup destination')).toHaveCount(0);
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
  await expect(page.getByText('Completed', { exact: true }).first()).toBeVisible();
  expect(state.writes[0].configuration.action).toEqual(command('create_backup'));
  state.outcome = { state: 'running', detail: 'recovery_pending' };
  await button(page, 'Restore backup').click();
  const dialog = page.getByRole('dialog');
  await expect(dialog).toContainText(backup);
  await button(dialog, 'Confirm').click();
  state.receipts[state.writes[0].path].receipt = { state: 'succeeded' };
  const pending = page.getByRole('status').filter({ hasText: /Recovery can finish the next time the appliance starts/ });
  await expect(pending).toContainText('Do not submit the restore again.');
  await expect(button(page, 'Restore backup')).toBeDisabled();
  await expect(button(page, 'Create backup')).toBeDisabled();
  state.outcome = { state: 'failed', error: 'activation_failed', result: { rolled_back: true } };
  await expect(page.getByText(/previous configuration was restored/).first()).toBeVisible();
  await expect(pending).toHaveCount(0);
  expect(state.writes).toHaveLength(2);
  expect(state.writes[1].configuration.action).toEqual({ action: 'restore_backup', backup_id: backup, destination_id: destination });
  await page.reload();
  await expect(page.getByText('Failed', { exact: true }).first()).toBeVisible();
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
});

test('schedule editing retains conditional writes and hides destinations', async ({ page }) => {
  const state = await management(page);
  await open(page);
  await button(page, 'Backups').click();
  await page.getByLabel('Scheduled backups').check();
  await page.getByLabel('Backup time', { exact: true }).fill('18:30');
  await button(page, 'Save schedule').click();
  await expect(page.getByText(/Next backup/)).toBeVisible();
  expect(state.writes[0].configuration).toEqual({ enabled: true, at: 'every day at 18:30' });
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
  state.faults = { 'packages/?updates=true': 412 };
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
  await expect(button(page, 'Save destination')).toHaveCount(0);
  await button(page, 'Backups').click();
  await expect(page.getByText(/No verified backups/)).toBeVisible();
  state.receipts[scheduled] = { configuration: { action: command('create_backup') } };
  state.outcome = { state: 'queued' };
  await button(page, 'Latest scheduled backup receipt').click();
  await expect(page.getByText('Queued')).toBeVisible();
  await expect(button(page, 'Create backup')).toBeDisabled();
  state.outcome = { state: 'succeeded' };
  await expect(page.getByText('Completed', { exact: true }).first()).toBeVisible();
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
  await button(page, 'Back').click();
  unblock();
  await expect(homeHeading(page)).toHaveText('River County Radio');
  await button(page, 'System Management').click();
  await expect(page.getByText('Completed', { exact: true }).first()).toBeVisible();
  expect(state.writes).toHaveLength(1);
});

test('a log dialog searches the opened snapshot and downloads identical bytes', async ({ page }) => {
  const record = { name: 'debug.log', id: 'abc', size: 12, directory: false };
  const state = await management(page, { records: {
    'logs/': { entries: [record, { name: 'apt', directory: true, id: 'apt' }] },
    'logs/?path=apt': { entries: [record] },
    'logs/?path=abc': { data: btoa('First\n'), _links: { next: link('logs/?path=abc&at=1.12-6') } },
    'logs/?path=abc&at=1.12-6': { data: btoa('Other\n') },
  } });
  const ready = Promise.withResolvers();
  await page.route('**/logs/?path=abc', async route => { await ready.promise; await route.fallback(); });
  await open(page);
  await button(page, 'Logs').click();
  await page.getByRole('button', { name: /apt Folder/ }).click();
  await page.getByRole('button', { name: /debug\.log/ }).click();
  const dialog = page.getByRole('dialog', { name: 'debug.log' });
  await expect(dialog.getByRole('status')).toHaveText('Loading log file…');
  ready.resolve();
  const text = dialog.getByRole('textbox', { name: 'debug.log' });
  await expect(text).toBeFocused();
  await expect(text).toHaveJSProperty('readOnly', true);
  await expect(text).toHaveValue('First\nOther\n');
  const find = dialog.getByRole('searchbox');
  await find.fill('FIRST');
  await expect(text).toHaveValue('First');
  await expect(find).toBeFocused();
  await expect(dialog.getByRole('status')).toContainText('1');
  const next = page.waitForEvent('download');
  await dialog.getByRole('link', { name: 'Download log' }).click();
  const download = await next;
  expect(download.suggestedFilename()).toBe('debug.log');
  expect(await readFile(await download.path(), 'utf8')).toBe('First\nOther\n');
  await page.keyboard.press('Escape');
  await expect(page.getByRole('button', { name: /debug\.log/ })).toBeFocused();
  await button(page, '/var/log /').click();
  await expect(page.getByRole('button', { name: /apt Folder/ })).toBeVisible();
  expect(state.requests.filter(path => path === 'logs/?path=abc')).toHaveLength(1);
});

test('logs report unavailable paths and retire a denied file request', async ({ page }) => {
  const state = await management(page, { faults: { 'logs/': 404 }, records: {
    'logs/': { entries: [{ name: 'auth.log', id: 'auth', size: 1, directory: false }] },
  } });
  await open(page);
  await button(page, 'Logs').click();
  await expect(page.getByRole('alert')).toContainText(/verify/);
  state.faults = { 'logs/?path=auth': 404 };
  await button(page, 'Packages').click();
  await button(page, 'Logs').click();
  const file = page.getByRole('button', { name: /auth\.log/ });
  await file.click();
  await expect(page.getByRole('dialog').getByRole('alert')).toBeVisible();
  await page.keyboard.press('Escape');
  state.faults['logs/?path=auth'] = 403;
  await file.click();
  await expect(page.getByText(/requires system administrator/)).toBeVisible();
});

test('updates are the default, refresh is a job and rollback confirms the advertised version', async ({ page }) => {
  const state = await management(page, { records: {
    'packages/?updates=true': { _embedded: { item: [] } },
    'packages/': { _embedded: { item: [
      { package_id: 'example:arm64', installed_version: '2', rollback_version: '1' },
    ] } },
  } });
  await open(page);
  await button(page, 'Packages').click();
  await expect(page.getByText('No matching packages.')).toBeVisible();
  await expect(page.getByText('Package index time unavailable')).toHaveCount(0);
  await button(page, 'Refresh').click();
  await expect.poll(() => state.writes[0]?.configuration.action).toEqual(command('refresh_packages'));
  await page.getByRole('combobox').selectOption('all');
  await page.getByRole('button', { name: /Actions for .*example:arm64/ }).click();
  await page.getByRole('menuitem', { name: 'Roll Back' }).click();
  await button(page.getByRole('dialog'), 'Confirm').click();
  await expect.poll(() => state.writes[1]?.configuration.action).toEqual({
    action: 'rollback_package', package_id: 'example:arm64', candidate_version: '1',
  });
  await expect(page.getByRole('heading', { name: 'Job Status' })).toBeVisible();
  await expect(page.getByText('Completed', { exact: true })).toHaveCount(2);
});

test('package upgrades queue behind a running job and retain both statuses', async ({ page }) => {
  const state = await management(page, { outcome: { state: 'running' } });
  await open(page);
  await button(page, 'Packages').click();
  await confirm(page, 'Upgrade all packages');
  await expect(page.getByText('Running', { exact: true })).toBeVisible();
  state.outcome = { state: 'queued' };
  await confirm(page, 'Upgrade all packages');
  await expect.poll(() => state.writes.length).toBe(2);
  await expect(page.getByText('Queued', { exact: true }).first()).toBeVisible();
  await expect(page.getByText(/another operation is already/i)).toHaveCount(0);
});

test('an open tab reloads once when an upgrade replaces the entry bundle', async ({ page }) => {
  await page.addInitScript(() => {
    const listen = window.addEventListener.bind(window);
    window.addEventListener = (type, handler, options) => {
      if (type === 'vite:preloadError') window.probeBundle = handler;
      return listen(type, handler, options);
    };
  });
  await management(page);
  let version = 'old';
  let documents = 0;
  await page.route('**/assets/{old,new}.js', route => route.fulfill({ contentType: 'text/javascript', body: '' }));
  await page.route(url => url.pathname === '/', async route => {
    const request = route.request();
    const marker = '<script type="module" src="/assets/' + version + '.js"></script>';
    if (request.resourceType() === 'document') {
      documents++;
      const response = await route.fetch();
      return route.fulfill({ response, body: (await response.text()).replace(/<head[^>]*>/i, match => match + marker) });
    }
    if (version === 'offline') return route.abort();
    if (version === 'down') return route.fulfill({ status: 503 });
    return route.fulfill({ contentType: 'text/html', body: version === 'empty' ? '<html></html>' : marker });
  });
  await open(page);
  await expect(page.locator('script[src="/assets/old.js"]')).toHaveCount(1);
  await page.evaluate(async () => {
    Object.defineProperty(document, 'hidden', { configurable: true, value: true });
    await window.probeBundle();
    delete document.hidden;
  });
  for (version of ['offline', 'down', 'empty', 'old']) {
    await page.evaluate(() => window.probeBundle());
    expect(documents).toBe(1);
  }
  version = 'new';
  await Promise.all([page.waitForEvent('load'), page.evaluate(() => window.dispatchEvent(new Event('vite:preloadError')))]);
  await expect(page.getByRole('heading', { name: 'System Management' })).toBeVisible();
  expect(documents).toBe(2);
});

test('log folders precede files, sorted by name within each type', async ({ page }) => {
  await management(page, { records: { 'logs/': { entries: [
    { name: 'z.log', directory: false, id: 'z', size: 20 },
    { name: 'mail', directory: true, id: 'mail' },
    { name: 'a.log', directory: false, id: 'a', size: 10 },
    { name: 'apt', directory: true, id: 'apt' },
  ] } } });
  await open(page);
  await button(page, 'Logs').click();
  const files = page.locator('.log-files button');
  await expect(files).toHaveCount(4);
  await expect(files.locator('bdi')).toHaveText(['apt', 'mail', 'a.log', 'z.log']);
});

test('a conflicting management read is surfaced independently of package submission', async ({ page }) => {
  await management(page, { faults: { 'logs/': 409 } });
  await open(page);
  await button(page, 'Logs').click();
  await expect(page.getByRole('alert')).toContainText(/Another operation is already in progress/);
});

test('management search filters categories and package rows and Back clears the search', async ({ page }) => {
  const state = await management(page);
  state.receipts['operations/' + boot + '/' + backup + '/'] = {
    configuration: { kind: 'local' }, receipt: { state: 'succeeded' },
  };
  await open(page);
  const search = page.getByRole('searchbox', { name: 'Search', exact: true });
  await search.fill('missing category');
  await expect(page.getByText('No matching packages.')).toBeVisible();
  await expect(page.getByText('Package index time unavailable')).toHaveCount(0);
  await button(page, 'Back').click();
  await expect(search).toBeFocused();
  await expect(search).toHaveValue('');
  await search.fill('upgrade');
  await button(page, 'Packages').click();
  await search.fill('radio:arm64');
  await expect(page.getByRole('rowheader', { name: 'radio:arm64' })).toBeVisible();
  await expect(page.getByText('held:all')).toHaveCount(0);
  await expect(page.getByText(/Backup destination/)).toBeVisible();
});

test('backup inventory and schedule errors leave the form available for a successful retry', async ({ page }) => {
  const state = await management(page, { faults: { 'backups/': 422 }, reject: 412 });
  await open(page);
  await button(page, 'Backups').click();
  await expect(page.getByText(/Check the entered values/)).toBeVisible();
  await button(page, 'Save schedule').click();
  await expect(page.getByText(/changed since/)).toBeVisible();
  state.reject = null;
  state.faults = {};
  const scheduled = 'operations/' + boot + '/' + destination + '/';
  state.receipts[scheduled] = { configuration: { action: command('create_backup') } };
  await page.route('**/api/v1/management/backup-schedule/', async route => {
    if (route.request().method() !== 'PUT') return route.fallback();
    await route.fulfill({ status: 202, json: { _links: { 'rpt:switch': link(scheduled) } } });
  });
  await button(page, 'Save schedule').click();
  await expect(page.getByText('Completed', { exact: true })).toBeVisible();
});

test('package access revocation retires management controls', async ({ page }) => {
  await management(page, { faults: { 'packages/?updates=true': 403 } });
  await open(page);
  await button(page, 'Packages').click();
  await expect(page.getByText(/requires system administrator/)).toBeVisible();
});

test('changing inventory filters cancels pending package reads', async ({ page }) => {
  await management(page);
  let release;
  const barrier = new Promise(resolve => { release = resolve; });
  await page.route('**/api/v1/management/packages/?updates=true', async route => {
    await barrier;
    await route.fallback();
  });
  await open(page);
  const pending = page.waitForRequest(req => req.url().endsWith('/packages/?updates=true'));
  await button(page, 'Packages').click();
  await pending;
  await page.getByRole('combobox').selectOption('all');
  release();
  await expect(page.getByRole('rowheader', { name: 'last:arm64' })).toBeVisible();
  await expect(page.getByRole('alert')).toHaveCount(0);
});
