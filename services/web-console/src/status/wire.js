import { isUuid } from '../display-names.js';

/** Scoped HAL status snapshots and the read-only rptadv.status.v1 stream. */
const topicsForView = {
  overview: ['radio', 'resources'],
  configuration: [],
  'link-accounts': ['links', 'phone_patch'],
  diagnostics: ['links', 'phone_patch', 'equipment', 'resources', 'diagnostics', 'meters'],
};

const object = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const own = (value, key) => value && Object.hasOwn(value, key) ? value[key] : undefined;
export function decimal(value) {
  if (typeof value !== 'string' || !/^(0|[1-9]\d{0,19})$/.test(value)) return null;
  const number = BigInt(value);
  return number <= (1n << 64n) - 1n ? number : null;
}

/** Include the front panel observations whenever a port is selected. */
export function statusSelection({ portId, portIds = [], view, allPorts = false, playback = false }) {
  const viewTopics = own(topicsForView, view);
  if (!viewTopics || (!portId && (view === 'configuration' || view === 'link-accounts'))) return null;
  const panelTopics = ['radio', 'meters'];
  if (view === 'diagnostics' || playback) panelTopics.push('telemetry');
  const topics = portId ? [...new Set([...viewTopics, ...panelTopics])]
    : view === 'overview' ? ['radio', 'meters', 'resources'] : viewTopics;
  if (!portId && view === 'overview' && allPorts) {
    return { site: true, all_ports: true, ports: [], topics };
  }
  const ports = portId ? [portId] : view === 'overview' ? [...new Set(portIds)] : [];
  return { site: !portId || view === 'overview' || view === 'diagnostics', ports, topics };
}

/** Resolve an advertised status link against its response URL within the console origin. */
export function statusUrl(target, base) {
  if (typeof target !== 'string' || target.length === 0) throw new Error('Missing status link');
  const url = new URL(target, base);
  if (url.origin !== new URL(base).origin || !['https:', 'http:'].includes(url.protocol)
      || url.username || url.password || url.hash) throw new Error('Invalid status link');
  return url;
}

/** Apply the current scope to the advertised snapshot or stream endpoint. */
export function selectStatusUrl(target, base, selection, stream = false) {
  const url = statusUrl(target, base);
  url.search = '';
  if (selection.site) url.searchParams.set('site', 'true');
  if (selection.all_ports) url.searchParams.set('all_ports', 'true');
  for (const port of selection.ports) url.searchParams.append('port', port);
  url.searchParams.set('topics', selection.topics.join(','));
  if (stream && selection.topics.includes('meters')) url.searchParams.set('meter_hz', '10');
  return url;
}

function matchesSelection(actual, expected) {
  return actual?.site === expected.site && (actual.all_ports ?? false) === Boolean(expected.all_ports)
    && ['ports', 'topics'].every((key) =>
    Array.isArray(actual[key]) && actual[key].length === expected[key].length
      && actual[key].every((item) => expected[key].includes(item))
      && new Set(actual[key]).size === actual[key].length);
}

function includesPort(selection, id) {
  return selection.all_ports ? isUuid(id) : selection.ports.includes(id);
}

function mergeRecords(previous, next) {
  return Object.fromEntries([
    ...Object.entries(previous ?? {}),
    ...Object.entries(next).map(([key, value]) => [
      key, object(value) && object(own(previous, key)) ? mergeRecords(previous[key], value) : value,
    ]),
  ]);
}

function admitPage(pending, page, selection, now) {
  const site = own(page?.status, 'site');
  const ports = own(page?.status, 'ports');
  if (!object(page?.status) || typeof page.snapshot_id !== 'string' || typeof page.boot_id !== 'string'
      || decimal(page.state_cursor) === null || decimal(page.monotonic_ms) === null
      || typeof page.complete !== 'boolean' || !matchesSelection(page.selection, selection)
      || (site !== undefined && (!selection.site || !object(site)))
      || (ports !== undefined && (!object(ports) || Object.entries(ports).some(
        ([id, record]) => !includesPort(selection, id) || !object(record))))
      || page.page_index !== (pending ? pending.page_index + 1 : 0)
      || (pending && ['snapshot_id', 'boot_id', 'state_cursor', 'monotonic_ms', 'active_revision', 'observed_at']
        .some((key) => page[key] !== pending[key]))) {
    throw new Error('Inconsistent status snapshot');
  }
  return {
    ...page,
    _links: pending?._links ?? page._links,
    status: mergeRecords(pending?.status, page.status),
    clock: { monotonicMs: decimal(page.monotonic_ms), at: pending?.clock.at ?? now },
  };
}

/** Follow a captured continuation; an expired capture restarts from its advertised first page. */
export async function loadSnapshot(first, selection, {
  signal, fetcher = fetch, now = () => performance.now(),
} = {}) {
  let url = first;
  let pending;
  let retried = false;
  const visited = new Set();
  while (true) {
    if (visited.has(url.href)) throw new Error('Repeated status continuation');
    visited.add(url.href);
    const response = await fetcher(url, {
      signal, redirect: 'manual', credentials: 'same-origin', mode: 'same-origin', headers: { Accept: 'application/hal+json' },
      cache: 'no-store',
    });
    if (response.type === 'opaqueredirect' || (response.status >= 300 && response.status < 400)) {
      throw Object.assign(new Error('Status session requires sign-in'), { status: 401 });
    }
    if (response.status === 410 && pending && !retried) {
      const body = await response.json();
      url = statusUrl(body._links?.['rpt:status-snapshot']?.href, url);
      visited.clear();
      pending = undefined;
      retried = true;
      continue;
    }
    if (!response.ok) throw Object.assign(new Error('Status snapshot request failed'), { status: response.status });
    const page = await response.json();
    pending = admitPage(pending, page, selection, now());
    if (page.complete) return pending;
    url = statusUrl(page._links?.next?.href, url);
  }
}

function putRecord(records, path, value) {
  const [key, ...rest] = path;
  if (rest.length) return { ...records, [key]: putRecord(own(records, key), rest, value) };
  const next = { ...records };
  if (value === undefined) delete next[key];
  else Object.defineProperty(next, key, { value, enumerable: true, configurable: true, writable: true });
  return next;
}

function eventPath(owner, subject) {
  const { id, type } = subject;
  if (type === 'registration') {
    // Registration events omit their family. Resolve an existing account from the snapshot.
    const family = ['link_registrations', 'phone_patch'].find((name) =>
      own(owner?.[name]?.registrations, id) !== undefined);
    return family && [family, 'registrations', id];
  }
  const paths = {
    site: ['identity'], port: ['identity'], resources: ['resources'],
    radio: id === owner?.identity?.id ? ['radio'] : ['radio_signals', id],
    link: ['links', id], call: ['phone_patch', 'calls', id],
    phone_progress: ['phone_patch', 'progress', id],
    graph: ['graphs', id], equipment: ['equipment', id], playback: ['telemetry', id],
    diagnostics: ['diagnostics', 'summary'], scheduler: ['diagnostics', 'scheduled_events', id],
  };
  return own(paths, type);
}

function retain(records, keep) {
  return Object.fromEntries(Object.entries(records ?? {}).filter(([, record]) => keep(record)));
}

function sameMedia(graph, reading) {
  const description = graph.media_correlation;
  const measurement = reading.media_correlation;
  return description?.binding === measurement?.binding
    && description?.anchor?.epoch === measurement?.anchor?.epoch
    && description?.anchor?.source_generation === measurement?.anchor?.source_generation;
}

function matchesGraph(graph, reading) {
  return graph != null && graph.graph_generation === reading.graph_generation
    && graph.entity?.id === reading.entity?.id && graph.entity?.type === reading.entity?.type
    && graph.entity?.generation === reading.entity?.generation && sameMedia(graph, reading)
    && graph.stages?.some((stage) => stage.id === reading.stage_id && stage.signals?.includes(reading.signal));
}

export const meterKey = ({ chain_id, stage_id, signal }) => [chain_id, stage_id, signal].join(':');

function stateEvent(cut, frame, now) {
  const { scope, subject, operation, data, state_cursor: cursor } = frame;
  const monotonicMs = decimal(frame.monotonic_ms);
  const site = scope?.site === true;
  const portId = scope?.port_id;
  if (decimal(cursor) === null || decimal(cursor) <= decimal(cut.state_cursor) || monotonicMs === null
      || typeof subject?.id !== 'string' || typeof subject.type !== 'string'
      || (subject.generation != null && decimal(subject.generation) === null)
      || !['upsert', 'remove'].includes(operation) || !object(data)
      || (site ? portId !== undefined : typeof portId !== 'string')) {
    throw new Error('Invalid status event');
  }
  const root = site ? ['site'] : ['ports', portId];
  if (!(site ? cut.selection.site : includesPort(cut.selection, portId))) {
    throw new Error('Unselected status event');
  }
  let owner = root.reduce(own, cut.status);
  const path = eventPath(owner, subject);
  const remove = operation === 'remove';
  if (subject.type === 'registration' && owner && !path && !remove) {
    throw new Error('Status registration needs a fresh snapshot');
  }
  if (subject.type === 'port' && remove) {
    const activeGeneration = owner?.identity?.generation;
    if (activeGeneration == null || activeGeneration === subject.generation) owner = undefined;
  }
  else if (path && (owner || subject.type === 'port' || subject.type === 'site')) {
    const current = path.reduce(own, owner);
    const generation = current?.connection_generation ?? current?.graph_generation ?? current?.generation;
    if (generation == null || subject.generation == null
        || (remove ? String(generation) === subject.generation
          : decimal(subject.generation) >= decimal(String(generation)))) {
      // A disconnected entity or rebuilt graph cannot leave its previous meter lane behind.
      owner = putRecord(owner, path, remove ? undefined : data);
      if (subject.type === 'graph') {
        owner.meters = retain(owner.meters, (reading) =>
          reading.chain_id !== subject.id || (!remove && matchesGraph(data, reading)));
      }
      const entityEnded = (subject.type === 'link' && data.state !== 'connected')
        || (subject.type === 'call' && data.attached !== true);
      if (entityEnded) {
        const otherEntity = (row) => row.entity?.type !== subject.type || row.entity.id !== subject.id
          || (subject.generation != null && row.entity.generation !== subject.generation);
        owner.graphs = retain(owner.graphs, otherEntity);
        owner.meters = retain(owner.meters, otherEntity);
      }
    }
  }
  return {
    ...cut, ...recordTime(cut, monotonicMs, now),
    state_cursor: cursor, status: putRecord(cut.status, root, owner),
  };
}

function recordTime(cut, observed, now) {
  const elapsed = BigInt(Math.max(0, Math.floor(now - cut.clock.at)));
  return {
    monotonic_ms: observed > decimal(cut.monotonic_ms) ? String(observed) : cut.monotonic_ms,
    clock: observed > cut.clock.monotonicMs + elapsed ? { monotonicMs: observed, at: now } : cut.clock,
  };
}

function applyMeters(cut, readings, now) {
  if (!Array.isArray(readings)) throw new Error('Invalid status meters');
  const updates = new Map();
  let lastMeasured = decimal(cut.monotonic_ms);
  for (const reading of readings) {
    const port = own(cut.status.ports, reading?.port_id);
    const graph = own(port?.graphs, reading?.chain_id);
    const epoch = decimal(reading?.measurement_epoch);
    const measured = decimal(reading?.monotonic_ms);
    if (epoch === null || measured === null || !matchesGraph(graph, reading)) continue;
    const key = meterKey(reading);
    const meters = updates.get(reading.port_id);
    const previous = own(meters ?? port.meters, key);
    if (previous && (epoch < decimal(previous.measurement_epoch)
        || (epoch === decimal(previous.measurement_epoch) && measured <= decimal(previous.monotonic_ms)))) continue;
    if (meters) meters[key] = reading;
    else updates.set(reading.port_id, { ...port.meters, [key]: reading });
    if (measured > lastMeasured) lastMeasured = measured;
  }
  if (!updates.size) return cut;
  const ports = { ...cut.status.ports };
  for (const [portId, meters] of updates) ports[portId] = { ...ports[portId], meters };
  return { ...cut, ...recordTime(cut, lastMeasured, now), status: { ...cut.status, ports } };
}

/** One parser per connection, starting at seq 1 and delivering only committed state. */
export function statusStream(selection) {
  let pending;
  let cut;
  let boot;
  let seq = 0n;
  return (frame, now = performance.now()) => {
    if (typeof frame?.boot_id !== 'string' || (boot !== undefined && frame.boot_id !== boot)
        || decimal(frame.seq) !== seq + 1n || frame.type === 'resync_required') {
      throw new Error('Status connection needs a fresh snapshot');
    }
    boot = frame.boot_id;
    seq += 1n;
    if (frame.type === 'snapshot' && !cut && frame.data?.boot_id === boot) {
      pending = admitPage(pending, frame.data, selection, now);
      if (!pending.complete) return undefined;
      cut = pending;
      return { cut };
    }
    if (cut && frame.type === 'event') {
      cut = stateEvent(cut, frame, now);
      return { cut, event: frame };
    }
    if (cut && frame.type === 'meters') {
      const updated = applyMeters(cut, frame.data, now);
      if (updated === cut) return undefined;
      cut = updated;
      return { cut };
    }
    throw new Error('Unexpected status frame');
  };
}
