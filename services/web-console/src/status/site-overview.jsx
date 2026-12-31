import { useId, useLayoutEffect, useRef, useState } from 'react';
import { entityName } from '../display-names.js';
import { PortFrontPanel } from '../front-panel/index.jsx';
import { describePort } from '../navigation.js';
import { PortActionsMenu } from '../section-navigation.jsx';
import { ControlIcon } from '../icons.jsx';
import { Feed, StatusTable, useClock, useDisplay } from './display.jsx';
import { decimal } from './wire.js';

function memoryPercent(memory) {
  const total = decimal(memory?.total_bytes);
  const available = decimal(memory?.available_bytes);
  if (memory?.quality !== 'valid' || !total || available == null || available > total) return null;
  return Number(total - available) / Number(total) * 100;
}

function bandwidth(value, format, t) {
  const bits = decimal(value);
  if (bits == null) return t('status-no-value');
  if (bits >= 1_000_000_000n) return t('status-bandwidth-gbps', { value: format.format(Number(bits) / 1e9) });
  if (bits >= 1_000_000n) return t('status-bandwidth-mbps', { value: format.format(Number(bits) / 1e6) });
  return t('status-bandwidth-kbps', { value: format.format(Number(bits) / 1e3) });
}

export function SiteResources({ resources, display, locale, stale }) {
  const { t, text } = display;
  const cpu = resources?.cpu?.host;
  const percent = cpu?.percent;
  const hostCpu = cpu?.quality === 'valid' && Number.isFinite(percent) && percent >= 0 && percent <= 100
    ? percent : null;
  const entries = [
    [t('status-site-cpu-usage'), text('percent', hostCpu)],
    [t('status-site-memory-usage'), text('percent', memoryPercent(resources?.memory?.host))],
  ];
  const format = new Intl.NumberFormat(locale, { maximumFractionDigits: 2 });
  const interfaces = Object.entries(resources?.network?.interfaces ?? {});
  for (const [id, reading] of interfaces) {
    const name = entityName(reading, id) ?? t('status-unnamed-interface');
    const valid = reading?.quality === 'valid';
    entries.push(
      [t('status-site-network-rx', { name }), bandwidth(valid ? reading.rx_bps : null, format, t), 'rx-' + id],
      [t('status-site-network-tx', { name }), bandwidth(valid ? reading.tx_bps : null, format, t), 'tx-' + id],
    );
  }
  if (!interfaces.length) entries.push([t('status-site-bandwidth'), t('status-no-value')]);
  const caption = t('status-site-resources');
  const readings = stale ? entries.map(([name, value, key]) => [
    name, value === t('status-no-value') ? value : t('status-last-observed-value', { value }), key,
  ]) : entries;
  const element = useRef(null);
  const [wide, setWide] = useState(false);
  const minimum = Math.max(560, readings.length * 120);
  useLayoutEffect(() => {
    const section = element.current;
    const measure = width => setWide(width >= minimum);
    measure(section.clientWidth);
    const size = new ResizeObserver(([reading]) => measure(reading.contentRect.width));
    size.observe(section);
    return () => size.disconnect();
  }, [minimum]);

  return <section ref={element}>
    <h2><ControlIcon name="resources" />{caption}</h2>
    {wide ? <table className="status-table site-resource-columns">
      <caption><span className="status-table-caption">{caption}</span></caption>
      <thead><tr>{readings.map(([name, , key = name]) => <th scope="col" key={key}>{name}</th>)}</tr></thead>
      <tbody><tr>{readings.map(([name, value, key = name]) => <td key={key}>{value}</td>)}</tr></tbody>
    </table> : <StatusTable caption={caption} headers={['status-column-metric', 'status-column-reading']}
      entries={readings} display={display} />}
  </section>;
}

function SitePortCard({ resource, radioPortId, onPortAction, multiport, canManagePorts, cut, now, stale, locale, t }) {
  const { id, name: configuredName } = describePort(resource);
  const name = configuredName ?? t('console-unnamed-port');
  const [expanded, setExpanded] = useState(false);
  const panelId = useId();
  const connected = radioPortId === id;
  const open = !multiport || connected || expanded;

  return <div className="site-port-card" role="group" aria-label={name} data-port-id={id}
    data-expanded={open || undefined} data-connected={connected || undefined}>
    {multiport && <button type="button" className="site-port-toggle" aria-expanded={open} aria-controls={panelId}
      disabled={connected} onClick={() => setExpanded(value => !value)}>
      <span className="site-port-name">{name}</span>
    </button>}
    <div className="site-port-panel" id={panelId} hidden={!open}>
      {open && <PortFrontPanel portId={id} {...{ name, cut, now, stale, locale, t }} />}
    </div>
    <PortActionsMenu t={t} name={name} connected={connected} radioBusy={Boolean(radioPortId)} expanded={open}
      connect={() => onPortAction('connect', resource)}
      disconnect={() => {
        setExpanded(true);
        onPortAction('disconnect', resource);
      }}
      settings={multiport ? () => onPortAction('settings', resource) : undefined}
      remove={multiport && canManagePorts ? () => onPortAction('remove', resource) : undefined} />
  </div>;
}

export function SiteOverview({ status, portResources, radioPortId, onPortAction, multiport, canManagePorts, ...localization }) {
  const display = useDisplay(localization);
  const { locale, t } = localization;
  const { cut } = status;
  const now = useClock(250, status.pausedAt);
  const stale = status.stale || (status.pausedAt == null && status.phase === 'loading');
  return <div className="controller-status">
    <Feed status={status} display={display} showLive={false} />
    {canManagePorts && (multiport || !portResources.length) && <div className="site-overview-actions">
      <button type="button" onClick={() => onPortAction('add')}>
        <ControlIcon name="add" />{t(multiport ? 'console-add-port' : 'console-setup-port')}
      </button>
    </div>}
    <div className="site-front-panels">
      {portResources.map(resource => <SitePortCard key={resource.body.id}
        {...{ resource, radioPortId, onPortAction, multiport, canManagePorts, cut, now, stale, locale, t }} />)}
    </div>
    <SiteResources resources={cut?.status?.site?.resources} display={display} locale={locale} stale={stale} />
  </div>;
}
