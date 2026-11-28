import React from 'react';
import { Feed, Fields, isStatusObservation, useDisplay } from './display.jsx';
import { Meters } from './meters.jsx';
import { useRegistrationLabels } from './registrations.js';
import { entityName } from '../display-names.js';
import { describePort } from '../navigation.js';
export { useStatus } from './use-status.js';

const portStatus = (status, portId) => status.cut?.status?.ports?.[portId];
const statusFields = ['availability', 'desired_revision', 'active_revision', 'tx_inhibited'];
const peerFields = ['state', 'direction', 'mode', 'active', 'muted', 'transmit_keyed', 'permanent'];
const callFields = ['direction', 'phase', 'authenticated', 'attached', 'active', 'muted'];

function Equipment({ equipment, display, Heading = 'h3' }) {
  const rows = Object.entries(equipment ?? {});
  if (!rows.length) return null;
  return <section>
    <Heading>{display.t('status-equipment')}</Heading>
    <ul>{rows.map(([id, record]) => <li key={id}>
      <Fields caption={entityName(record, id) ?? display.t('status-unnamed-equipment')} visibleCaption
        headers={['status-column-indicator']} record={{ ...record, ...(Object.hasOwn(record, 'unsafe') ? { unsafe_condition: record.unsafe } : {}) }} fields={[
        'active', 'acknowledged', 'unsafe_condition', 'reset_ready', 'fault', 'requested_on',
        'requested_duty', 'value', 'smoothed', 'minimum', 'maximum',
      ]} display={display} />
    </li>)}</ul>
  </section>;
}

/** Site health and per-port summaries from the current complete status cut. */
export function Overview({ status, portId, portResources = [], ...localization }) {
  const display = useDisplay(localization);
  const { t } = display;
  const site = status.cut?.status?.site;
  const ports = Object.values(status.cut?.status?.ports ?? {});
  const portNames = new Map(portResources.map(describePort).map(({ id, name }) => [id, name]));
  return <div className="controller-status">
    <Feed key={portId} status={status} display={display} />
    {site?.identity && <section>
      <h2>{t('status-controller-health')}</h2>
      <Fields caption={t('status-controller-health')} headers={['status-column-indicator']}
        record={site.identity} fields={statusFields} display={display} />
      {site.identity.activation && <Fields caption={display.field('activation')} record={site.identity.activation} display={display} />}
      {site.identity.storage && <Fields caption={display.field('storage')} record={site.identity.storage} display={display} />}
      <Equipment equipment={site.equipment} display={display} />
    </section>}
    {ports.length > 0 && <section>
      <h2>{t('status-port-summaries')}</h2>
      <ul>{ports.map(({ identity, radio }) => identity && <li key={identity.id}>
        <Fields caption={portNames.get(identity.id) ?? entityName(identity) ?? t('console-unnamed-port')} visibleCaption
          headers={['status-column-indicator']} display={display} record={{
          ...(Object.hasOwn(identity, 'state') && { state: identity.state }),
          ...(radio && Object.hasOwn(radio, 'physical_ptt') && { physical_ptt: radio.physical_ptt }),
        }} />
      </li>)}</ul>
      <Equipment equipment={portStatus(status, portId)?.equipment} display={display} />
    </section>}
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
  const linkRegistrations = port?.link_registrations?.registrations ?? {};
  const phoneRegistrations = port?.phone_patch?.registrations ?? {};
  const registrationLabels = useRegistrationLabels(
    api, portResource, linkRegistrations, phoneRegistrations, revision, refreshedAt,
  );
  const registrations = Object.entries({ ...linkRegistrations, ...phoneRegistrations });
  return <section>
    <h2>{t(transport ? 'status-transport' : 'status-peer-call')}</h2>
    <h3>{t('status-peers')}</h3>
    {links.length ? <ul>{links.map(([id, row]) => {
      const name = entityName(row);
      const caption = name ? t('status-peer-name', { type: display.text('type', row.type), node: name })
        : t('status-unnamed-peer');
      return <li key={id}>
        <Fields caption={caption} visibleCaption headers={['status-column-peer']} record={row} fields={peerFields} display={display} />
        {transport && <MediaCounters caption={t('status-media-counters')} record={row.media} display={display} />}
      </li>;
    })}</ul> : <p>{t('status-no-peers')}</p>}
    <h3>{t('status-calls')}</h3>
    {calls.length ? <ul>{calls.map(([id, row]) => <li key={id}>
      <Fields caption={entityName(row) ?? t('status-unnamed-call')} visibleCaption
        headers={['status-column-call']} record={row} fields={callFields} display={display} />
    </li>)}</ul> : <p>{t('status-no-calls')}</p>}
    {registrations.length > 0 && <>
      <h3>{t('status-registrations')}</h3>
      <ul>{registrations.map(([id, row]) => {
        const match = registrationLabels?.get(id);
        const service = Object.hasOwn(phoneRegistrations, id) ? t('status-phone-patch-service')
          : match ? display.field(match.service) : t('status-link-registration');
        const name = match?.name;
        const caption = name ? t('status-registration-name', { service, name }) : service;
        return <li key={id}>
          <Fields caption={caption} visibleCaption headers={['status-column-registration']} record={row}
            fields={['state', 'registered', 'fresh', 'available']} display={display} />
        </li>;
      })}</ul>
    </>}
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
