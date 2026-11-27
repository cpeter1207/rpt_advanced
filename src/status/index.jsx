import React from 'react';
import { Feed, Fields, useDisplay } from './display.jsx';
import { Meters } from './meters.jsx';
export { useStatus } from './use-status.js';

const portStatus = (status, portId) => status.cut?.status?.ports?.[portId];
const statusFields = ['availability', 'desired_revision', 'active_revision', 'tx_inhibited'];
const peerFields = ['state', 'direction', 'mode', 'active', 'muted', 'transmit_keyed', 'permanent', 'quality'];
const callFields = ['direction', 'phase', 'authenticated', 'attached', 'active', 'muted'];

function Equipment({ equipment, display, Heading = 'h3' }) {
  const rows = Object.entries(equipment ?? {});
  if (!rows.length) return null;
  return <section>
    <Heading>{display.t('status-equipment')}</Heading>
    <ul>{rows.map(([id, record]) => <li key={id}>
      <strong>{record.name ?? id}</strong>
      <Fields record={{ ...record, ...(Object.hasOwn(record, 'unsafe') ? { unsafe_condition: record.unsafe } : {}) }} fields={[
        'active', 'acknowledged', 'unsafe_condition', 'reset_ready', 'fault', 'requested_on',
        'requested_duty', 'value', 'smoothed', 'minimum', 'maximum', 'quality',
      ]} display={display} />
    </li>)}</ul>
  </section>;
}

/** Site health and per-port summaries from the current complete status cut. */
export function Overview({ status, portId, ...localization }) {
  const display = useDisplay(localization);
  const { t } = display;
  const site = status.cut?.status?.site;
  const ports = Object.values(status.cut?.status?.ports ?? {});
  return <div className="controller-status">
    <Feed status={status} display={display} />
    {site?.identity && <section>
      <h2>{t('status-controller-health')}</h2>
      <Fields record={site.identity} fields={statusFields} display={display} />
      {site.identity.activation && <Fields record={site.identity.activation} display={display} />}
      {site.identity.storage && <Fields record={site.identity.storage} display={display} />}
      <Equipment equipment={site.equipment} display={display} />
    </section>}
    {ports.length > 0 && <section>
      <h2>{t('status-port-summaries')}</h2>
      <ul>{ports.map(({ identity, radio }) => identity && <li key={identity.id}>
        <strong>{identity.key ?? identity.id}</strong>
        <Fields record={identity} fields={['state']} display={display} />
        <Fields record={radio} fields={['physical_ptt', 'quality']} display={display} />
      </li>)}</ul>
      <Equipment equipment={portStatus(status, portId)?.equipment} display={display} />
    </section>}
  </div>;
}

/** Current receiver, transmitter, public telemetry and signal levels for a port. */
export function RadioStatus({ status, portId, media, ...localization }) {
  const display = useDisplay(localization);
  const { t } = display;
  const port = portStatus(status, portId);
  const radio = port?.radio;
  const signals = port?.radio_signals;
  const receive = radio?.receiver_signaling;
  const source = signals?.source;
  const admission = signals?.admission;
  const requested = signals?.transmit;
  const physical = signals?.physical_transmit;
  const policy = signals?.transmit_policy ?? radio?.transmit_policy;
  const telemetry = Object.entries(port?.telemetry ?? {});
  return <div className="controller-status">
    <Feed status={status} display={display} announce />
    {portId && <>
      <section>
        <h2>{t('status-radio-observations')}</h2>
        <h3>{t('status-receive')}</h3>
        <Fields record={{
          carrier_detected: receive?.carrier_detected ?? source?.physical_cos,
          raw_keyed: source?.raw_keyed,
          qualified_carrier: admission?.qualified ?? receive?.qualified ?? source?.qualified_carrier,
          subaudible_detected: receive?.subaudible_detected,
          ctcss_decode_index: receive?.ctcss_decode_index,
          dcs_valid: receive?.dcs_valid,
          speech: source?.vad?.speech,
          quality: source?.quality ?? receive?.quality ?? radio?.quality,
        }} display={display} />
        <h3>{t('status-transmit')}</h3>
        <Fields record={{
          transmit_key_requested: requested ? requested.transmit_key_requested : radio?.transmit_key_requested,
          physical_ptt: physical ? physical.physical_ptt : radio?.physical_ptt,
          rendered_ptt: physical ? physical.rendered_ptt : radio?.feedback?.rendered_ptt,
          serviced_ptt: physical ? physical.serviced_ptt : radio?.feedback?.serviced_ptt,
          quality: physical?.quality ?? radio?.feedback?.quality,
        }} display={display} />
        <Fields record={policy} fields={['inhibited', 'timed_out', 'traffic_holding', 'quality']} display={display} />
        <Fields record={radio} fields={['frequency_mhz', 'rx_frequency_mhz', 'tx_frequency_mhz', 'mode']} display={display} />
      </section>
      {telemetry.length > 0 && <section>
        <h2>{t('status-public-telemetry')}</h2>
        <ul>{telemetry.map(([id, record]) => <li key={id}>
          <Fields record={record} fields={['category', 'audience', 'phase', 'quality', 'reason']} display={display} />
        </li>)}</ul>
      </section>}
      <Meters key={portId} cut={status.cut} stale={status.stale} pausedAt={status.pausedAt} portId={portId} display={display} media={media} />
    </>}
  </div>;
}

function Connections({ port, display, transport }) {
  const { t } = display;
  const links = Object.entries(port?.links ?? {});
  const calls = Object.entries(port?.phone_patch?.calls ?? {});
  const registrations = {
    ...port?.link_registrations?.registrations, ...port?.phone_patch?.registrations,
  };
  return <section>
    <h2>{t(transport ? 'status-transport' : 'status-peer-call')}</h2>
    <h3>{t('status-peers')}</h3>
    {links.length ? <ul>{links.map(([id, row]) => <li key={id}>
      <strong>{row.node ? t('status-peer-name', { type: display.text('type', row.type), node: row.node }) : id}</strong>
      <Fields record={row} fields={peerFields} display={display} />
      {transport && <MediaCounters record={row.media} display={display} />}
    </li>)}</ul> : <p>{t('status-no-peers')}</p>}
    <h3>{t('status-calls')}</h3>
    {calls.length ? <ul>{calls.map(([id, row]) => <li key={id}>
      <strong>{row.call_id ?? id}</strong>
      <Fields record={row} fields={callFields} display={display} />
    </li>)}</ul> : <p>{t('status-no-calls')}</p>}
    {Object.keys(registrations).length > 0 && <>
      <h3>{t('status-registrations')}</h3>
      <ul>{Object.entries(registrations).map(([id, row]) => <li key={id}>
        <strong>{id}</strong>
        <Fields record={row} fields={['state', 'registered', 'fresh', 'available']} display={display} />
      </li>)}</ul>
    </>}
  </section>;
}

function MediaCounters({ record, display }) {
  if (record == null || typeof record !== 'object') return null;
  return <>
    <Fields record={record} display={display} />
    {Object.entries(record).filter(([, row]) => row != null && typeof row === 'object').map(([key, row]) => (
      <details key={key}>
        <summary>{display.field(key)}</summary>
        {Array.isArray(row) ? row.map((sample, index) => <Fields key={index} record={sample} display={display} />)
          : <MediaCounters record={row} display={display} />}
      </details>
    ))}
  </>;
}

function Resources({ resources, display }) {
  const { t, field } = display;
  if (!resources) return null;
  return <section>
    <h2>{t('status-system-resources')}</h2>
    <h3>{field('cpu')}</h3>
    <Fields record={resources.cpu} fields={['online_count']} display={display} />
    {['host', 'process'].map((key) => resources.cpu?.[key] && <React.Fragment key={key}>
      <h4>{field(key)}</h4>
      <Fields record={resources.cpu[key]} fields={['percent', 'window_ms', 'quality']} display={display} />
    </React.Fragment>)}
    <h3>{field('memory')}</h3>
    {['host', 'process', 'service'].map((key) => resources.memory?.[key] && <React.Fragment key={key}>
      <h4>{field(key)}</h4>
      <Fields record={resources.memory[key]} fields={[
        'available_bytes', 'total_bytes', 'resident_bytes', 'current_bytes', 'limit_bytes', 'quality', 'limit_quality',
      ]} display={display} />
    </React.Fragment>)}
    <h3>{field('network')}</h3>
    <Fields record={resources.network} fields={['quality']} display={display} />
    {Object.entries(resources.network?.interfaces ?? {}).map(([name, row]) => <React.Fragment key={name}>
      <h4>{name}</h4>
      <Fields record={row} fields={['rx_bps', 'tx_bps', 'window_ms', 'quality']} display={display} />
    </React.Fragment>)}
  </section>;
}

/** Diagnostics and the independent connection and call observations. */
export function Diagnostics({ status, portId, mode, ...localization }) {
  const display = useDisplay(localization);
  const port = portStatus(status, portId);
  const site = status.cut?.status?.site;
  if (mode === 'connections') return <div className="controller-status">
    <Feed status={status} display={display} announce />
    {portId && status.cut && <Connections port={port} display={display} />}
  </div>;
  return <div className="controller-status">
    <Feed status={status} display={display} announce />
    <Resources resources={site?.resources} display={display} />
    <Equipment equipment={portId ? port?.equipment : site?.equipment} display={display} Heading="h2" />
    {portId && <>
      {status.cut && <Connections port={port} display={display} transport />}
      <Meters key={portId} cut={status.cut} stale={status.stale} pausedAt={status.pausedAt} portId={portId} display={display} />
    </>}
  </div>;
}
