import { useState } from 'react';
import { ActionPopup } from '../configuration/action-menu.jsx';
import { ControlIcon } from '../icons.jsx';
import { message, useDocument } from './service.js';
import './services.css';

const icons = { start: 'play', stop: 'stop', restart: 'refresh', enable: 'connect', disable: 'disconnect' };

function ServiceActions({ row, t, ask, busy }) {
  const { unit, state, enabled } = row;
  const available = {
    start: ['inactive', 'failed'].includes(state) && !enabled.startsWith('masked'),
    stop: !['inactive', 'failed'].includes(state),
    restart: !enabled.startsWith('masked'),
    enable: ['disabled', 'enabled-runtime'].includes(enabled),
    disable: ['enabled', 'enabled-runtime'].includes(enabled),
  };
  return <ActionPopup title={t('config-account-actions-for', { name: unit })} t={t}
    items={Object.keys(icons).map(operation => ({
      key: operation, icon: icons[operation], label: t('management-service-' + operation),
      disabled: busy || !available[operation], dialog: true,
      activate: () => ask({ action: 'service', unit, operation }),
    }))} />;
}

export default function Services(props) {
  const { t, revision, busy, ask, query } = props;
  const { document, error } = useDocument(props, 'services', revision);
  const [all, setAll] = useState(false);
  const needle = query.trim().toLowerCase();
  const rows = document?.body.items.filter(row =>
    (all || row.state === 'running') && (row.unit + ' ' + row.description).toLowerCase().includes(needle));
  return <section className="console-panel">
    <h2>{t('management-services')}</h2>
    <div className="management-row">
      <label>{t('management-service-filter')}
        <select value={all ? 'all' : 'running'} onChange={event => setAll(event.target.value === 'all')}>
          <option value="running">{t('management-services-running')}</option>
          <option value="all">{t('management-services-all')}</option>
        </select>
      </label>
    </div>
    {error ? <p role="alert">{t(message(error))}</p> : !rows ? <p role="status">{t('management-loading')}</p> :
      rows.length ? <div className="inventory-scroll service-inventory" tabIndex={0} role="region" aria-label={t('management-services')}>
        <table>
          <thead><tr>
            <th scope="col">{t('management-service-name')}</th>
            <th scope="col">{t('management-service-status')}</th>
            <th scope="col">{t('management-service-startup')}</th>
            <th scope="col">{t('management-actions')}</th>
          </tr></thead>
          <tbody>{rows.map(row => <tr key={row.unit}>
            <th scope="row"><bdi>{row.unit}</bdi>{row.description && <p><bdi>{row.description}</bdi></p>}</th>
            <td><span className="service-state" data-state={row.state}>
              <ControlIcon name="diagnostics" /><bdi>{row.state}</bdi>
            </span></td>
            <td><bdi>{row.enabled}</bdi></td>
            <td><ServiceActions {...{ row, t, ask, busy }} /></td>
          </tr>)}</tbody>
        </table>
      </div> : <p role="status">{t('management-service-empty')}</p>}
  </section>;
}
