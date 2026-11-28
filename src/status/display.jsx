import React, { useEffect, useState } from 'react';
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
    if (key === 'activation' || key === 'storage') return t('status-configuration-state', { state: value });
    return label?.({ key, value }) ?? value;
  };
  return { t, field, text, number };
}

/** Refresh the meter freshness clock independently of wire events. */
export function useClock(interval, pausedAt) {
  const [now, setNow] = useState(() => performance.now());
  useEffect(() => {
    if (pausedAt != null) return;
    const timer = setInterval(() => setNow(performance.now()), interval);
    return () => clearInterval(timer);
  }, [interval, pausedAt]);
  return pausedAt ?? now;
}

export function StatusTable({ caption, visibleCaption, entries, display, headers = ['status-column-detail'] }) {
  const [labelHeader, valueHeader] = headers;
  return <table className="status-table">
    <caption>{visibleCaption ? caption : <span className="status-table-caption">{caption}</span>}</caption>
    <thead><tr>
      <th scope="col">{display.t(labelHeader)}</th>
      <th scope="col">{valueHeader ? display.t(valueHeader) : display.field('value')}</th>
    </tr></thead>
    <tbody>{entries.map(([name, value, key = name]) => <tr key={key}>
      <th scope="row">{name}</th><td>{value}</td>
    </tr>)}</tbody>
  </table>;
}

export function isStatusObservation(key) {
  return !containsUuid(key) && !key.split('_').includes('quality') && key !== 'window'
    && key !== 'window_ms' && !key.endsWith('_window_ms') && key !== 'age' && key !== 'age_ms';
}

export function Fields({ record, fields, display, caption, visibleCaption = false, headers }) {
  const keys = fields ?? Object.keys(record ?? {});
  const visible = keys.filter((key) => {
    const value = record?.[key];
    return isStatusObservation(key) && Object.hasOwn(record ?? {}, key)
      && (value === null || typeof value !== 'object');
  });
  if (!visible.length) return visibleCaption ? <strong>{caption}</strong> : null;
  const entries = visible.map((key) => [display.field(key), display.text(key, record[key]), key]);
  return <StatusTable caption={caption} visibleCaption={visibleCaption} entries={entries} display={display}
    headers={headers} />;
}

const feedFailures = new Set(['stale', 'denied']);

export function StatusWarnings({ status: { latestCut, phase, telemetryFault }, t }) {
  const receiverFault = Object.values(latestCut?.status?.ports ?? {})
    .some(port => port.radio_signals?.source?.quality === 'fault');
  return <>
    {feedFailures.has(phase) && <p role="alert">{t(`status-feed-${phase}`)}</p>}
    {receiverFault && <p role="alert">{t('status-event-receiver-fault')}</p>}
    {telemetryFault && <p role="alert" key={JSON.stringify([telemetryFault.boot_id, telemetryFault.state_cursor])}>
      {t('status-event-telemetry-failed')}
    </p>}
  </>;
}

export function Feed({ status, display, showLive = true }) {
  const { t } = display;
  const { cut, phase, pausedAt, refresh, togglePause } = status;
  const paused = pausedAt != null;
  const [refreshing, setRefreshing] = useState(false);
  const [refreshAnnouncement, setRefreshAnnouncement] = useState('');
  useEffect(() => {
    if (!refreshing || phase === 'loading') return;
    setRefreshing(false);
    if (phase === 'snapshot' || phase === 'live') setRefreshAnnouncement(t('status-refreshed'));
  }, [phase, refreshing, t]);
  const feedback = t(`status-feed-${phase}`);
  const showFeedback = !feedFailures.has(phase) && (!paused || phase === 'loading')
    && (showLive || phase !== 'live');
  return <div className="status-feed">
    {cut && <button type="button" onClick={togglePause}>
      {t(paused ? 'status-resume' : 'status-pause')}
    </button>}
    {phase !== 'unavailable' && <button type="button" onClick={() => {
      setRefreshing(true);
      setRefreshAnnouncement('');
      refresh();
    }}>{t('status-refresh')}</button>}
    {showFeedback && <p>{feedback}</p>}
    {paused && <p>{t('status-feed-paused')}</p>}
    {refreshAnnouncement && <p>{refreshAnnouncement}</p>}
  </div>;
}
