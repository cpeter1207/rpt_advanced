import { ActionPopup } from '../configuration/action-menu.jsx';
import { useState, useEffect } from 'react';
import { ControlIcon } from '../icons.jsx';
import { ScheduleBuilder } from '../configuration/schedule-builder.jsx';
import { dateTime, message, useDocument } from './service.js';

function Resource({ context, relation, page, children }) {
  const { t, revision } = context;
  const { document, error } = useDocument(context, relation, revision, page);
  if (error) return <p role="alert">{t(message(error))}</p>;
  return document ? children(document) : <p>{t('management-loading')}</p>;
}


function ScheduleForm({ context, document, children }) {
  const { api, entry, t, onDenied, onSwitch, refresh, busy } = context;
  const [progress, setProgress] = useState('');
  async function save(event) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const configuration = Object.fromEntries(fields);
    configuration.enabled = fields.has('enabled');
    setProgress('management-submitting');
    try {
      const updated = await api.write(entry, document.url, 'PUT', { etag: document.etag, body: { configuration } });
      const [target] = api.links(updated, 'rpt:switch');
      if (target) onSwitch(target);
      refresh();
    } catch (error) {
      if (error.status === 403) onDenied();
      else setProgress(message(error));
    }
  }
  return <form className="config-settings-editor" onSubmit={save}>
    <fieldset disabled={busy || progress === 'management-submitting'}>
      {children}
      <button type="submit">{t('management-save-schedule')}</button>
    </fieldset>
    {progress && <p role="status">{t(progress)}</p>}
  </form>;
}

function Schedule({ context, document }) {
  const { t, locale, api, onSwitch } = context;
  const { configuration, status } = document.body;
  const [enabled, setEnabled] = useState(configuration.enabled);
  const [at, setAt] = useState(configuration.at);
  const [latest] = api.links(document, 'rpt:latest');
  return <>
    <ScheduleForm context={context} document={document}>
      <label>
        <input type="checkbox" name="enabled" checked={enabled} onChange={event => setEnabled(event.target.checked)} />
        {t('management-enabled')}
      </label>
      <input type="hidden" name="at" value={at} />
      <ScheduleBuilder name={t('management-time')} path={['at']} value={at} update={setAt}
        context={{ t }} required={enabled} schema={{ type: 'string' }} />
    </ScheduleForm>
    {status.timezone && <p>{t('management-timezone', { zone: status.timezone })}</p>}
    {status.next_occurrence && <p>{t('management-due', { date: dateTime(status.next_occurrence, locale) })}</p>}
    {latest && <button type="button" onClick={() => onSwitch(latest)}>{t('management-latest')}</button>}
  </>;
}

export function Backups(props) {
  const { t, locale, ask, busy, submit } = props;
  return <>
    <section className="console-panel">
      <h2>{t('management-backups')}</h2>
      <button type="button" disabled={busy} onClick={() => submit({ action: 'create_backup' })}>{t('management-create_backup')}</button>
      <Resource context={props} relation="backups">{({ body }) =>
        body._embedded.item.length ? <ul className="management-list">
          {body._embedded.item.map(({ backup_id, destination_id, created_at, trigger, revision, size }) =>
            <li key={backup_id}>
              <div>
                <strong>{dateTime(created_at, locale)}</strong>
                <p>{t('management-' + trigger)} · {t('management-bytes', { size })}</p>
                <p>{t('management-revision', { revision })}</p>
                <p>{t('management-archive', { id: backup_id })}</p>
              </div>
              <button type="button" disabled={busy} onClick={() => ask({ action: 'restore_backup', backup_id, destination_id })}>
                {t('management-restore_backup')}
              </button>
            </li>)}
        </ul> : <p>{t('management-empty')}</p>}
      </Resource>
    </section>
    <section className="console-panel">
      <h2>{t('management-schedule')}</h2>
      <Resource context={props} relation="backup-schedule">{document => <Schedule context={props} document={document} />}</Resource>
    </section>
  </>;
}

export function Packages(props) {
  const { t, locale, api, ask, busy, submit, entry, revision, query } = props;
  const [all, setAll] = useState(false);
  const [base] = api.links(entry, 'rpt:packages');
  const [inventory, setInventory] = useState({});
  useEffect(() => {
    const request = new AbortController();
    const { signal } = request;
    async function load() {
      const rows = [];
      let url = all ? base : base + '?updates=true';
      while (url) {
        const page = await api.get(url, { signal });
        rows.push(...page.body._embedded.item);
        [url] = api.links(page, 'next');
      }
      signal.throwIfAborted();
      setInventory({ rows });
    }
    setInventory({});
    void load().catch(error => {
      if (signal.aborted) return;
      if (error.status === 403) props.onDenied();
      else setInventory({ error });
    });
    return () => request.abort();
  }, [api, base, all, revision, props.onDenied]);

  const items = inventory.rows?.filter(item => item.package_id.toLowerCase().includes(query.trim().toLowerCase()));
  const updated = inventory.rows?.[0]?.index_updated_at;
  return <section className="console-panel">
    <h2>{t('management-packages')}</h2>
    <div className="management-row">
      <label>{t('management-filter')}
        <select value={all ? 'all' : 'updates'} onChange={event => setAll(event.target.value === 'all')}>
          <option value="updates">{t('management-updates')}</option>
          <option value="all">{t('management-all')}</option>
        </select>
      </label>
      <button type="button" disabled={busy} onClick={() => submit({ action: 'refresh_packages' })}>
        <ControlIcon name="refresh" />{t('management-refresh')}
      </button>
      <button type="button" disabled={busy} onClick={() => ask({ action: 'upgrade_all_packages' })}>{t('management-upgrade_all_packages')}</button>
    </div>
    {inventory.error ? <p role="alert">{t(message(inventory.error))}</p> : !items ?
      <p role="status">{t('management-loading')}</p> : <>
      {updated != null && <p>{t('management-index', { date: dateTime(updated, locale) })}</p>}
      {items.length ? <div className="inventory-scroll" tabIndex={0} role="region" aria-label={t('management-packages')}>
        <table>
          <thead><tr>{['name','version','available','actions'].map(key => <th scope="col" key={key}>{t('management-' + key)}</th>)}</tr></thead>
          <tbody>{items.map(({ package_id, installed_version, candidate_version, held, eligible, rollback_version }) =>
            <tr key={package_id}>
              <th scope="row"><bdi>{package_id}</bdi>{held && <p>{t('management-on-hold')}</p>}</th>
              <td>{installed_version}</td><td>{candidate_version || '—'}</td>
              <td>{(eligible || rollback_version) && <ActionPopup t={t} title={t('management-package-actions', { name: package_id })} items={[
                ...(eligible ? [{ key: 'upgrade', icon: 'download', label: t('management-upgrade', { name: package_id }),
                  disabled: busy, dialog: true, activate: () => ask({ action: 'upgrade_package', package_id, candidate_version }) }] : []),
                ...(rollback_version ? [{ key: 'rollback', icon: 'back', label: t('management-rollback_package'),
                  disabled: busy, dialog: true, activate: () => ask({ action: 'rollback_package', package_id, candidate_version: rollback_version }) }] : []),
              ]} />}</td>
            </tr>)}</tbody>
        </table>
      </div> : <p role="status">{t('management-none')}</p>}
    </>}
  </section>;
}
