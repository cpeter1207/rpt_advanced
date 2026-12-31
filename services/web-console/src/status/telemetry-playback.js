import { decimal } from './wire.js';

const publicAudiences = new Set(['local', 'local_and_peers', 'peers']);

export function currentPlayback(activity, portId) {
  if (!portId || activity?.phase !== 'live' || activity.pausedAt != null) return undefined;
  const telemetry = activity.latestCut?.status?.ports?.[portId]?.telemetry ?? {};
  let current;
  let latest = -1n;
  for (const record of Object.values(telemetry)) {
    if (record?.phase !== 'playing' || !publicAudiences.has(record.audience)) continue;
    const sample = decimal(record.sample_position) ?? 0n;
    if (sample >= latest) {
      current = record;
      latest = sample;
    }
  }
  return current;
}
