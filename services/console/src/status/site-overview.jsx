import { entityName } from '../display-names.js';
import { PortFrontPanel } from '../front-panel/index.jsx';
import { describePort } from '../navigation.js';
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
  return <section>
    <h2>{caption}</h2>
    <StatusTable caption={caption} headers={['status-column-metric', 'status-column-reading']}
      entries={stale ? entries.map(([name, value, key]) => [
        name, value === t('status-no-value') ? value : t('status-last-observed-value', { value }), key,
      ]) : entries} display={display} />
  </section>;
}

export function SiteOverview({ status, portResources = [], radioPortId, onPortAction, ...localization }) {
  const display = useDisplay(localization);
  const { locale, t } = localization;
  const { cut } = status;
  const now = useClock(250, status.pausedAt);
  const stale = status.stale || (status.pausedAt == null && status.phase === 'loading');
  return <div className="controller-status">
    <Feed status={status} display={display} showLive={false} />
    <button type="button" onClick={() => onPortAction('add')}>{t('console-add-port')}</button>
    <div className="site-front-panels">
      {portResources.map(resource => {
        const { id, name } = describePort(resource);
        const radioAction = id === radioPortId ? 'disconnect' : 'connect';
        return <div key={id} className="site-port-card">
        <PortFrontPanel key={id} portId={id} name={name ?? t('console-unnamed-port')} cut={cut}
          now={now} stale={stale} locale={locale} t={t} />
          <div className="port-actions" role="group" aria-label={name ?? t('console-unnamed-port')}>
            <button type="button" disabled={Boolean(radioPortId) && radioAction === 'connect'}
              onKeyDown={event => { if (event.key === 'Enter' && event.repeat) event.preventDefault(); }}
              onClick={() => onPortAction(radioAction, resource)}>{t('console-' + radioAction + '-port')}</button>
            {['configure', 'remove'].map(action => <button key={action} type="button"
              onClick={() => onPortAction(action, resource)}>{t('console-' + action + '-port')}</button>)}
          </div>
        </div>;
      })}
    </div>
    <SiteResources resources={cut?.status?.site?.resources} display={display} locale={locale} stale={stale} />
  </div>;
}
