import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import {
  applySettingEdits, clearValidationError, draftPatch, pendingSettingDefault, recordSettingEdit, resetSettingPaths, settingsRevisionMatches,
} from '../src/configuration/authoring.js';

const document = configuration => ({ configuration });
const edit = (key, value) => ({ path: ['configuration', key], value });

test('resolving field validation does not dismiss a newer request error', () => {
  const rejectedSave = { code: 'readback_failed' };
  assert.equal(clearValidationError({ code: 'invalid_fields' }), null);
  assert.equal(clearValidationError(rejectedSave), rejectedSave);
  assert.equal(clearValidationError(null), null);
});

test('matching site values remove only the touched typed overrides', () => {
  const initial = document({ gain: -8.25, enabled: true, name: 'Untouched' });
  const effective = document({ ...initial.configuration, pin: 2, node: '001' });
  const site = document({ gain: -1.5, enabled: false, pin: 2, node: '001' });
  const { local, display } = applySettingEdits(initial, effective, site, [
    edit('gain', -1.5), edit('enabled', false), edit('pin', null), edit('node', 1),
  ]);

  assert.deepEqual(draftPatch(initial, local), [
    { op: 'remove', path: '/configuration/enabled' },
    { op: 'remove', path: '/configuration/gain' },
    { op: 'add', path: '/configuration/node', value: 1 },
    { op: 'add', path: '/configuration/pin', value: null },
  ]);
  assert.deepEqual(display, document({ gain: -1.5, enabled: false, name: 'Untouched', pin: null, node: 1 }));
});

test('typed intent stays available for renewed review if the site changed', () => {
  const initial = document({});
  const original = document({ gain: 0 });
  const edits = [edit('gain', -0)];
  const before = applySettingEdits(initial, original, original, edits);
  assert.deepEqual(draftPatch(initial, before.local), []);

  const currentSite = document({ gain: -3.75 });
  const after = applySettingEdits(initial, currentSite, currentSite, edits);
  assert.deepEqual(draftPatch(initial, after.local), [
    { op: 'add', path: '/configuration/gain', value: 0 },
  ]);
});

test('editing nested inherited array values keeps the whole ordered array', () => {
  const initial = document({});
  const inherited = document({ actions: [{ action: 'mute', value: 2 }, { action: 'mute', value: 5 }] });
  const path = ['configuration', 'actions', 1, 'value'];
  const edits = recordSettingEdit([], inherited, path, 3);
  const { local, display } = applySettingEdits(initial, inherited, inherited, edits);
  assert.deepEqual(draftPatch(initial, local), [{
    op: 'add', path: '/configuration/actions',
    value: [{ action: 'mute', value: 2 }, { action: 'mute', value: 3 }],
  }]);

  const returned = applySettingEdits(initial, inherited, inherited, recordSettingEdit(edits, display, path, 5));
  assert.deepEqual(draftPatch(initial, returned.local), []);
  assert.deepEqual(returned.display, inherited);
});

test('a confirmed port-only settings editor accepts ordinary edits without a site default', () => {
  const initial = document({});
  const edits = [edit('gain', 0), { path: ['configuration', 'unused', 'leaf'], value: undefined }];
  const { local, display } = applySettingEdits(initial, document({ gain: -2 }), undefined, edits);
  assert.deepEqual(draftPatch(initial, local), [{ op: 'add', path: '/configuration/gain', value: 0 }]);
  assert.deepEqual(display, document({ gain: 0 }));
});

test('reset stages ordinary fields and retains protected fields and presence', () => {
  const { $defs } = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const schema = { $defs, properties: { configuration: {
    properties: {
      enabled: { type: 'boolean' }, input_gain_db: { type: 'number' },
      name: { type: 'string' }, identity: { const: 'local' }, secret: { writeOnly: true },
      future_mode: { type: 'string' },
      processing: { $ref: '#/$defs/localProcessing' },
    },
    required: ['name'],
  } } };
  const initial = document({
    enabled: true, input_gain_db: -3, name: 'Receiver', identity: 'local', secret: 'test-placeholder',
    future_mode: 'vendor-mode',
    processing: { enabled: false, input_gain_db: -12 },
  });
  const site = document({ enabled: false, input_gain_db: 0, processing: { input_gain_db: 2 } });
  const label = ({ key }) => key === 'future_mode' ? undefined : key;
  const edits = resetSettingPaths(schema, initial, 'rx-audio', label)
    .map(path => ({ path }));
  const { local, display } = applySettingEdits(initial, initial, site, edits);
  assert.deepEqual(draftPatch(initial, local), [
    { op: 'remove', path: '/configuration/enabled' },
    { op: 'remove', path: '/configuration/input_gain_db' },
    { op: 'remove', path: '/configuration/processing/input_gain_db' },
  ]);
  assert.deepEqual(display.configuration.processing, { enabled: false, input_gain_db: 2 });
  assert.equal(display.configuration.enabled, false);
  assert.equal(local.configuration.future_mode, 'vendor-mode');
});

test('removing an authored command can await its controller default without hiding a known fallback', () => {
  const path = ['configuration', 'mappings', 'status'];
  const authored = document({ mappings: { status: { command: '*781' } } });
  const builtIn = document({ mappings: { status: { command: '*70' } } });
  const removed = recordSettingEdit([], authored, path, undefined, { remove: 'controller-default', baseline: authored });
  const waiting = applySettingEdits(authored, authored, undefined, removed);
  assert.deepEqual(draftPatch(authored, waiting.local), [{ op: 'remove', path: '/configuration/mappings/status' }]);
  assert.equal(waiting.display.configuration.mappings.status, pendingSettingDefault);
  assert.deepEqual(applySettingEdits(authored, authored, builtIn, removed).display, builtIn);

  const noLocal = document({ mappings: {} });
  const alreadyRemoved = applySettingEdits(noLocal, builtIn, undefined, removed);
  assert.deepEqual(alreadyRemoved.local, noLocal);
  assert.deepEqual(alreadyRemoved.display, builtIn);
});

test('canceling a draft-only mapping cannot delete a concurrent definition after review', () => {
  const path = ['configuration', 'mappings', 'net-check'];
  const before = document({ inactivity_timeout_ms: 1500, mappings: {} });
  const mapping = { action: 'link_status', command: '*780', protected: true };
  const added = recordSettingEdit([], before, path, mapping);
  const draft = applySettingEdits(before, before, undefined, added).display;
  const removed = recordSettingEdit(added, draft, path, undefined, { remove: 'controller-default', baseline: before });
  const edits = recordSettingEdit(removed, before, ['configuration', 'inactivity_timeout_ms'], 2000);
  const concurrent = document({ inactivity_timeout_ms: 1500, mappings: { 'net-check': mapping } });
  const { local } = applySettingEdits(concurrent, concurrent, undefined, edits);
  assert.deepEqual(draftPatch(concurrent, local), [
    { op: 'replace', path: '/configuration/inactivity_timeout_ms', value: 2000 },
  ]);
});

test('a comparison requires the complete matching configuration revision', () => {
  const response = configuration_revision => ({ body: { meta: { configuration_revision } } });
  const current = response('rev-1');
  assert.equal(settingsRevisionMatches(current, current, current, current), true);
  assert.equal(settingsRevisionMatches(current, current, current, response('rev-2')), false);
  assert.equal(settingsRevisionMatches(current, current, current, undefined), false);
  assert.equal(settingsRevisionMatches(response(undefined), response(undefined)), false);
});

test('Reset keeps an unknown default pending without retaining or submitting the old value', () => {
  const before = document({ enabled: true, gain: -3.75, pin: 2 });
  const edits = ['enabled', 'gain', 'pin'].map(key => ({ ...edit(key), reset: true }));
  const site = document({ pin: null });
  const { local, display } = applySettingEdits(before, before, site, edits);

  assert.equal(typeof display.configuration.enabled, 'symbol');
  assert.equal(typeof display.configuration.gain, 'symbol');
  assert.equal(display.configuration.pin, null);
  assert.deepEqual(draftPatch(before, local), [
    { op: 'remove', path: '/configuration/enabled' },
    { op: 'remove', path: '/configuration/gain' },
    { op: 'remove', path: '/configuration/pin' },
  ]);
});
