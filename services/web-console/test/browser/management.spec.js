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
const entry = { _links: Object.fromEntries(['health', 'clock', 'services', 'network', 'logs', 'operations', 'packages', 'backup-schedule', 'backups', 'backup-destination']
  .map(name => ['rpt:' + name, link(name + '/')]).concat([['describedby', link('openapi.json')]])) };
const api = { paths: Object.fromEntries(['operations/{boot_id}/{request_id}/', 'backup-schedule/', 'backup-destination/', 'network/']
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
        const action = configuration.action;
        if (action.action === 'service') {
          const service = records['services/'].items.find(row => row.unit === action.unit);
          service.description = 'Updated inventory ' + state.writes.length;
        }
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
  await button(page, 'System Settings').click();
  await expect(page.getByRole('heading', { level: 1, name: 'System Settings' })).toBeFocused();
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
  await button(page, 'System Settings').click();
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
    await expect(button(page, 'System Settings')).toHaveCount(0);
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
  await confirm(page, 'Reboot System');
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
  await expect(button(page, 'Reboot System')).toBeDisabled();
  state.faults = { 'packages/?updates=true': 412 };
  await button(page, 'Refresh').click();
  await button(page, 'Packages').click();
  await expect(page.getByText(/changed since/)).toBeVisible();
  state.faults = { 'backups/': 403 };
  await button(page, 'Backups').click();
  await expect(page.getByText(/requires system administrator/)).toBeVisible();
  await expect(button(page, 'System Settings')).toHaveCount(0);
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
  await confirm(page, 'Reboot System');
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
  await button(page, 'System Settings').click();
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
  const caret = () => text.evaluate(area => area.selectionStart);
  await text.press('Control+Home');
  await text.press('ArrowUp');
  expect(await caret()).toBe(0);
  await text.press("ArrowLeft");
  expect(await caret()).toBe(0);
  await text.press('ArrowRight');
  await text.press('ArrowDown');
  expect(await caret()).toBe(7);
  await text.press('ArrowUp');
  expect(await caret()).toBe(1);
  await text.press('Control+End');
  await text.press("ArrowRight");
  await text.press("ArrowLeft");
  expect(await caret()).toBe(11);
  await text.press("ArrowRight");
  await text.press('ArrowDown');
  expect(await caret()).toBe(12);
  await text.press('ArrowUp');
  expect(await caret()).toBe(6);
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
  await expect(page.getByRole('heading', { name: 'System Settings' })).toBeVisible();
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

test('Date and Time applies the chosen zone and NTP servers without a stale wall time', async ({ page }) => {
  const state = await management(page, { records: {
    'clock/': { status: {
      now: '2026-12-31T09:02:01', timezone: 'Europe/Paris', ntp: true,
      zones: ['America/Chicago', 'Europe/Paris'], pool: 'time.example.org',
    } },
  } });
  await open(page);
  await button(page, 'Date and Time').click();
  await expect(page.getByText('2026-12-31 09:02:01')).toBeVisible();
  const timezone = page.getByRole('combobox', { name: 'Time zone', exact: true });
  await expect(timezone).toHaveValue('Europe/Paris');
  await timezone.selectOption('America/Chicago');
  const sync = page.getByRole('checkbox', { name: /automatically using NTP/ });
  const wall = page.getByLabel('Date and time in the selected time zone', { exact: true });
  await expect(sync).toBeChecked();
  await expect(wall).toHaveCount(0);
  const servers = page.getByLabel('NTP server pool', { exact: true });
  await expect(servers).toHaveValue('time.example.org');
  await servers.fill('time1.example.org time2.example.org');
  await sync.uncheck();
  await wall.fill('2026-12-31T10:15');
  await sync.check();
  const save = button(page, 'Save date and time');
  await save.click();
  await expect.poll(() => state.writes[0]?.configuration.action).toEqual({
    action: 'configure_clock', timezone: 'America/Chicago', ntp: true,
    pool: 'time1.example.org time2.example.org', local_time: null,
  });
  await expect(page.getByText('Completed', { exact: true }).first()).toBeVisible();
  await expect(save).toBeEnabled();
  await sync.uncheck();
  await wall.fill('2026-12-31T12:30');
  await save.click();
  await expect.poll(() => state.writes[1]?.configuration.action).toEqual({
    action: 'configure_clock', timezone: 'Europe/Paris', ntp: false,
    pool: 'time.example.org', local_time: '2026-12-31T12:30',
  });
  await expect(page.getByText('Completed', { exact: true })).toHaveCount(2);
  const audit = await new AxeBuilder({ page }).analyze();
  expect(audit.violations).toEqual([]);
});

test('an unavailable clock can be read again after Refresh', async ({ page }) => {
  let proceed;
  const barrier = new Promise(resolve => { proceed = resolve; });
  const state = await management(page, { faults: { 'clock/': 422 }, records: {
    'clock/': { status: { now: '2026-12-31T09:02:01', timezone: 'Etc/UTC', zones: ['Etc/UTC'], ntp: false, pool: '' } },
  } });
  await page.route('**/api/v1/management/clock/', async route => {
    await barrier;
    await route.fallback();
  }, { times: 1 });
  await open(page);
  await button(page, 'Date and Time').click();
  await expect(page.getByRole('status').filter({ hasText: 'Loading system date and time' })).toBeVisible();
  proceed();
  await expect(page.getByRole('alert')).toBeVisible();
  state.faults = {};
  await button(page, 'Refresh').click();
  await expect(page.getByLabel('Date and time in the selected time zone', { exact: true })).toBeVisible();
});

test('the Services table exposes each service action through a keyboard menu and confirms the selected unit', async ({ page }) => {
  const unit = 'nginx.service';
  const state = await management(page, { records: { 'services/': { items: [
    { unit, description: 'Web server', state: 'running', enabled: 'enabled' },
    { unit: 'serial@ttyS0.service', description: '', state: 'inactive', enabled: 'disabled' },
    { unit: 'monitor.service', description: 'Monitor', state: 'failed', enabled: 'static' },
  ] } } });
  await open(page);
  await button(page, 'Services').click();
  const menu = page.getByRole('button', { name: /Actions for .*nginx\.service/ });
  await expect(menu).toHaveAttribute('aria-haspopup', 'menu');
  await expect(page.getByRole('rowheader', { name: /serial@ttyS0/ })).toHaveCount(0);
  await menu.press('ArrowDown');
  const choice = name => page.getByRole('menuitem', { name, exact: true });
  await expect(choice('Start')).toHaveAttribute('aria-disabled', 'true');
  await choice('Start').press('Enter');
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(choice('Enable')).toHaveAttribute('aria-disabled', 'true');
  await page.keyboard.press('Escape');
  await expect(menu).toBeFocused();
  const audit = await new AxeBuilder({ page }).analyze();
  expect(audit.violations).toEqual([]);
  const filter = page.getByRole('combobox', { name: 'Show services' });
  await filter.selectOption('all');
  await expect(page.getByRole('rowheader', { name: /serial@ttyS0/ })).toBeVisible();
  for (const [label, target] of [
    ['Stop', unit], ['Restart', unit], ['Disable', unit],
    ['Start', 'serial@ttyS0.service'], ['Enable', 'serial@ttyS0.service'],
  ]) {
    const trigger = page.getByRole('row', { name: new RegExp(target) }).getByRole('button');
    await expect(trigger).toBeEnabled();
    await trigger.press('ArrowDown');
    await choice(label).press('Enter');
    const dialog = page.getByRole('dialog');
    await expect(dialog).toContainText(target);
    const before = state.writes.length;
    await button(dialog, 'Confirm').click();
    await expect.poll(() => state.writes[before]?.configuration.action)
      .toEqual({ action: 'service', unit: target, operation: label.toLowerCase() });
    await expect(page.getByText('Completed', { exact: true })).toHaveCount(before + 1);
    await expect(page.getByText('Updated inventory ' + (before + 1))).toBeVisible();
  }
  await page.getByRole('searchbox', { name: 'Search', exact: true }).fill('monitor');
  await expect(page.getByRole('rowheader', { name: /monitor\.service/ })).toBeVisible();
  await expect(menu).toHaveCount(0);
  await filter.selectOption('running');
  await expect(page.getByText('No matching services.')).toBeVisible();
});

test('a service inventory failure keeps job status accessible', async ({ page }) => {
  await management(page, { faults: { 'services/': 503 } });
  await open(page);
  await button(page, 'Services').click();
  await expect(page.getByRole('alert')).toContainText(/Could not verify/);
  await expect(page.getByRole('heading', { name: 'Job Status' })).toBeVisible();
});

const devices = [
  { name: 'eth0', type: 'ethernet', state: 'connected', connection: 'Office' },
  { name: 'wlan0', type: 'wifi', state: 'disconnected', connection: '' },
];
const profiles = [
  { id: 'wired', type: 'ethernet', device: 'eth0', label: 'Office', method: 'auto',
    address: '', gateway: '', dns: '192.0.2.53,192.0.2.54', autojoin: true, priority: 1 },
  { id: 'home', type: 'wifi', device: '', label: 'Home', method: 'manual',
    address: '192.0.2.55/24', gateway: '192.0.2.1', dns: '', autojoin: false, priority: 3 },
];
const nearby = ['WPA2', 'WPA3', '--', '802.1X', 'WEP', ''].map((security, index) =>
  ({ device: 'wlan0', ssid: 'Station ' + index, security, signal: 87 }));

async function openNetworkPanel(page, data = { devices, profiles }) {
  const state = await management(page, { records: { 'network/': data } });
  state.nearby = nearby;
  state.changes = [];
  await page.route('**/api/v1/management/network/**', route => {
    const request = route.request();
    if (request.method() === 'GET' && !request.url().endsWith('?scan=true')) return route.fallback();
    if (request.method() === 'PUT') {
      expect(request.headers()['if-match']).toBe('"observed"');
      state.changes.push(request.postDataJSON().configuration);
    }
    return route.fulfill({ status: state.code || 200, json: { ...data, networks: state.nearby } });
  });
  await open(page);
  await button(page, 'Network').click();
  return state;
}

async function networkAction(page, name, item) {
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Refresh', exact: true })).toBeEnabled();
  const row = page.getByRole('row').filter({ has: page.getByRole('rowheader', { name, exact: true }) });
  await row.getByRole('button').press('ArrowDown');
  await page.getByRole('menuitem', { name: item, exact: true }).press('Enter');
  return page.getByRole('dialog');
}

test('settings use the advertised profile ID, IPv4 and network fallback order', async ({ page }) => {
  const state = await openNetworkPanel(page);
  const edit = 'Edit connection';
  const dialog = await networkAction(page, 'Office', edit);
  const audit = await new AxeBuilder({ page }).analyze();
  expect(audit.violations).toEqual([]);
  await dialog.getByLabel('Address assignment').selectOption('manual');
  await dialog.getByLabel(/IPv4 address and prefix/).fill('192.0.2.23/24');
  await dialog.getByLabel('Default gateway').fill('192.0.2.1');
  await dialog.getByLabel('Auto-join priority').fill('15');
  await button(dialog, edit).click();
  await expect.poll(() => state.changes[0]).toEqual({
    action: 'configure', id: 'wired', method: 'manual', address: '192.0.2.23/24',
    gateway: '192.0.2.1', dns: '192.0.2.53 192.0.2.54', autojoin: true, priority: 15,
  });
  await expect(page.getByText('Network settings applied.')).toBeVisible();
  await networkAction(page, 'Home', edit);
  await dialog.getByLabel('Address assignment').selectOption('auto');
  await dialog.getByLabel('Join automatically').check();
  await button(dialog, edit).click();
  await expect.poll(() => state.changes[1]).toEqual({ action: 'configure', id: 'home', method: 'auto',
    address: '', gateway: '', dns: '', autojoin: true, priority: 3 });
  await expect(page.getByText('Network settings applied.')).toBeVisible();
  await networkAction(page, 'Home', 'Connect');
  await expect(dialog.getByLabel('Interface')).toHaveValue('wlan0');
  await button(dialog, 'Connect').click();
  await expect.poll(() => state.changes[2]).toEqual({ action: 'connect', id: 'home', device: 'wlan0' });
  await expect(page.getByText('Network settings applied.')).toBeVisible();
  await networkAction(page, 'Home', 'Forget network');
  await button(dialog, 'Forget network').click();
  await expect.poll(() => state.changes[3]).toEqual({ action: 'forget', id: 'home' });
});

test('Wi-Fi scan, protected and open connections and managed network errors', async ({ page }) => {
  const state = await openNetworkPanel(page);
  const scan = button(page, 'Scan for Wi-Fi');
  await scan.click();
  const name = 'Connect and save';
  const dialog = await networkAction(page, 'Station 0', name);
  await dialog.getByLabel('Wi-Fi password').fill('fixture-only');
  await dialog.getByLabel('Auto-join priority').fill('40');
  state.code = 422;
  await button(dialog, name).click();
  await expect(dialog.getByRole('alert')).toContainText(/Check the entered values/);
  expect(state.changes[0]).toEqual({ action: 'join', ssid: 'Station 0', device: 'wlan0', security: 'wpa-psk',
    password: 'fixture-only', priority: 40 });
  await button(dialog, 'Cancel').click();
  await networkAction(page, 'Station 2', name);
  await expect(dialog.getByLabel('Wi-Fi password')).toHaveCount(0);
  state.code = 0;
  await button(dialog, name).click();
  await expect.poll(() => state.changes[1]).toEqual({ action: 'join', ssid: 'Station 2', device: 'wlan0',
    security: 'open', password: '', priority: 0 });
  await expect(scan).toBeEnabled();
  await networkAction(page, 'Station 1', name);
  await expect(dialog.getByLabel('Wi-Fi password')).toHaveValue('');
  await page.keyboard.press('Escape');
  state.nearby = [];
  await scan.click();
  await expect(page.getByText('No Wi-Fi networks detected.')).toBeVisible();
  state.code = 503;
  await scan.click();
  await expect(page.getByRole('alert')).toContainText('Could not complete the network operation');
  state.code = 403;
  await scan.click();
  await expect(page.getByText(/requires system administrator/)).toBeVisible();
});

test('network discovery shows service failures and hides radio controls without Wi-Fi', async ({ page }) => {
  const state = await openNetworkPanel(page, { devices: [devices[0]], profiles: [profiles[0]] });
  const scan = button(page, 'Scan for Wi-Fi');
  await expect(page.getByRole('rowheader', { name: 'Office' })).toBeVisible();
  await expect(scan).toHaveCount(0);
  state.faults = { 'network/': 503 };
  await button(page, 'Refresh').click();
  await expect(page.getByRole('alert')).toBeVisible();
});

test('log arrows follow blank lines, scrolling and a final line without a newline', async ({ page }) => {
  const value = '\n' + 'line\n'.repeat(48) + 'end';
  await management(page, { records: {
    'logs/': { entries: [{ name: 'long.log', id: 'long', size: value.length, directory: false }] },
    'logs/?path=long': { data: btoa(value) },
  } });
  await open(page);
  await button(page, 'Logs').click();
  await page.getByRole('button', { name: /long\.log/ }).click();
  const area = page.getByRole('textbox', { name: 'long.log' });
  await expect(area).toBeFocused();
  await area.press('Control+Home');
  await area.press('ArrowDown');
  await area.press('ArrowUp');
  await expect(area).toHaveJSProperty('selectionStart', 0);
  for (let i = 0; i < 49; i++) await area.press('ArrowDown');
  await expect(area).toHaveJSProperty('selectionStart', value.length - 3);
  const offset = () => area.evaluate(field => field.scrollTop);
  expect(await offset()).toBeGreaterThan(0);
  for (let i = 0; i < 49; i++) await area.press('ArrowUp');
  await expect(area).toHaveJSProperty('selectionStart', 0);
  expect(await offset()).toBe(0);
});

test('System Settings offers only the advertised Security pages and returns to the category list', async ({ page }) => {
  await management(page);
  await page.route('**/api/v1/', route => route.fulfill({ json: { _links: {
    'rpt:site': { href: '/api/v1/configuration/site/' },
    'rpt:access-users': { href: '/api/v1/access/users/' },
    'rpt:api-keys': { href: '/api/v1/access/api-keys/' },
  } } }));
  await page.route(/\/api\/v1\/access\/(users|api-keys)\/$/, route => route.fulfill({ json: { _links: { item: [] } } }));
  await open(page);
  const search = page.getByRole('searchbox', { name: 'Search', exact: true });
  await search.fill('security');
  await expect(page.getByRole('heading', { name: 'Security', exact: true })).toBeVisible();
  await button(page, 'Users and API Keys').click();
  await expect(page.getByRole('heading', { name: 'Users and API Keys', level: 1 })).toBeFocused();
  await button(page, 'Back').click();
  await expect(page.getByRole('heading', { name: 'System Settings', level: 1 })).toBeFocused();
});
