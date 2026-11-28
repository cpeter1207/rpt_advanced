import React, { useEffect, useId, useState } from 'react';
import { meterQuality, meterStages, playbackLevels, readingAge } from './levels.js';
import { StatusTable, useClock } from './display.jsx';
import { publicName } from '../display-names.js';

const levelKeys = ['peak_dbfs', 'peak_hold_dbfs', 'rms_dbfs', 'lufs', 'true_peak_dbtp', 'integrated_lufs'];
const stageNames = new Set([
  'device_input', 'radio_receive_dsp', 'detector_input', 'provider_output', 'local_gate',
  'local_ring_output', 'station_input', 'voice', 'telemetry_input', 'telemetry', 'incoming_text',
  'regeneration', 'programme', 'radio_transmit_dsp', 'signaling', 'device_output', 'decoded',
  'jitter_resample', 'provider_dsp_output', 'native_ring_output', 'provider_dsp_pcm_output',
  'station_mix_input', 'mix_minus', 'opus_encoder_input', 'rtp_transport',
]);

function formatLevel(key, reading, display) {
  const value = reading?.[key];
  if (value == null && reading?.signal_state === 'silence' && reading.quality === 'valid') {
    return display.t('status-silence');
  }
  return display.text(key, value);
}

function stageName({ graph, stage, signal }, { t }) {
  const id = stageNames.has(stage.id) ? t(`status-stage-${stage.id.replaceAll('_', '-')}`) :
    publicName(stage.name, stage.id) ?? t('status-stage');
  const chain = ['local_rx', 'local_tx'].includes(graph.chain_id)
    ? t(`status-chain-${graph.chain_id.replaceAll('_', '-')}`) : publicName(graph.name, graph.chain_id) ?? t('status-unnamed-path');
  const channel = publicName(signal);
  return !channel || channel === 'mono' ? t('status-stage-name', { chain, stage: id })
    : t('status-stage-channel-name', { chain, stage: id, signal: channel });
}

/** Inspect a current or frozen meter without announcing incoming samples. */
export function Meters({ cut, portId, stale, pausedAt, display, media }) {
  const { t, field, text, number } = display;
  const selectId = useId();
  const meterId = useId();
  const [picked, setPicked] = useState('');
  const [frozen, setFrozen] = useState(null);
  const [announcement, setAnnouncement] = useState(null);
  const [timed, setTimed] = useState(null);
  const timeline = media?.timeline;
  const now = useClock(timeline && !frozen ? 50 : 250, pausedAt);
  const hasCut = cut != null;
  // A frozen readout is only valid while the current scope still has a cut.
  const view = hasCut ? frozen?.cut ?? cut : null;
  useEffect(() => {
    if (hasCut) return;
    setFrozen(null);
    setAnnouncement(null);
  }, [hasCut]);
  const stages = meterStages(view?.status?.ports?.[portId]);
  const chosen = stages.find(({ key }) => picked === key)
    ?? stages.find(({ reading }) => reading) ?? stages[0];
  const raw = chosen?.reading;
  const graph = chosen?.sourceGraph;
  const correlated = graph?.media_correlation != null;
  useEffect(() => {
    if (!timeline || frozen || pausedAt != null) return;
    const result = timeline.meter(raw, graph, now);
    if (!raw || !correlated) {
      setTimed(null);
      return;
    }
    setTimed((previous) => previous?.raw === raw && previous.graph === graph
      && previous.timeline === timeline && previous.result.quality === result.quality
      && previous.result.eligible?.reading === result.eligible?.reading
      ? previous : { raw, graph, timeline, result });
  }, [timeline, raw, graph, now, correlated, frozen, pausedAt]);

  const timing = timed?.raw === raw && timed?.graph === graph
    && (pausedAt != null || timed?.timeline === timeline) ? timed?.result : undefined;
  const levels = frozen?.levels ?? (correlated
    ? playbackLevels(raw, timing ?? { quality: pausedAt == null && timeline && raw ? 'pending' : 'unaligned' })
    : { reading: raw });
  const { reading, alignment } = levels;
  const age = frozen?.age ?? readingAge(view, reading, now);
  const quality = frozen?.quality ?? meterQuality(reading, age, stale);
  const entries = levelKeys.filter((key, index) => index < 4 || Object.hasOwn(reading ?? {}, key))
    .map((key) => [field(key), formatLevel(key, reading, display)]);
  if (reading && age !== null) entries.push([t('status-age'), display.formatAge(age)]);
  if (reading?.signal_state && quality !== 'silence') {
    entries.push([field('signal_state'), text('signal_state', reading.signal_state)]);
  }
  if (correlated) entries.push([t('status-alignment'), t(`status-alignment-${alignment}`)]);

  const notice = ['stale', 'warming', 'fault'].includes(quality) ? t('status-meter-' + quality) : null;

  function readCurrentLevels() {
    const numberOfReads = (announcement?.numberOfReads ?? 0) + 1;
    const values = entries.map(([name, value]) => t('status-level-entry', { name, value }));
    if (notice) values.push(notice);
    setAnnouncement({
      numberOfReads, text: t('status-readout', {
        stage: stageName(chosen, display), values: values.join(' '), number: number.format(numberOfReads),
      }),
    });
  }

  const peak = reading?.peak_dbfs;
  const displayedPeak = typeof peak === 'number' || quality === 'silence';
  return <section className="status-meters">
    <h2>{t('status-meters')}</h2>
    {chosen ? <>
      <label htmlFor={selectId}>{t('status-stage')}</label>
      <select id={selectId} value={chosen.key} disabled={Boolean(frozen)} onChange={(event) => setPicked(event.target.value)}>
        {stages.map((stage) => <option key={stage.key} value={stage.key}>{stageName(stage, display)}</option>)}
      </select>
      {displayedPeak && <div>
        <label htmlFor={meterId}>{field('peak_dbfs')}</label>
        <meter id={meterId} min={-60} max={0} value={Math.min(0, Math.max(-60, peak ?? -60))}
          aria-valuetext={formatLevel('peak_dbfs', reading, display)} />
      </div>}
      <StatusTable caption={t('status-meter-readings')} entries={entries} display={display} />
      {notice && <p role={quality === 'fault' ? 'alert' : undefined}>{notice}</p>}
      <button type="button" aria-pressed={Boolean(frozen)} onClick={() => {
        setFrozen(frozen ? null : { cut, levels, age, quality });
      }}>{t('status-freeze-meters')}</button>
      <button type="button" onClick={readCurrentLevels}>{t('status-read-levels')}</button>
    </> : <p>{t('status-no-stages')}</p>}
    <div role="status">{hasCut ? announcement?.text : null}</div>
  </section>;
}
