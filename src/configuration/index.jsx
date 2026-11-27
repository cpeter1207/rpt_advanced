import { useEffect, useRef, useState } from 'react';
import { actionVariants, fieldDefault, schemaNode, setField } from './authoring.js';
import { ProfileFields } from './fields.jsx';
import { Activation, Editor, Feedback, editorData, scopeResource, useRead } from './resource.jsx';

function Progress({ result, t }) {
  if (result.error) return <Feedback error={result.error} t={t} />;
  return <p role="status">{t(Object.hasOwn(result, 'data') ? 'config-unavailable' : 'config-loading')}</p>;
}

function localName(resource, fallback) {
  return resource?.body?.configuration?.name ?? resource?.body?.key ?? fallback;
}

function childSections(api, resource, label) {
  const navigation = new Set(['rpt:sections', 'rpt:changes', 'rpt:status', 'rpt:effective', 'rpt:source',
    'rpt:maintenance', 'rpt:start-macro', 'rpt:end-macro', 'rpt:warning-macro']);
  const known = Object.keys(resource.body._links ?? {}).flatMap(rel => {
    const name = navigation.has(rel) || !rel.startsWith('rpt:') ? undefined : label({ key: rel });
    return name ? api.links(resource, rel).map(url => [url, name]) : [];
  });
  const allowed = new Set(api.links(resource, 'rpt:sections'));
  return [...new Map(known.filter(([url]) => !allowed.size || allowed.has(url)))];
}

/** Load each resource on opening its disclosure, preserving siblings' drafts. */
function Branch({ api, entry, url, name, label, t, onSaved, ancestors = [] }) {
  const [opened, setOpened] = useState(false);
  const [version, setVersion] = useState(0);
  const disclosure = useRef(null);
  const result = useRead(signal => opened ? api.get(url, { signal }) : undefined, [api, url, opened, version]);
  const resource = result.data;
  return <details onToggle={event => { if (event.currentTarget.open) setOpened(true); }}>
    <summary ref={disclosure}>{localName(resource, name)}</summary>
    {opened && (resource ? <ResourceCard key={version} api={api} entry={entry} resource={resource} t={t} label={label}
      ancestors={ancestors} onSaved={(receipt, method) => {
        onSaved(receipt, method);
        const relation = method === 'POST' ? 'up' : 'self';
        if (api.links(receipt, relation).includes(url)) {
          const summary = disclosure.current;
          const focused = summary?.ownerDocument.activeElement;
          if (summary && (focused === summary.ownerDocument.body || summary.parentElement.contains(focused))) {
            summary.focus();
          }
          setVersion(value => value + 1);
        }
      }} /> : <Progress t={t} result={result} />)}
  </details>;
}

function Creation({ api, entry, resource, t, label, onSaved }) {
  const [open, setOpen] = useState(false);
  const result = useRead(signal => open ? editorData(api, entry, resource, signal, true) : undefined,
    [api, entry, resource, open]);
  return <details onToggle={event => setOpen(event.currentTarget.open)}>
    <summary>{t('config-create-member')}</summary>
    {open && (result.data?.schema
      ? <Editor api={api} entry={entry} initial={resource} info={result.data} create t={t} label={label} onSaved={onSaved} />
      : <Progress t={t} result={result} />)}
  </details>;
}

function ResourceCard({ api, entry, resource, t, label, onSaved, ancestors = [] }) {
  const result = useRead(signal => editorData(api, entry, resource, signal), [api, entry, resource]);
  const state = result.data;
  const items = api.links(resource, 'item');
  const canonical = api.links(resource, 'self')[0] ?? resource.url;
  const lineage = [...ancestors, canonical];
  const members = items.filter(url => !lineage.includes(url));
  const sections = childSections(api, resource, label).filter(([url]) => !lineage.includes(url));
  const inspect = () => {
    if (!state) return <Progress t={t} result={result} />;
    if (!state.schema || (!state.schema.properties && state.schema.readOnly)) return null;
    return <Editor api={api} entry={entry} initial={resource} info={state} t={t} label={label} onSaved={onSaved} />;
  };
  return <>
    {inspect()}
    {members.length > 0 && <ul>{members.map(url => <li key={url}>
      <Branch api={api} entry={entry} url={url} name={new URL(url).pathname.split('/').at(-2)}
        t={t} label={label} onSaved={onSaved} ancestors={lineage} />
    </li>)}</ul>}
    {state?.methods.has('POST') && <Creation api={api} entry={entry} resource={resource}
      t={t} label={label} onSaved={onSaved} />}
    {sections.length > 0 && <section>
      <h3>{t('config-sections')}</h3>
      {sections.map(([url, name]) => <Branch key={url} api={api} entry={entry} url={url} name={name}
        t={t} label={label} onSaved={onSaved} ancestors={lineage} />)}
    </section>}
  </>;
}

/** Browse the selected scope's authoring graph and maintain resource-local drafts. */
export function Configuration({ api, entry, scope, t, label }) {
  return <ScopeConfiguration key={scope} api={api} entry={entry} scope={scope} t={t} label={label} />;
}

function ScopeConfiguration({ api, entry, scope, t, label }) {
  const [receipt, setReceipt] = useState(null);
  const [version, setVersion] = useState(0);
  const result = useRead(signal => scopeResource(api, entry, scope, signal), [api, entry, scope, version]);
  const onSaved = (accepted) => {
    setReceipt(accepted);
    if (api.links(accepted, 'self').includes(result.data?.url)) setVersion(value => value + 1);
  };
  const [ports] = api.links(entry, 'rpt:ports');
  return <>
    {receipt && <Activation api={api} receipt={receipt} t={t} />}
    {result.data ? <ResourceCard key={version} api={api} entry={entry} resource={result.data} t={t} label={label} onSaved={onSaved} />
      : <Progress result={result} t={t} />}
    {scope === 'site' && ports && <Branch api={api} entry={entry} url={ports} name={t('config-ports')}
      label={label} t={t} onSaved={onSaved} />}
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

function ConnectionsTable({ rows, title, t, label }) {
  return <section>
    <h3>{t(title)}</h3>
    {!rows.length && <p>{t('connections-no-active')}</p>}
    {rows.map((row, index) => {
      const { node, call_id: call, media_binding: binding } = row;
      const keys = ['type', 'direction', 'state', 'phase', 'mode', 'muted', 'active', 'permanent', 'transmit_keyed'];
      return <dl key={binding ?? call ?? (row.type + ':' + (node ?? index))}>
        <dt>{t('connections-identity')}</dt><dd>{node ?? call ?? binding ?? t('config-not-set')}</dd>
        {keys.filter(key => row[key] != null).map(key => <div key={key}>
          <dt>{label({ key }) ?? key}</dt>
          <dd>{label({ key, value: row[key] }) ??
            (typeof row[key] === 'boolean' ? t(row[key] ? 'config-on' : 'config-off') : row[key])}</dd>
        </div>)}
      </dl>;
    })}
  </section>;
}

async function operationControls(api, entry, resource, status, signal) {
  const operations = await api.follow(entry, 'rpt:operations', { signal });
  const previewId = '00000000-0000-4000-8000-000000000000';
  const [template] = api.links(operations, 'rpt:request', { request: previewId });
  if (!template || !(await api.methods(entry, template)).has('PUT')) return;
  const schema = await api.requestSchema(entry, template, 'PUT', { signal });
  const action = schemaNode(schema, schema?.properties?.configuration)?.properties?.action;
  const active = status?.body.status;
  if (!active?.active_revision || active.owner_generation == null) return;
  const protocols = await Promise.all([...linkNames, 'phone-patch'].map(async protocol => {
    const account = await api.follow(resource, 'rpt:' + protocol, { signal });
    return [protocol, api.links(account, 'item').length > 0];
  }));
  const configured = new Map(protocols);
  const links = linkNames.some(name => configured.get(name));
  const phone = configured.get('phone-patch');
  const choices = [...actionVariants(schema, action)].flatMap(([name, variants]) => {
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
  useEffect(() => () => action.current?.abort(), []);
  useEffect(() => {
    const button = submitButton.current;
    if (!busy && reviewed && button && button.ownerDocument.activeElement === button.ownerDocument.body) {
      button.focus();
    }
  }, [busy, reviewed]);
  const submit = async event => {
    event.preventDefault();
    if (!draft.action?.action || busy) return;
    const controller = new AbortController();
    const { signal } = controller;
    action.current = controller;
    setBusy(true);
    setError(null);
    if (reviewed) {
      setReviewed(null);
      setReceipt(null);
    }
    try {
      const freshStatus = await api.get(status.url, { signal });
      const active = freshStatus.body.status;
      if (!active?.active_revision || active.owner_generation == null ||
        (reviewed && (active.owner_generation !== reviewed.owner_generation ||
          active.active_revision !== reviewed.active_revision))) {
        setError({ status: 409 });
        onComplete();
        return;
      }
      if (!reviewed) {
        setReviewed({ owner_generation: active.owner_generation, active_revision: active.active_revision });
        return;
      }
      const request = globalThis.crypto.randomUUID();
      const [target] = api.links(controls.operations, 'rpt:request', { request });
      const payload = { configuration: {
        submitted: true, action: draft.action, targets: [resource.body.id], expected_active_revision: active.active_revision,
      } };
      let result = await api.write(entry, target, 'PUT', { create: true, body: payload, signal });
      setReceipt(result.body.receipt);
      for (let attempt = 0; attempt < 12 && result.body.receipt?.state === 'submitted'; attempt++) {
        await new Promise(resolve => setTimeout(resolve, 500));
        signal.throwIfAborted();
        result = await api.follow(result, 'self', { signal }) ?? await api.get(target, { signal });
        setReceipt(result.body.receipt);
      }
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
    {receipt && <div role="status">
      <p>{t('connections-receipt', { state: label({ key: 'state', value: receipt.state }) ?? receipt.state })}</p>
      {receipt.outcomes?.map(({ target, outcome, result }) => <div key={target}>
        <p>{label({ key: 'outcome', value: outcome }) ?? outcome}</p>
        {result && <pre>{JSON.stringify(result, null, 2)}</pre>}
      </div>)}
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
        {reviewed && <button type="button" onClick={() => setReviewed(null)}>{t('config-cancel')}</button>}
      </fieldset>
    </form>
  </section>;
}

/** Show current peers and callers and check owner admission before a deliberate live action. */
export function Connections({ api, entry, scope, t, label }) {
  return <ScopeConnections key={scope} api={api} entry={entry} scope={scope} t={t} label={label} />;
}

function ScopeConnections({ api, entry, scope, t, label }) {
  const [refresh, setRefresh] = useState(0);
  const result = useRead(async signal => {
    if (scope === 'site') return undefined;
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
  if (scope === 'site') return <p>{t('connections-select-port')}</p>;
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
