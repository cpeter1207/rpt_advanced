import { useEffect, useRef, useState } from 'react';
import { discoverOperationRequest, operationNeedsAttention, operationOwner, sameOperationOwner, submitPortOperation } from '../hal/operations.js';
import { fieldDefault, setField } from './authoring.js';
import { ProfileFields } from './fields.jsx';
import { entityName, publicName } from '../display-names.js';
import { Fields, useDisplay } from '../status/display.jsx';
import { Activation, Feedback, scopeResource, useRead } from './resource.jsx';
import { ConfigurationTasks, Progress } from './tasks.jsx';

export function Configuration({ scope, ...props }) {
  return <ScopeConfiguration key={scope} scope={scope} {...props} />;
}

function ScopeConfiguration({ api, entry, scope, t, label, activity, statusLocale, onMetadataReadback, onPortsReadback }) {
  const [receipt, setReceipt] = useState(null);
  const result = useRead(signal => scopeResource(api, entry, scope, signal), [api, entry, scope]);
  useEffect(() => {
    if (result.data) onMetadataReadback?.(result.data);
  }, [result.data, onMetadataReadback]);
  return <>
    {receipt && <Activation api={api} receipt={receipt} t={t} />}
    {result.data ? <ConfigurationTasks api={api} entry={entry} owner={result.data} scope={scope}
      t={t} label={label} activity={activity} statusLocale={statusLocale} onSaved={setReceipt}
      onMetadataReadback={onMetadataReadback} onPortsReadback={onPortsReadback} />
      : <Progress result={result} t={t} />}
  </>;
}

const commands = new Set(['connect', 'disconnect', 'disconnect_all', 'link_status', 'connect_permanent',
  'disconnect_permanent', 'pause_permanent_links', 'resume_permanent_links', 'rx_mute_toggle',
  'phone_dial', 'phone_hangup']);
const linkNames = ['allstarlink', 'echolink'];

async function roster(api, status, rel, signal) {
  const rows = [];
  const visited = new Set();
  let page = await api.follow(status, rel, { signal });
  while (page && !visited.has(page.url)) {
    visited.add(page.url);
    rows.push(...page.body._embedded?.item ?? []);
    page = await api.follow(page, 'next', { signal });
  }
  return rows;
}

const rosterFields = ['type', 'direction', 'state', 'phase', 'mode', 'muted', 'active', 'permanent', 'transmit_keyed'];

function ConnectionsTable({ rows, title, t, label }) {
  const display = useDisplay({ t, label });
  const calls = title === 'connections-calls';
  return <section>
    <h3>{t(title)}</h3>
    {!rows.length && <p>{t('connections-no-active')}</p>}
    {rows.map((row, index) => {
      const { node, call_id: call, media_binding: binding } = row;
      const caption = entityName(row) ?? t(calls ? 'status-unnamed-call' : 'status-unnamed-peer');
      return <Fields key={binding ?? call ?? (row.type + ':' + (node ?? index))}
        caption={caption} headers={[calls ? 'status-column-call' : 'status-column-peer']}
        visibleCaption display={display} record={row} fields={rosterFields} />;
    })}
  </section>;
}

async function operationControls(api, entry, resource, status, signal) {
  const request = await discoverOperationRequest(api, entry, signal);
  if (!request || !operationOwner(status)) return;
  const { operations, schema, actions } = request;
  const protocols = await Promise.all([...linkNames, 'phone-patch'].map(async protocol => {
    const account = await api.follow(resource, 'rpt:' + protocol, { signal });
    return [protocol, api.links(account, 'item').length > 0];
  }));
  const configured = new Map(protocols);
  const links = linkNames.some(name => configured.get(name));
  const phone = configured.get('phone-patch');
  const choices = [...actions].flatMap(([name, variants]) => {
    if (!commands.has(name) || (name.startsWith('phone_') && !phone)) return [];
    if (name === 'connect' || name === 'connect_permanent') return links ? variants : [];
    if (name === 'rx_mute_toggle') return variants.filter(variant => phone || variant.properties.target?.const !== 'phone_patch');
    return variants;
  });
  if (!choices.length) return;
  return { operations, schema: { ...schema, type: 'object', properties: { action: { oneOf: choices } } } };
}

function OperationForm({ api, entry, controls, resource, status, t, label, onComplete }) {
  const [draft, setDraft] = useState({});
  const [receipt, setReceipt] = useState(null);
  const [error, setError] = useState(null);
  const [busy, setBusy] = useState(false);
  const [reviewed, setReviewed] = useState(null);
  const action = useRef(null);
  const submitButton = useRef(null);
  const returnToSubmit = useRef(false);
  useEffect(() => () => action.current?.abort(), []);
  useEffect(() => {
    if (busy) return;
    const restore = reviewed || returnToSubmit.current;
    returnToSubmit.current = false;
    const button = submitButton.current;
    if (!error && restore && button && button.ownerDocument.activeElement === button.ownerDocument.body) {
      button.focus();
    }
  }, [busy, error, reviewed]);
  const submit = async event => {
    event.preventDefault();
    if (!draft.action?.action || busy) return;
    const controller = new AbortController();
    const { signal } = controller;
    action.current = controller;
    setBusy(true);
    setError(null);
    if (reviewed) {
      const button = submitButton.current;
      returnToSubmit.current = button === button?.ownerDocument.activeElement;
      setReviewed(null);
      setReceipt(null);
    }
    try {
      const active = operationOwner(await api.get(status.url, { signal }));
      if (!active || reviewed && !sameOperationOwner(reviewed, active)) {
        setError({ status: 409 });
        onComplete();
        return;
      }
      if (!reviewed) {
        setReviewed({ owner_generation: active.owner_generation, active_revision: active.active_revision });
        return;
      }
      await submitPortOperation(api, entry, controls.operations, {
        action: draft.action, targets: [resource.body.id], expected_active_revision: active.active_revision,
      }, signal, setReceipt);
      onComplete();
    } catch (error) {
      if (!signal.aborted) setError(error);
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  };
  return <section>
    <h3>{t('connections-actions')}</h3>
    <Feedback error={error} t={t} />
    {receipt && <div role={operationNeedsAttention(receipt.state) ? 'alert' : undefined}>
      <p>{t('connections-receipt', { state: label({ key: 'state', value: receipt.state }) ?? publicName(receipt.state) ?? t('config-not-set') })}</p>
      {receipt.outcomes?.map(({ target, outcome }) => <p key={target}>
        {label({ key: 'outcome', value: outcome }) ?? publicName(outcome) ?? t('config-not-set')}
      </p>)}
    </div>}
    <form onSubmit={submit}>
      <fieldset disabled={busy}>
        <legend>{t('connections-operation')}</legend>
        <ProfileFields schema={controls.schema} draft={draft} profile="operation" t={t} label={label}
          api={api} base={status.url} editableAll update={(path, value) => {
            setReviewed(null);
            setDraft(current => setField(current, path, value));
          }} />
        {reviewed && <p>{t('connections-operation-confirm')}</p>}
        <button ref={submitButton} type="submit" disabled={!draft.action?.action}>
          {t(reviewed ? 'connections-action-submit' : 'connections-action-review')}
        </button>
        {reviewed && <button type="button" onClick={() => {
          setReviewed(null);
          submitButton.current?.focus();
        }}>{t('config-cancel')}</button>}
      </fieldset>
    </form>
  </section>;
}

/** Show current peers and callers and check owner admission before a deliberate live action. */
export function Connections({ api, entry, scope, t, label }) {
  const [refresh, setRefresh] = useState(0);
  const result = useRead(async signal => {
    const resource = await scopeResource(api, entry, scope, signal);
    return { resource, status: await api.follow(resource, 'rpt:status', { signal }) };
  }, [api, entry, scope]);
  const status = result.data?.status;
  const connections = useRead(signal => status ? Promise.all([
    roster(api, status, 'rpt:peers', signal), roster(api, status, 'rpt:calls', signal),
  ]) : undefined, [api, status, refresh]);
  const controls = useRead(signal => status
    ? operationControls(api, entry, result.data.resource, status, signal) : undefined,
  [api, entry, status]);
  if (!status) return <Progress t={t} result={result} />;
  return <>
    <button type="button" onClick={() => setRefresh(value => value + 1)}>{t('connections-refresh')}</button>
    {connections.data ? <>
      <ConnectionsTable rows={connections.data[0]} title="connections-peers" label={label} t={t} />
      <ConnectionsTable rows={connections.data[1]} title="connections-calls" label={label} t={t} />
    </> : <Progress t={t} result={connections} />}
    {controls.data ? <OperationForm api={api} entry={entry} controls={controls.data}
      resource={result.data.resource} status={status} t={t} label={label}
      onComplete={() => setRefresh(value => value + 1)} /> : <Progress t={t} result={controls} />}
  </>;
}
