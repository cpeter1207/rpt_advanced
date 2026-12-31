import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { applySettingEdits, draftPatch, portOnlySetting, resetSettingPaths } from '../src/configuration/authoring.js';

const bindings = ['/configuration/squelch/source', '/configuration/squelch/scancode', '/configuration/squelch/pin'];
const tokens = key => ['configuration', 'squelch', key];
const document = squelch => ({ configuration: { squelch } });

test('scoped hardware setting paths match whole JSON Pointer segments and protect enclosing comparisons', () => {
  assert.equal(portOnlySetting([...tokens('pin'), 0], bindings), true);
  assert.equal(portOnlySetting(tokens('pinned'), bindings), false);
  assert.equal(portOnlySetting('/configuration/squelch/pin/0', bindings), true);
  assert.equal(portOnlySetting(['configuration', 'squelch'], bindings), false);
  assert.equal(portOnlySetting(['configuration', 'squelch'], bindings, true), true);
});

test('Reset preserves local source and binding while removing ordinary receive settings', () => {
  const { $defs } = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const article = { $defs, properties: { configuration: { properties: { squelch: { $ref: '#/$defs/squelch' } } } } };
  const before = document({ source: 'key_down', scancode: 27, level: 18 });
  const edits = resetSettingPaths(article, before, 'rx-signaling', ({ key }) => key,
    path => !portOnlySetting(path, bindings)).map(path => ({ path }));
  const { local } = applySettingEdits(before, before, undefined, edits);
  assert.deepEqual(local, document({ source: 'key_down', scancode: 27 }));
  assert.deepEqual(draftPatch(before, local), [{ op: 'remove', path: '/configuration/squelch/level' }]);
});

test('an explicit Port binding survives equality with a legacy Site binding', () => {
  const before = document({ source: 'serial', pin: ['CTS'], level: 24 });
  const site = document({ source: 'parallel', pin: [10], level: 18 });
  const edits = [
    { path: tokens('source'), value: 'parallel' },
    { path: tokens('pin'), value: [10] },
    { path: tokens('level'), value: 18 },
  ];
  const { local } = applySettingEdits(before, before, site, edits, path => !portOnlySetting(path, bindings, true));
  assert.deepEqual(local, document({ source: 'parallel', pin: [10] }));
});
