import { useState } from 'react';
import { ScheduleBuilder } from '../configuration/schedule-builder.jsx';
import { dateTime, message, useDocument } from './service.js';

function Resource({ context, relation, page, children }) {
  const { t, revision } = context;
  const { document, error } = useDocument(context, relation, revision, page);
  if (error) return <p role="alert">{t(message(error))}</p>;
  return document ? children(document) : <p>{t('management-loading')}</p>;
}

export function Packages(props) {
  const { t, locale, api, ask, busy } = props;
  const [page, setPage] = useState(null);
  return <section className="console-panel">
    <h2>{t('management-packages')}</h2>
    <div className="management-row">
      <button type="button" disabled={busy} onClick={() => ask({ action: 'upgrade_all_packages' })}>{t('management-upgrade_all_packages')}</button>
      {page && <button type="button" onClick={() => setPage(null)}>{t('management-first')}</button>}
    </div>
    <Resource context={props} relation="packages" page={page}>{document => {
      const items = document.body._embedded.item;
      const [next] = api.links(document, 'next');
      const updated = items[0]?.index_updated_at;
      return <>
        <p>{updated ? t('management-index', { date: dateTime(updated, locale) }) : t('management-index-unknown')}</p>
        <ul className="management-list">
          {items.map(({ package_id, installed_version, candidate_version, held, eligible }) =>
            <li key={package_id}>
              <div><strong><bdi>{package_id}</bdi></strong>
                <p>{t('management-installed', { version: installed_version })}</p>
                {candidate_version && <p>{t('management-candidate', { version: candidate_version })}</p>}
              </div>
              {held && <strong>{t('management-on-hold')}</strong>}
              {eligible && <button type="button" disabled={busy}
                onClick={() => ask({ action: 'upgrade_package', package_id, candidate_version })}>
                {t('management-upgrade', { name: package_id })}
              </button>}
            </li>)}
        </ul>
        {next && <button type="button" onClick={() => setPage(next)}>{t('management-next')}</button>}
      </>;
    }}</Resource>
  </section>;
}

function Editor({ context, document, editor, children }) {
  const { api, entry, t, onDenied, onSwitch, refresh, busy } = context;
  const [progress, setProgress] = useState('');
  async function save(event) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const configuration = Object.fromEntries(fields);
    if (editor === 'schedule') configuration.enabled = fields.has('enabled');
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
      <button type="submit">{t('management-save-' + editor)}</button>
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
    <Editor context={context} document={document} editor="schedule">
      <label>
        <input type="checkbox" name="enabled" checked={enabled} onChange={event => setEnabled(event.target.checked)} />
        {t('management-enabled')}
      </label>
      <input type="hidden" name="at" value={at} />
      <ScheduleBuilder name={t('management-time')} path={['at']} value={at} update={setAt}
        context={{ t }} required={enabled} schema={{ type: 'string' }} />
    </Editor>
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

const kinds = ['local', 'nfs', 'smb', 'onedrive', 'dropbox', 'google_drive'];

function Storage({ context, document }) {
  const { t } = context;
  const { configuration, status } = document.body;
  const [kind, choose] = useState(configuration.kind);
  const initial = configuration.kind === kind ? configuration : {};
  const network = kind === 'smb' || kind === 'nfs';
  return <>
    <p>{t('management-selected', { kind: t('management-' + configuration.kind), id: status.requested_destination_id })}</p>
    <p>{status.active_destination_id ? t('management-mounted', { id: status.active_destination_id }) : t('management-unmounted')}</p>
    <p><strong>{t(status.ready ? 'management-ready' : 'management-offline')}</strong></p>
    {status.error && <p role="alert">{t('management-switch-failed')}</p>}
    {status.pending ? <p role="status">{t('management-switching')}</p> :
      <Editor context={context} editor="destination" document={document}>
        <label>{t('management-type')}
          <select name="kind" value={kind} onChange={event => choose(event.target.value)}>
            {kinds.map(value => <option key={value} value={value}>{t('management-' + value)}</option>)}
          </select>
        </label>
        <div key={kind}>
          {network && <label>{t('management-server')}<input name="server" required defaultValue={initial.server} /></label>}
          {kind === 'smb' && <label>{t('management-share')}<input name="share" required defaultValue={initial.share} /></label>}
          {kind !== 'local' && kind !== 'nfs' && <>
            <label>{t('management-profile')}
              <select name="profile" required defaultValue={initial.profile}>
                <option value="">{t('config-choose')}</option>
                {status.profiles.filter(item => item.kind === kind).map(({ profile }) => <option key={profile}>{profile}</option>)}
              </select>
            </label>
            <p>{t('management-profile-help')}</p>
          </>}
          {kind !== 'local' && kind !== 'smb' && <>
            <label>{t(network ? 'management-export' : 'management-folder')}
              <input name="path" required={network} defaultValue={initial.path} />
            </label>
            <p>{t(network ? 'management-export-help' : 'management-folder-help')}</p>
          </>}
        </div>
      </Editor>}
  </>;
}

export function Destination(props) {
  return <section className="console-panel">
    <h2>{props.t('management-destination')}</h2>
    <Resource key={props.revision} context={props} relation="backup-destination">
      {document => <Storage context={props} document={document} />}
    </Resource>
  </section>;
}
