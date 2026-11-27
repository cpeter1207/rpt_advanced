import assert from 'node:assert/strict';
import test from 'node:test';
import { draftPatch, rebaseDraft, actionVariants, credentialPatch, fieldsAt, setField } from '../src/configuration/authoring.js';

test('drafts add inherited arrays wholesale and edit local arrays at zero-based indices', () => {
  assert.deepEqual(draftPatch({ configuration: {} }, { configuration: { scans: [1, 3] } }), [
    { op: 'add', path: '/configuration/scans', value: [1, 3] },
  ]);
  assert.deepEqual(draftPatch({ configuration: { scans: [1, 3], 'A~/B': false } }, { configuration: { scans: [1, 5] } }), [
    { op: 'remove', path: '/configuration/A~0~1B' }, { op: 'replace', path: '/configuration/scans/1', value: 5 },
  ]);
});

test('rebasing after a stale response preserves edits to independent fields', () => {
  assert.deepEqual(rebaseDraft({ configuration: { a: 1, b: 2 } }, { configuration: { a: 5, b: 2 } },
    { configuration: { a: 4, b: 3, c: 7 } }), { configuration: { a: 5, b: 3, c: 7 } });
});

test('schema resolves command alternatives through local refs and filters prohibited actions', () => {
  const root = { $defs: { controller: { oneOf: [
    { properties: { action: { enum: ['connect', 'disconnect'] }, parameter: { type: 'string' } } },
    { properties: { action: { const: 'unlock' } } },
  ] } } };
  const node = { allOf: [{ $ref: '#/$defs/controller' }, { not: { anyOf: [
    { properties: { action: { const: 'unlock' } } },
  ] } }] };
  assert.deepEqual([...actionVariants(root, node).keys()], ['connect', 'disconnect']);
});

test('only explicit credential choices write and cleared password masks inheritance', () => {
  const fields = [
    { path: '/configuration/credentials/password', key: 'password', valueType: 'password' },
    { path: '/configuration/pin_hash', key: 'pin_hash', valueType: 'hash' },
  ];
  assert.deepEqual(credentialPatch(fields, () => null), []);
  assert.deepEqual(credentialPatch(fields, key => key.endsWith('password:mode') ? 'clear' : null),
    [{ op: 'replace', path: '/configuration/credentials/password', value: '' }]);
});

test('exact map keys survive editing without mutating prototypes', () => {
  const value = setField({}, ['configuration', '__proto__', 'key~/'], '007');
  assert.equal(fieldsAt(value, ['configuration', '__proto__', 'key~/']), '007');
  assert.equal(fieldsAt({}, ['__proto__']), undefined);
  assert.equal({}.key, undefined);
});
