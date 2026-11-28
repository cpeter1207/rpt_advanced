import { decimal, meterKey } from './wire.js';

function describeStage(port, graph, stage, signal) {
  const coordinate = { chain_id: graph.chain_id, stage_id: stage.id, signal, ...stage.measurement_ref };
  const reading = port.meters?.[meterKey(coordinate)];
  const sourceGraph = port.graphs[coordinate.chain_id] ?? graph;
  const generation = coordinate.graph_generation ?? sourceGraph.graph_generation;
  return {
    graph, stage, signal, sourceGraph,
    reading: reading?.graph_generation === generation ? reading : undefined,
    key: meterKey({ chain_id: graph.chain_id, stage_id: stage.id, signal }),
  };
}

/** Return stages (including unavailable taps) and current reading references for one port. */
export function meterStages(port) {
  return Object.values(port?.graphs ?? {}).flatMap(graph => (graph.stages ?? []).flatMap(stage =>
    (stage.signals?.length ? stage.signals : ['mono']).map(signal => describeStage(port, graph, stage, signal))));
}

/** Look up a named tap without enumerating unrelated peer graphs. */
export function meterReading(port, chain, stageId) {
  const graph = port?.graphs?.[chain];
  const stage = graph?.stages?.find(({ id }) => id === stageId);
  return stage && describeStage(port, graph, stage, 'mono').reading;
}

/** Convert the estimated service-clock age to a display value. */
export function readingAge(cut, reading, now) {
  if (!cut?.clock) return null;
  const at = decimal(reading?.monotonic_ms ?? cut.monotonic_ms);
  if (at === null) return null;
  const age = cut.clock.monotonicMs + BigInt(Math.max(0, Math.floor(now - cut.clock.at))) - at;
  return Math.max(0, Number(age));
}

/** Keep quality, signal state, and numeric level separate. */
export function meterQuality(reading, age, stale) {
  if (!reading) return 'unavailable';
  if (stale || reading.quality === 'stale' || (age !== null && age > reading.freshness_ms)) return 'stale';
  if (reading.quality === 'valid' && reading.signal_state === 'silence') return 'silence';
  return reading.quality ?? 'unavailable';
}

/** Physical provider observations describe one block and do not supply a held peak. */
export function physicalAudioReading(port, cut, channel, now, stale) {
  const audio = port?.radio?.physical_audio;
  if (!audio || !Object.hasOwn(audio, channel)) return;
  if (audio.quality !== 'valid') {
    const quality = ['stale', 'fault', 'warming'].includes(audio.quality) ? audio.quality : 'unavailable';
    return { quality, clip: quality };
  }
  const age = decimal(audio.monotonic_ms) === null ? null : readingAge(cut, audio, now);
  const sample = audio[channel];
  if (age === null || ![sample?.peak, sample?.rms].every(value => Number.isFinite(value) && value >= 0)) {
    return { quality: 'unavailable', clip: 'unavailable' };
  }
  const freshness = Number.isSafeInteger(audio.freshness_ms) && audio.freshness_ms > 0 ? audio.freshness_ms : 1500;
  if (stale || age > freshness) return { quality: 'stale', clip: 'stale' };
  const rails = channel === 'rx_input' || channel === 'rx_output' ? audio[channel + '_rail_samples'] : undefined;
  const clips = Number.isSafeInteger(rails) && rails >= 0 ? BigInt(rails) : decimal(rails);
  const db = value => value > 0 ? 20 * Math.log10(value) : undefined;
  return {
    quality: sample.peak === 0 && sample.rms === 0 ? 'silence' : 'valid',
    peak: db(sample.peak), rms: db(sample.rms),
    clip: clips === null ? 'unavailable' : clips > 0n ? 'clipping' : 'clear',
  };
}

/** Display only a delivered window, unless the feed must use labeled raw levels. */
export function playbackLevels(reading, timing) {
  if (timing.eligible) return { alignment: 'aligned', reading: timing.eligible.reading };
  return {
    alignment: timing.quality,
    reading: timing.quality === 'pending' ? undefined : reading,
  };
}
