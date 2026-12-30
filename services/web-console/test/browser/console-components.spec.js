import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
import { expect, test } from './runner.js';

const fixture = '/test/components/editor/';
const component = '/test/components/editor.js';
const definitions = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url))).$defs;

async function mountEditor(page, editor) {
  const { outputFiles } = await build({
    stdin: {
      loader: 'jsx',
      resolveDir: fileURLToPath(new URL('../../', import.meta.url)),
      contents: `
import { createRoot } from 'react-dom/client';
${editor}
createRoot(document.getElementById('fixture')).render(<Editor />);
`,
    },
    bundle: true, format: 'esm', jsx: 'automatic', write: false, loader: { '.css': 'empty' },
    define: { 'process.env.NODE_ENV': '"production"' },
  });
  await page.route('**' + component, route => route.fulfill({ contentType: 'text/javascript', body: outputFiles[0].text }));
  await page.route('**' + fixture, route => route.fulfill({ contentType: 'text/html', body:
    '<!doctype html><html lang="en"><title>Configuration editor test</title><div id="fixture"></div>' +
    '<script type="module" src="' + component + '"></script>',
  }));
  await page.goto(fixture);
}

function mountDraft(page, properties, labels) {
  const schema = { type: 'object', properties: { configuration: { type: 'object', properties } } };
  return mountEditor(page, `
import { useState } from 'react';
import { setField } from './src/configuration/authoring.js';
import { ProfileFields } from './src/configuration/fields.jsx';

const schema = ${JSON.stringify(schema)};
const labels = ${JSON.stringify(labels)};
const label = ({ key, value }) => labels[value ?? key];
const t = key => labels[key] ?? key;
function Editor() {
  const [draft, setDraft] = useState({ configuration: {} });
  return <>
    <ProfileFields schema={schema} draft={draft} label={label} t={t} creating editableAll
      update={(path, value) => setDraft(current => setField(current, path, value))} />
    <output aria-label="Draft request">{JSON.stringify(draft)}</output>
  </>;
}
`);
}

test('an optional number restores its retained draft after a DOM-only reset', async ({ page }) => {
  await mountDraft(page, { timing: definitions.input.properties.timing }, {
    configuration: 'Configuration', timing: 'Timing', debounce_ms: 'Debounce',
  });
  const debounce = page.getByRole('spinbutton', { name: 'Debounce', exact: true });
  const draft = page.getByLabel('Draft request', { exact: true });
  await debounce.fill('24');
  await expect(draft).toHaveText('{"configuration":{"timing":{"debounce_ms":24}}}');
  await debounce.evaluate(input => { input.value = ''; });
  await expect(debounce).toHaveValue('');
  await debounce.press('Tab');
  await expect(debounce).toHaveValue('24');
  await expect(draft).toHaveText('{"configuration":{"timing":{"debounce_ms":24}}}');
});

test('a refreshed profile keeps newly returned permitted modes visible', async ({ page }) => {
  const schema = { type: 'object', properties: {
    configuration: { type: 'object', properties: { modes: definitions.radio.properties.limits.properties.modes } },
  } };
  await mountEditor(page, `
import { useState } from 'react';
import { ProfileFields } from './src/configuration/fields.jsx';
const schema = ${JSON.stringify(schema)};
const label = ({ key, value }) => value ?? key;
const t = (key, args) => key === 'config-row' ? 'Mode ' + args.index : key;
function Editor() {
  const [modes, setModes] = useState(['FM']);
  return <>
    <button type="button" onClick={() => setModes(['FM', 'USB'])}>Read current settings</button>
    <ProfileFields schema={schema} draft={{ configuration: { modes } }} label={label} t={t}
      profile="limits" update={(_path, value) => setModes(value)} />
  </>;
}
`);
  const first = page.getByRole('combobox', { name: 'Mode 1', exact: true });
  const second = page.getByRole('combobox', { name: 'Mode 2', exact: true });
  await expect(first.locator('option:checked')).toHaveText('FM');
  const firstId = await first.getAttribute('id');
  await expect(second).toHaveCount(0);
  await page.getByRole('button', { name: 'Read current settings', exact: true }).press('Enter');
  await expect(first).toHaveAttribute('id', firstId);
  await expect(first.locator('option:checked')).toHaveText('FM');
  await expect(second.locator('option:checked')).toHaveText('USB');
});

test('the saved equipment device survives a repeated selection while undiscovered', async ({ page }) => {
  await mountEditor(page, `
import { useState } from 'react';
import { EquipmentSourceFields } from './src/configuration/equipment.jsx';
const devices = [{ type: 'parallel', device: '/dev/parport0', pins: [{ pin: '12', directions: ['input'] }] }];
const saved = { type: 'parallel', device: '/dev/parport1', pin: '10' };
function Editor() {
  const [source, setSource] = useState(saved);
  return <>
    <EquipmentSourceFields source={source} devices={devices} direction="input" name="Input source"
      t={key => key === 'config-equipment-device' ? 'Device' : key} update={setSource} />
    <output aria-label="Input source draft">{JSON.stringify(source)}</output>
  </>;
}
`);
  const device = page.getByRole('combobox', { name: 'Device', exact: true });
  const draft = page.getByLabel('Input source draft', { exact: true });
  await expect(device.locator('option:checked')).toHaveText('/dev/parport1');
  await device.selectOption('current');
  await expect(draft).toHaveText('{"type":"parallel","device":"/dev/parport1","pin":"10"}');
  await device.selectOption({ label: '/dev/parport0' });
  await expect(draft).toHaveText('{"type":"parallel","device":"/dev/parport0"}');
});

test('the memory table handles missing frequency and an unrecognized mode in controller data', async ({ page }) => {
  await mountEditor(page, `
import { MemoryTable } from './src/configuration/memories.jsx';
const label = ({ value }) => value === undefined ? 'Operating mode' : ({ FM: 'FM' })[value];
const t = key => ({ 'config-not-set': 'Not set', 'config-memory-table': 'Memories' })[key] ?? key;
function Editor() {
  return <MemoryTable value={[{ frequency: 146.52, mode: 'FM' }, { mode: 'CW' }]} schema={{}}
    context={{ t, label, readOnly: true, collectionCommit: { blocked: true } }} />;
}
`);
  const table = page.getByRole('table', { name: 'Memories', exact: true });
  await expect(table.getByRole('row').nth(1).getByRole('cell')).toContainText(['146.52', 'FM']);
  await expect(table.getByRole('row').nth(2).getByRole('cell')).toContainText(['Not set', 'Not set']);
});

test('an optional pin can be selected and cleared from a new draft', async ({ page }) => {
  const pinSchema = { oneOf: [{ type: 'object', properties: {
    domain: { const: 'parallel' }, pin: { type: 'integer', minimum: 2 },
  }, required: ['domain', 'pin'] }] };
  await mountDraft(page, { pin: pinSchema }, {
    configuration: 'Configuration', domain: 'Pin domain', pin: 'Output pin',
    parallel: 'Parallel', 'config-choose': 'Choose an option',
  });
  const domain = page.getByRole('combobox', { name: 'Pin domain', exact: true });
  const pin = page.getByRole('spinbutton', { name: 'Output pin', exact: true });
  const draft = page.getByLabel('Draft request', { exact: true });
  await expect(domain).toHaveValue('');
  await domain.press('End');
  await expect(domain).toHaveValue('parallel');
  await pin.fill('3');
  await expect(draft).toHaveText('{"configuration":{"pin":{"domain":"parallel","pin":3}}}');
  await domain.press('Home');
  await expect(domain).toHaveValue('');
  await expect(pin).toHaveCount(0);
  await expect(draft).toHaveText('{"configuration":{}}');
});

test('clearing an optional operation action leaves an unsubmitted draft empty', async ({ page }) => {
  const action = { oneOf: [{ type: 'object', properties: { action: {
    enum: ['apply_configuration', 'reload_configuration'],
  } }, required: ['action'], additionalProperties: false }] };
  const writes = [];
  page.on('request', request => { if (request.method() !== 'GET') writes.push(request.method()); });
  await mountDraft(page, { action }, {
    configuration: 'Configuration', action: 'Requested action', 'config-action': 'Action',
    'config-choose': 'Choose an option',
  });
  const choice = page.getByRole('combobox', { name: 'Action', exact: true });
  const draft = page.getByLabel('Draft request', { exact: true });
  await expect(choice).toHaveValue('');
  await choice.press('ArrowDown');
  await choice.press('ArrowDown');
  await expect(choice).toHaveValue('reload_configuration');
  await expect(draft).toHaveText('{"configuration":{"action":{"action":"reload_configuration"}}}');
  await choice.press('Home');
  await expect(choice).toHaveValue('');
  await expect(draft).toHaveText('{"configuration":{}}');
  expect(writes).toEqual([]);
});

test('reopening a proxy password replacement starts without the discarded text', async ({ page }) => {
  await mountEditor(page, `
import { Editor as ResourceEditor } from './src/configuration/resource.jsx';

const initial = {
  url: '/api/v1/configuration/site/protocols/echolink/proxy/credentials/',
  etag: '"revision"', body: { meta: { credentials: { password_configured: true } } },
};
const schema = { type: 'object', properties: { configuration: { type: 'object', properties: {
  credentials: { type: 'object', properties: { password: { type: 'string', writeOnly: true } } },
} } } };
const info = { profile: 'proxy-credentials', schema, methods: new Set(['PATCH']) };
const label = () => undefined;
const t = (key, args) => key === 'config-credential-choice' ? 'Change ' + args.name
  : key === 'config-credential' ? 'Credential' : key;
function Editor() {
  return <ResourceEditor {...{ initial, info, t, label }} DetailHeading="h3" />;
}
`);
  const group = page.getByRole('group', { name: 'Credential', exact: true });
  const choice = group.getByRole('combobox', { name: 'Change Credential', exact: true });
  const password = group.getByLabel('Credential', { exact: true });
  await expect(choice).toHaveValue('omit');
  await expect(password).toHaveCount(0);
  await choice.press('ArrowDown');
  await expect(choice).toHaveValue('replace');
  await expect(password).toHaveAttribute('type', 'password');
  await expect(password).toHaveAttribute('autocomplete', 'new-password');
  await password.fill('discard this fixture value');
  await choice.press('Home');
  await expect(choice).toHaveValue('omit');
  await expect(password).toHaveCount(0);
  await choice.press('ArrowDown');
  await expect(password).toHaveValue('');
});

test('an AllStarLink Connect draft preserves a mode without an available label', async ({ page }) => {
  const writes = [];
  page.on('request', request => { if (request.method() !== 'GET') writes.push(request.method()); });
  await mountEditor(page, `
import { useState } from 'react';
import { AccountConnectionDialog } from './src/configuration/account-connections.jsx';

const labels = {
  'config-account-connect': 'Connect', 'config-account-node-number': 'Node number', 'config-account-mode': 'Mode',
};
const t = key => labels[key] ?? key;
const label = () => undefined;
const variant = { properties: { mode: { enum: ['transceive', 'monitor', 'local-monitor'] } } };
function Editor() {
  const [draft, setDraft] = useState();
  const actions = { available: true, variant: command => command === 'connect' ? variant : undefined,
    submit: action => setDraft(action) };
  return <>
    <AccountConnectionDialog family="allstarlink" dialog={{ kind: 'connect', command: 'connect' }}
      status={{ connections: [] }} {...{ actions, t, label }} onClose={() => {}} />
    <output>{JSON.stringify(draft)}</output>
  </>;
}
`);
  const dialog = page.getByRole('dialog', { name: 'Connect', exact: true });
  const mode = dialog.getByRole('combobox', { name: 'Mode', exact: true });
  await expect(mode).toHaveValue('transceive');
  await expect(mode.getByRole('option', { name: 'monitor', exact: true })).toHaveCount(1);
  await mode.press('ArrowDown');
  await expect(mode).toHaveValue('monitor');
  await expect(mode.locator('option:checked')).toHaveText('monitor');
  await dialog.getByRole('textbox', { name: 'Node number', exact: true }).fill('23456');
  await dialog.getByRole('button', { name: 'Connect', exact: true }).press('Enter');
  await expect(page.locator('output')).toHaveText('{"action":"connect","parameter":"23456","mode":"monitor"}');
  expect(writes).toEqual([]);
});

test('closing a Permanent Link dialog aborts its pending group receipt and restores focus', async ({ page }) => {
  await mountEditor(page, `
import { useState } from 'react';
import { AccountConnectionDialog } from './src/configuration/account-connections.jsx';

const labels = {
  'config-account-connect-permanent': 'Connect Permanent Link',
  'config-account-node-number': 'Node number', 'config-account-link-group': 'Link group',
};
const t = key => labels[key] ?? key;
const owner = {};
const meta = { configuration_revision: 'fixture-revision' };
const collection = { url: '/api/v1/configuration/ports/port/permanent-groups/',
  etag: '"fixture-groups"', body: { meta } };
const effective = { body: { meta } };
const member = { body: { meta, key: 'site-net', effective: { group_name: 'Site net', remote_node: ['23456'] } } };
const pending = Promise.withResolvers();
let write;
const api = {
  follow(resource, relation) {
    if (resource === owner && relation === 'rpt:permanent-groups') return Promise.resolve(collection);
    if (resource === collection && relation === 'rpt:effective') return Promise.resolve(effective);
    throw new Error('Unexpected resource relation');
  },
  methods: () => Promise.resolve(new Set(['POST'])),
  links: (resource, relation) => resource === effective && relation === 'item' ? ['group-projection'] : [],
  get: url => url === 'group-projection' ? Promise.resolve(member) : Promise.reject(new Error('Unadvertised group')),
  write(_entry, target, method, { etag, signal, body }) {
    if (write) throw new Error('Unexpected second group write');
    write = { url: target.url, method, etag, signal, body };
    return pending.promise;
  },
};
window.permanentFixture = {
  started: () => Boolean(write),
  submitted() {
    const { signal, ...request } = write;
    return { ...request, aborted: signal.aborted };
  },
  deliver: () => pending.resolve({ body: { desired_revision: 'retired-receipt' } }),
};
function Editor() {
  const [visible, setVisible] = useState(false);
  const actions = { available: true, variant: () => undefined, submit: () => { throw new Error('Unexpected command'); } };
  return <>
    <button type="button" onClick={() => setVisible(true)}>Open permanent link</button>
    {visible && <AccountConnectionDialog family="allstarlink" dialog={{ kind: 'connect', command: 'connect_permanent' }}
      status={{ connections: [] }} {...{ actions, api, owner, t }} label={() => undefined} onClose={() => setVisible(false)} />}
  </>;
}
`);
  const open = page.getByRole('button', { name: 'Open permanent link', exact: true });
  const dialog = page.getByRole('dialog', { name: 'Connect Permanent Link', exact: true });
  const group = dialog.getByRole('combobox', { name: 'Link group', exact: true });
  const submit = dialog.getByRole('button', { name: 'Connect Permanent Link', exact: true });
  await open.press('Enter');
  await group.selectOption({ label: 'Site net' });
  await dialog.getByRole('textbox', { name: 'Node number', exact: true }).fill('34567');
  await submit.press('Enter');
  await page.waitForFunction(() => window.permanentFixture.started());
  await expect(submit).toBeDisabled();
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  await expect(open).toBeFocused();
  expect(await page.evaluate(() => window.permanentFixture.submitted())).toMatchObject({
    url: '/api/v1/configuration/ports/port/permanent-groups/', method: 'POST', etag: '"fixture-groups"', aborted: true,
    body: { key: 'site-net', configuration: { group_name: 'Site net', remote_node: ['23456', '34567'] } },
  });
  await open.press('Enter');
  await expect(group).toHaveValue('');
  await page.evaluate(async () => {
    window.permanentFixture.deliver();
    await new Promise(requestAnimationFrame);
  });
  await expect(submit).toBeEnabled();
  await expect(dialog).not.toContainText('config-saved');
});

test('a refreshed unread count wins over a late successful response from its retired request', async ({ page }) => {
  await mountEditor(page, `
import { useEffect, useState } from 'react';
import { useUnreadMessages } from './src/account/unread.js';

const entry = {};
const retired = Promise.withResolvers();
let oldSignal;
const api = {
  links: () => ['/api/v1/voice-messaging/'],
  get(_href, { signal }) {
    if (oldSignal) return Promise.resolve({ body: { unread_count: 3 } });
    oldSignal = signal;
    return retired.promise;
  },
};
window.unreadFixture = {
  started: () => Boolean(oldSignal),
  aborted: () => oldSignal.aborted,
  deliver: () => retired.resolve({ body: { unread_count: 8 } }),
};
function Editor() {
  const { count, refresh } = useUnreadMessages(api, entry);
  const [delivered, setDelivered] = useState(false);
  useEffect(() => { void retired.promise.then(() => setDelivered(true)); }, []);
  return <>
    <output aria-label="Unread messages">{count}</output>
    <button type="button" onClick={refresh}>Refresh</button>
    <output aria-label="Retired response">{delivered ? 'Received' : 'Pending'}</output>
  </>;
}
`);
  const unread = page.getByLabel('Unread messages', { exact: true });
  await page.waitForFunction(() => window.unreadFixture.started());
  await expect(unread).toHaveText('0');
  await page.getByRole('button', { name: 'Refresh', exact: true }).press('Enter');
  await expect(unread).toHaveText('3');
  expect(await page.evaluate(() => window.unreadFixture.aborted())).toBe(true);
  await page.evaluate(() => window.unreadFixture.deliver());
  await expect(page.getByLabel('Retired response', { exact: true })).toHaveText('Received');
  await expect(unread).toHaveText('3');
});

async function verifyRetiredStatus(page, failure) {
  await mountEditor(page, `
import { useEffect, useState } from 'react';
import { useRead } from './src/configuration/resource.jsx';
import { useStatus } from './src/status/use-status.js';
import { statusSelection } from './src/status/wire.js';

const oldPath = '/api/v1/status/snapshot/old/';
const newPath = '/api/v1/status/snapshot/current/';
const old = Promise.withResolvers();
const previousSettings = Promise.withResolvers();
const decoded = Promise.withResolvers();
let oldSignal, settingsSignal;
const response = name => Response.json({
  snapshot_id: name, boot_id: 'fixture-boot', state_cursor: '1', monotonic_ms: '10',
  page_index: 0, complete: true, selection: statusSelection({ view: 'overview' }),
  status: { site: { identity: { name } } },
});
window.fetch = async (url, { signal }) => {
  const path = new URL(url).pathname;
  if (path === newPath) return response('Current station');
  if (path !== oldPath) throw new Error('Unexpected snapshot URL');
  oldSignal = signal;
  return old.promise;
};
window.snapshotFixture = {
  started: () => Boolean(oldSignal && settingsSignal),
  aborted: () => oldSignal.aborted && settingsSignal.aborted,
  deliver(failure) {
    previousSettings.resolve('Previous settings');
    if (failure) {
      old.resolve(new Response(null, { status: 401 }));
      setTimeout(decoded.resolve, 0);
      return;
    }
    const previous = response('Previous station');
    const json = previous.json.bind(previous);
    previous.json = async () => {
      const body = await json();
      setTimeout(decoded.resolve, 0);
      return body;
    };
    old.resolve(previous);
  },
};
function Editor() {
  const [current, setCurrent] = useState(false);
  const [delivered, setDelivered] = useState(false);
  const { cut, pausedAt, togglePause } = useStatus({ view: 'overview', snapshotHref: current ? newPath : oldPath });
  const settings = useRead(signal => {
    if (current) return 'Current settings';
    settingsSignal = signal;
    return previousSettings.promise;
  }, [current]);
  useEffect(() => { void decoded.promise.then(() => setDelivered(true)); }, []);
  return <>
    <output aria-label="Station name">{cut?.status.site.identity.name}</output>
    <output aria-label="Settings name">{settings.data}</output>
    <button type="button" onClick={togglePause}>Toggle pause</button>
    <output aria-label="Status display">{pausedAt === undefined ? 'Live' : 'Paused'}</output>
    <button type="button" onClick={() => setCurrent(true)}>Switch source</button>
    <output aria-label="Retired snapshot">{delivered ? 'Received' : 'Pending'}</output>
  </>;
}
`);
  const station = page.getByLabel('Station name', { exact: true });
  const settings = page.getByLabel('Settings name', { exact: true });
  const display = page.getByLabel('Status display', { exact: true });
  const pause = page.getByRole('button', { name: 'Toggle pause', exact: true });
  await page.waitForFunction(() => window.snapshotFixture.started());
  await pause.press('Enter');
  await expect(display).toHaveText('Live');
  await page.getByRole('button', { name: 'Switch source' }).press('Enter');
  await expect(station).toHaveText('Current station');
  await expect(settings).toHaveText('Current settings');
  expect(await page.evaluate(() => window.snapshotFixture.aborted())).toBe(true);
  await page.evaluate(fail => window.snapshotFixture.deliver(fail), failure);
  await expect(page.getByLabel('Retired snapshot', { exact: true })).toHaveText('Received');
  await expect(station).toHaveText('Current station');
  await expect(settings).toHaveText('Current settings');
  await pause.press('Enter');
  await expect(display).toHaveText('Paused');
  await pause.press('Enter');
  await expect(display).toHaveText('Live');
}

test('newer status and settings reads stay visible after previous responses finish', async ({ page }) => {
  await verifyRetiredStatus(page, false);
});

test('a rejected retired status request cannot clear the new snapshot', async ({ page }) => {
  await verifyRetiredStatus(page, true);
});

test('a pending Home roster read cannot consume a newer Refresh request', async ({ page }) => {
  await mountEditor(page, `
import { startTransition } from 'react';
import { useStatus } from './src/status/use-status.js';
import { statusSelection } from './src/status/wire.js';

const previous = Promise.withResolvers();
let rosterReads = 0;
const refreshPorts = () => ++rosterReads === 1 ? previous.promise : Promise.resolve([]);
window.rosterReads = () => rosterReads;
window.fetch = async url => {
  if (new URL(url).pathname !== '/api/v1/status/snapshot/') throw new Error('Unexpected station snapshot URL');
  const name = ['Initial station', 'Earlier refresh', 'Current station'][rosterReads];
  return Response.json({
    snapshot_id: name, boot_id: 'fixture-boot', state_cursor: '1', monotonic_ms: '10',
    page_index: 0, complete: true, selection: statusSelection({ view: 'overview' }),
    status: { site: { identity: { name } } },
  });
};
function Editor() {
  const status = useStatus({ view: 'overview', snapshotHref: '/api/v1/status/snapshot/', refreshPorts });
  const refresh = () => {
    startTransition(status.refresh);
    // The earlier roster response was already queued while the next refresh
    // was pending. Deliver it before the transition commits.
    if (rosterReads === 1) previous.resolve([]);
  };
  return <>
    <output aria-label="Station name">{status.cut?.status.site.identity.name}</output>
    <button type="button" onClick={refresh}>Refresh</button>
  </>;
}
`);
  const station = page.getByLabel('Station name', { exact: true });
  const refresh = page.getByRole('button', { name: 'Refresh', exact: true });
  await expect(station).toHaveText('Initial station');
  await refresh.press('Enter');
  await expect.poll(() => page.evaluate(() => window.rosterReads())).toBe(1);
  await refresh.press('Enter');
  await expect(station).toHaveText('Current station');
  expect(await page.evaluate(() => window.rosterReads())).toBe(2);
});

test('reselecting a telemetry category keeps current options when the old read resolves', async ({ page }) => {
  const telemetry = definitions.macroControlAction.oneOf.find(option => option.properties.action.const === 'set_telemetry_enabled');
  await mountEditor(page, `
import { useState } from 'react';
import { setField } from './src/configuration/authoring.js';
import { ProfileFields } from './src/configuration/fields.jsx';

const schema = { type: 'object', properties: { configuration: { type: 'object', properties: {
  action: { oneOf: [${JSON.stringify(telemetry)}] },
} } } };
const names = {
  'config-telemetry-message-type': 'Message type', 'config-telemetry-message': 'Message',
  'config-loading': 'Loading', 'config-choose': 'Choose',
};
const label = ({ key, value }) => value ?? key;
const t = key => names[key] ?? key;
const previous = Promise.withResolvers();
let oldSignal;
const eventReferences = {
  loadTelemetryOptions(kind, signal) {
    if (kind === 'announcement') return Promise.resolve([{ key: 'current-announcement', title: 'Current announcement' }]);
    if (oldSignal) return Promise.resolve([{ key: 'current-id', title: 'Current station ID' }]);
    oldSignal = signal;
    return previous.promise;
  },
};
window.telemetryOptions = {
  started: () => Boolean(oldSignal),
  aborted: () => oldSignal.aborted,
  deliver: () => previous.resolve([{ key: 'old-id', title: 'Retired station ID' }]),
};
function Editor() {
  const [draft, setDraft] = useState({ configuration: { action: {
    action: 'set_telemetry_enabled', kind: 'identifier', enabled: true,
  } } });
  return <>
    <ProfileFields {...{ schema, draft, label, t, eventReferences }} profile="macro" editableAll
      update={(path, value) => setDraft(current => setField(current, path, value))} />
    <output aria-label="Draft request">{JSON.stringify(draft.configuration.action)}</output>
  </>;
}
`);
  const type = page.getByRole('combobox', { name: 'Message type', exact: true });
  const messages = page.getByRole('combobox', { name: 'Message', exact: true });
  await page.waitForFunction(() => window.telemetryOptions.started());
  await type.selectOption('announcement');
  await expect(messages.getByRole('option', { name: 'Current announcement', exact: true })).toHaveCount(1);
  await type.selectOption('identifier');
  await messages.selectOption({ label: 'Current station ID' });
  expect(await page.evaluate(() => window.telemetryOptions.aborted())).toBe(true);
  await page.evaluate(async () => {
    window.telemetryOptions.deliver();
    await new Promise(requestAnimationFrame);
  });
  await expect(messages.getByRole('option', { name: 'Retired station ID', exact: true })).toHaveCount(0);
  await expect(messages).toHaveValue('current-id');
  await expect(page.getByLabel('Draft request', { exact: true }))
    .toHaveText('{"action":"set_telemetry_enabled","kind":"identifier","enabled":true,"name":"current-id"}');
});

test('a warning setup finishing after dismissal cannot replace the reopened draft', async ({ page }) => {
  const { event, eventStartBoundary, eventBoundary, eventWarning, hronExpression, replacementGroupKeys } = definitions;
  await mountEditor(page, `
import { useState } from 'react';
import { setField } from './src/configuration/authoring.js';
import { ProfileFields } from './src/configuration/fields.jsx';

const schema = { ...${JSON.stringify(event)},
  $defs: ${JSON.stringify({ eventStartBoundary, eventBoundary, eventWarning, hronExpression, replacementGroupKeys })} };
const label = ({ key, value }) => value ?? key;
const t = key => key === 'config-warning-message' ? 'Warning message' : key;
const oldWarning = Promise.withResolvers();
let oldSignal;
const eventReferences = {
  macros: [], messages: [{ key: 'retired', title: 'Earlier warning' }, { key: 'current', title: 'Current warning' }],
  currentMessage: value => value === 'current-macro' ? 'current' : undefined,
  canCreate: () => false,
  configureWarning(item, signal) {
    if (item.key === 'current') return Promise.resolve('current-macro');
    oldSignal = signal;
    return oldWarning.promise;
  },
};
window.warningFixture = {
  started: () => Boolean(oldSignal),
  aborted: () => oldSignal.aborted,
  deliver: () => oldWarning.resolve('retired-macro'),
};
function Editor() {
  const [visible, setVisible] = useState(true);
  const [draft, setDraft] = useState({ start: { warnings: [{ at: 'every day at 18:55 in America/Chicago' }] } });
  const warn = draft.start.warnings[0];
  return <>
    <button type="button" onClick={() => setVisible(!visible)}>{visible ? 'Dismiss editor' : 'Open editor'}</button>
    {visible && <ProfileFields {...{ schema, draft, label, t, eventReferences }} profile="event" editableAll
      update={(path, value) => setDraft(current => setField(current, path, value))} />}
    <output aria-label="Draft warning macro">{warn.macro}</output>
  </>;
}
`);
  const warning = page.getByRole('combobox', { name: 'Warning message', exact: true });
  const macro = page.getByLabel('Draft warning macro', { exact: true });
  await warning.selectOption({ label: 'Earlier warning' });
  await page.waitForFunction(() => window.warningFixture.started());
  await expect(warning).toBeDisabled();
  await page.getByRole('button', { name: 'Dismiss editor', exact: true }).press('Enter');
  await expect(warning).toHaveCount(0);
  expect(await page.evaluate(() => window.warningFixture.aborted())).toBe(true);
  await page.getByRole('button', { name: 'Open editor', exact: true }).press('Enter');
  await warning.selectOption({ label: 'Current warning' });
  await expect(macro).toHaveText('current-macro');
  await page.evaluate(async () => {
    window.warningFixture.deliver();
    await new Promise(requestAnimationFrame);
  });
  await expect(warning).toHaveValue('item:current');
  await expect(macro).toHaveText('current-macro');
});

test('an optional write-only legacy credential starts omitted and retains its input constraints', async ({ page }) => {
  const pinHash = definitions.mailbox.properties.pin_hash;
  await mountEditor(page, `
import { credentialFields } from './src/configuration/authoring.js';
import { SecretEdit } from './src/configuration/resource.jsx';

const [field] = credentialFields({ type: 'object', properties: { pin_hash: ${JSON.stringify(pinHash)} } });
const messages = {
  'config-credential-choice': 'Credential intent', 'config-credential-omit': 'Omit',
  'config-credential-replace': 'Replace', 'config-credential-clear': 'Clear',
  'config-pin-hash-help': 'Enter a PHC hash for this legacy credential.',
  'config-credential-invalid': 'The credential format is invalid.',
};
const t = key => messages[key] ?? key;
function Editor() {
  return <SecretEdit {...{ field, t }} create name="Stored credential" fieldMessages={new Map()} clearFieldError={() => {}} />;
}
`);
  const intent = page.getByRole('combobox', { name: 'Credential intent', exact: true });
  const password = page.getByLabel('Stored credential', { exact: true });
  await expect(intent.locator('option:checked')).toHaveText('Omit');
  await expect(intent.getByRole('option', { name: 'Clear', exact: true })).toHaveCount(0);
  await expect(password).toHaveCount(0);
  await intent.press('ArrowDown');
  await expect(password).toHaveAttribute('type', 'password');
  await expect(password).toHaveAttribute('maxlength', String(pinHash.maxLength));
  await expect(password).toHaveAccessibleDescription('Enter a PHC hash for this legacy credential.');
  await expect(password).toHaveValue('');
  await password.fill('invalid fixture data');
  await expect(password).toHaveJSProperty('validationMessage', 'The credential format is invalid.');
  await intent.press('Home');
  await expect(password).toHaveCount(0);
});
