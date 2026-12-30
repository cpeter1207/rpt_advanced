import assert from 'node:assert/strict';
import test from 'node:test';
import { loadSnapshot, selectStatusUrl, statusSelection, statusStream } from '../src/status/wire.js';
import { meterQuality, meterStages, physicalAudioReading, playbackLevels, readingAge } from '../src/status/levels.js';

const origin = 'https://console.example';
const port = '361c602c-7664-4600-990d-6bd6cae4b32c';
const selection = { site: false, ports: [port], topics: ['radio', 'telemetry', 'meters'] };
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

test('selected-port views keep the front panel live while site configuration has no status feed', () => {
  assert.equal(statusSelection({ view: 'configuration' }), null);
  assert.deepEqual(statusSelection({ portId: port, view: 'configuration' }),
    { site: false, ports: [port], topics: ['radio', 'meters'] });
  assert.equal(statusSelection({ view: 'link-accounts' }), null);
  assert.deepEqual(statusSelection({ portId: port, view: 'link-accounts' }),
    { site: false, ports: [port], topics: ['links', 'phone_patch', 'radio', 'meters'] });
  const diagnostics = statusSelection({ portId: port, view: 'diagnostics' });
  for (const topic of ['resources', 'radio', 'telemetry', 'meters']) assert.ok(diagnostics.topics.includes(topic));
  assert.deepEqual(diagnostics.ports, [port]);
  assert.equal(diagnostics.site, true);
});

test('the advertised all-port scope keeps one compact selection across pages and live topology', async () => {
  const ports = Array.from({ length: 48 }, (_, index) =>
    '361c602c-7664-4600-990d-' + String(index).padStart(12, '0'));
  const selected = statusSelection({ view: 'overview', portIds: ports, allPorts: true });
  const href = '/api/v1/status/snapshot/?site=true&all_ports=true';
  const next = href + '&cursor=cut&page=1';
  const url = selectStatusUrl(href, origin, selected);
  assert.equal(url.searchParams.get('all_ports'), 'true');
  assert.equal(url.searchParams.has('port'), false);
  const [firstPort] = ports;
  const lastPort = ports.at(-1);
  const resources = { cpu: { host: { percent: 40, quality: 'valid' } } };
  const first = page({ site: { resources }, ports: {
    [firstPort]: { identity: { id: firstPort, generation: '1' } },
  } }, { selection: selected, complete: false, _links: { next: { href: next } } });
  const second = page({ ports: {
    [lastPort]: { identity: { id: lastPort, generation: '2' } },
  } }, { selection: selected, page_index: 1 });
  const pages = [first, second];
  const urls = [];
  const cut = await loadSnapshot(url, selected, { fetcher: async url => {
    urls.push(url.pathname + url.search);
    return Response.json(pages.shift());
  }, now: () => 400 });
  assert.deepEqual(Object.keys(cut.status.ports), [firstPort, lastPort]);
  assert.deepEqual(cut.status.site.resources, resources);
  assert.equal(urls.at(-1), next);
  const stream = statusStream(selected);
  const receive = (seq, type, extras) => stream({ boot_id: 'boot', seq, type, ...extras }, 400);
  assert.equal(receive('1', 'snapshot', { data: first }), undefined);
  assert.deepEqual(receive('2', 'snapshot', { data: second }).cut.status, cut.status);
  const retire = receive('3', 'event', {
    state_cursor: '9007199254740995', monotonic_ms: '1601', scope: { port_id: lastPort },
    subject: { type: 'port', id: lastPort, generation: '2' },
    kind: 'port.removed', operation: 'remove', data: {},
  });
  assert.equal(Object.hasOwn(retire.cut.status.ports, lastPort) && retire.cut.status.ports[lastPort] != null, false);

  for (const invalid of [
    { ...selected, all_ports: false },
    { ...selected, ports: [firstPort] },
  ]) {
    await assert.rejects(loadSnapshot(url, selected, {
      fetcher: async () => Response.json({ ...second, selection: invalid, page_index: 0 }),
    }), /Inconsistent status snapshot/);
  }
  await assert.rejects(loadSnapshot(url, selected, {
    fetcher: async () => Response.json({ ...second, page_index: 0, status: { ports: { invalid: {} } } }),
  }), /Inconsistent status snapshot/);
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

test('default status requests use a fresh same-origin HAL snapshot without following sign-in redirects', async (t) => {
  const first = new URL('/api/v1/status/snapshot/', origin);
  const radio = { physical_ptt: false };
  const fetcher = t.mock.method(globalThis, 'fetch', async (url, options) => {
    assert.equal(url.href, first.href);
    assert.equal(options.credentials, 'same-origin');
    assert.equal(options.mode, 'same-origin');
    assert.equal(options.redirect, 'manual');
    assert.equal(options.cache, 'no-store');
    assert.equal(options.headers.Accept, 'application/hal+json');
    return Response.json(page({ ports: { [port]: { radio } } }));
  });
  const cut = await loadSnapshot(first, selection);
  assert.deepEqual(cut.status.ports[port].radio, radio);
  assert.equal(fetcher.mock.callCount(), 1);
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
  const txGraph = { ...monitor, chain_id: 'tx' };
  const txReading = { ...reading, chain_id: 'tx' };

  assert.equal(frame(1, 'snapshot', { data: page({ ports: { [port]: {
    identity: { id: port, generation: '2' }, graphs: { rx: monitor, tx: txGraph },
  } } }, { complete: false }) }), undefined);
  const first = frame(2, 'snapshot', { data: page({ ports: { [port]: {
    meters: { 'rx:input:mono': reading, 'tx:input:mono': txReading },
  } } }, { page_index: 1 }) });
  assert.equal(first.cut.status.ports[port].meters['rx:input:mono'].quality, 'valid');
  const retired = event(3, '9007199254741000', graph('28'), 'remove', 'audio.graph_retired', {}).cut.status.ports[port];
  assert.deepEqual(retired.graphs, { tx: txGraph });
  assert.deepEqual(retired.meters, { 'tx:input:mono': txReading });
  event(4, '9007199254741002', graph('29'), 'upsert', 'audio.graph_changed', { ...monitor, graph_generation: '29' });
  assert.equal(frame(5, 'meters', { data: [reading] }), undefined);
  const current = { ...reading, graph_generation: '29', measurement_epoch: '9007199254740996' };
  assert.equal(frame(6, 'meters', { data: [current] }).cut.status.ports[port].meters['rx:input:mono'], current);
  assert.equal(frame(7, 'meters', { data: [{ ...current, measurement_epoch: '9007199254740995' }] }), undefined);
  const removePort = (seq, cursor, generation) => event(seq, cursor, { type: 'port', id: port, generation },
    'remove', 'port.removed', {}).cut;
  const delayed = removePort(8, '9007199254741003', '1');
  assert.equal(delayed.state_cursor, '9007199254741003');
  assert.equal(delayed.status.ports[port].identity.generation, '2');
  assert.deepEqual(delayed.status.ports[port].meters, { 'rx:input:mono': current, 'tx:input:mono': txReading });
  assert.deepEqual(removePort(9, '9007199254741004', '2').status.ports, {});
  assert.deepEqual(removePort(10, '9007199254741005', '2').status.ports, {});
  assert.equal(frame(11, 'meters', { data: [current] }), undefined);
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

test('incomplete graph descriptions keep mono taps without trusting old readings or clock-free age', () => {
  const stage = { id: 'bypassed', measurement_ref: { chain_id: 'rx', stage_id: 'input' } };
  const graph = { chain_id: 'alias', graph_generation: '28', stages: [stage] };
  const model = {
    graphs: { alias: graph, pending: { chain_id: 'pending', graph_generation: '2' } },
    meters: { 'rx:input:mono': reading },
  };
  assert.deepEqual(meterStages(model), [
    { graph, stage, signal: 'mono', sourceGraph: graph, reading, key: 'alias:bypassed:mono' },
  ]);
  model.meters['rx:input:mono'] = { ...reading, graph_generation: '27' };
  assert.equal(meterStages(model)[0].reading, undefined);
  assert.equal(readingAge(page({}), reading, 400), null);
  const cut = { ...page({}), clock: { monotonicMs: 1600n, at: 400 } };
  assert.equal(readingAge(cut, { ...reading, monotonic_ms: 'invalid' }, 400), null);
  assert.equal(meterQuality({ ...reading, quality: undefined }, null, false), 'unavailable');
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

test('snapshot pages require decimal cursors and correctly shaped scope records', async (t) => {
  const siteSelection = { ...selection, site: true };
  const cases = [
    ['numeric state cursor', page({}, { state_cursor: 1 })],
    ['unsigned cursor overflow', page({}, { state_cursor: '18446744073709551616' })],
    ['duplicate selected topics', page({}, { selection: {
      ...selection, topics: ['radio', 'radio', 'meters'],
    } })],
    ['unexpected port', page({ ports: { other: {} } })],
    ['ports map is an array', page({ ports: [] })],
    ['ports map is null', page({ ports: null })],
    ['port record is not an object', page({ ports: { [port]: [] } })],
    ['site record is not an object', page({ site: null }, { selection: siteSelection }), siteSelection],
  ];
  for (const [name, document, selected = selection] of cases) {
    await t.test(name, async () => {
      await assert.rejects(loadSnapshot(new URL('/api/v1/status/snapshot/', origin), selected, {
        fetcher: async () => Response.json(document),
      }), /Inconsistent status snapshot/);
    });
  }
});

test('snapshot loading rejects repeated and missing continuations and reports sign-in redirects', async () => {
  const first = new URL('/api/v1/status/snapshot/', origin);
  await assert.rejects(loadSnapshot(first, selection, {
    fetcher: async () => Response.json(page({}, { complete: false, _links: { next: { href: first.href } } })),
  }), /Repeated status continuation/);
  await assert.rejects(loadSnapshot(first, selection, {
    fetcher: async () => Response.json(page({}, { complete: false })),
  }), /Missing status link/);
  let requests = 0;
  await assert.rejects(loadSnapshot(first, selection, {
    fetcher: async (url, options) => {
      requests++;
      assert.equal(url.href, first.href);
      assert.equal(options.redirect, 'manual');
      return Response.redirect(origin + '/oauth2/start', 302);
    },
  }), { status: 401 });
  assert.equal(requests, 1);
});

const snapshotFrame = (status = {}, extras) => ({ type: 'snapshot', seq: '1', boot_id: 'boot',
  data: page(status, extras),
});
const eventFrame = (extras = {}) => ({
  type: 'event', seq: '2', boot_id: 'boot', scope: { port_id: port },
  state_cursor: '9007199254740995', monotonic_ms: '1601', operation: 'upsert',
  subject: { type: 'radio', id: port, generation: '1' }, kind: 'radio.changed',
  data: { physical_ptt: true }, ...extras,
});

test('the stream rejects malformed events instead of advancing the status cursor', async (t) => {
  const cases = [
    ['noncanonical state cursor', { state_cursor: '01' }],
    ['nonadvancing state cursor', { state_cursor: '9007199254740994' }],
    ['nondecimal event clock', { monotonic_ms: 1601 }],
    ['non-object state payload', { data: [] }],
    ['unknown operation', { operation: 'patch' }],
    ['scope is not selected', { scope: { site: true } }, /Unselected status event/],
    ['subject type is not a string', { subject: { id: port, generation: '1' } }],
    ['subject generation is not a canonical coordinate', { subject: { type: 'radio', id: port, generation: 'bad' } }],
    ['new subject generation is not an embedded legacy counter', { subject: { type: 'radio', id: port, generation: 1 } }],
  ];
  for (const [name, fields, error = /Invalid status event/] of cases) {
    await t.test(name, () => {
      const stream = statusStream(selection);
      stream(snapshotFrame({ ports: { [port]: { radio: { generation: '0', physical_ptt: false } } } }), 400);
      assert.throws(() => stream(eventFrame(fields), 401), error);
    });
  }
});

test('status events cannot target the site and a port at the same time', () => {
  const both = { ...selection, site: true };
  const site = { identity: { name: 'Station' } };
  const snapshot = () => {
    const stream = statusStream(both);
    stream(snapshotFrame({ site, ports: {
      [port]: { identity: { id: port, generation: '1' } },
    } }, { selection: both }), 400);
    return stream;
  };
  const remove = scope => eventFrame({
    scope, subject: { type: 'port', id: port, generation: '1' },
    kind: 'port.removed', operation: 'remove', data: {},
  });
  for (const scope of [{ site: true, port_id: port }, { site: true, port_id: null }]) {
    assert.throws(() => snapshot()(remove(scope), 401), /Invalid status event/);
  }
  const { cut } = snapshot()(remove({ site: false, port_id: port }), 401);
  assert.deepEqual(cut.status, { site, ports: {} });
});

test('the stream rejects measurements before a complete snapshot and unexpected frame payloads', () => {
  const meters = { type: 'meters', seq: '2', boot_id: 'boot', data: [] };
  const assembling = statusStream(selection);
  assert.equal(assembling(snapshotFrame({}, { complete: false }), 400), undefined);
  assert.throws(() => assembling(meters, 401), /Unexpected status frame/);
  for (const [frame, message] of [
    [{ ...meters, data: {} }, /Invalid status meters/],
    [{ ...meters, type: 'future_frame' }, /Unexpected status frame/],
    [{ ...snapshotFrame(), seq: '2' }, /Unexpected status frame/],
  ]) {
    const stream = statusStream(selection);
    stream(snapshotFrame(), 400);
    assert.throws(() => stream(frame, 401), message);
  }
});

test('a valid port removal leaves a ports map even if the initial cut contained only site data', () => {
  const both = { ...selection, site: true };
  const stream = statusStream(both);
  stream(snapshotFrame({ site: { identity: { name: 'Station' } } }, { selection: both }), 400);
  const removed = stream(eventFrame({
    subject: { type: 'port', id: port, generation: '1' }, kind: 'port.removed', operation: 'remove', data: {},
  }), 401).cut;
  assert.deepEqual(removed.status.ports, {});
  const updatedSite = stream(eventFrame({
    seq: '3', state_cursor: '9007199254740996', scope: { site: true },
    subject: { type: 'resources', id: 'host' }, kind: 'resources.sampled',
    data: { cpu: { host: { percent: 50 } } },
  }), 402).cut;
  assert.deepEqual(updatedSite.status.ports, {});
  assert.deepEqual(updatedSite.status.site.resources, { cpu: { host: { percent: 50 } } });
});

test('ordered events preserve embedded numeric generations and ignore undisplayed subjects', () => {
  const selected = statusSelection({ portId: port, view: 'link-accounts' });
  const linked = { generation: 9, state: 'registered', registered: true };
  const registrations = (cut) => cut.status.ports[port].link_registrations.registrations;
  const stream = statusStream(selected);
  const phone = { generation: 1, state: 'registered', registered: true };
  stream(snapshotFrame({ ports: { [port]: {
    link_registrations: { registrations: { account: linked } },
    phone_patch: { registrations: { patch: phone } },
  } } }, { selection: selected }), 400);
  const subject = { type: 'registration', id: 'account' };
  const retired = stream(eventFrame({ operation: 'remove', subject: { ...subject, generation: '8' }, data: {} }), 401);
  assert.deepEqual(registrations(retired.cut).account, linked);
  const latest = { generation: 10, state: 'reconnecting', registered: false, future_status_member: 'value' };
  const updated = stream(eventFrame({
    seq: '3', state_cursor: '9007199254740996', subject: { ...subject, generation: '10' }, data: latest,
  }), 402);
  assert.deepEqual(registrations(updated.cut).account, latest);
  const phonePath = (cut) => cut.status.ports[port].phone_patch.registrations;
  assert.deepEqual(phonePath(updated.cut), { patch: phone });
  const phoneUpdate = { ...phone, generation: 2, state: 'reconnecting', registered: false };
  const updatedPhone = stream(eventFrame({
    seq: '4', state_cursor: '9007199254740997',
    subject: { ...subject, id: 'patch', generation: '2' }, data: phoneUpdate,
  }), 403);
  assert.deepEqual(phonePath(updatedPhone.cut), { patch: phoneUpdate });
  assert.deepEqual(registrations(updatedPhone.cut), { account: latest });
  const ignored = stream(eventFrame({
    seq: '5', state_cursor: '9007199254740998',
    subject: { type: 'new_diagnostic_entity', id: port, generation: null }, kind: 'diagnostic.future',
  }), 404);
  assert.equal(ignored.cut.state_cursor, '9007199254740998');
  assert.deepEqual(ignored.cut.status, updatedPhone.cut.status);
});

test('an unknown registration removal advances the cursor and an unknown upsert forces resync', async (t) => {
  const selected = statusSelection({ portId: port, view: 'link-accounts' });
  const status = { ports: { [port]: { identity: { id: port } } } };
  const subject = { type: 'registration', id: 'new-account', generation: '3' };
  function connect() {
    const stream = statusStream(selected);
    stream(snapshotFrame(status, { selection: selected }), 400);
    return stream;
  }
  await t.test('remove treats the record as already absent', () => {
    const stream = connect();
    const removed = stream(eventFrame({ subject, operation: 'remove', data: {} }), 401);
    assert.equal(removed.cut.state_cursor, '9007199254740995');
    assert.deepEqual(removed.cut.status, status);
  });
  await t.test('upsert refreshes the snapshot to find the registration family', () => {
    const stream = connect();
    assert.throws(() => stream(eventFrame({ subject, data: { generation: 3 } }), 401), /needs a fresh snapshot/);
  });
});

test('the site identity can arrive on a selected stream after an empty site snapshot', () => {
  const selected = { ...selection, site: true };
  const radio = { physical_ptt: true };
  const stream = statusStream(selected);
  stream(snapshotFrame({ ports: { [port]: { radio } } }, { selection: selected }), 400);
  const identity = { id: 'site', generation: '1', name: 'Trial site' };
  const { cut } = stream(eventFrame({
    scope: { site: true }, subject: { type: 'site', id: 'site', generation: '1' },
    kind: 'site.changed', data: identity,
  }), 401);
  assert.deepEqual(cut.status.site, { identity });
  assert.deepEqual(cut.status.ports, { [port]: { radio } });
});

test('ended links and detached calls retire only their own audio lanes', () => {
  const selected = statusSelection({ portId: port, view: 'diagnostics' });
  const peer = { type: 'link', id: 'peer-a', generation: '3' };
  const otherPeer = { ...peer, id: 'peer-b' };
  const caller = { type: 'call', id: 'phone-a', generation: '2' };
  const graphs = {
    rx: monitor,
    peer: { ...monitor, chain_id: 'peer', entity: peer },
    'other-peer': { ...monitor, chain_id: 'other-peer', entity: otherPeer },
    phone: { ...monitor, chain_id: 'phone', entity: caller },
  };
  const meters = Object.fromEntries(Object.values(graphs).map(({ chain_id, entity }) => [
    chain_id + ':input:mono', { ...reading, chain_id, ...(entity && { entity }) },
  ]));
  const stream = statusStream(selected);
  stream(snapshotFrame({ ports: { [port]: {
    links: {
      'peer-a': { connection_generation: 3, state: 'connected' },
      'peer-b': { connection_generation: 3, state: 'connected' },
    },
    phone_patch: { calls: { 'phone-a': { generation: 2, attached: true } } },
    graphs, meters,
  } } }, { selection: selected }), 400);

  const disconnect = { operation: 'remove', kind: 'link.disconnected', data: {} };
  const delayed = stream(eventFrame({ ...disconnect, subject: { ...peer, generation: '2' } }), 401);
  assert.deepEqual(delayed.cut.status.ports[port].meters, meters);
  const disconnected = stream(eventFrame({
    ...disconnect, subject: peer, seq: '3', state_cursor: '9007199254740996',
  }), 402).cut.status.ports[port];
  assert.deepEqual(disconnected.links, { 'peer-b': { connection_generation: 3, state: 'connected' } });
  assert.deepEqual(Object.keys(disconnected.graphs).sort(), ['other-peer', 'phone', 'rx']);
  assert.deepEqual(disconnected.meters['phone:input:mono'], meters['phone:input:mono']);
  assert.equal(disconnected.meters['peer:input:mono'], undefined);

  const detached = stream(eventFrame({
    seq: '4', state_cursor: '9007199254740997', subject: caller, kind: 'phone_patch.call_changed',
    data: { generation: 2, attached: false, authenticated: true },
  }), 403).cut.status.ports[port];
  assert.equal(detached.phone_patch.calls['phone-a'].attached, false);
  assert.deepEqual(detached.graphs, { rx: graphs.rx, 'other-peer': graphs['other-peer'] });
  assert.deepEqual(detached.meters, {
    'rx:input:mono': meters['rx:input:mono'],
    'other-peer:input:mono': meters['other-peer:input:mono'],
  });
});

test('a meter frame commits both channel readings and keeps the newest reading per channel', () => {
  const stereo = { ...monitor, stages: [{ id: 'input', state: 'active', signals: ['left', 'right'] }] };
  const stream = statusStream(selection);
  stream(snapshotFrame({ ports: { [port]: { graphs: { rx: stereo } } } }), 400);
  const left = { ...reading, signal: 'left', monotonic_ms: '1601', peak_dbfs: -12, signal_state: 'present' };
  const right = { ...left, signal: 'right', peak_dbfs: -17 };
  const stale = { ...left, monotonic_ms: '1600', peak_dbfs: -1 };
  const { cut } = stream({ type: 'meters', seq: '2', boot_id: 'boot', data: [left, right, stale] }, 401);
  assert.deepEqual(cut.status.ports[port].meters, { 'rx:input:left': left, 'rx:input:right': right });
  assert.equal(cut.monotonic_ms, '1601');
});

test('a restarted WebRTC media epoch replaces the held meter for an unchanged graph', () => {
  const binding = '188a8e15-8cdf-4149-b532-fefb99f34270';
  const entity = { type: 'link', id: 'webrtc:' + binding, generation: '2' };
  const chain = 'link:' + entity.id + ':egress';
  const stage = 'opus_encoder_input';
  const key = chain + ':' + stage + ':mono';
  const anchor = {
    binding, ssrc: 1234, epoch: '3', source_generation: '7', source_sample: '1000',
    rtp_timestamp: '4294967000', time_basis: 'session_monotonic', time_ns: '1000', uncertainty_ns: '0',
  };
  const correlation = { binding, track: 'audio', direction: 'egress', quality: 'valid', anchor };
  const graph = {
    ...monitor, chain_id: chain, entity, direction: 'egress', media_correlation: correlation,
    stages: [{ id: stage, state: 'active', signals: ['mono'] }],
  };
  const previous = {
    ...reading, chain_id: chain, stage_id: stage, entity, media_correlation: correlation,
  };
  const stream = statusStream(selection);
  stream(snapshotFrame({ ports: { [port]: {
    graphs: { [chain]: graph }, meters: { [key]: previous },
  } } }), 400);

  const describe = (seq, cursor, data) => stream(eventFrame({
    seq, state_cursor: cursor, subject: { type: 'graph', id: chain, generation: graph.graph_generation },
    kind: 'audio.graph_changed', data,
  }), 401).cut.status.ports[port].meters;
  assert.equal(describe('2', '9007199254740995', graph)[key], previous);

  const current = { ...correlation, anchor: { ...anchor, epoch: '4', rtp_timestamp: '1970' } };
  assert.equal(describe('3', '9007199254740996', { ...graph, media_correlation: current })[key], undefined);

  const late = { ...previous, monotonic_ms: '1602' };
  assert.equal(stream({ type: 'meters', seq: '4', boot_id: 'boot', data: [late] }, 402), undefined);
  const next = {
    ...late, media_correlation: current, measurement_epoch: '9007199254740995',
  };
  const updated = stream({ type: 'meters', seq: '5', boot_id: 'boot', data: [next] }, 403);
  assert.equal(updated.cut.status.ports[port].meters[key], next);
});

test('physical tuning uses latest-block amplitudes and only sample-local clipping evidence', () => {
  const cut = { clock: { monotonicMs: 1600n, at: 20 }, monotonic_ms: '1600' };
  const physical_audio = {
    quality: 'valid', monotonic_ms: '1500',
    rx_input: { peak: 0.5, rms: 0.25 }, rx_output: { peak: 1, rms: 0.5 },
    tx_program: { peak: 0, rms: 0 }, tx_output: { peak: 1, rms: 0.5 },
    rx_input_rail_samples: 0, rx_output_rail_samples: '7',
    device_input_clip_sample_count: '900', device_output_clip_sample_count: '800',
  };
  const sample = channel => physicalAudioReading({ radio: { physical_audio } }, cut, channel, 21, false);
  assert.deepEqual(sample('rx_input'), { quality: 'valid', peak: 20 * Math.log10(0.5),
    rms: 20 * Math.log10(0.25), clip: 'clear' });
  assert.deepEqual(sample('rx_output'), { quality: 'valid', peak: 0,
    rms: 20 * Math.log10(0.5), clip: 'clipping' });
  assert.deepEqual(sample('tx_program'), { quality: 'silence', peak: undefined, rms: undefined, clip: 'unavailable' });
  assert.deepEqual(sample('tx_output'), { quality: 'valid', peak: 0,
    rms: 20 * Math.log10(0.5), clip: 'unavailable' });
});

test('physical tuning respects source quality, exact sample time and an advertised freshness limit', () => {
  const cut = { clock: { monotonicMs: 1600n, at: 20 }, monotonic_ms: '1600' };
  const physical_audio = { quality: 'valid', monotonic_ms: '1500', rx_input: { peak: 1, rms: 0.5 } };
  const sample = (overrides, now = 21, stale = false) => physicalAudioReading(
    { radio: { physical_audio: { ...physical_audio, ...overrides } } }, cut, 'rx_input', now, stale);
  assert.deepEqual(sample({ quality: 'unavailable' }), { quality: 'unavailable', clip: 'unavailable' });
  assert.deepEqual(sample({ quality: 'stale' }), { quality: 'stale', clip: 'stale' });
  assert.deepEqual(sample({}, 1421), { quality: 'stale', clip: 'stale' });
  assert.deepEqual(sample({ freshness_ms: 50 }), { quality: 'stale', clip: 'stale' });
  assert.deepEqual(sample({}, 21, true), { quality: 'stale', clip: 'stale' });
  assert.deepEqual(sample({ monotonic_ms: null }), { quality: 'unavailable', clip: 'unavailable' });
  assert.deepEqual(sample({ rx_input: null }), { quality: 'unavailable', clip: 'unavailable' });
  assert.equal(physicalAudioReading({ radio: {} }, cut, 'rx_input', 21, false), undefined);
});
