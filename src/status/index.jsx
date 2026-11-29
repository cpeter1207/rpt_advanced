import React from 'react';
import { Feed, Fields, isStatusObservation, useDisplay } from './display.jsx';
import { Meters } from './meters.jsx';
import { SiteOverview, SiteResources } from './site-overview.jsx';
import { useRegistrationLabels } from './registrations.js';
import { entityName } from '../display-names.js';
export { useStatus } from './use-status.js';

const portStatus = (status, portId) => status.cut?.status?.ports?.[portId];
const peerFields = ['state', 'direction', 'mode', 'active', 'muted', 'transmit_keyed', 'permanent'];
const callFields = ['direction', 'phase', 'authenticated', 'attached', 'active', 'muted'];

function Equipment({ equipment, display, Heading = 'h3' }) {
  const rows = Object.entries(equipment ?? {});
  const group = record => Object.hasOwn(record, 'value') ? 'inputs'
    : Object.hasOwn(record, 'requested_on') || Object.hasOwn(record, 'requested_duty') ? 'outputs'
      : 'alarms';
  if (!rows.length) return null;
  const Group = Heading === 'h2' ? 'h3' : 'h4';
  return <section>
    <Heading>{display.t('status-equipment')}</Heading>
    {['inputs', 'outputs', 'alarms'].map(kind => {
      const items = rows.filter(([, record]) => group(record) === kind);
      return items.length > 0 && <section key={kind}>
        <Group>{display.t('status-equipment-' + kind)}</Group>
        <ul>{items.map(([id, record]) => <li key={id}>
          <Fields caption={entityName(record, id) ?? display.t('status-unnamed-equipment')} visibleCaption
            headers={['status-column-indicator']} record={{ ...record, ...(Object.hasOwn(record, 'unsafe') ? { unsafe_condition: record.unsafe } : {}) }} fields={[
              'active', 'acknowledged', 'unsafe_condition', 'reset_ready', 'fault', 'requested_on',
              'requested_duty', 'value', 'smoothed', 'minimum', 'maximum',
            ]} display={display} />
        </li>)}</ul>
      </section>;
    })}
  </section>;
}

export function Overview({ portId, ...props }) {
  return portId ? <PortOverview portId={portId} {...props} /> : <SiteOverview {...props} />;
}

function PortOverview({ status, ...localization }) {
  const display = useDisplay(localization);
  return <div className="controller-status">
    <Feed status={status} display={display} showLive={false} />
    <SiteResources resources={status.cut?.status?.site?.resources} display={display} locale={localization.locale}
      stale={status.stale || (status.pausedAt == null && status.phase === 'loading')} />
  </div>;
}

/** Detailed receiver, transmitter and public telemetry observations. */
function RadioObservations({ port, display }) {
  const { t } = display;
  const radio = port?.radio;
  const signals = port?.radio_signals;
  const receive = radio?.receiver_signaling;
  const source = signals?.source;
  const admission = signals?.admission;
  const requested = signals?.transmit;
  const physical = signals?.physical_transmit;
  const policy = signals?.transmit_policy ?? radio?.transmit_policy;
  function signalValue(record, field, fallback, quality = record?.quality) {
    const value = record?.[field];
    if (value === undefined) return fallback;
    return quality === 'stale' && value !== null
      ? t('status-last-observed-value', { value: display.text(field, value) }) : value;
  }
  const telemetry = Object.entries(port?.telemetry ?? {});
  return <>
    <section>
      <h2>{t('status-radio-observations')}</h2>
      <h3>{t('status-receive')}</h3>
      <Fields caption={t('status-receive')} headers={['status-column-signal', 'status-column-reading']}
        record={{
        carrier_detected: signalValue(receive, 'carrier_detected', signalValue(source, 'physical_cos')),
        raw_keyed: signalValue(source, 'raw_keyed'),
        qualified_carrier: signalValue(admission, 'qualified',
          signalValue(receive, 'qualified', signalValue(source, 'qualified_carrier'))),
        subaudible_detected: receive?.subaudible_detected,
        ctcss_decode_index: receive?.ctcss_decode_index,
        dcs_valid: receive?.dcs_valid,
        speech: signalValue(source?.vad, 'speech', source?.vad === null ? null : undefined, source?.quality),
      }} display={display} />
      <h3>{t('status-transmit')}</h3>
      <Fields caption={t('status-transmit')} headers={['status-column-signal', 'status-column-reading']}
        record={{
        transmit_key_requested: signalValue(requested, 'transmit_key_requested', radio?.transmit_key_requested),
        physical_ptt: signalValue(physical, 'physical_ptt', radio?.physical_ptt),
        rendered_ptt: signalValue(physical, 'rendered_ptt', radio?.feedback?.rendered_ptt),
        serviced_ptt: signalValue(physical, 'serviced_ptt', radio?.feedback?.serviced_ptt),
      }} display={display} />
      <Fields caption={display.field('transmit_policy')} headers={['status-column-condition', 'status-column-state']}
        record={{
        inhibited: signalValue(policy, 'inhibited'),
        timed_out: signalValue(policy, 'timed_out'),
        traffic_holding: signalValue(policy, 'traffic_holding'),
      }} display={display} />
      <Fields caption={t('status-frequency-mode')} headers={['status-column-parameter']} record={radio}
        fields={['frequency_mhz', 'rx_frequency_mhz', 'tx_frequency_mhz', 'mode']} display={display} />
    </section>
    {telemetry.length > 0 && <section>
      <h2>{t('status-public-telemetry')}</h2>
      <ul>{telemetry.map(([id, record]) => {
        const name = entityName(record, id);
        return <li key={id}>
          <Fields caption={name ? t('status-telemetry-instance', { name }) : t('status-unnamed-telemetry')}
            headers={['status-column-telemetry']} record={record}
            fields={['category', 'audience', 'phase', 'reason']} display={display} />
        </li>;
      })}</ul>
    </section>}
  </>;
}

function Connections({ port, display, transport, api, portResource, revision, refreshedAt }) {
  const { t } = display;
  const links = Object.entries(port?.links ?? {});
  const calls = Object.entries(port?.phone_patch?.calls ?? {});
  const registrations = { ...port?.link_registrations?.registrations, ...port?.phone_patch?.registrations };
  const accounts = useRegistrationLabels(api, portResource, revision, refreshedAt);
  const linkDisplay = {
    ...display,
    field: key => key === 'mode' ? t('status-link-mode') : key === 'transmit_keyed'
      ? t('status-link-transmitting') : display.field(key),
    text: (key, value) => key === 'mode' && ['listen', 'monitor', 'receive_only'].includes(value)
      ? 'RCV' : key === 'mode' && value === 'transceive' ? 'XCV' : display.text(key, value),
  };
  const registrationDisplay = {
    ...display,
    field: key => key === 'state' ? t('status-registration-reason') : display.field(key),
    text: (key, value) => key === 'registered' ? t(value === true ? 'status-registered'
      : value === false ? 'status-not-registered' : 'status-no-value') : display.text(key, value),
  };
  const types = [['allstarlink', 'rpt:allstarlink'], ['echolink', 'rpt:echolink'], ['webrtc', 'status-webrtc']];
  const knownTypes = new Set(types.map(([type]) => type));
  if (links.some(([, row]) => !knownTypes.has(row.type))) types.push(['other', 'status-other-links']);
  return <section>
    <h2>{t(transport ? 'status-transport' : 'status-peer-call')}</h2>
    {accounts.length > 0 && <section>
      <h3>{t('status-registrations')}</h3>
      <ul>{accounts.map(({ id, service, name }) => {
        const title = display.field('rpt:' + service);
        const caption = name ? t('status-registration-name', { service: title, name }) : title;
        const row = registrations[id] ?? { registered: null, state: 'unavailable' };
        return <li key={id}>
          <Fields caption={caption} visibleCaption headers={['status-column-registration']} record={row}
            fields={row.registered === true ? ['registered'] : ['registered', 'state']} display={registrationDisplay} />
        </li>;
      })}</ul>
    </section>}
    <h3>{t('status-peers')}</h3>
    {!links.length && <p>{t('status-no-peers')}</p>}
    {types.map(([type, label]) => {
      const group = links.filter(([, row]) => type === 'other' ? !knownTypes.has(row.type) : row.type === type);
      return group.length > 0 && <section key={type}>
        <h4>{label.startsWith('rpt:') ? display.field(label) : t(label)}</h4>
        <ul>{group.map(([id, row]) => <li key={id}>
          <Fields caption={entityName(row) ?? t('status-unnamed-peer')} visibleCaption
            headers={['status-column-peer']} record={row} fields={peerFields} display={linkDisplay} />
          {transport && <MediaCounters caption={t('status-media-counters')} record={row.media} display={display} />}
        </li>)}</ul>
      </section>;
    })}
    <h3>{t('status-calls')}</h3>
    {calls.length ? <ul>{calls.map(([id, row]) => <li key={id}>
      <Fields caption={entityName(row) ?? t('status-unnamed-call')} visibleCaption
        headers={['status-column-call']} record={row} fields={callFields} display={display} />
    </li>)}</ul> : <p>{t('status-no-calls')}</p>}
  </section>;
}

function MediaCounters({ record, display, caption }) {
  if (record == null || typeof record !== 'object') return null;
  return <>
    <Fields caption={caption} headers={['status-column-metric']} record={record} display={display} />
    {Object.entries(record).filter(([key, row]) =>
      isStatusObservation(key) && row != null && typeof row === 'object').map(([key, row]) => (
      <details key={key}>
        <summary>{display.field(key)}</summary>
        {Array.isArray(row) ? row.map((sample, index) => <Fields key={index}
          caption={display.t('status-media-sample', { name: display.field(key), index: index + 1 })}
          headers={['status-column-metric']} record={sample} display={display} />)
          : <MediaCounters caption={display.field(key)} record={row} display={display} />}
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
    <Fields caption={field('cpu')} headers={['status-column-metric']}
      record={resources.cpu} fields={['online_count']} display={display} />
    {['host', 'process'].map((key) => resources.cpu?.[key] && <React.Fragment key={key}>
      <h4>{field(key)}</h4>
      <Fields caption={t('status-resource-group', { resource: field('cpu'), group: field(key) })}
        headers={['status-column-metric']} record={resources.cpu[key]} fields={['percent']} display={display} />
    </React.Fragment>)}
    <h3>{field('memory')}</h3>
    {['host', 'process', 'service'].map((key) => resources.memory?.[key] && <React.Fragment key={key}>
      <h4>{field(key)}</h4>
      <Fields caption={t('status-resource-group', { resource: field('memory'), group: field(key) })}
        headers={['status-column-metric']} record={resources.memory[key]} fields={[
        'available_bytes', 'total_bytes', 'resident_bytes', 'current_bytes', 'limit_bytes',
      ]} display={display} />
    </React.Fragment>)}
    <h3>{field('network')}</h3>
    {Object.entries(resources.network?.interfaces ?? {}).map(([id, row]) => {
      const name = entityName(row, id) ?? t('status-unnamed-interface');
      return <React.Fragment key={id}>
        <h4>{name}</h4>
        <Fields caption={t('status-interface', { name })} headers={['status-column-direction', 'status-column-rate']}
          record={row} fields={['rx_bps', 'tx_bps']} display={display} />
      </React.Fragment>;
    })}
  </section>;
}

/** Diagnostics and the independent connection and call observations. */
export function Diagnostics({ status, portId, mode, api, portResource, media, ...localization }) {
  const display = useDisplay(localization);
  const port = portStatus(status, portId);
  const site = status.cut?.status?.site;
  const registrationContext = { api, portResource, revision: status.cut?.active_revision, refreshedAt: status.refreshedAt };
  if (mode === 'connections') return <div className="controller-status">
    <Feed key={portId} status={status} display={display} />
    {portId && status.cut && <Connections port={port} display={display} {...registrationContext} />}
  </div>;
  return <div className="controller-status">
    <Feed key={portId} status={status} display={display} />
    <Resources resources={site?.resources} display={display} />
    <Equipment equipment={portId ? port?.equipment : site?.equipment} display={display} Heading="h2" />
    {portId && <>
      {status.cut && <Connections port={port} display={display} transport {...registrationContext} />}
      <RadioObservations port={port} display={display} />
      <Meters key={portId} cut={status.cut} stale={status.stale} pausedAt={status.pausedAt} portId={portId} display={display} media={media} />
    </>}
  </div>;
}
