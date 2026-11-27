import assert from 'node:assert/strict';
import test from 'node:test';
import { loadSnapshot, statusSelection, statusStream } from '../src/status/wire.js';
import { meterQuality, meterStages, playbackLevels } from '../src/status/levels.js';

const origin = 'https://console.example';
const port = '361c602c-7664-4600-990d-6bd6cae4b32c';
const selection = statusSelection({ portId: port, view: 'radio' });
const link = { href: '/api/v1/status/snapshot/?cursor=cut&page=1' };
const monitor = {
  chain_id: 'rx', graph_generation: '28',
  stages: [{ id: 'input', state: 'active', signals: ['mono'] }],
};
const reading = {
  port_id: port, chain_id: 'rx', stage_id: 'input', signal: 'mono',
  graph_generation: '28', measurement_epoch: '9007199254740994',
  monotonic_ms: '1500', freshness_ms: 500, quality: 'valid',
  signal_state: 'silence', peak_dbfs: null, peak_hold_dbfs: -10, rms_dbfs: null, lufs: null,
};
const page = (status, extras = {}) => ({
  _links: { self: { href: '/api/v1/status/snapshot/' } },
  snapshot_id: 'cut', boot_id: 'boot', active_revision: 'revision',
  observed_at: null, monotonic_ms: '1600', state_cursor: '9007199254740994',
  selection, page_index: 0, complete: true, status, ...extras,
});

test('loads only a whole selected cut and discards pages of an expired cut', async () => {
  const fresh = page({ ports: { [port]: { radio: { physical_ptt: false } } } }, { snapshot_id: 'new' });
  const completed = page({ ports: { [port]: { graphs: { rx: monitor } } } }, {
    snapshot_id: 'new', page_index: 1,
  });
  const responses = [
    Response.json(page({ ports: { [port]: { radio: { physical_ptt: true } } } }, {
      complete: false, _links: { next: link },
    })),
    Response.json({ _links: { 'rpt:status-snapshot': { href: '/api/v1/status/snapshot/' } } }, {
      status: 410,
    }),
    Response.json({ ...fresh, complete: false, _links: { next: link } }),
    Response.json(completed),
  ];
  const cut = await loadSnapshot(new URL('/api/v1/status/snapshot/', origin), selection, {
    fetcher: async () => responses.shift(), now: () => 400,
  });
  assert.equal(cut.snapshot_id, 'new');
  assert.deepEqual(cut.status.ports[port], {
    radio: { physical_ptt: false }, graphs: { rx: monitor },
  });
  assert.equal(responses.length, 0);
});

test('rejects a mixed cut or an off-origin continuation', async () => {
  for (const invalid of [
    Response.json(page({}, { page_index: 1, boot_id: 'another' })),
    Response.json(page({}, { page_index: 1, selection: { ...selection, ports: [] } })),
  ]) {
    const responses = [
      Response.json(page({}, { complete: false, _links: { next: link } })), invalid,
    ];
    await assert.rejects(loadSnapshot(new URL('/api/v1/status/snapshot/', origin), selection, {
      fetcher: async () => responses.shift(),
    }));
  }
  await assert.rejects(loadSnapshot(new URL('/api/v1/status/snapshot/', origin), selection, {
    fetcher: async (url) => {
      assert.equal(url.origin, origin);
      return Response.json(page({}, { complete: false, _links: { next: { href: '//outside.example/' } } }));
    },
  }));
});

test('stream accepts filtered cursor jumps, waits for the full snapshot, and fences graph/port retirement', () => {
  const stream = statusStream(selection);
  const frame = (seq, type, fields, boot_id = 'boot') => stream({
    seq: String(seq), type, boot_id, ...fields,
  }, 400);
  const event = (seq, cursor, subject, operation, kind, data) => frame(seq, 'event', {
    state_cursor: cursor, monotonic_ms: '1601', scope: { port_id: port },
    subject, operation, kind, data,
  });
  const graph = (generation) => ({ type: 'graph', id: 'rx', generation });

  assert.equal(frame(1, 'snapshot', { data: page({ ports: { [port]: {
    identity: { id: port, generation: '2' }, graphs: { rx: monitor },
  } } }, { complete: false }) }), undefined);
  const first = frame(2, 'snapshot', { data: page({ ports: { [port]: {
    meters: { 'rx:input:mono': reading },
  } } }, { page_index: 1 }) });
  assert.equal(first.cut.status.ports[port].meters['rx:input:mono'].quality, 'valid');
  assert.equal(event(3, '9007199254741000', graph('28'), 'remove', 'audio.graph_retired', {}).cut.status.ports[port].meters['rx:input:mono'], undefined);
  event(4, '9007199254741002', graph('29'), 'upsert', 'audio.graph_changed', { ...monitor, graph_generation: '29' });
  assert.equal(frame(5, 'meters', { data: [reading] }), undefined);
  const current = { ...reading, graph_generation: '29', measurement_epoch: '9007199254740996' };
  assert.equal(frame(6, 'meters', { data: [current] }).cut.status.ports[port].meters['rx:input:mono'], current);
  assert.equal(frame(7, 'meters', { data: [{ ...current, measurement_epoch: '9007199254740995' }] }), undefined);
  assert.deepEqual(event(8, '9007199254741003', { type: 'port', id: port, generation: '2' }, 'remove', 'port.removed', {}).cut.status.ports, {});
  assert.equal(frame(9, 'meters', { data: [current] }), undefined);
});

test('stream requires a fresh connection on sequence gaps, boot replacement or resync', () => {
  const first = { type: 'snapshot', data: page({}), seq: '1', boot_id: 'boot' };
  for (const second of [
    { type: 'meters', seq: '3', boot_id: 'boot', data: [] },
    { type: 'meters', seq: '2', boot_id: 'new-boot', data: [] },
    { type: 'resync_required', seq: '2', boot_id: 'boot', reason: 'state_overflow' },
  ]) {
    const stream = statusStream(selection);
    stream(first, 400);
    assert.throws(() => stream(second, 401));
  }
});

test('meter stages follow measurement references and label quiet or expired data without treating zero as silence', () => {
  const alternate = {
    chain_id: 'alias', graph_generation: '28', stages: [{ id: 'bypassed', state: 'bypassed',
      signals: ['mono'], measurement_ref: {
        chain_id: 'rx', stage_id: 'input', signal: 'mono', graph_generation: '28',
      } }],
  };
  const stages = meterStages({
    graphs: { rx: monitor, alias: alternate },
    meters: { 'rx:input:mono': reading },
  });
  assert.equal(stages.find(({ stage }) => stage.id === 'bypassed').reading, reading);
  assert.equal(meterQuality(reading, 100, false), 'silence');
  assert.equal(meterQuality({ ...reading, peak_dbfs: 0, signal_state: 'present' }, 100, false), 'valid');
  assert.equal(meterQuality(reading, 501, false), 'stale');
  assert.equal(meterQuality({ quality: 'fault' }, 30, false), 'fault');
  assert.equal(meterQuality({ quality: 'warming' }, 30, false), 'warming');
  assert.equal(meterQuality(null, 30, false), 'unavailable');
});

test('playout defers raw levels until delivery and keeps honest fallback readings', () => {
  const raw = { peak_dbfs: -3 };
  const delivered = { peak_dbfs: -12 };
  assert.deepEqual(playbackLevels(raw, { quality: 'pending' }), { alignment: 'pending', reading: undefined });
  assert.deepEqual(playbackLevels(raw, { quality: 'pending', eligible: { reading: delivered } }),
    { alignment: 'aligned', reading: delivered });
  for (const quality of ['unaligned', 'stale']) {
    assert.deepEqual(playbackLevels(raw, { quality }), { alignment: quality, reading: raw });
  }
});
