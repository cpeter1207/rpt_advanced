import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { activeObjectSchema } from '../src/configuration/authoring.js';
import { taskOptions } from '../src/configuration/navigation.js';
import { readEffectiveRigControl, readRigOptions } from '../src/rig-control/capabilities.js';

const root = JSON.parse(readFileSync(new URL('../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));

test('the canonical pin domain follows the local source before the effective source', () => {
  const schema = root.$defs.squelch;
  const inherited = { source: 'parallel', pin: [10] };
  assert.equal(activeObjectSchema(root, schema, {}, {}).properties.pin, schema.properties.pin);
  assert.deepEqual(activeObjectSchema(root, schema, {}, inherited).properties.pin.items.enum, [10, 12, 13, 15]);
  assert.equal(activeObjectSchema(root, schema, { source: 'serial' }, inherited).properties.pin.items.$ref,
    '#/$defs/serialInputPin');
  assert.equal(activeObjectSchema(root, schema, { source: 'radio_interface_gpio' }, inherited).properties.pin.maxItems, 1);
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

test('schema conditions without a supported projection remain the controller’s responsibility', () => {
  const schema = { properties: { mode: { type: 'string' }, memory: { type: 'integer' } }, allOf: [
    { if: { required: ['mode'] }, then: { properties: { memory: false } } },
    { if: { properties: { mode: { const: 'FM' } }, additionalProperties: false },
      then: { properties: { memory: false } } },
    { if: { properties: { mode: { const: 'FM' } }, required: ['mode'] },
      then: { properties: { memory: { minimum: 1 } } } },
    { if: { properties: { mode: { const: 'AM' } } },
      then: { properties: { memory: { maximum: 9 } } } },
  ] };
  assert.equal(activeObjectSchema(schema, schema, {}, {}), schema);
  assert.deepEqual(activeObjectSchema(schema, schema, { mode: 'FM' }, {}).properties.memory,
    { type: 'integer', minimum: 1 });
  assert.deepEqual(activeObjectSchema(schema, schema, { mode: 'AM' }, {}).properties.memory,
    { type: 'integer', maximum: 9 });
});

test('rig settings use the authored controller when the effective relation is unavailable', async () => {
  const owner = { url: '/owner/' };
  const control = { body: { configuration: { backend: 'hamlib', hamlib: { model: 229 } } } };
  const signal = new AbortController().signal;
  const api = {
    async follow(resource, relation, options) {
      assert.equal(options.signal, signal);
      if (relation === 'rpt:control') {
        assert.equal(resource, owner);
        return control;
      }
      assert.equal(relation, 'rpt:effective');
      assert.equal(resource, control);
    },
  };
  assert.deepEqual(await readEffectiveRigControl(api, owner, signal), control.body.configuration);
});

test('missing rig options fall back to the current profile, while an aborted read remains canceled', async () => {
  const unavailable = { async follow() { throw new Error('no rig provider available'); } };
  const controller = new AbortController();
  assert.equal(await readRigOptions(unavailable, {}, controller.signal), undefined);
  const canceled = new Error('rig settings closed');
  controller.abort(canceled);
  await assert.rejects(readRigOptions(unavailable, {}, controller.signal), error => error === canceled);
});

test('site equipment choices use the site owner and exclude port-only equipment', () => {
  const site = { body: { _links: {
    'rpt:devices': { href: '/site/devices/' }, 'rpt:inputs': { href: '/site/inputs/' },
    'rpt:interface': { href: '/site/interface/' },
  } } };
  const api = { links: (resource, relation) => resource?.body._links[relation] ? [resource.body._links[relation].href] : [] };
  const choices = taskOptions(api, {}, site, 'site', 'equipment', ['devices', 'interface', 'inputs'],
    message => message, ({ key }) => key);
  assert.deepEqual(choices.map(({ key, owner, scope }) => [key, owner, scope]),
    [['devices', site, 'site'], ['inputs', site, 'site']]);
});
