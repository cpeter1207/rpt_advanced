import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { activeObjectSchema } from '../src/configuration/authoring.js';

const root = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));

test('the canonical pin domain follows the local source before the effective source', () => {
  const schema = root.$defs.squelch;
  const inherited = { source: 'parallel', pin: [10] };
  assert.equal(activeObjectSchema(root, schema, {}, {}).properties.pin, schema.properties.pin);
  assert.deepEqual(activeObjectSchema(root, schema, {}, inherited).properties.pin.items.enum, [10, 12, 13, 15]);
  assert.equal(activeObjectSchema(root, schema, { source: 'serial' }, inherited).properties.pin.items.$ref,
    '#/$defs/serialInputPin');
  assert.equal(activeObjectSchema(root, schema, { source: 'sound_chip_gpio' }, inherited).properties.pin.maxItems, 1);
  const heldKey = activeObjectSchema(root, schema, { source: 'key_down' }, inherited);
  assert.equal(heldKey.properties.pin, false);
  assert.deepEqual(heldKey.required, ['scancode']);
  assert.equal(activeObjectSchema(root, schema, { source: 'dsp' }, inherited).properties.scancode, false);
  assert.equal(inherited.pin[0], 10);
});

test('the canonical memory offset preserves resolution and tightens only the enabled bound', () => {
  const schema = root.$defs.memoryOffset;
  const enabled = activeObjectSchema(root, schema, { enabled: true }, {});
  assert.equal(enabled.properties.frequency.exclusiveMinimum, 0);
  assert.equal(enabled.properties.frequency.multipleOf, 0.000001);
  const disabled = activeObjectSchema(root, schema, { enabled: false }, { enabled: true });
  assert.equal(disabled.properties.frequency.exclusiveMinimum, undefined);
  assert.equal(disabled.properties.frequency.minimum, 0);
  const unsupported = { ...schema, allOf: [{ if: { properties: { enabled: { not: { const: false } } } },
    then: { properties: { frequency: false } } }] };
  assert.equal(activeObjectSchema(root, unsupported, { enabled: true }, {}), unsupported);
});
