import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import {
  actionVariants, activeObjectSchema, credentialFields, credentialPatch, draftPatch, fieldDefault,
  fieldsAt, invalidSettingFields, objectProperties, rebaseDraft, scalarVariants, schemaNode, setField, setNewEventField,
  validCredentialValue,
} from '../src/configuration/authoring.js';

test('field validation reports localized constraints without echoing invalid settings', () => {
  const t = (key, parameters) => [key, ...Object.values(parameters ?? {})].join(' ');
  const fields = invalidSettingFields({ elements: [
    {
      id: 'name', dataset: {}, willValidate: true, value: 'An overlong name',
      labels: [{ textContent: 'Display name' }], maxLength: 12, validity: { valid: false, tooLong: true },
    },
    {
      id: 'extra', dataset: {}, willValidate: true, labels: [],
      validity: { valid: false, valueMissing: true },
    },
    { id: 'disabled', dataset: {}, willValidate: false, validity: { valid: false, valueMissing: true } },
  ] }, t);
  assert.deepEqual(fields, [
    { id: 'name', name: 'Display name', message: 'config-invalid-long 12' },
    { id: 'extra', name: 'config-invalid-field', message: 'config-required-value' },
  ]);
});

test('new event authoring retains other fields when clearing an optional end', () => {
  const start = { at: 'every day at 19:00', macro: 'open-net' };
  const event = { key: 'evening-net', start };
  const ending = { at: 'every day at 20:00', macro: 'close-net' };
  const paired = setNewEventField(event, ['end'], ending);
  assert.deepEqual(setNewEventField(paired, ['end', 'at'], ''), { ...event, end: { macro: 'close-net' } });
  const onlyTime = setNewEventField(paired, ['end', 'macro'], undefined);
  assert.deepEqual(setNewEventField(onlyTime, ['end', 'at'], ''), event);
  assert.deepEqual(setNewEventField(paired, ['end'], undefined), event);
  assert.deepEqual(setNewEventField(paired, ['sequence_number'], 2), { ...paired, sequence_number: 2 });
  assert.equal(paired.start, start);
  assert.equal(paired.end, ending);
});

const contract = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));

test('patterned mailbox definitions allow numeric keys and preserve their leading zeros', () => {
  const schema = contract.$defs.siteSet.properties.mailboxes;
  const fields = objectProperties(schema, ['02742', 'bad-key', '2742']);
  assert.deepEqual([...fields.keys()], ['02742', '2742']);
  assert.deepEqual(schemaNode(contract, fields.get('02742')), contract.$defs.mailbox);
  assert.deepEqual(schemaNode(contract, fields.get('2742')), contract.$defs.mailbox);
});

test('wire editors refuse ambiguous number variants and keep selectively constrained actions', () => {
  const numeric = { anyOf: [{ type: 'number' }, { type: 'integer' }] };
  assert.equal(scalarVariants(numeric, numeric).size, 0);

  const commands = {
    properties: { action: { enum: ['connect', 'disconnect'] } },
    not: { anyOf: [{ required: ['parameter'] }, {
      properties: { action: { const: 'connect' }, link_type: { const: 'phone-patch' } },
      required: ['action', 'link_type'],
    }] },
  };
  assert.deepEqual([...actionVariants(commands, commands).keys()], ['connect', 'disconnect']);
});

test('the credential editor ignores unsupported write-only shapes and rejects empty or missing replacement values', () => {
  const schema = { properties: {
    password: { type: 'string', writeOnly: true },
    controller_token: { type: 'string', writeOnly: true },
  } };
  const fields = credentialFields(schema);
  assert.deepEqual(fields.map(({ key }) => key), ['password']);
  assert.equal(validCredentialValue(fields[0], undefined), false);
  assert.equal(validCredentialValue(fields[0], ''), false);
  assert.equal(validCredentialValue({ valueType: 'pin', pattern: '[' }, '1234'), false);
});

test('drafts add inherited arrays wholesale and edit local arrays at zero-based indices', () => {
  assert.deepEqual(draftPatch({ configuration: {} }, { configuration: { scans: [1, 3] } }), [
    { op: 'add', path: '/configuration/scans', value: [1, 3] },
  ]);
  assert.deepEqual(draftPatch({ configuration: { scans: [1, 3], 'A~/B': false } }, { configuration: { scans: [1, 5] } }), [
    { op: 'remove', path: '/configuration/A~0~1B' }, { op: 'replace', path: '/configuration/scans/1', value: 5 },
  ]);
});

test('scan member patches keep one-based references and compact a large reorder', () => {
  const scan = members => ({ configuration: { members, priority: 1 } });
  const original = scan([1, 3, 5, 7]);
  const tokens = ['configuration', 'members', 1];
  const withoutMember = setField(original, tokens, undefined);
  assert.deepEqual(withoutMember.configuration.members, [1, 5, 7]);
  assert.deepEqual(draftPatch(original, scan([1, 5])), [
    { op: 'replace', path: '/configuration/members/1', value: 5 },
    { op: 'remove', path: '/configuration/members/3' },
    { op: 'remove', path: '/configuration/members/2' },
  ]);

  const originalMembers = Array.from({ length: 34 }, (_, index) => index + 1);
  const reordered = [...originalMembers].reverse();
  assert.deepEqual(draftPatch(scan(originalMembers), scan(reordered)), [
    { op: 'replace', path: '/configuration/members', value: reordered },
  ]);
});

test('rebasing after a stale response preserves edits to independent fields', () => {
  assert.deepEqual(rebaseDraft({ configuration: { a: 1, b: 2 } }, { configuration: { a: 5, b: 2 } },
    { configuration: { a: 4, b: 3, c: 7 } }), { configuration: { a: 5, b: 3, c: 7 } });
});

test('stale nested edits preserve concurrent settings and recreate only the intended value', () => {
  const draft = { configuration: { processing: { input_gain_db: 3 } } };
  const unrelated = { configuration: { processing: { enabled: false } } };
  assert.deepEqual(rebaseDraft({ configuration: {} }, draft, unrelated), {
    configuration: { processing: { enabled: false, input_gain_db: 3 } },
  });
  assert.deepEqual(rebaseDraft({
    configuration: { processing: { enabled: true, input_gain_db: 1 } },
  }, {
    configuration: { processing: { enabled: true, input_gain_db: 3 } },
  }, { configuration: {} }), draft);
});

test('rebasing an inherited scan priority preserves unrelated remote list and timing changes', () => {
  const before = { configuration: { members: [1, 3, 5], priority: 1, timing: { dwell_ms: 500 } } };
  const draft = setField(before, ['configuration', 'priority'], undefined);
  const current = {
    configuration: { members: [1, 3, 5, 9], priority: 3, timing: { dwell_ms: 650, resume_delay_ms: 2000 } },
  };
  const rebased = rebaseDraft(before, draft, current);
  assert.deepEqual(rebased, {
    configuration: { members: [1, 3, 5, 9], timing: { dwell_ms: 650, resume_delay_ms: 2000 } },
  });
  assert.equal(current.configuration.priority, 3);
  assert.deepEqual(draftPatch(current, rebased), [{ op: 'remove', path: '/configuration/priority' }]);
  assert.deepEqual(rebaseDraft(before, structuredClone(before), current), current);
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

test('the interface profile keeps explicit disable distinct from named and numbered pins', () => {
  const root = contract;
  const pin = root.$defs.interface.properties.gpio.properties.clip_led_pin;
  const variants = scalarVariants(root, pin);
  assert.deepEqual([...variants.keys()], ['string', 'integer', 'null']);
  assert.equal(variants.get('string').minLength, 1);
  assert.equal(variants.get('integer').minimum, 0);
  assert.equal(fieldDefault(root, pin), null);
  assert.equal(fieldDefault(root, variants.get('integer')), 0);

  const commandValue = root.$defs.radioCommand.oneOf.find(row => Array.isArray(row.properties?.value?.type)).properties.value;
  assert.deepEqual([...scalarVariants(root, commandValue).keys()], ['number', 'boolean', 'string']);
  assert.equal(scalarVariants(root, { anyOf: [{ const: -1 }, { type: 'number' }] }).size, 0);
});

test('canonical transmit pins follow inherited and explicit sources without coercing IDs', () => {
  const ptt = contract.$defs.ptt;
  const pinProfile = (local, effective) => activeObjectSchema(contract, ptt, local, effective).properties.pin;
  assert.deepEqual([...scalarVariants(contract, pinProfile({}, {}).items).keys()], ['string', 'integer']);
  const serial = pinProfile({}, { source: 'serial' });
  assert.equal(serial.maxItems, 2);
  assert.deepEqual(schemaNode(contract, serial.items).enum, ['RTS', 'DTR']);
  assert.equal(pinProfile({ source: 'none' }, { source: 'serial' }), false);
});

test('canonical memory offsets retain numeric zero only when the offset is disabled', () => {
  const offset = contract.$defs.memoryOffset;
  const frequency = (local, effective) => activeObjectSchema(contract, offset, local, effective).properties.frequency;
  const disabled = frequency({ enabled: false }, { enabled: true });
  assert.equal(disabled.type, 'number');
  assert.equal(disabled.minimum, 0);
  assert.equal(disabled.exclusiveMinimum, undefined);
  assert.equal(fieldDefault(contract, disabled), 0);
  assert.equal(frequency({}, { enabled: true }).exclusiveMinimum, 0);
  assert.deepEqual(fieldDefault(contract, contract.$defs.radio.properties.memories), []);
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

test('mailbox and administration hashes use their distinct advertised policies', () => {
  const salt = btoa('example-test-salt').replace(/=+$/, '');
  const output = btoa('a'.repeat(32)).replace(/=+$/, '');
  const hash = params => `$argon2id$v=19$${params}$${salt}$${output}`;
  const replace = (key, value) => credentialPatch([{ path: '/hash', key, valueType: 'hash' }],
    name => name.endsWith(':mode') ? 'replace' : value);
  assert.equal(replace('pin_hash', hash('p=1,m=19456,t=2')).length, 1);
  assert.throws(() => replace('pin_hash', hash('m=8192,t=2,p=1')), /credential_invalid/);
  assert.equal(replace('lock_hash', hash('m=8192,t=2,p=1')).length, 1);
  assert.throws(() => replace('lock_hash', 'raw passphrase'), /credential_invalid/);
});

test('DTMF administration hashes require a complete PHC output', () => {
  const encode = size => btoa('x'.repeat(size)).replace(/=+$/, '');
  const field = { key: 'unlock_hash', path: '/configuration/admin/unlock_hash', valueType: 'hash' };
  const edit = digest => credentialPatch([field], name => name.endsWith(':mode') ? 'replace'
    : '$argon2id$v=19$m=8192,t=2,p=1$' + encode(16) + '$' + digest);
  for (const length of [10, 64]) assert.equal(edit(encode(length)).length, 1);
  for (const digest of [encode(9), encode(65), 'A'.repeat(17), encode(32).slice(0, -1) + 'h']) {
    assert.throws(() => edit(digest), { code: 'credential_invalid' });
  }
});

test('mailbox hashes enforce canonical PHC fields', async t => {
  // Public shape-only bytes exercise parsing without a PIN or derived credential.
  const encode = length => btoa('x'.repeat(length)).replace(/=+$/, '');
  const salt = encode(16);
  const digest = encode(32);
  const params = 'm=19456,t=2,p=1';
  const hash = (options = {}) =>
    '$argon2id$v=19$' + (options.params ?? params) + '$' + (options.salt ?? salt) + '$' + (options.digest ?? digest);
  const replace = value => credentialPatch([{ path: '/hash', key: 'pin_hash', valueType: 'hash' }],
    name => name.endsWith(':mode') ? 'replace' : value);
  const saltWithTrailingBits = salt.slice(0, -1) + 'B';
  const digestWithTrailingBits = digest.slice(0, -1) + 'h';
  assert.equal(atob(saltWithTrailingBits), atob(salt));
  assert.equal(atob(digestWithTrailingBits), atob(digest));

  await t.test('accepts the maximum 64-character encoded salt', () => {
    assert.doesNotThrow(() => replace(hash({ salt: encode(48) })));
  });
  for (const [label, options] of [
    ['rejects malformed Base64 salt', { salt: 'a' }],
    ['rejects an oversized PHC record', { digest: 'a'.repeat(257) }],
    ['rejects an oversized encoded salt', { salt: encode(49) }],
    ['rejects a leading zero in memory cost', { params: 'm=019456,t=2,p=1' }],
    ['rejects a leading zero in iteration cost', { params: 'm=19456,t=02,p=1' }],
    ['rejects a leading zero in lane count', { params: 'm=19456,t=2,p=01' }],
    ['rejects noncanonical salt trailing bits', { salt: saltWithTrailingBits }],
    ['rejects noncanonical digest trailing bits', { digest: digestWithTrailingBits }],
  ]) {
    await t.test(label, () => assert.throws(() => replace(hash(options)), { code: 'credential_invalid' }));
  }
});

test('mailbox PIN is a write-only digit string, retaining leading zeros', () => {
  const root = { properties: { configuration: { properties: {
    pin: { writeOnly: true, type: 'string', minLength: 4, maxLength: 32 },
  } } } };
  const [field] = credentialFields(root);
  assert.equal(field?.path, '/configuration/pin');
  const replacement = value => credentialPatch([field], name => name.endsWith(':mode') ? 'replace' : value);
  assert.deepEqual(replacement('0012'), [{ op: 'replace', path: '/configuration/pin', value: '0012' }]);
  assert.throws(() => replacement('12#4'), /credential_invalid/);
  assert.throws(() => replacement('111'), /credential_invalid/);
  assert.throws(() => replacement('0'.repeat(33)), /credential_invalid/);
  assert.deepEqual(credentialPatch([field], () => 'omit'), []);
});
