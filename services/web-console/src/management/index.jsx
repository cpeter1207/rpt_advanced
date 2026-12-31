import { useCallback, useEffect, useState } from 'react';
import { SettingsModal } from '../configuration/modal.jsx';
import { ControlIcon } from '../icons.jsx';
import { useDocument, message } from './service.js';
import { Backups, Destination, Packages } from './resources.jsx';
import './management.css';

function Receipt({ api, target, t, onDenied, onActive, onComplete }) {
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
          if (pending) onComplete();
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
  }, [api, target, onActive, onComplete, onDenied]);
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
    <h2>{t('management-system')}</h2>
    {document && <p>{t(document.body.status.worker ? 'management-worker-ready' : 'management-worker-unavailable')}</p>}
    {error && <p role="alert">{t(message(error))}</p>}
    <div className="management-row">
      {['restart_controller', 'reboot_host'].map(action =>
        <button type="button" key={action} disabled={busy} onClick={() => ask({ action })}>{t('management-' + action)}</button>)}
    </div>
  </section>;
}

const pages = { system: System, packages: Packages, backups: Backups, destination: Destination };

export default function Management({ api, entry, receipt, setReceipt, t, locale, onDenied }) {
  const [page, setPage] = useState('system');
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
      refresh();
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
  return <div className="management">
    <div className="management-row">
      {Object.keys(pages).map(name =>
        <button type="button" key={name} aria-pressed={name === page} onClick={() => setPage(name)}>{t('management-' + name)}</button>)}
      <button type="button" onClick={() => { setError(null); refresh(); }}>
        <ControlIcon name="refresh" />{t('management-refresh')}
      </button>
    </div>
    {(error || operations.error) && <p role="alert">{t(error || message(operations.error))}</p>}
    <Page {...props} ask={ask} submit={submit} busy={busy} onSwitch={setReceipt} refresh={refresh} />
    <section className="console-panel">
      <h2>{t('management-history')}</h2>
      {saving ? <p role="status">{t('management-submitting')}</p> : selected ?
        <Receipt key={selected} {...props} target={selected} onActive={setActive} onComplete={refresh} /> :
        <p>{t('management-no-receipts')}</p>}
      {history.length > 1 && <div className="management-row">
        {history.slice(0, 8).map((url, index) => <button type="button" key={url}
          aria-pressed={selected === url} disabled={busy} onClick={() => setReceipt(url)}>
          {t('management-previous', { number: index + 1 })}
        </button>)}
      </div>}
    </section>
    {confirmation && <SettingsModal t={t} title={t('management-' + confirmation.action)} onClose={() => ask(null)} showClose={false}>
      <p>{t('management-confirm-' + confirmation.action, confirmation)}</p>
      <button type="button" onClick={() => ask(null)}>{t('config-cancel')}</button>
      <button type="button" disabled={busy} onClick={() => submit(confirmation)}>{t('management-confirm')}</button>
    </SettingsModal>}
  </div>;
}
