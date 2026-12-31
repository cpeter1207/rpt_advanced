import { test } from 'node:test';
import assert from 'node:assert/strict';
import { schemaSettings, searchSettings } from '../src/configuration/settings-search.js';

test('search matches setting names and their paths without accents or case', () => {
  const input = { title: 'Input gain', trail: ['Radio', 'Receive Audio'], aliases: ['input_gain_db'] };
  const output = { title: 'Output gain', trail: ['Radio', 'Transmit Audio'], aliases: ['output_gain_db'] };
  const general = { title: 'Réglage', trail: ['General Settings'], aliases: [] };
  assert.deepEqual(searchSettings([input, output, general], 'receive gain'), [input]);
  assert.deepEqual(searchSettings([input, output, general], 'REGLAGE'), [general]);
  assert.deepEqual(searchSettings([output, input], 'input_gain_db'), [input]);
  assert.deepEqual(searchSettings([input, output], 'DCS'), []);
});

test('search keeps one result per title, destination and breadcrumb after ranking', () => {
  const target = { task: 'command', part: 'settings' };
  const trail = ['Station', 'DTMF Commands'];
  const exact = { title: 'Enabled', trail, target, aliases: ['enabled'] };
  const duplicate = { ...exact, aliases: ['binding_enabled'] };
  const anotherPage = { ...exact, target: { task: 'macros', part: 'settings' } };
  const anotherGroup = { ...exact, trail: [...trail, 'Permissions'] };
  const prefix = { ...exact, title: 'Enabled Commands' };
  const synonym = { ...exact, title: 'Available' };
  const entries = [prefix, synonym, exact, duplicate, anotherPage, anotherGroup];
  assert.deepEqual(searchSettings(entries, 'enabled'), [exact, anotherPage, anotherGroup, prefix, synonym]);
  assert.deepEqual(searchSettings(entries, 'binding_enabled'), [duplicate]);
});

test('search resolves profile references and indexes only labelled writable settings in the editor', () => {
  const schema = {
    properties: { configuration: { $ref: '#/$defs/signaling' }, internal_id: { type: 'string' } },
    $defs: {
      signaling: { properties: {
        ptt: { $ref: '#/$defs/ptt' }, metrics: { readOnly: true, type: 'number' },
        generated: { type: 'string' },
      } },
      ptt: { properties: {
        inverted: { type: 'boolean' },
        timing: { properties: { hang_ms: { type: 'integer' }, settle_ms: { type: 'integer' } } },
      } },
    },
  };
  const labels = { ptt: 'PTT', timing: 'Timing', hang_ms: 'Hang time (ms)', settle_ms: 'TX Settle (ms)', metrics: 'Meters' };
  const results = schemaSettings(schema, 'tx-signaling', ({ key }) => labels[key], path =>
    path.length < 4 || path.at(-1) !== 'hang_ms');
  assert.deepEqual(results.map(({ title }) => title), ['PTT', 'Timing', 'TX Settle (ms)']);
  assert.deepEqual(results.at(-1).trail, ['PTT', 'Timing']);
});

test('search skips the root HAL envelope and terminates recursive array-item schemas', () => {
  const schema = { properties: {
    meta: { type: 'object', properties: { revision: { type: 'string' } } },
    actions: { type: 'array', items: { $ref: '#/$defs/action' } },
  }, allOf: [{ properties: { timeout: { type: 'integer' } } }], $defs: {
    action: { properties: {
      mode: { type: 'string' },
      nested: { type: 'array', items: { $ref: '#/$defs/action' } },
    } },
  } };
  const results = schemaSettings(schema, 'test', ({ key }) => key);
  assert.deepEqual(results, [
    { title: 'actions', trail: [], aliases: ['actions'] },
    { title: 'mode', trail: ['actions'], aliases: ['mode'] },
    { title: 'nested', trail: ['actions'], aliases: ['nested'] },
    { title: 'timeout', trail: [], aliases: ['timeout'] },
  ]);
  assert.deepEqual(searchSettings(results, '  !  '), []);
});
