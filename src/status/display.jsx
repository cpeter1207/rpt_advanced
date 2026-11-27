import React, { useEffect, useRef, useState } from 'react';
import { readingAge } from './levels.js';
import { decimal } from './wire.js';
import { containsUuid, isUuid } from '../display-names.js';

const COUNTERS = new Set([
  'available_bytes', 'current_bytes', 'limit_bytes', 'resident_bytes', 'total_bytes',
  'rx_bps', 'tx_bps',
]);

const identifierField = /(?:^|_)(?:id|uuid|key|revision|binding|name|callsign|node|number)$/;

/** Present public observations as localized text. */
export function useDisplay({ t, label, locale = 'en-US' }) {
  const number = new Intl.NumberFormat(locale, { maximumFractionDigits: 1 });
  const field = (key) => label?.({ key }) ?? key;
  const text = (key, value) => {
    if (value == null) return t('status-no-value');
    if (typeof value === 'boolean') return t(value ? 'status-yes' : 'status-no');
    if (typeof value === 'number') return key === 'percent'
      ? t('status-percent', { value: number.format(value) }) : number.format(value);
    const count = COUNTERS.has(key) ? decimal(value) : null;
    if (count !== null) return number.format(count);
    if (typeof value !== 'string' || isUuid(value.trim()) || identifierField.test(key) && containsUuid(value)) {
      return t('status-no-value');
    }
    return label?.({ key, value }) ?? value;
  };
  const formatAge = milliseconds => {
    const age = Math.round(milliseconds / 100) / 10;
    return t('status-age-value', { age, value: number.format(age) });
  };
  return { t, field, text, number, formatAge };
}

/** Refresh age independently of wire events without creating live-region text. */
export function useClock(interval = 1_000, pausedAt) {
  const [now, setNow] = useState(() => performance.now());
  useEffect(() => {
    if (pausedAt != null) return;
    const timer = setInterval(() => setNow(performance.now()), interval);
    return () => clearInterval(timer);
  }, [interval, pausedAt]);
  return pausedAt ?? now;
}

export function StatusTable({ caption, visibleCaption, entries, display }) {
  return <table className="status-table">
    <caption>{visibleCaption ? caption : <span className="status-table-caption">{caption}</span>}</caption>
    <thead><tr>
      <th scope="col">{display.t('status-observation')}</th>
      <th scope="col">{display.field('value')}</th>
    </tr></thead>
    <tbody>{entries.map(([name, value, key = name]) => <tr key={key}>
      <th scope="row">{name}</th><td>{value}</td>
    </tr>)}</tbody>
  </table>;
}

export function isStatusObservation(key) {
  return !containsUuid(key) && !key.split('_').includes('quality') && key !== 'window'
    && key !== 'window_ms' && !key.endsWith('_window_ms');
}

export function Fields({ record, fields, display, caption, visibleCaption = false }) {
  const keys = fields ?? Object.keys(record ?? {});
  const visible = keys.filter((key) => {
    const value = record?.[key];
    return isStatusObservation(key) && Object.hasOwn(record ?? {}, key)
      && (value === null || typeof value !== 'object');
  });
  if (!visible.length) return visibleCaption ? <strong>{caption}</strong> : null;
  const entries = visible.map((key) => [display.field(key), display.text(key, record[key]), key]);
  return <StatusTable caption={caption} visibleCaption={visibleCaption} entries={entries} display={display} />;
}

const events = {
  'link.connected': 'status-event-link-connected',
  'link.disconnected': 'status-event-link-disconnected',
  'phone_patch.call_attached': 'status-event-call-attached',
  'phone_patch.call_detached': 'status-event-call-detached',
  'telemetry.failed': 'status-event-telemetry-failed',
  'radio.rx.source_lost': 'status-event-receiver-fault',
};

export function Feed({ status, display, announce = false, showLiveMessage = true }) {
  const { t } = display;
  const { cut, phase, lastEvent, pausedAt, refresh, togglePause } = status;
  const paused = pausedAt != null;
  const [enabled, setEnabled] = useState(false);
  const [announcement, setAnnouncement] = useState('');
  const seen = useRef(null);
  const now = useClock(1_000, pausedAt);
  const age = readingAge(cut, cut, now);
  const eventId = Object.hasOwn(events, lastEvent?.kind) ? events[lastEvent.kind] : null;
  useEffect(() => {
    if (!lastEvent || seen.current === lastEvent) return;
    seen.current = lastEvent;
    if (!enabled || !eventId) return;
    // Key transitions and meter packets never populate this region.
    setAnnouncement(t(eventId));
  }, [enabled, eventId, lastEvent, t]);
  const [refreshing, setRefreshing] = useState(false);
  const [refreshAnnouncement, setRefreshAnnouncement] = useState('');
  useEffect(() => {
    if (!refreshing || phase === 'loading') return;
    setRefreshing(false);
    if (phase === 'snapshot' || phase === 'live') setRefreshAnnouncement(t('status-refreshed'));
  }, [phase, refreshing, t]);
  const feedback = t(`status-feed-${phase}`);
  const failure = ['stale', 'removed', 'unauthorized', 'denied'].includes(phase);
  const showAge = age != null && (paused || phase !== 'live');
  const showFeedback = (showLiveMessage || phase !== 'live') && (!paused || failure || phase === 'loading');
  return <div className="status-feed">
    {showFeedback && <p role={failure ? 'alert' : undefined}>{feedback}</p>}
    <div role="status">{paused ? t('status-feed-paused') : ''}</div>
    {showAge && <p>{display.formatAge(age)}</p>}
    {cut && <button type="button" onClick={togglePause}>
      {t(paused ? 'status-resume' : 'status-pause')}
    </button>}
    {phase !== 'unavailable' && <button type="button" onClick={() => {
      setRefreshing(true);
      setRefreshAnnouncement('');
      refresh();
    }}>{t('status-refresh')}</button>}
    <div role="status">{refreshAnnouncement}</div>
    {announce && <label>
      <input type="checkbox" checked={enabled} onChange={(event) => {
        setEnabled(event.target.checked);
        setAnnouncement('');
      }} />
      {t('status-announce-events')}
    </label>}
    <div role="status">{enabled ? announcement : ''}</div>
  </div>;
}
