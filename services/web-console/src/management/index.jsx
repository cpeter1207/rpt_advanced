import Clock from './clock.jsx';
import Services from './services.jsx';
import Network from './network.jsx';
import { Workspace } from '../workspace.jsx';
import Logs from './logs.jsx';
import { checkConsoleUpdate } from '../console-update.js';
import { useCallback, useEffect, useState } from 'react';
import { SettingsModal } from '../configuration/modal.jsx';
import { ControlIcon } from '../icons.jsx';
import { useDocument, message } from './service.js';
import { Backups, Packages } from './resources.jsx';
import './management.css';

function Receipt({ api, target, t, onDenied, onActive, onComplete, current }) {
  const [document, setDocument] = useState(null);
  const [offline, setOffline] = useState(false);
  useEffect(() => {
    const request = new AbortController();
    const { signal } = request;
    let timer;
    let pending = false;
    async function poll() {
      try {
        const { body } = await api.get(target, { signal });
        setDocument(body);
        setOffline(false);
        const running = ['running', 'queued'].includes(body.receipt.state);
        onActive(running);
        if (!running) {
          if (pending || current && ['configure_clock', 'service'].includes(body.configuration?.action?.action)) onComplete();
          if (body.receipt.state === 'succeeded' && body.configuration?.action?.action?.startsWith('upgrade_')) void checkConsoleUpdate();
          return;
        }
        pending = true;
      } catch (error) {
        if (signal.aborted) return;
        if (error.status === 403) return onDenied();
        setOffline(true);
        if (error.status === 410 || error.status === 404) {
          onActive(false);
          setDocument({ receipt: { state: 'indeterminate' } });
          setOffline(false);
          return;
        }
      }
      timer = setTimeout(poll, 1500);
    }
    void poll();
    return () => {
      request.abort();
      clearTimeout(timer);
    };
  }, [api, target, onActive, onComplete, onDenied, current]);
  const { configuration, receipt } = document ?? {};
  const result = receipt?.result;
  return <div role="status">
    {offline && <p>{t('management-reconnecting')}</p>}
    {receipt && <>
      <p>{configuration && <>{t('management-' + (configuration.action?.action ?? 'destination'))} · </>}
        <strong>{t('management-state-' + receipt.state)}</strong>
      </p>
      {receipt.state === 'running' && receipt.detail === 'recovery_pending' && <p>{t('management-recovery-pending')}</p>}
      {receipt.error && <p>{t('management-failure', { code: receipt.error })}</p>}
      {result?.rolled_back && <p>{t('management-rolled-back')}</p>}
      {result?.held?.length > 0 && <p>{t('management-held', { names: result.held.join(', ') })}</p>}
      {result?.skipped?.length > 0 && <p>{t('management-skipped', { names: result.skipped.join(', ') })}</p>}
      {result?.reboot_required && <p>{t('management-reboot-required')}</p>}
    </>}
  </div>;
}

function System(props) {
  const { t, ask, busy, revision } = props;
  const { document, error } = useDocument(props, 'health', revision);
  return <section className="console-panel">
    <h2><ControlIcon name="management" />{t('management-system')}</h2>
    {document && <p>{t(document.body.status.worker ? 'management-worker-ready' : 'management-worker-unavailable')}</p>}
    {error && <p role="alert">{t(message(error))}</p>}
    <div className="management-row">
      {['restart_controller', 'reboot_host'].map(action =>
        <button type="button" key={action} disabled={busy} onClick={() => ask({ action })}>{t('management-' + action)}</button>)}
    </div>
  </section>;
}

function ignoreActivity() {}

const pages = { system: System, clock: Clock, network: Network, services: Services, packages: Packages, backups: Backups, logs: Logs };

export default function Management({ back, accessViews, selectAccess, api, entry, receipt, setReceipt, t, locale, onDenied }) {
  const [page, setPage] = useState('system');
  const [query, setQuery] = useState('');
  const [confirmation, ask] = useState(null);
  const [revision, setRevision] = useState(0);
  const [active, setActive] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState(null);
  const refresh = useCallback(() => setRevision(value => value + 1), []);
  const props = { api, entry, t, locale, revision, onDenied };
  const operations = useDocument(props, 'operations', revision);
  const history = api.links(operations.document, 'item');
  const selected = receipt || history[0];
  const Page = pages[page];

  // Save the exact advertised link before dispatch. A lost PUT response is
  // reconciled by reading that receipt, never by creating another request.
  async function submit(action) {
    ask(null);
    setError(null);
    setSaving(true);
    const [target] = api.links(operations.document, 'rpt:request', { request: crypto.randomUUID() });
    setReceipt(target);
    try {
      await api.write(entry, target, 'PUT', { create: true, body: { configuration: { action, submitted: true } } });
      if (!['configure_clock', 'service'].includes(action.action)) refresh();
    } catch (error) {
      if (error.status === 403) onDenied();
      else if (error.status < 500) {
        setError(message(error));
        setReceipt(null);
      }
    } finally {
      setSaving(false);
    }
  }

  const busy = saving || active || !operations.document;
  const matches = Object.keys(pages).filter(name =>
    [name, ...(name === 'packages' ? ['upgrade_all_packages', 'rollback_package'] :
      name === 'system' ? ['reboot_host', 'restart_controller'] : name === 'backups' ? ['schedule', 'restore_backup'] : [])]
      .some(key => t('management-' + key).toLocaleLowerCase(locale).includes(query.trim().toLocaleLowerCase(locale))));
  const accessMatches = accessViews.filter(name =>
    (t("config-workspace-security") + " " + t("console-" + name)).toLocaleLowerCase(locale)
      .includes(query.trim().toLocaleLowerCase(locale)));
  const categories = <>
  <ul className="port-settings-choices">
    {matches.map(name => <li key={name}>
      <button type="button" aria-current={name === page ? 'page' : undefined}
        onClick={() => { setPage(name); setQuery(''); }}>
        <ControlIcon name={{ system: "management", clock: "clock", services: "services", network: "network", packages: "download", backups: "save", logs: "folder" }[name]} />
        {t('management-' + name)}
      </button>
    </li>)}
  </ul>
  {accessMatches.length > 0 && <div className="port-settings-category">
    <h2><ControlIcon name="security" />{t('config-workspace-security')}</h2>
    <ul className="port-settings-choices">
      {accessMatches.map(name => <li key={name}>
        <button type="button" onClick={() => selectAccess(name)}>
          <ControlIcon name={name} />{t('console-' + name)}
        </button>
      </li>)}
    </ul>
  </div>}
  </>;
  const jobs = [...new Set([selected, ...history].filter(Boolean))].slice(0, 5);
  return <Workspace {...{ t, back, query, setQuery, categories }}>
    <div className="management">
      {page !== 'packages' && page !== 'logs' && <div className="management-row">
        <button type="button" onClick={() => { setError(null); refresh(); }}>
          <ControlIcon name="refresh" />{t('management-refresh')}
        </button>
      </div>}
      {(error || operations.error) && <p role="alert">{t(error || message(operations.error))}</p>}
      {matches.length === 0 && accessMatches.length === 0 && !['packages', 'logs'].includes(page) && <p role="status">{t('management-none')}</p>}
      <Page {...props} ask={ask} submit={submit} busy={page === "packages" ? saving || !operations.document : busy} onSwitch={setReceipt} refresh={refresh}
        query={matches.includes(page) ? '' : query} />
      <section className="console-panel">
        <h2><ControlIcon name="diagnostics" />{t('management-history')}</h2>
        {saving ? <p role="status">{t('management-submitting')}</p> : jobs.length ?
          <ul className="management-list">{jobs.map(target => <li key={target}>
            <Receipt {...props} target={target} current={target === selected} onActive={target === selected ? setActive : ignoreActivity} onComplete={refresh} />
          </li>)}</ul> : <p>{t('management-no-receipts')}</p>}
      </section>
    {confirmation && <SettingsModal t={t} title={t('management-' + confirmation.action)} onClose={() => ask(null)} showClose={false}>
      <p>{t('management-confirm-' + confirmation.action, confirmation.action === 'service'
        ? { ...confirmation, operation: t('management-service-' + confirmation.operation) } : confirmation)}</p>
      <button type="button" onClick={() => ask(null)}>{t('config-cancel')}</button>
      <button type="button" disabled={saving || !operations.document || (active && page !== "packages")} onClick={() => submit(confirmation)}>{t('management-confirm')}</button>
    </SettingsModal>}
    </div>
  </Workspace>;
}
