import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { protocols, taskOptions } from './navigation.js';
import { Activation, Feedback, useRead } from './resource.jsx';
import { SetupServiceStatus } from './setup-service-status.jsx';

function hasAccount(api, collection) {
  if (api.links(collection, 'item').length) return true;
  const members = collection?.body?.configuration?.members;
  if (Array.isArray(members)) return members.length > 0;
  const items = collection?.body?._links?.item;
  if (Array.isArray(items) && items.length === 0) return false;
}

function ServiceStep({ task, api, entry, port, t, label, Editor, accepted, onAccepted, denied, onDenied, busy, setBusy, back, next, finish }) {
  const title = t('config-setup-service-' + task.key);
  const heading = useRef(null);
  const [checkRequired, setCheckRequired] = useState(false);
  const [readVersion, setReadVersion] = useState(0);
  const result = useRead(async signal => ({ version: readVersion, collection: await api.get(task.href, { signal }) }),
    [api, task.href, readVersion]);
  const collection = result.data?.version === readVersion ? result.data.collection : undefined;
  const existing = hasAccount(api, collection);
  const configured = accepted ?? (existing ? { state: 'existing' } : undefined);
  const unavailable = denied || result.error?.status === 403;
  const canCreate = collection && existing === false;
  const needsCheck = checkRequired || collection && existing === undefined;
  useLayoutEffect(() => { heading.current?.focus(); }, [unavailable]);

  async function onSaveFailure(error, signal) {
    if (error.status === 403) {
      onDenied(task.key);
      setBusy(false);
      return true;
    }
    if (error.status >= 300 && error.status < 500 && ![409, 412].includes(error.status)) return false;
    try {
      const current = await api.get(task.href, { signal });
      const found = hasAccount(api, current);
      if (found === false) return false;
      if (found) onAccepted(task.key, { state: 'existing' });
      else setCheckRequired(true);
      setBusy(false);
    } catch {
      if (!signal.aborted) {
        setCheckRequired(true);
        setBusy(false);
      }
    }
    return true;
  }

  const retry = () => {
    setCheckRequired(false);
    setReadVersion(version => version + 1);
  };
  const saved = receipt => {
    const href = [receipt.location, ...api.links(receipt, 'self')].find(link => link && link !== collection.url);
    const id = typeof receipt.body?.created === 'string' ? receipt.body.created : undefined;
    onAccepted(task.key, { state: 'saved', href, id });
    next(true);
  };
  return <section>
    <h3 ref={heading} tabIndex={-1}>{title}</h3>
    {configured ? <p role="status">{t('config-setup-service-' + configured.state)}</p>
      : unavailable ? <p role="alert">{t('config-denied')}</p>
        : needsCheck ? <p role="alert">{t('config-setup-service-check-required')}</p>
          : result.error ? <Feedback error={result.error} t={t} />
            : canCreate ? <Editor key={readVersion} {...{ api, entry, t, label, title }} resource={collection}
            scope={port.body.id} task={task.key} create Heading={null}
            setupAccount={{ onSaveFailure }} createLabel={t('config-setup-service-next')}
            setupAccountCallsign={port.body.configuration?.callsign}
            onBusyChange={setBusy} onSaved={saved} />
              : <p>{t('config-loading')}</p>}
    <div className="config-account-actions">
      {back && <button type="button" disabled={busy} onClick={back}>{t('config-setup-service-back')}</button>}{' '}
      {configured ? <button type="button" onClick={() => { onAccepted(task.key, configured); next(true); }}>
        {t('config-setup-service-next')}
      </button> : <button type="button" disabled={busy} onClick={() => next()}>{t('config-setup-service-skip')}</button>}{' '}
      {(needsCheck || result.error) && !configured && !unavailable && <button type="button" disabled={busy} onClick={retry}>
        {t('config-setup-service-retry')}
      </button>}{' '}
      <button type="button" disabled={busy} onClick={finish}>{t('config-setup-service-skip-remaining')}</button>
    </div>
  </section>;
}

function ServicesComplete({ api, t, tasks, accepted, onClose, onAnotherPort }) {
  const heading = useRef(null);
  useLayoutEffect(() => { heading.current?.focus(); }, []);
  return <section>
    <h3 ref={heading} tabIndex={-1}>{t('config-setup-service-complete')}</h3>
    <SetupServiceStatus {...{ api, t, tasks, accepted }} />
    {onAnotherPort && <button type="button" onClick={onAnotherPort}>{t('config-setup-service-another-port')}</button>}{' '}
    <button type="button" onClick={onClose}>{t('config-setup-service-finish')}</button>
  </section>;
}

export function SetupServices({ api, entry, port, receipt, t, label, Editor, busy, setBusy, onClose, onAnotherPort, onNoServices, verifiedActive }) {
  const [step, setStep] = useState(0);
  const [accepted, setAccepted] = useState({});
  const [denied, setDenied] = useState({});
  const [active, setActive] = useState(Boolean(verifiedActive));
  const [retry, setRetry] = useState(0);
  const tracksActivation = Boolean(receipt.body?.desired_revision && api.links(receipt, 'rpt:changes').length);
  const result = useRead(async signal => {
    const root = await api.follow(port, 'rpt:protocols', { signal });
    const choices = taskOptions(api, entry, port, port.body.id, 'accounts', [...protocols], t, label, root);
    const writable = await Promise.all(choices.map(async task => (await api.methods(entry, task.href)).has('POST')));
    return choices.filter((_, index) => writable[index]);
  }, [api, entry, port, t, label, retry]);
  const tasks = result.data;
  useEffect(() => {
    if (tasks?.length === 0) onNoServices();
  }, [tasks, onNoServices]);

  if (!tasks?.length || tracksActivation && !active) return <>
    {result.error ? <>
      <Feedback error={result.error} t={t} />
      <button type="button" onClick={() => setRetry(value => value + 1)}>{t('config-setup-service-retry')}</button>
    </> : tasks?.length ? <Activation {...{ api, receipt, t }} onActive={() => setActive(true)} />
      : <p>{t('config-loading')}</p>}
    <button type="button" onClick={onClose}>{t('config-setup-service-skip-remaining')}</button>
  </>;

  if (step === tasks.length) return <ServicesComplete {...{ api, t, tasks, accepted, onClose, onAnotherPort }} />;
  const finish = (savedNow = false) => {
    if (onAnotherPort || savedNow || Object.keys(accepted).length) setStep(tasks.length);
    else onClose();
  };
  const task = tasks[step];
  const move = (direction, savedNow) => {
    setBusy(false);
    if (step + direction === tasks.length) finish(savedNow);
    else setStep(step + direction);
  };
  return <ServiceStep key={task.key} {...{ task, api, entry, port, t, label, Editor, busy, setBusy }}
    accepted={accepted[task.key]} onAccepted={(key, status) => setAccepted(current => ({ ...current, [key]: status }))}
    denied={denied[task.key]} onDenied={key => setDenied(current => ({ ...current, [key]: true }))}
    back={step > 0 ? () => move(-1) : undefined} next={savedNow => move(1, savedNow)} finish={() => finish()} />;
}
