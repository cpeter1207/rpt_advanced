import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createServer } from 'vite';
import { hasPortStationSettings } from '../src/configuration/port-station.js';
import { configurationMenu, singlePortSettings } from '../src/configuration/navigation.js';

await import('../scripts/build-catalog.js');
const app = await createServer({
  root: fileURLToPath(new URL('..', import.meta.url)),
  configFile: false, appType: 'custom', esbuild: { jsx: 'automatic' },
  server: { middlewareMode: true, hmr: false, watch: null },
});
after(() => app.close());

// Load the authored JSX with the application's compiler and exercise its domain functions directly.
const { settingPathFilter, updateCollectionRoster } = await app.ssrLoadModule('/src/configuration/tasks.jsx');
const { DeviceTable, EquipmentSourceFields, PortAccessChoices, deviceDefaults, deviceRows, deviceSettingsField, discoveredDevices } =
  await app.ssrLoadModule('/src/configuration/equipment.jsx');
const { Editor, Feedback, OperationReceipt, editorData, inheritSetting, scopeResource } = await app.ssrLoadModule('/src/configuration/resource.jsx');
const { ProfileFields } = await app.ssrLoadModule('/src/configuration/fields.jsx');
const { SettingsWorkspace } = await app.ssrLoadModule('/src/configuration/workspace.jsx');
const { ConfigurationCollectionTable, collectionColumns } = await app.ssrLoadModule('/src/configuration/collection-table.jsx');
const { ActionMenu } = await app.ssrLoadModule('/src/configuration/action-menu.jsx');
const { accountCreationDefaults } = await app.ssrLoadModule('/src/configuration/protocol-accounts.jsx');
const { SpeechVoiceSetting } = await app.ssrLoadModule('/src/configuration/speech-voices.jsx');
const { CodecOrder } = await app.ssrLoadModule('/src/configuration/codec-order.jsx');
const { accountStatus, accountConnectionOptions, AccountOperationFeedback } =
  await app.ssrLoadModule('/src/configuration/account-connections.jsx');
const { Diagnostics } = await app.ssrLoadModule('/src/status/index.jsx');
const { Fields } = await app.ssrLoadModule('/src/status/display.jsx');
const { Meters } = await app.ssrLoadModule('/src/status/meters.jsx');
const { SiteResources } = await app.ssrLoadModule('/src/status/site-overview.jsx');
const { MessageLocale, MessageTemplateInput } = await app.ssrLoadModule('/src/configuration/message-parts.jsx');
const { readScheduleTime, writeScheduleTime } = await app.ssrLoadModule('/src/configuration/schedule-builder.jsx');
const { CalibrationStep, InterfaceStep, measurementPrompt, PortSettingsStep, transmitProgress, TransmitToneStep, VerifyPortStep } =
  await app.ssrLoadModule('/src/configuration/setup-radio-steps.jsx');
const { savedPortReceipt } = await app.ssrLoadModule('/src/configuration/setup-radio-session.js');
const { isSa818 } = await app.ssrLoadModule('/src/configuration/setup-sa818.jsx');
const localized = key => key;
const render = (Component, props) => renderToStaticMarkup(createElement(Component, { ...props, t: localized }));
const profileFields = (properties, configuration, options = {}) => render(ProfileFields, {
  schema: { type: 'object', $defs: { ctcssTone: { enum: [66, 67, 69.3, 99, 100] } },
    properties: { configuration: { type: 'object', properties } } },
  draft: { configuration }, label: ({ key, value }) => value === undefined ? key : undefined,
  editableAll: true, ...options,
});

test('a courtesy resource inherits only a named site level, leaving General level to its own scope', () => {
  const path = ['configuration', 'level_db'];
  const tone = '/api/v1/configuration/site/telemetry/courtesies/site-tone/';
  const settings = '/api/v1/configuration/site/telemetry/settings/';
  const projection = (origin, field = '/level_db') => ({
    body: { _links: { 'rpt:source': { href: tone } }, meta: { sources: { [field]: origin } } },
  });
  assert.equal(inheritSetting(path, 'courtesy', projection({ kind: 'resource', href: tone })), true);
  assert.equal(inheritSetting(path, 'courtesy', projection({ kind: 'resource', href: settings })), false);
  assert.equal(inheritSetting(path, 'courtesy', projection({ kind: 'resource', href: settings }, '/configuration/level_db')), false);
  assert.equal(inheritSetting(path, 'courtesy', projection({ kind: 'built-in' })), false);
  assert.equal(inheritSetting(['configuration', 'tone', 'sequence'], 'courtesy', projection({ kind: 'resource', href: settings })), true);
});

test('advertised Port Setup Wizard is first in single-port and multiport settings', () => {
  const api = { links: (owner, relation) => owner?.links?.[relation] ?? [] };
  const site = { body: { configuration: { multiport: false } } };
  const port = { body: { id: 'port' }, links: { 'rpt:commissioning': ['/commissioning/'] } };
  const label = ({ key }) => key;
  const first = singlePortSettings(api, {}, port, site, {}, localized, label)[0].choices;
  assert.deepEqual(first.slice(0, 2).map(choice => choice.key), ['setup-wizard', 'metadata']);
  site.body.configuration.multiport = true;
  assert.equal(configurationMenu(api, {}, port, 'port', localized, label, site)[0].choices[0].key, 'setup-wizard');
  assert.equal(configurationMenu(api, {}, site, 'site', localized, label, site)[0].choices[0].key, 'metadata');
  port.links = {};
  assert.equal(configurationMenu(api, {}, port, 'port', localized, label, site)[0].choices[0].key, 'metadata');
});

test('setup action prompts distinguish a full keypad check, a pending transmitter, and a local microphone', () => {
  const prompt = (kind, prompt, radioless) => measurementPrompt({ kind, state: 'running', prompt }, localized, radioless);
  assert.equal(prompt('dtmf_full', 'send_digits'), 'config-radio-setup-prompt-send-full-keypad');
  assert.equal(prompt('dtmf', 'send_digits'), 'config-radio-setup-prompt-send-digits');
  assert.equal(prompt('voice', 'record_voice', true), 'config-radio-setup-local-prompt-speak');
  assert.equal(prompt('noise', 'measure_noise', true), undefined);
  assert.equal(transmitProgress({ ptt_requested: true, physical_ptt: false }, false, localized),
    'config-radio-setup-ptt-awaiting-key');
});

test('commissioning recovery accepts the saved resource link and identifies SA818 only from supported profiles or product names', () => {
  const session = { url: '/commissioning/saved/', body: { saved: { created: 'port1' } } };
  const api = { links: () => ['/configuration/ports/port1/'] };
  assert.equal(savedPortReceipt(api, session).location, '/configuration/ports/port1/');
  assert.equal(savedPortReceipt(api, { ...session, body: {} }), undefined);
  assert.equal(isSa818({ usb_identity: { product: ' SHARI PiXX ' } }), true);
  assert.equal(isSa818({ usb_identity: { product: 'General USB Audio' } }), false);
  assert.equal(isSa818({ selected_preset: 'shari' }), true);
});

test('setup settings preserve historical CTCSS and withhold signaling choices a receiver cannot use', () => {
  const legacy = render(PortSettingsStep, { draft: { tone_family: 'ctcss', rx_tone_enabled: true,
    rx_ctcss_hz: 99.9, rx_ctcss_source: 'external' }, capabilities: { external_ctcss: true } });
  assert.match(legacy, /<option value="99\.9" selected="">99\.9<\/option>/);
  assert.match(legacy, /<option value="external" selected="">config-radio-setup-source-external<\/option>/);
  assert.doesNotMatch(legacy, /<option value="dsp"/);
  const independent = render(PortSettingsStep, { draft: { rx_tone_family: 'none', tx_tone_family: 'ctcss' },
    capabilities: { external_ctcss: false } });
  assert.equal((independent.match(/<option value="ctcss"/g) ?? []).length, 1);
  assert.doesNotMatch(independent, /<option value="dcs"/);
  assert.match(independent, /config-radio-setup-ctcss-tone/);

  const report = render(VerifyPortStep, { operation: 'simplex', identity: { callsign: 'N0TEST', name: 'Demo' },
    draft: { rx_tone_family: 'dcs', rx_dcs_code: '023N', tx_tone_family: 'ctcss' },
    capabilities: { dsp_squelch: true }, checks: { squelch: 'not_applicable' } });
  assert.match(report, /config-radio-setup-review-dcs/);
  assert.match(report, /config-not-set/);
  assert.match(report, /config-radio-setup-result-not_applicable/);
  assert.doesNotMatch(report, /config-radio-setup-check-cos|config-radio-setup-check-reference/);
  const hardware = render(VerifyPortStep, { operation: 'simplex', identity: { callsign: 'N0TEST' },
    draft: { cos_source: 'hardware' }, capabilities: { cos: true }, checks: { squelch: 'passed', cos: 'passed' } });
  assert.match(hardware, /config-radio-setup-check-cos/);
  assert.doesNotMatch(hardware, /config-radio-setup-check-squelch/);
  const external = render(TransmitToneStep, { draft: { tx_tone_family: 'dcs' }, capabilities: { ptt: false } });
  assert.match(external, /config-radio-setup-external-signaling/);
  assert.doesNotMatch(external, /config-radio-setup-test-signaling/);
});

test('interface and voice calibration distinguish missing hardware, clipping, and an out-of-target sample', () => {
  const devices = [{ id: '1', label: 'Radio', presets: [] }, { id: '2', label: 'Radio', location: 'rack' }];
  const controls = { devices, selected: '1', capabilities: {}, pins: [], draft: {} };
  const inventory = render(InterfaceStep, controls);
  assert.match(inventory, /Radio · 1/);
  assert.match(inventory, /Radio · rack/);
  assert.match(inventory, /config-radio-setup-wiring-unavailable/);
  const receiver = render(InterfaceStep, { ...controls, session: { settings: { cos_source: 'hardware' },
    interface: { audio: { playback_channels: 2 } }, result: { kind: 'squelch', state: 'running' }, observations: { adc_clipped: true } } });
  assert.match(receiver, /config-radio-setup-temp-dsp/);
  assert.match(receiver, /config-radio-setup-clipping/);
  assert.doesNotMatch(receiver, /config-radio-setup-cos-source/);
  assert.match(receiver, /<option value="shared" selected="">config-radio-setup-wiring-shared<\/option>/);
  const localControls = render(InterfaceStep, { ...controls, radioless: true, capabilities: { cos: true },
    session: { settings: {}, observations: {} } });
  assert.match(localControls, /config-radio-setup-local-talk-state[\s\S]+config-radio-setup-read-unavailable/);

  const voice = (observations, radioless) => render(CalibrationStep, {
    step: 'voice', result: { kind: 'voice', state: 'needs_verification' }, capabilities: {}, observations, radioless,
    draft: {}, limits: { rx_gain_db: [-30, 30, 0.1, 0] },
  });
  assert.match(voice({ adc_clipped: true }), /config-radio-setup-clipping/);
  assert.match(voice({ adc_clipped: true }, true), /config-radio-setup-local-clipping/);
  assert.match(voice({}), /config-radio-setup-voice-not-measured/);
  assert.match(voice({}, true), /config-radio-setup-local-voice-not-measured/);
  assert.match(voice({ voice_lufs: -39 }), /config-radio-setup-voice-outside-targets/);
  const keypad = render(CalibrationStep, { step: 'dtmf', result: { kind: 'dtmf_full', state: 'passed' } });
  assert.match(keypad, /<button type="button" disabled="">config-radio-setup-dtmf-full<\/button>/);
  const returned = render(CalibrationStep, { step: 'voice', checks: { voice: 'passed' } });
  assert.match(returned, /config-radio-setup-result-passed/);
});

test('first port settings retain a controller-advertised language tag without a browser display name', () => {
  const html = profileFields({ language: { type: 'string', enum: ['en-US', 'legacy_locale'] } },
    { language: 'legacy_locale' }, { portSetup: true });
  assert.match(html, /<option value="1" selected="">legacy_locale<\/option>/);
});

test('on-air language choices reflect installed packs without rewriting a saved unknown locale', () => {
  const entry = { body: { _embedded: { 'rpt:message-locales': {
    locales: ['en-US', 'es', 'es', '', null],
  } } } };
  const schema = { language: { type: 'string' } };
  const html = profileFields(schema, { language: 'fr-CA' }, { entry });
  assert.match(html, /<select /);
  assert.match(html, /<option value="current" selected="">/);
  assert.equal([...html.matchAll(/<option /g)].length, 3);
  assert.match(profileFields(schema, { language: 'es' }, { entry }), /<option value="1" selected="">/);
  const limited = profileFields({ language: { type: 'string', enum: ['en-US'] } }, { language: 'en-US' }, { entry });
  assert.equal([...limited.matchAll(/<option /g)].length, 1);
});

test('the Settings workspace leaves categories without a visible editor out of navigation', () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'window');
  Object.defineProperty(globalThis, 'window', { configurable: true, value: { innerWidth: 1280 } });
  try {
    const general = { family: 'general', choices: [{ key: 'metadata', title: 'General Settings' }] };
    const equipment = choices => render(SettingsWorkspace, {
      api: { links: () => [] }, scope: 'site', currentScope: 'site', task: 'metadata', parts: {}, visible: true,
      sections: [general, { family: 'equipment', title: 'Equipment', choices }],
    });
    const empty = equipment([]);
    assert.match(empty, /aria-current="page"[^>]*>General Settings</);
    assert.doesNotMatch(empty, />Equipment<|>Device Settings</);
    const present = equipment([{ key: 'devices', title: 'Device Settings' }]);
    assert.match(present, />Equipment<\/h2>/);
    assert.match(present, />Device Settings<\/button>/);
  } finally {
    if (previous) Object.defineProperty(globalThis, 'window', previous);
    else delete globalThis.window;
  }
});

test('a collection edit applies to the current roster or the first visible readback', () => {
  const original = { body: { key: 'opening-net' } };
  const published = { body: { key: 'closing-net' } };
  const latest = { body: { key: 'evening-net' } };
  const visible = { version: 1, items: [original], projected: [original] };
  const current = { version: 2, items: [original, latest], projected: [latest] };
  const afterSave = roster => ({ items: [...roster.items, published] });
  assert.deepEqual(updateCollectionRoster(undefined, visible, afterSave), {
    version: 1, items: [original, published], projected: [original],
  });
  assert.deepEqual(updateCollectionRoster(current, visible, afterSave), {
    version: 2, items: [original, latest, published], projected: [latest],
  });
  assert.deepEqual(current.items, [original, latest]);
});

test('Settings projections keep interface ownership and timing on their designated pages', () => {
  const shared = { hasInterface: true, hasSharedDevices: true };
  const local = { hasInterface: false, hasSharedDevices: false };
  const filter = (key, options = shared) => settingPathFilter({ key }, options);
  const radio = settingPathFilter({ key: 'metadata', radioMetadata: true }, shared);
  const interfaceFields = settingPathFilter({ key: 'interface', sharedInterface: true }, shared);
  const includes = (predicate, ...settings) =>
    settings.map(setting => predicate(['configuration', ...setting.split('/')]));

  assert.deepEqual(includes(radio, 'name', 'enabled', 'duplex_mode'), [true, true, false]);
  assert.equal(radio(['meta', 'name']), false);
  assert.deepEqual(includes(interfaceFields, 'keyboard', 'audio/device', 'parallel/device', 'parallel/base_address',
    'serial/device', 'serial/baud', 'gpio'), [true, true, true, false, true, false, false]);
  assert.deepEqual(includes(filter('output-assignments'), 'output_a_assignment', 'output_b_assignment', 'bandpass'),
    [true, true, false]);
  assert.deepEqual(includes(filter('tx-audio'), 'output_a_assignment', 'output_b_assignment', 'bandpass'),
    [false, false, true]);
  assert.equal(filter('tx-audio', local), undefined);
  assert.deepEqual(includes(filter('rig-timing'), 'timing', 'timing/status_snapshot_interval_ms',
    'timing/tune_duration_ms', 'timing/scan_fast_ms', 'offset_magnitude_mhz'), [true, true, true, false, true]);
  assert.deepEqual(includes(filter('scan-timing'), 'timing/scan_fast_ms', 'timing/scan_medium_ms',
    'timing/scan_slow_ms', 'offset_magnitude_mhz'), [true, true, true, false]);
  assert.deepEqual(includes(filter('rx-bindings'), 'squelch/source', 'squelch/scancode', 'ctcss/frequency', 'dcs/source'),
    [true, true, false, true]);
  assert.deepEqual(includes(filter('rx-signaling'), 'squelch/source', 'squelch/enabled', 'ctcss/frequency'),
    [false, true, true]);
  assert.deepEqual(includes(filter('tx-signaling'), 'ptt/source', 'ptt/timing/hang_ms', 'ctcss/frequency'),
    [false, false, true]);
  assert.deepEqual(includes(filter('tx-hangtimes'), 'ptt/timing/hang_ms', 'ctcss/timing/hang_ms', 'dcs/timing/hang_ms',
    'ptt/timing/settle_ms'), [true, true, false, false]);
});

test('equipment discovery retains offline authored devices and omits invalid devices and pins', () => {
  const serial = { type: 'serial', device: '/dev/ttyUSB0' };
  const parallel = { type: 'parallel', device: '/dev/parport0', pins: [{ pin: '7', directions: ['output'] }, null, { pin: '8' }] };
  const collection = { body: { discovered: [serial, parallel, null, { type: 'serial', device: 2 }, { type: 'other', device: 'test' }] } };
  const disconnected = { url: '/serialized-port/', body: { configuration: { type: 'serial', device: '/dev/ttyUSB1', baud: 9600 } } };
  const discovered = { url: '/parallel-port/', body: { configuration: { type: 'parallel', device: '/dev/parport0', base_address: 888 } } };
  const malformed = { url: '/removed-driver/', body: { configuration: { type: 'other', device: 'test' } } };

  assert.deepEqual(discoveredDevices(undefined), []);
  assert.deepEqual(discoveredDevices({ body: { discovered: {} } }), []);
  assert.deepEqual(discoveredDevices(collection), [
    { ...serial, pins: [] }, { ...parallel, pins: [{ pin: '7', directions: ['output'] }] },
  ]);
  assert.deepEqual(deviceRows(collection, [disconnected, discovered, malformed]), [
    { ...serial, pins: [], available: true },
    { ...discovered.body.configuration, pins: [{ pin: '7', directions: ['output'] }], available: true, resource: discovered },
    { ...disconnected.body.configuration, available: false, resource: disconnected },
  ]);
});

test('device defaults and available settings match the selected device domain', () => {
  const serial = { type: 'serial', device: '/dev/ttyUSB0' };
  assert.deepEqual(deviceDefaults(serial, { configuration: { baud: 19200, parity: 'even', base_address: 888, pin: 3 } }),
    { key: 'serial:/dev/ttyUSB0', configuration: { ...serial, baud: 19200, parity: 'even' } });
  assert.deepEqual(deviceDefaults(serial, {}), { key: 'serial:/dev/ttyUSB0', configuration: serial });
  const serialFields = deviceSettingsField('serial');
  assert.equal(serialFields(['configuration']), true);
  assert.equal(serialFields(['configuration', 'baud']), true);
  assert.equal(serialFields(['configuration', 'base_address']), false);
  assert.equal(serialFields(['metadata', 'baud']), false);
  assert.equal(deviceSettingsField('unrecognized')(['configuration', 'baud']), undefined);
});

test('account creation omits hidden fields and defaults only settings advertised by that controller', () => {
  const fromProfile = properties => ({ properties: { configuration: { properties } } });
  const echoSchema = fromProfile({
    jitter: { properties: {
      target_ms: { default: 80 },
      calculated_ms: { readOnly: true, default: 40 },
      password: { writeOnly: true, default: 'must-stay-hidden' },
      maximum_ms: { type: 'integer' },
    } },
    transport: { properties: { mtu: { type: 'integer' } } },
  });
  const draft = { configuration: { callsign: 'N0CALL' } };
  assert.deepEqual(accountCreationDefaults('echolink', echoSchema, draft), {
    configuration: { callsign: 'N0CALL', jitter: { target_ms: 80 } },
  });
  assert.deepEqual(accountCreationDefaults('echolink', {}, draft), draft);
  assert.deepEqual(accountCreationDefaults('phone-patch', fromProfile({ provider: { properties: {
    protocol: { type: 'string' },
  } } }), { configuration: { provider: { server: 'pbx.test' } } }), {
    configuration: { provider: { protocol: 'sip', server: 'pbx.test' } },
  });
  assert.deepEqual(accountCreationDefaults('phone-patch', fromProfile({}), { configuration: {} }),
    { configuration: { provider: {} } });
  assert.deepEqual(draft, { configuration: { callsign: 'N0CALL' } });
});

test('collection rows summarize tones, recordings and millisecond timing with readable labels', () => {
  const renderRows = (columns, values) => render(ConfigurationCollectionTable, {
    title: 'Settings', columns, label: () => undefined, canRemove: () => false,
    rows: values.map((summary, index) => ({ key: 'fixture-' + index, title: 'Item ' + (index + 1), summary })),
  });
  const toneRows = renderRows(collectionColumns.courtesies, [
    { file_contents: 'fixture-encoded-audio', input: 'link', remote_node: 524951 },
    { tone: { sequence: '600 + 900' }, input: 'local' },
    { morse: { text: 'P' }, input: 'phone-patch' },
  ]);
  assert.match(toneRows, /<td>link · 524951<\/td><td>config-message-section-sound<\/td>/u);
  assert.match(toneRows, /<td>local<\/td><td>600 \+ 900<\/td>/u);
  assert.match(toneRows, /<td>phone-patch<\/td><td>P<\/td>/u);
  assert.doesNotMatch(toneRows, /fixture-encoded-audio/u);
  const announcement = renderRows(collectionColumns.announcements, [
    { file: 'announcement-4a9fd23b-4f4a-4ef6-9d48-d85153d950b0.opus', timing: { interval_ms: 2500 } },
  ]);
  const formatMs = new Intl.NumberFormat(undefined, { style: 'unit', unit: 'millisecond' });
  assert(announcement.includes('<td>config-message-section-sound</td><td>' + formatMs.format(2500) + '</td>'));
  assert.doesNotMatch(announcement, /4a9fd23b/u);
  assert.match(renderRows(collectionColumns.macros, [{ actions: undefined }]), /<td>—<\/td>/u);
  assert.match(renderRows(['members'], [{ members: undefined }]), /<td>—<\/td>/u);
});

test('speech selection preserves a configured voice while its catalog is unavailable', () => {
  const html = render(SpeechVoiceSetting, {
    context: { api: { links: () => [] }, t: localized, readOnly: true },
    value: '/voices/operator-configured.onnx',
  });
  assert.match(html, /<select[^>]* disabled=""/u);
  assert.match(html, /config-speech-voice-current/u);
  assert.doesNotMatch(html, /operator-configured|config-speech-manage/u);
});

test('codec preferences retain an inherited override while an unsupported schema has no controls', () => {
  const schema = { type: 'array', items: { type: 'string', enum: ['opus', 'ulaw'] }, default: ['opus'] };
  const context = { root: schema, t: localized, label: () => undefined, readOnly: true };
  const inherited = render(CodecOrder, { schema, context, optional: true, effective: ['slin@48000', 'opus'] });
  assert.match(inherited, /config-asl-codec-inherited/u);
  assert.match(inherited, /<li><span>slin@48000<\/span><\/li><li><span>opus<\/span><\/li>/u);
  assert.doesNotMatch(inherited, /<button|<select/u);
  assert.equal(render(CodecOrder, { schema: { type: 'array', items: { type: 'string' } }, context }), '');
});

test('single-port settings checks include legacy port mailboxes only before an account service is advertised', async () => {
  const entry = {};
  const ports = {};
  const port = { body: { configuration: { name: 'Local repeater' } } };
  const mailbox = {};
  const signal = new AbortController().signal;
  let collection = ports;
  let accountService = false;
  const reads = [];
  const api = {
    async follow(owner, relation, options) {
      assert.equal(options.signal, signal);
      if (owner === entry) { assert.equal(relation, 'rpt:ports'); return collection; }
      assert.equal(owner, port);
      reads.push(relation);
      return relation === 'rpt:mailboxes' ? mailbox : undefined;
    },
    async get(url, options) {
      assert.equal(options.signal, signal);
      assert.equal(url, '/ports/local/');
      return port;
    },
    links(owner, relation) {
      if (owner === entry && relation === 'rpt:access-roles') return accountService ? ['/access/roles/'] : [];
      if (owner === ports && relation === 'item') return ['/ports/local/'];
      if (owner === mailbox && relation === 'item') return ['/ports/local/mailboxes/one/'];
      return [];
    },
  };
  assert.equal(await hasPortStationSettings(api, entry, signal), true);
  assert(reads.includes('rpt:mailboxes'));
  reads.length = 0;
  accountService = true;
  assert.equal(await hasPortStationSettings(api, entry, signal), false);
  assert(!reads.includes('rpt:mailboxes'));
  collection = undefined;
  await assert.rejects(hasPortStationSettings(api, entry, signal), /Port collection unavailable/u);
});

test('account status counts only live connections and honors an explicitly reported permanent pause state', () => {
  const links = {
    paused: { type: 'allstarlink', state: 'paused', permanent: true },
    temporary: { type: 'allstarlink', state: 'connected' },
    unrelated: { type: 'echolink', state: 'connected', permanent: true },
  };
  const status = accountStatus({ links }, 'allstarlink', 'account');
  assert.equal(status.paused, true);
  assert.equal(status.temporary, 1);
  assert.equal(status.permanent, 0);
  assert.equal(accountStatus({ links, link_registrations: { registrations: {
    account: { registered: true, permanent_links_paused: false },
  } } }, 'allstarlink', 'account').paused, false);

  const active = { account: 'phone', phase: 'authenticated' };
  const calls = { active, ended: { account: 'phone', phase: 'disconnected' },
    another: { account: 'another-account', attached: true } };
  const phone = accountStatus({ phone_patch: { calls } }, 'phone-patch', 'phone');
  assert.deepEqual(phone.connections, [['active', active]]);
  const invoked = [];
  const actions = { available: true, variant: () => true, reset: () => invoked.push('reset') };
  const items = accountConnectionOptions('phone-patch', phone, actions, dialog => invoked.push(dialog), localized);
  assert(!items.some(item => item.key === 'permanent' || item.key === 'connect-permanent'));
  const disconnect = items.find(item => item.key === 'disconnect-all');
  assert.equal(disconnect.disabled, false);
  disconnect.activate();
  assert.deepEqual(invoked, ['reset', { kind: 'confirm', command: { action: 'phone_hangup', parameter: 'all' } }]);
});

test('account operation receipts display a public fallback for an unrecognized state', () => {
  const feedback = renderToStaticMarkup(createElement(AccountOperationFeedback, {
    actions: { receipt: { state: 'vendor-specific' } }, label: () => undefined,
    t: (key, args) => [key, args?.state].filter(Boolean).join(' '),
  }));
  assert.match(feedback, /connections-receipt config-not-set/u);
  assert.doesNotMatch(feedback, /vendor-specific/u);
});

test('an EchoLink proxy credential resource shows presence without exposing a password', () => {
  const schema = { type: 'object', properties: { configuration: { type: 'object', properties: {
    credentials: { type: 'object', properties: { password: { type: 'string', writeOnly: true } } },
  } } } };
  const initial = { url: '/api/v1/configuration/site/protocols/echolink/proxy/credentials/', etag: '"revision"',
    body: { meta: { credentials: { password_configured: true } } } };
  const editor = render(Editor, {
    initial, info: { profile: 'proxy-credentials', schema, methods: new Set(['PATCH']) },
    label: ({ key }) => key === 'password' ? 'Password' : undefined, DetailHeading: 'h3',
  });
  assert.match(editor, /<legend>Password<\/legend><p>config-credential-set<\/p>/u);
  assert.match(editor, /<option value="omit" selected="">config-credential-keep<\/option>/u);
  assert.match(editor, /<option value="replace">config-credential-replace<\/option>/u);
  assert.doesNotMatch(editor, /<input[^>]+type="password"/u);
});

test('a generic create editor uses advertised defaults when no caller provides replacements', () => {
  const schema = { title: 'device-collection', type: 'object', required: ['configuration'], properties: { key: { type: 'string' },
    configuration: { type: 'object', required: ['name'], properties: { name: { type: 'string', default: 'Spare device' } } },
  } };
  const editor = render(Editor, { create: true, initial: { body: {}, url: '/configuration/devices/', etag: '"revision"' },
    info: { schema, methods: new Set(['POST']) }, label: ({ key }) => key, DetailHeading: 'h3' });
  assert.match(editor, /value="Spare device"/);
  assert.match(editor, /config-create<\/button>/);
});

test('radio operation receipts announce failure and retain untranslated state text', () => {
  const localized = { submitted: 'Submitted', rejected: 'Rejected', indeterminate: 'Indeterminate' };
  const receipt = state => renderToStaticMarkup(createElement(OperationReceipt, {
    state, label: ({ value }) => localized[value], t: (key, { state }) => key + ' ' + state,
  }));
  assert.equal(receipt(undefined), '');
  assert.equal(receipt('submitted'), '<p>connections-receipt Submitted</p>');
  assert.equal(receipt('controller-queued'), '<p>connections-receipt controller-queued</p>');
  assert.equal(receipt('rejected'), '<p role="alert">connections-receipt Rejected</p>');
  assert.equal(receipt('indeterminate'), '<p role="alert">connections-receipt Indeterminate</p>');
});

test('diagnostics render monitored and new link types, output status, and unnamed records without displaying UUIDs', () => {
  const id = '9b3ce41d-fbbf-41b7-93d0-8a4c0e6cfa31';
  const other = 'aae11ef6-7a96-4779-93d3-e2c1a2eb3357';
  const page = render(Diagnostics, { portId: 'local', status: {
    phase: 'snapshot', cut: { status: {
      site: { resources: { network: { interfaces: { [id]: { rx_bps: '12000' } } } } },
      ports: { local: {
        equipment: { relay: { name: 'Power relay', requested_on: true } },
        telemetry: { [id]: { category: 'courtesy' } },
        links: { [id]: { type: 'allstarlink', name: 'Monitor', mode: 'monitor', media: { samples: [{ packets: 4 }] } },
          [other]: { type: 'fixture-link-provider', state: 'connected' } },
      } },
    } },
  } });
  for (const title of ['status-equipment-outputs', 'status-unnamed-telemetry', 'status-unnamed-interface',
    'status-other-links', 'status-unnamed-peer', 'status-media-sample']) assert(page.includes(title));
  assert.match(page, /<td>RCV<\/td>/u);
  assert.match(page, /<td>4<\/td>/u);
  assert(!page.includes(id));
  assert(!page.includes(other));
});

test('equipment source selectors preserve existing pins and omit unavailable or incompatible devices', () => {
  const parallel = { type: 'parallel', device: '/dev/parport0', pins: [
    { pin: '7', directions: ['input'], label: 'COS' }, { pin: '8', directions: ['output'], label: 'PTT' },
  ] };
  const poweredOff = { ...parallel, device: '/dev/parport1', available: false };
  const serial = { type: 'serial', device: '/dev/ttyUSB0' };
  const props = { name: 'Detector', devices: [parallel, poweredOff, serial], direction: 'input' };
  const unavailablePin = render(EquipmentSourceFields, { ...props,
    source: { type: 'parallel', device: '/dev/parport0', line: 9 },
  });
  assert.match(unavailablePin, /<option value="9" selected="">9<\/option>/u);
  assert.match(unavailablePin, /<option value="7">COS<\/option>/u);
  assert.doesNotMatch(unavailablePin, /PTT|parport1|ttyUSB0/u);

  const removed = render(EquipmentSourceFields, { ...props,
    source: { type: 'gpiod', device: 'f74bd3e3-5c3a-4cc2-bd05-83a43522a84f' }, readOnly: true,
  });
  assert.match(removed, /value="current" selected="">config-equipment-existing-source/u);
  assert.match(removed, /<select[^>]+disabled=""/u);
  assert.doesNotMatch(removed, /f74bd3e3|config-equipment-pin/u);
  assert.match(render(EquipmentSourceFields, props), /value="" selected="">config-choose/u);
});

test('equipment access shows unavailable port references and exposes a disabled configure button for read-only devices', () => {
  const orphaned = render(PortAccessChoices, { name: 'Allowed ports', ports: [], allow: true, value: ['removed'], readOnly: true });
  assert.match(orphaned, /config-equipment-allow-help/u);
  assert.match(orphaned, /<button[^>]+disabled=""[^>]*>config-equipment-remove-missing-ports/u);
  assert.match(orphaned, /config-equipment-no-ports/u);
  const unrestricted = render(PortAccessChoices, { name: 'Blocked ports', ports: [{ key: 'local', title: 'Local' }] });
  assert.match(unrestricted, /<input type="checkbox"\/>Local/u);
  assert.doesNotMatch(unrestricted, /config-equipment-remove-missing-ports/u);

  const row = { type: 'serial', device: '/dev/ttyUSB1', available: false, resource: { url: '/hardware/serial/' } };
  const method = method => new Map([[row.resource.url, new Set([method])]]);
  const props = { title: 'Devices', rows: [row], canCreate: false };
  assert.match(render(DeviceTable, { ...props, methods: method('GET') }), /<button[^>]+disabled=""[^>]*aria-haspopup="dialog"/u);
  assert.doesNotMatch(render(DeviceTable, { ...props, methods: method('PUT') }), /<button[^>]+disabled=""/u);
  const hidden = 'dd7d2580-35a3-478e-bfe0-7b83111dde56';
  const unnamed = { type: 'gpiod', device: hidden, available: true };
  for (const rows of [[row, unnamed], [unnamed, row]]) {
    const devices = render(DeviceTable, { ...props, rows, methods: method('PUT') });
    assert.match(devices, /scope="row">config-equipment-device<\/th>/u);
    assert(!devices.includes(hidden));
  }
});

test('an advertised port with a mismatched returned identity cannot be used for settings', async () => {
  const requested = '6afba27d-3742-4ec5-a367-ed0961cc5e1f';
  const unrelated = { body: { id: 'adec4fac-1ed7-4dc1-85db-7b5d879055cc' } };
  const link = 'https://controller.test/api/v1/configuration/ports/' + requested + '/';
  const api = {
    follow: async (_, relation) => { assert.equal(relation, 'rpt:ports'); return {}; },
    links: (_, relation) => { assert.equal(relation, 'item'); return [link]; },
    get: async target => { assert.equal(target, link); return unrelated; },
  };
  assert.equal(await scopeResource(api, {}, requested, new AbortController().signal), undefined);
});

test('an absent port member does not trigger a speculative settings fetch', async () => {
  const current = 'f6f49f8a-adff-42ab-ada0-67d14bd0c510';
  const api = {
    follow: async (_, relation) => { assert.equal(relation, 'rpt:ports'); return {}; },
    links: () => ['https://controller.test/api/v1/configuration/ports/' + current + '/'],
    get: async () => assert.fail('the requested member is absent from the advertised collection'),
  };
  assert.equal(await scopeResource(api, {}, 'deleted-port', new AbortController().signal), undefined);
});

test('an inherited settings editor only accepts a current projection linked back to its source', async () => {
  const signal = new AbortController().signal;
  const collection = { body: { meta: { configuration_revision: 'new' } } };
  const inherited = { url: '/effective/member/', body: { key: 'night-net', meta: { configuration_revision: 'old' } } };
  const descriptor = { body: { profile: 'event' } };
  const schema = { type: 'object', title: 'event-create' };
  const entry = {};
  const latest = { url: inherited.url, body: { key: inherited.body.key, meta: { configuration_revision: 'new' } } };
  let response = latest;
  let hasSource = true;
  const api = {
    follow: async (target, relation) => {
      assert.equal(target, inherited);
      assert.equal(relation, 'profile');
      return descriptor;
    },
    methods: async (_, target) => { assert.equal(target, collection); return new Set(['POST']); },
    requestSchema: async (base, target, method) => {
      assert.equal(base, entry);
      assert.equal(target, collection);
      assert.equal(method, 'POST');
      return schema;
    },
    async get(url) {
      assert.equal(url, inherited.url);
      if (response instanceof Error) throw response;
      return response;
    },
    links: (_, relation) => { assert.equal(relation, 'rpt:source'); return hasSource ? ['/site/member/'] : []; },
  };
  const read = () => editorData(api, entry, collection, signal, true, { inherited });
  const opened = await read();
  assert.equal(opened.schema, schema);
  assert.equal(opened.effective, latest);
  assert.equal(opened.siteEffective, latest);
  hasSource = false;
  const unlinked = await read();
  assert.equal(unlinked.comparisonBlocked, true);
  assert.equal(unlinked.effective, inherited);
  response = Object.assign(new Error('projection no longer exists'), { status: 404 });
  assert.equal((await read()).comparisonBlocked, true);
  response = Object.assign(new Error('access denied'), { status: 403 });
  await assert.rejects(read(), error => error === response);
});

test('a denied site default preserves the readable port projection and blocks comparison', async () => {
  const signal = new AbortController().signal;
  const resource = { body: { configuration: { input_gain_db: 4 }, meta: { configuration_revision: 'rev-1' } } };
  const descriptor = { body: { profile: 'rx-audio' } };
  const projection = { body: { effective: { input_gain_db: 4 }, meta: { configuration_revision: 'rev-1' } } };
  const schema = { body: { type: 'object', properties: { configuration: { type: 'object',
    properties: { input_gain_db: { type: 'number' } },
  } } } };
  const denied = Object.assign(new Error('access denied'), { status: 403 });
  let denyPort = false;
  let siteReads = 0;
  const api = {
    methods: async () => new Set(['PATCH']),
    async follow(target, relation, options) {
      assert.equal(options.signal, signal);
      if (target === descriptor && relation === 'describedby') return schema;
      assert.equal(target, resource);
      if (relation === 'profile') return descriptor;
      assert.equal(relation, 'rpt:effective');
      if (denyPort) throw denied;
      return projection;
    },
  };
  const read = () => editorData(api, {}, resource, signal, false, {
    scope: 'port',
    async loadSiteResource(cancel) { assert.equal(cancel, signal); siteReads++; throw denied; },
  });
  const visible = await read();
  assert.equal(visible.schema, schema.body);
  assert.equal(visible.effective, projection);
  assert.equal(visible.siteEffective, undefined);
  assert.equal(visible.comparisonBlocked, true);

  denyPort = true;
  await assert.rejects(read(), error => error === denied);
  assert.equal(siteReads, 1);
});

test('an interrupted site fallback aborts the retired settings read', async () => {
  const resource = { body: { configuration: {} } };
  const task = { body: { profile: 'radio' } };
  const projection = { body: { effective: {} } };
  const schema = { body: { title: 'radio', type: 'object' } };
  const controller = new AbortController();
  const reason = new Error('operator switched settings');
  const api = {
    methods: async () => new Set(['PATCH']),
    follow: async (source, relation) => {
      if (relation === 'describedby') { assert.equal(source, task); return schema; }
      assert.equal(source, resource);
      return relation === 'profile' ? task : projection;
    },
  };
  await assert.rejects(editorData(api, {}, resource, controller.signal, false, {
    scope: 'port',
    async loadSiteResource() { controller.abort(reason); throw reason; },
  }), error => error === reason);
});

test('resource feedback distinguishes a missing credential from an unavailable operation and mailbox limits', () => {
  const cases = [
    [{ code: 'mailbox_full' }, 'voice-mailbox-full'],
    [{ code: 'last_account' }, 'access-last-account-error'],
    [{ code: 'credential_invalid' }, 'config-credential-invalid'],
    [{ code: 'method_unavailable' }, 'config-unavailable'],
  ];
  for (const [error, message] of cases) {
    const alert = render(Feedback, { error });
    assert.match(alert, /role="alert"/u);
    assert(alert.includes(message));
  }
});

test('link audio keeps its declared stage order when the schema omits a default', () => {
  const { $defs } = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const stageOrder = { ...$defs.linkProcessing.properties.stage_order };
  delete stageOrder.default;
  const properties = { ...$defs.linkProcessing.properties, stage_order: stageOrder };
  const options = {
    profile: 'peer-audio',
    schema: { type: 'object', $defs, properties: { configuration: { type: 'object', properties } } },
  };
  const stages = configuration => [...profileFields(properties, configuration, options)
    .matchAll(/<th scope="row">([^<]+)<\/th>/gu)].map(row => row[1]);
  const declared = stageOrder.items.enum;
  assert.deepEqual(stages({}), ['input_gain_db', ...declared, 'peak_limiter', 'output_gain_db']);
  const last = declared.at(-1);
  assert.deepEqual(stages({ stage_order: [last] }),
    ['input_gain_db', last, ...declared.slice(0, -1), 'peak_limiter', 'output_gain_db']);
});

test('tone choices honor exclusive endpoints and the advertised step without flattening fractional tones', () => {
  const tone = frequency_hz => ({ ctcss: { type: 'object', properties: { frequency_hz } } });
  const current = { ctcss: { frequency_hz: 67 } };
  const integral = profileFields(tone({ type: 'number', multipleOf: 1, exclusiveMinimum: 66, exclusiveMaximum: 100 }), current);
  assert.match(integral, /type="number" min="67" max="99" step="1"/u);
  assert.match(integral, /<option value="67" selected=""/u);
  assert.match(integral, /<option value="99"/u);
  assert.doesNotMatch(integral, /<option value="(?:66|69\.3|100)"/u);

  const fractional = profileFields(tone({ type: 'number', exclusiveMinimum: 66.5, exclusiveMaximum: 100 }),
    { ctcss: { frequency_hz: 69.3 } });
  assert.match(fractional, /type="number" step="any"/u);
  assert.match(fractional, /<option value="69\.3" selected=""/u);
  assert.doesNotMatch(fractional, /<option value="(?:66|100)"/u);
});

test('read-only settings hide write-only values and identify a disabled clipping output', () => {
  const readOnly = profileFields({
    clip_led_pin: { type: 'integer', title: 'Clip output' },
    enabled: { type: 'boolean', title: 'Audio enabled' },
    password: { type: 'string', writeOnly: true, title: 'Password' },
  }, { clip_led_pin: null, enabled: false, password: 'fixture-secret' }, { readOnly: true });
  assert.match(readOnly, /config-wire-disabled/u);
  assert.match(readOnly, /config-off/u);
  assert.doesNotMatch(readOnly, /Password|fixture-secret|<input/u);
  assert.equal(render(ProfileFields, { label: () => undefined }), '');
});

test('an empty read-only profile makes the absence of settings explicit', () => {
  const schema = { type: 'object', readOnly: true };
  const profile = render(ProfileFields, { schema, readOnly: true, label: () => undefined });
  assert.equal(profile, '<p>config-no-fields</p>');
});

test('the editor preserves an existing enum value absent from the advertised choices', () => {
  const authored = profileFields({
    mode: { type: 'string', enum: ['standard', 'alternate'] },
  }, { mode: 'configured-mode' });
  assert.match(authored, /<option value="current" selected="">configured-mode<\/option>/u);
  assert.match(authored, /<option value="0">standard<\/option>/u);
  assert.match(authored, /<option value="1">alternate<\/option>/u);
});

test('a nullable pin enum keeps the null option distinct from the blank selector', () => {
  const properties = { clip_led_pin: { type: ['integer', 'null'], enum: [null, 3] } };
  const disabled = profileFields(properties, { clip_led_pin: null });
  assert.match(disabled, /<option value="0" selected="">null<\/option>/u);
  assert.match(disabled, /<option value="1">3<\/option>/u);
  const unset = profileFields(properties, {});
  assert.match(unset, /<option value="" disabled="" selected="">config-choose<\/option>/u);
  assert.match(unset, /<option value="0">null<\/option>/u);
});

test('frequency range inputs bound the upper frequency and still allow an unentered range', () => {
  const bound = { type: 'number', exclusiveMinimum: 0, multipleOf: 0.000001 };
  const properties = { frequency: { type: 'array', prefixItems: [bound, bound], items: false } };
  const configured = profileFields(properties, { frequency: [144.25, 148] }, { profile: 'limits' });
  assert.match(configured, /min="0\.000001" step="0\.000001"[^>]*value="144\.25"/u);
  assert.match(configured, /min="144\.25" step="0\.000001"[^>]*value="148"/u);
  const empty = profileFields(properties, {}, { profile: 'limits', creating: true });
  assert.equal(Array.from(empty.matchAll(/min="0\.000001" step="0\.000001"[^>]*value=""/gu)).length, 2);
});

test('a DCS editor preserves inverted polarity and leaves polarity unavailable before a code is entered', () => {
  const properties = { code: { type: 'string', pattern: '^[0-7]{3}[NI]$' } };
  const empty = profileFields(properties, {}, { creating: true });
  assert.match(empty, /aria-label="config-dcs-polarity" disabled=""/u);
  const inverted = profileFields(properties, { code: '023I' });
  assert.match(inverted, /pattern="\[0-7\]\{3\}"[^>]*value="023"/u);
  assert.match(inverted, /<option value="023" selected=""/u);
  assert.match(inverted, /<option value="I" selected="">config-inverted-polarity<\/option>/u);
});

test('fan inputs allow a blank port and flag only later occurrences of a duplicate port', () => {
  const properties = { ptt_nodes: { type: 'array', items: { type: 'string', minLength: 1 }, uniqueItems: true } };
  const fan = profileFields(properties, { ptt_nodes: ['local', '', 'local'] }, { profile: 'fan' });
  assert.equal((fan.match(/data-config-issue="config-duplicate-ptt-port"/gu) ?? []).length, 1);
  assert.doesNotMatch(fan, /<input[^>]* required=""/u);
  const other = profileFields(properties, { ptt_nodes: ['local', 'local'] });
  assert.match(other, /data-config-issue="config-duplicate-row"/u);
  assert.match(other, /<input[^>]* required=""/u);
});

test('field provenance recognizes calculated values and ignores missing or invalid sources', () => {
  const properties = { limit: { type: 'integer' } };
  const base = 'https://controller.test/ports/local/';
  const source = kind => ({ '/configuration/limit': kind });
  const options = { readOnly: true, effective: { configuration: { limit: 12 } }, base,
    api: { resolve: href => new URL(href, base).href } };
  const renderSource = sources => profileFields(properties, {}, { ...options, sources });
  assert.match(renderSource(source({ kind: 'derived' })), /config-derived/u);
  assert.match(renderSource({ '/limit': { kind: 'resource', href: '/site/' } }), /config-inherited-resource/u);
  assert.doesNotMatch(renderSource(source({ kind: 'resource', href: base })), /config-inherited-resource/u);
  assert.doesNotMatch(renderSource(source({ kind: 'resource', href: 'http://[' })), /config-inherited-resource/u);
});

test('a general-purpose output uses the devices and output pins available to its settings editor', () => {
  const properties = { source: { type: 'object', properties: { type: { type: 'string' }, pin: { type: 'string' } } } };
  const output = { type: 'serial', device: '/dev/ttyUSB0', pin: 'RTS' };
  const devices = [{ type: 'serial', device: output.device, pins: [{ pin: 'RTS', directions: ['output'] },
    { pin: 'CTS', directions: ['input'] }] }];
  const bindings = profileFields(properties, { source: output }, { profile: 'output', equipment: { devices } });
  assert.match(bindings, /<option value="RTS" selected=""/u);
  assert.doesNotMatch(bindings, /<option value="CTS"/u);
});

test('an output shows its effective port grants while keeping its hwmon channel editable', () => {
  const { $defs } = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const options = {
    profile: 'output',
    schema: { type: 'object', $defs, properties: { configuration: $defs.output } },
    effective: { configuration: { allow_ports: ['east'], deny_ports: ['west'] } },
    equipment: {
      ports: [{ key: 'east', title: 'East repeater' }, { key: 'west', title: 'West repeater' }],
      devices: [{ type: 'serial', device: '/dev/ttyUSB0', pins: [{ pin: 'RTS', directions: ['output'] }] }],
    },
  };
  const source = { type: 'hwmon', device: 'board-fan', channel: 'pwm1' };
  const output = profileFields($defs.output.properties, { source }, options);
  const allow = html => html.match(/<legend>allow_ports<\/legend>(.*?)<\/fieldset>/u)?.[1];
  const deny = output.match(/<legend>deny_ports<\/legend>(.*?)<\/fieldset>/u)?.[1];
  assert.match(allow(output), /checked=""\/>East repeater/u);
  assert.match(deny, /checked=""\/>West repeater/u);
  assert.match(output, /selected="">hwmon<\/option>/u);
  assert.match(output, /<input type="text"[^>]*value="pwm1"/u);
  assert.doesNotMatch(output, /config-equipment-pin|<option value="RTS"/u);

  const overridden = profileFields($defs.output.properties, { source, allow_ports: [] }, options);
  assert.match(allow(overridden), /East repeater/u);
  assert.doesNotMatch(allow(overridden), /checked=""/u);
});

test('an optional pin keeps its wire domain and provides a usable label when its catalog is absent', () => {
  const gpio = { type: 'object', properties: { domain: { const: 'parallel' }, pin: { type: 'integer', minimum: 2 } },
    required: ['domain', 'pin'] };
  const properties = { pin: { oneOf: [gpio] } };
  const labels = ({ key }) => ({ configuration: 'Configuration', pin: 'Output pin' })[key];
  const options = { creating: true, label: labels };
  const empty = profileFields(properties, {}, options);
  assert.match(empty, /<select id="[^"]+"><option value="" selected="">config-choose<\/option>/u);
  assert.doesNotMatch(empty, /type="number"/u);
  const configured = profileFields(properties, { pin: { domain: 'parallel', pin: 3 } }, options);
  assert.match(configured, /<label for="[^"]+">Output pin<\/label>/u);
  assert.match(configured, /<option value="parallel" selected="">parallel<\/option>/u);
  assert.match(configured, /type="number" min="2" step="1"[^>]*value="3"/u);
});

test('an unsupported authored setting can be removed while available settings are still editable', () => {
  const properties = { optional_filter: false, enabled: { type: 'boolean' } };
  const persisted = { optional_filter: true, enabled: false };
  const editing = profileFields(properties, persisted);
  assert.match(editing, /config-action-field-inactive/u);
  assert.match(editing, /<option value="remove">config-remove<\/option>/u);
  assert.match(editing, /type="checkbox"/u);
  const readOnly = profileFields(properties, persisted, { readOnly: true });
  assert.doesNotMatch(readOnly, /optional_filter|type="checkbox"/u);
  assert.match(readOnly, /config-off/u);
});

test('parrot variants accept equivalent boolean enum and excluded-field schemas', () => {
  const { $defs } = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const variants = $defs.linkCommandAction.oneOf.filter(row => row.properties?.action?.const === 'set_parrot')
    .map(row => ({ ...row, properties: { ...row.properties, enabled: { enum: [row.properties.enabled.const] }, timing: false } }));
  const properties = { actions: { ...$defs.commandMacro.properties.actions, items: { oneOf: variants } } };
  const options = {
    profile: 'macro',
    schema: { type: 'object', $defs, properties: { configuration: { type: 'object', properties } } },
  };
  for (const [enabled, index] of [[true, 0], [false, 1]]) {
    const authoring = profileFields(properties, { actions: [{ action: 'set_parrot', enabled }] }, options);
    assert.match(authoring, new RegExp('<option value="' + index + '" selected="">' + enabled + '</option>', 'u'));
    assert.doesNotMatch(authoring, />timing</u);
  }
});

test('a controller may lock output polarity while leaving the output switch editable', () => {
  const { $defs } = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const { active_level, enabled } = $defs.output.properties;
  const editor = profileFields({ active_level: { ...active_level, readOnly: true }, enabled },
    { active_level: 'high', enabled: true }, { profile: 'output' });
  assert.match(editor, /<input [^>]*type="checkbox"[^>]*checked=""\/?>/u);
  assert.doesNotMatch(editor, /active_level|<select/u);
});

test('a structurally distinct untitled Pause variant has an accessible option label', () => {
  const { $defs } = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const pause = $defs.macroControlAction.oneOf.find(row => row.properties?.action?.const === 'pause');
  const options = [
    { ...pause, title: 'Use the standard delay', properties: { ...pause.properties, timing: false } },
    { ...pause, required: [...pause.required, 'timing'] },
  ];
  const properties = { actions: { ...$defs.commandMacro.properties.actions, items: { oneOf: options } } };
  const explicit = profileFields(properties, { actions: [{ action: 'pause', timing: { duration_ms: 150 } }] }, {
    profile: 'macro',
    schema: { type: 'object', $defs, properties: { configuration: { type: 'object', properties } } },
  });
  assert.match(explicit, /<option value="0">Use the standard delay<\/option>/u);
  assert.match(explicit, /<option value="1" selected="">config-row<\/option>/u);
  assert.match(explicit, /<input [^>]*type="number"[^>]*value="150"/u);
});

test('a scheduled event displays Start before End even when the schema advertises End first', () => {
  const boundary = { type: 'object', properties: { macro: { type: 'string' } } };
  const editor = render(ProfileFields, {
    schema: { type: 'object', properties: { end: boundary, start: boundary } },
    draft: { end: { macro: 'close' }, start: { macro: 'open' } },
    profile: 'event', editableAll: true, label: ({ key }) => key,
  });
  assert.match(editor, /<details[^>]* open=""><summary>start<\/summary>.*<details[^>]*><summary>end<\/summary>/u);
});

test('message bindings distinguish exact equipment names from public runtime fields', () => {
  const properties = { bindings: { type: 'object', additionalProperties: {
    oneOf: [{ enum: ['node.name', 'time'] }, { pattern: '^(?:sensor|input):[^\\s\\[\\]:]{1,63}$' }],
  } } };
  const content = profileFields(properties, { bindings: { station: 'node.name', door: 'input:door-switch',
    temperature: 'sensor:room-temperature', unsupported: 42 } }, { profile: 'message' });
  assert.match(content, /<option value="node.name" selected="">node.name<\/option>/u);
  assert.match(content, /<option value="input:" selected="">config-message-variable-input<\/option>/u);
  assert.match(content, /<option value="sensor:" selected="">config-message-variable-sensor<\/option>/u);
  assert.match(content, /value="door-switch"/u);
  assert.match(content, /value="room-temperature"/u);
  assert.doesNotMatch(content, /value="42"/u);
  const simple = profileFields({ bindings: { type: 'object', additionalProperties: { type: 'string', enum: ['time'] } } },
    { bindings: { clock: 'time' } }, { profile: 'message' });
  assert.match(simple, /<option value="time" selected="">time<\/option>/u);
  assert.doesNotMatch(simple, /sensor:|input:/u);
});

test('a message preserves an effective sensor binding until the port supplies its own input', () => {
  const { $defs } = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const properties = { bindings: $defs.message.properties.bindings };
  const options = {
    profile: 'message',
    schema: { type: 'object', $defs, properties: { configuration: { type: 'object', properties } } },
    effective: { configuration: { bindings: { reading: 'sensor:room-temperature' } } },
  };
  const inherited = profileFields(properties, {}, options);
  assert.match(inherited, /<option value="sensor:" selected="">config-message-variable-sensor<\/option>/u);
  assert.match(inherited, /value="room-temperature"/u);

  const local = profileFields(properties, { bindings: { reading: 'input:door-switch' } }, options);
  assert.match(local, /<option value="input:" selected="">config-message-variable-input<\/option>/u);
  assert.match(local, /value="door-switch"/u);
  assert.doesNotMatch(local, /room-temperature/u);
});

test('message composition offers only variables available to the current type of message', () => {
  const input = { id: 'message', value: 'Repeater announcement', onChange: () => {} };
  const ordinary = render(MessageTemplateInput, { input });
  assert.match(ordinary, /<option value="node-callsign">/u);
  assert.doesNotMatch(ordinary, /value="time-remaining"/u);
  const scheduled = render(MessageTemplateInput, { input, allowDeadline: true, customVariables: ['time', 'temperature'] });
  assert.match(scheduled, /<option value="time-remaining">/u);
  assert.match(scheduled, /<option value="temperature">temperature<\/option>/u);
  assert.equal(scheduled.match(/value="time"/gu)?.length, 1);
});

test('a message remains editable when an older locale lacks a browser display name', () => {
  const authored = 'legacy locale';
  const html = render(MessageLocale, { locales: [authored, 'en-US'], language: authored, children: active => 'Draft: ' + active });
  assert.match(html, /<option value="legacy locale" selected="">legacy locale<\/option>/u);
  assert.match(html, /Draft: legacy locale/u);
});

test('the calendar model preserves controller startup and custom expressions and exposes saved weekday aliases', () => {
  assert.equal(readScheduleTime('').time, '');
  assert.equal(readScheduleTime('controller_start').rule, 'controller_start');
  assert.deepEqual(readScheduleTime('every mon, fri at 8:05').days, ['monday', 'friday']);
  for (const unmodeled of ['every last day of the month at 10:15', 'on the final Monday at 10:15']) {
    assert.equal(readScheduleTime(unmodeled).expression, unmodeled);
    assert.equal(writeScheduleTime(readScheduleTime(unmodeled)), unmodeled);
  }
});

test('the calendar model waits for required date and time fields and uses ordinary ordinals', () => {
  const once = readScheduleTime('on 2027-01-04 at 8:15');
  assert.equal(writeScheduleTime({ ...once, time: '' }), undefined);
  assert.equal(writeScheduleTime({ ...once, date: '' }), undefined);
  assert.equal(writeScheduleTime(once), 'on 2027-01-04 at 08:15');
  const monthly = readScheduleTime('every month on the 10th at 09:05');
  assert.equal(writeScheduleTime(monthly), 'every month on the 10th at 09:05');
  assert.equal(writeScheduleTime({ ...monthly, monthDay: '31' }), 'every month on the 31st at 09:05');
  assert.equal(writeScheduleTime({ ...monthly, monthDay: '11' }), 'every month on the 11th at 09:05');
  assert.equal(writeScheduleTime({ ...monthly, monthDay: '32' }), undefined);
  const daily = readScheduleTime('every day at 10:00');
  assert.equal(writeScheduleTime(daily), 'every day at 10:00');
  assert.equal(writeScheduleTime({ ...daily, interval: '0' }), undefined);
});

test('server-rendered component contracts', async context => {
  const display = {
    t: (key, { chain, stage, signal, name, value } = {}) => [key, chain, stage, signal, name, value].filter(Boolean).join(' '),
    field: key => key,
    text: (key, value) => value ?? 'Unavailable',
    number: new Intl.NumberFormat('en-US'),
  };
  await context.test('an empty action menu renders nothing and one immediate action renders a button', () => {
    const actions = items => render(ActionMenu, { title: 'Actions', items });
    assert.equal(actions([]), '');
    const button = actions([{ key: 'refresh', label: 'Refresh' }]);
    assert.match(button, /^<button type="button".*>Refresh<\/button>$/s);
    assert.doesNotMatch(button, /aria-haspopup=|role="menuitem"/);
  });
  await context.test('the last codec is protected when the advertised schema omits its minimum', () => {
    const codecs = value => render(CodecOrder, {
      schema: { type: 'array', items: { enum: ['opus', 'ulaw'] } }, value,
      context: { root: {}, label: ({ value }) => value, t: (key, { name } = {}) => name ? key + ' ' + name : key },
    });
    assert.match(codecs(['opus']), /<button type="button" disabled="">config-asl-codec-remove opus<\/button>/);
    const pair = codecs(['opus', 'ulaw']);
    for (const codec of ['opus', 'ulaw']) {
      assert.match(pair, new RegExp('<button type="button">config-asl-codec-remove ' + codec + '</button>'));
    }
  });
  await context.test('a caption survives when diagnostics has only hidden metadata', () => {
    const fields = record => render(Fields, {
      caption: 'Linked receiver', record, visibleCaption: true, display, headers: ['status-column-indicator'],
    });
    const metadata = { quality: 'warming', age_ms: 250, rms_window_ms: 100 };
    assert.equal(fields(metadata), '<strong>Linked receiver</strong>');
    const withState = fields({ ...metadata, state: 'listening' });
    assert.match(withState, /<caption>Linked receiver<\/caption>/);
    assert.match(withState, /<th scope="row">state<\/th><td>listening<\/td>/);
    assert.doesNotMatch(withState, />[^<]*(quality|age_ms|window_ms)/);
  });
  await context.test('meters label individual channels without exposing the internal stage identifier', () => {
    const internal = '25d5813b-610c-46e9-9a28-3793292f2b4c';
    const portId = '79985449-47db-4b33-afb8-80dd5beee5cf';
    const graph = { chain_id: 'local_rx', stages: [{ id: internal, signals: ['left', 'right'] }] };
    const status = { ports: { [portId]: { graphs: { [graph.chain_id]: graph } } } };
    const meter = render(Meters, { cut: { status }, portId, display });
    for (const channel of ['left', 'right']) {
      assert.match(meter, new RegExp('>status-stage-channel-name status-chain-local-rx status-stage ' + channel + '</option>'));
    }
    assert.doesNotMatch(meter, new RegExp('>[^<]*' + internal));
  });
  await context.test('site bandwidth keeps readable rates when an interface has no public name', () => {
    const internal = 'a403831a-5de2-4807-9db5-607ad4d19f66';
    const interfaces = { [internal]: { quality: 'valid', rx_bps: '400000', tx_bps: '2000000' } };
    const network = render(SiteResources, { resources: { network: { interfaces } }, display, locale: 'en-US' });
    assert.match(network, /status-site-network-rx status-unnamed-interface<\/th><td>status-bandwidth-kbps 400<\/td>/);
    assert.match(network, /status-site-network-tx status-unnamed-interface<\/th><td>status-bandwidth-mbps 2<\/td>/);
    assert.doesNotMatch(network, new RegExp(internal));
  });
});

test('an empty scan list projection renders a named read-only table', () => {
  const { $defs } = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url)));
  const schema = {
    type: 'object', properties: { configuration: $defs.radio.properties.scan_lists }, $defs: { scanList: $defs.scanList },
  };
  const settings = draft => render(ProfileFields, {
    schema, draft, profile: 'scan-lists', readOnly: true, label: ({ key }) => key,
  });
  const empty = settings({});
  assert.match(empty, /<caption[^>]*>config-scan-list-title<\/caption>/);
  assert.match(empty, /<tbody><\/tbody>/);
  assert.doesNotMatch(empty, /config-scan-list-add|role="menuitem"|<button/);
  assert.equal(empty, settings({ configuration: {} }));
});
