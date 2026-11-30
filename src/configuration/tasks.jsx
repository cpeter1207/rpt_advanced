import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { publicName } from '../display-names.js';
import { PortTuningReadout } from '../front-panel/index.jsx';
import { collections, configurationMenu, portOnlyTasks, protocols, relationName, taskOptions } from './navigation.js';
import { settingsRevisionMatches } from './authoring.js';
import { Editor, Feedback, editorData, scopeResource, useRead } from './resource.jsx';
import { GeneralEditors } from './general-actions.jsx';
import { SettingsModal } from './modal.jsx';

const generalRadioFields = new Set(['duplex_mode', 'parrot']);
const rigTimingFields = new Set(['offset_magnitude_mhz', 'startup_memory', 'scan_fast_ms', 'scan_medium_ms',
  'scan_slow_ms', 'status_snapshot_interval_ms', 'tune_duration_ms']);
const onlyRadioFields = allowed => path => path.length === 1 || allowed.has(path[1])
  || allowed === rigTimingFields && path[1] === 'timing' && (path.length === 2 || allowed.has(path[2]));
const newMember = Symbol('new collection member');
const portOnlyPaths = {
  interface: ['/configuration'],
  control: ['/configuration/backend', '/configuration/hamlib', '/configuration/access', '/configuration/enabled'],
  allstarlink: ['/configuration/callsign', '/configuration/node_number'],
  echolink: ['/configuration/callsign', '/configuration/node_number'],
  'phone-patch': ['/configuration/provider'],
  'rx-signaling': [
    '/configuration/squelch/source', '/configuration/squelch/pin', '/configuration/squelch/scancode',
    '/configuration/squelch/inverted', '/configuration/ctcss/source', '/configuration/ctcss/pin',
    '/configuration/ctcss/inverted',
  ],
  'tx-signaling': [
    '/configuration/ptt/source', '/configuration/ptt/pin', '/configuration/ptt/inverted',
    '/configuration/ctcss/source', '/configuration/ctcss/output',
    '/configuration/dcs/source', '/configuration/dcs/output',
  ],
  'tx-audio': ['/configuration/output_a_assignment', '/configuration/output_b_assignment'],
};
const relations = (api, resource, name) => api.links(resource, 'rpt:' + name);

const internalUri = /^(?:[a-z][a-z\d+.-]*:\/\/|urn:|file:|\.{0,2}\/)/i;

function memberName(resource, fallback) {
  const { name, label, callsign, node_number } = resource.body.configuration ?? resource.body.effective ?? {};
  const candidates = [name, label, callsign, node_number, resource.body.key]
    .filter(value => typeof value !== 'string' || !internalUri.test(value.trim()));
  return publicName(...candidates) ?? fallback;
}

export function Progress({ result, t }) {
  if (result.error) return <Feedback error={result.error} t={t} />;
  return Object.hasOwn(result, 'data') ? <p role="alert">{t('config-unavailable')}</p> : <p>{t('config-loading')}</p>;
}

// Loading a different route hides visited editors without losing their drafts or reviewed ETags.
function useVisited(active) {
  const [visited, setVisited] = useState(() => new Set());
  useEffect(() => {
    if (active !== undefined) {
      setVisited(previous => previous.has(active) ? previous : new Set(previous).add(active));
    }
  }, [active]);
  return key => key === active || visited.has(key);
}

async function members(api, collection, signal, ignoreMissing = false) {
  return (await Promise.all(api.links(collection, 'item').map(async (url) => {
    try {
      return await api.get(url, { signal });
    } catch (error) {
      if (ignoreMissing && error.status === 404) return undefined;
      throw error;
    }
  }))).filter(Boolean);
}

async function siteDefaults(api, entry, task, memberKey, signal) {
  const site = await scopeResource(api, entry, 'site', signal);
  if (!site) throw new Error('Site settings are unavailable');
  if (task === 'metadata') return site;
  const source = await api.follow(site, 'rpt:' + relationName(task), { signal });
  if (collections[task] && source) {
    if (typeof memberKey !== 'string' || !memberKey) throw new Error('The member has no registered key');
    return (await members(api, source, signal)).find(({ body }) => body.key === memberKey);
  }
  return source;
}

function settingsContext(api, entry, resource, scope, task) {
  const settings = portOnlyPaths[task] ? { portOnlyPaths: portOnlyPaths[task] } : {};
  if (scope === 'site' && task !== 'ports') return { scope: 'site', ...settings };
  if (portOnlyTasks.has(task)) return { scope: 'port', ...settings };
  return {
    scope: 'port',
    ...settings,
    loadSiteResource: signal => siteDefaults(api, entry, task === 'ports' ? 'metadata' : task, resource.body.key, signal),
  };
}

function SettingsEditor({ api, entry, resource, scope, task, title, t, label, onSaved, onReadback, onDiscard,
  create = false, inherited, credential = false, previewActive, defaults, removalOnly, eventReferences, Heading = "h2" }) {
  const context = useMemo(() => {
    if (inherited) return { scope: 'port', inherited };
    return create || credential ? undefined : settingsContext(api, entry, resource, scope, task);
  }, [api, entry, resource, scope, task, create, inherited, credential]);
  const result = useRead(signal => editorData(api, entry, resource, signal, create, context),
    [api, entry, resource, create, context]);
  const info = result.data;
  const headingId = useId();
  return <section className="config-settings-editor" aria-labelledby={headingId}>
    <Heading id={headingId}>{title}</Heading>
    {info?.schema && (info.schema.properties || !info.schema.readOnly)
      ? <Editor api={api} entry={entry} initial={resource} info={info} t={t} label={label}
        create={create} onSaved={onSaved} onReadback={onReadback} onDiscard={onDiscard} defaults={defaults}
        removalOnly={removalOnly} eventReferences={eventReferences}
        visiblePath={task === 'rig-timing' ? onlyRadioFields(rigTimingFields)
          : task === 'radio' ? onlyRadioFields(generalRadioFields) : undefined}
        previewActive={previewActive && scope !== 'site' && !credential} DetailHeading={Heading === "h2" ? "h3" : "h4"} /> : <Progress result={result} t={t} />}
  </section>;
}

function SettingsResource({ resource, task, title, t, proxy = false, onReadback, previewActive,
  direct = false, active = true, part, onParts, ...props }) {
  const [credentials] = relations(props.api, resource, 'credentials');
  const [proxyHref] = task === 'echolink' && !proxy ? relations(props.api, resource, 'proxy') : [];
  const credentialTitle = t('config-task-credentials');
  const choices = [
    { key: 'settings', title },
    ...(credentials ? [{ key: 'credentials', title: credentialTitle, href: credentials }] : []),
    ...(proxyHref ? [{ key: 'proxy', title: t('config-task-echo-proxy'), href: proxyHref }] : []),
  ];
  const [localPart, setLocalPart] = useState('settings');
  const requested = direct ? part : localPart;
  const selected = choices.some(choice => choice.key === requested) ? requested : 'settings';
  const visited = useVisited(active ? selected : undefined);
  useEffect(() => {
    if (direct) onParts?.(props.scope, task, credentials ? [{ key: 'credentials', title: credentialTitle }] : []);
  }, [direct, onParts, props.scope, task, credentials, credentialTitle]);

  return <>
    {!direct && choices.length > 1 && <div className="config-resource-parts" role="group"
      aria-label={t('config-task-settings-part', { name: title })}>
      {choices.map(choice => <button type="button" key={choice.key}
        aria-pressed={choice.key === selected} onClick={() => setLocalPart(choice.key)}>{choice.title}</button>)}
    </div>}
    {choices.filter(choice => visited(choice.key)).map(choice =>
      <div key={choice.key} hidden={selected !== choice.key}>
        {choice.key === 'settings'
          ? <SettingsEditor task={task} resource={resource} title={title} t={t} onReadback={onReadback}
              previewActive={previewActive && selected === choice.key} {...props} />
          : <RelatedSettings choice={choice} task={task} t={t} {...props} />}
      </div>)}
  </>;
}

function RelatedSettings({ choice, task, api, t, ...props }) {
  const result = useRead(signal => api.get(choice.href, { signal }), [api, choice.href]);
  if (!result.data) return <Progress result={result} t={t} />;
  const common = { resource: result.data, task, api, t, title: choice.title, ...props };
  return choice.key === 'proxy' ? <SettingsResource {...common} proxy /> : <SettingsEditor {...common} credential />;
}

function CollectionMemberSettings({ resource, ...props }) {
  // A roster refresh can discover a newer version without replacing an open draft.
  const [openedResource] = useState(resource);
  return <SettingsResource resource={openedResource} {...props} />;
}

function InheritedMemberSettings({ collection, resource, ...props }) {
  // Reopening a settings editor starts a new draft. A sibling save does not.
  const [opened] = useState(() => ({ collection, resource }));
  return <SettingsEditor resource={opened.collection} inherited={opened.resource} {...props} create />;
}

async function inheritedMembers(api, collection, authored, signal) {
  try {
    const effective = await api.follow(collection, 'rpt:effective', { signal });
    if (!effective) return [];
    const projected = await members(api, effective, signal);
    if (!settingsRevisionMatches(collection, effective, ...projected)) {
      throw new Error('Inherited settings have a different configuration revision');
    }
    const keys = new Set(authored.map(({ body }) => body.key));
    return projected.filter(item => typeof item.body.key === 'string' && item.body.key
      && !keys.has(item.body.key) && api.links(item, 'rpt:source').length);
  } catch (error) {
    if (error.status === 403) return [];
    throw error;
  }
}

function CollectionSettings({ resource, task, member, title, api, entry, t, scope, visible, onSaved, onMembersReadback,
  onReadback, ...props }) {
  // Mailboxes shadow a complete identity, including its own PIN. They cannot be sparse overrides.
  const inheriting = scope !== 'site' && Object.hasOwn(collections, task) && task !== 'ports' && task !== 'mailboxes';
  const memberKey = item => inheriting && item.body.key ? item.body.key : item.url;
  const [version, setVersion] = useState(0);
  const [current, setCurrent] = useState();
  const [selection, setSelection] = useState(null);
  const [opened, setOpened] = useState(null);
  useEffect(() => { if (!visible) setOpened(null); }, [visible]);
  const add = useRef(null);
  const heading = useRef(null);
  const result = useRead(async signal => {
    const collection = version ? await api.get(resource.url, { signal }) : resource;
    const [items, methods] = await Promise.all([members(api, collection, signal, true), api.methods(entry, collection)]);
    const roster = { version, collection, items, inherited: [], canCreate: methods.has('POST') };
    if (!inheriting) return roster;
    try {
      return { ...roster, inherited: await inheritedMembers(api, collection, items, signal) };
    } catch {
      signal.throwIfAborted();
      return { ...roster, inheritedUnavailable: true };
    }
  }, [api, entry, resource, version, inheriting]);
  // The previous read can still be rendered before the next request starts.
  const refreshed = result.data?.version === version ? result.data : undefined;
  useEffect(() => {
    if (!refreshed) return;
    setCurrent(previous => {
      if (!refreshed.inheritedUnavailable || !previous) return refreshed;
      const authored = new Set(refreshed.items.map(item => item.body.key));
      return { ...refreshed, inherited: previous.inherited.filter(item => !authored.has(item.body.key)) };
    });
    if (refreshed.version) onMembersReadback?.(refreshed.items);
  }, [refreshed, onMembersReadback]);
  const loaded = current?.version === version || (refreshed?.inheritedUnavailable && current)
    ? current : refreshed ?? current;
  if (!loaded) return <Progress result={result} t={t} />;
  const readMember = onReadback && (fresh => {
    setCurrent(previous => {
      const roster = previous ?? loaded;
      return { ...roster, items: roster.items.map(item => item.url === fresh.url ? fresh : item) };
    });
    onReadback(fresh);
  });
  const { collection, items, inherited, canCreate } = loaded;
  const named = [...items, ...inherited].map((resource, index) => ({
    resource, key: memberKey(resource), inherited: inherited.includes(resource),
    title: memberName(resource, t('config-task-unnamed', { number: index + 1 })),
  }));
  const active = named.find(item => item.key === selection) ?? named[0];
  const addTitle = t('config-task-add-' + member);
  const close = () => setOpened(null);
  const retryRoster = () => {
    setVersion(value => value + 1);
    heading.current?.focus();
  };
  const reopen = target => {
    setSelection(previous => previous ?? target);
    retryRoster();
  };
  const changed = target => (receipt, method) => {
    onSaved(receipt, method);
    if (!['POST', 'DELETE'].includes(method)) return;
    if (method === 'DELETE') {
      setCurrent(previous => {
        const roster = previous ?? loaded;
        return { ...roster, items: roster.items.filter(item => memberKey(item) !== target) };
      });
    }
    if (target !== newMember && active?.key === target && inheriting) setSelection(target);
    close();
    setVersion(value => value + 1);
    if (method === 'DELETE') heading.current?.focus();
  };
  const selected = named.find(item => item.key === opened);
  return <section className="config-collection">
    <h2 ref={heading} tabIndex={-1}>{title}</h2>
    {result.error && <Progress result={result} t={t} />}
    {loaded.inheritedUnavailable && <div>
      <p role="alert">{t('config-inherited-list-unavailable')}</p>
      <button type="button" disabled={loaded.version !== version} onClick={retryRoster}>
        {t('config-stale-refresh')}
      </button>
    </div>}
    {named.length > 0 && <>
      <label>
        {t('config-task-choose-member')}
        <select value={active?.resource.url ?? ''} onChange={event => {
          setSelection(named.find(({ resource }) => resource.url === event.target.value)?.key ?? null);
        }}>
          {named.map(({ resource, title }) => <option value={resource.url} key={resource.url}>{title}</option>)}
        </select>
      </label>
      {active && <button type="button" onClick={() => setOpened(active.key)}>{t('config-edit-member', { name: active.title })}</button>}
    </>}
    {canCreate && <button ref={add} type="button" onClick={() => setOpened(newMember)}>{addTitle}</button>}
    {visible && opened === newMember && <SettingsModal title={addTitle} t={t} onClose={close}>
      <SettingsEditor api={api} entry={entry} resource={collection} scope={scope} task={task}
        title={addTitle} t={t} onSaved={changed(newMember)} {...props} Heading="h3" create />
    </SettingsModal>}
    {visible && selected && <SettingsModal title={selected.title} t={t} onClose={close}>
      {selected.inherited
        ? <InheritedMemberSettings api={api} entry={entry} collection={collection} resource={selected.resource}
          scope={scope} task={task} title={selected.title} t={t} onSaved={changed(selected.key)}
          onDiscard={() => reopen(selected.key)} {...props} Heading="h3" />
        : <CollectionMemberSettings api={api} entry={entry} resource={selected.resource} scope={scope} task={task} title={selected.title}
          t={t} onSaved={changed(selected.key)} onReadback={readMember} {...props} Heading="h3" />}
    </SettingsModal>}
    {!named.length && !canCreate && <p>{t('config-task-empty')}</p>}
  </section>;
}

function useEventReferences(task, api, entry, owner, scope, t, label, onSaved) {
  const [version, setVersion] = useState(0);
  const [loaded, setLoaded] = useState();
  const result = useRead(async signal => {
    if (task !== 'events') return;
    return Object.fromEntries(await Promise.all(['macros', 'messages'].map(async kind => {
      const collection = await api.follow(owner, 'rpt:' + kind, { signal });
      if (!collection) return [kind, undefined];
      const [effective, methods] = await Promise.all([
        scope === 'site' ? null : api.follow(collection, 'rpt:effective', { signal }),
        api.methods(entry, collection),
      ]);
      const items = await members(api, effective ?? collection, signal);
      return [kind, { collection, items, canCreate: methods.has('POST') }];
    })));
  }, [task, api, entry, owner, scope, version]);
  useEffect(() => { if (result.data) setLoaded(result.data); }, [result.data]);
  const references = result.data ?? loaded;
  if (task !== 'events' || !references?.macros) return;
  function key(resource) {
    return resource.body.key;
  }
  function options(kind) {
    return (references[kind]?.items ?? []).filter(item => typeof key(item) === 'string' && key(item)).map(item => ({
      key: key(item), title: memberName(item, key(item)), resource: item,
    }));
  }
  function settings(resource) {
    return resource.body.effective ?? resource.body.configuration;
  }
  function warningAction({ key, resource }) {
    return {
      action: 'message', message: '{ ' + key + ' }',
      destination: settings(resource)?.playback?.destination ?? 'local',
    };
  }
  function uses(macro, action) {
    const row = settings(macro.resource)?.actions;
    const value = row?.[0];
    return row?.length === 1 && value?.action === action.action && value.message === action.message
      && value.destination === action.destination && value.parameter === undefined;
  }
  const macros = options('macros');
  const messages = options('messages');
  const currentMessage = macro => messages.find(message => {
    const selected = macros.find(item => item.key === macro);
    return selected && uses(selected, warningAction(message));
  })?.key;
  const refresh = () => setVersion(value => value + 1);
  async function configureWarning(message, signal) {
    const action = warningAction(message);
    const fallbackMacro = macros.find(macro => uses(macro, action));
    if (fallbackMacro) return fallbackMacro.key;
    const { collection } = references.macros;
    const fresh = await api.get(collection.url, { signal });
    const authored = (await members(api, fresh, signal)).map(resource => ({ key: key(resource), resource }));
    const existing = authored.find(macro => uses(macro, action));
    if (existing) return existing.key;
    const names = new Set([...macros, ...authored].map(macro => macro.key));
    const base = ('warning-' + message.key).slice(0, 63);
    let candidate = base;
    for (let count = 2; names.has(candidate); count++) {
      const suffix = '-' + count;
      candidate = base.slice(0, 63 - suffix.length) + suffix;
    }
    const receipt = await api.write(entry, fresh, 'POST', { etag: fresh.etag, signal,
      body: { key: candidate, configuration: { actions: [action] } } });
    onSaved(receipt, 'POST');
    refresh();
    return candidate;
  }
  return {
    macros, currentMessage, configureWarning,
    messages: references.macros.canCreate ? messages : messages.filter(message =>
      macros.some(macro => uses(macro, warningAction(message)))),
    create(kind, close, select, fail) {
      const source = references[kind];
      if (!source?.canCreate) return;
      const title = t(kind === 'macros' ? 'config-task-add-macro' : 'config-task-add-message');
      return <SettingsModal title={title} t={t} onClose={close}>
        <SettingsEditor api={api} entry={entry} resource={source.collection} scope={scope} task={kind}
          title={title} t={t} label={label} create Heading="h3" onSaved={async (receipt, method) => {
            onSaved(receipt, method);
            try {
              const target = api.links(receipt, 'self')[0] ?? receipt.location;
              const resource = await api.get(target);
              const created = key(resource);
              if (typeof created !== 'string' || !created) throw new Error('Configured item has no logical key');
              select({ key: created, resource });
            } catch (error) {
              fail(error);
            }
            refresh();
            close();
          }} />
      </SettingsModal>;
    },
    canCreate(kind) { return references[kind]?.canCreate && (kind !== 'messages' || references.macros.canCreate); },
  };
}

function TaskEditor({ task, api, t, onMembersReadback, active, part, onParts, owner, ...props }) {
  const eventReferences = useEventReferences(task.key, api, props.entry, owner, props.scope, t, props.label, props.onSaved);
  const result = useRead(signal => task.resource ?? api.get(task.href, { signal }), [api, task.resource, task.href]);
  if (!result.data) return <Progress result={result} t={t} />;
  const common = { resource: result.data, task: task.key, title: task.title, api, t, eventReferences, ...props };
  return task.member ? <CollectionSettings {...common} visible={active} member={task.member} onMembersReadback={onMembersReadback} />
    : <SettingsResource direct active={active} part={part} onParts={onParts} previewActive={active} {...common} />;
}

/** Reuse port authoring in the home screen's create and remove dialogs. */
export function PortHomeAction({ action, port, api, entry, t, label, onPortsReadback, onClose }) {
  const create = action === 'add';
  const result = useRead(signal => create ? api.follow(entry, 'rpt:ports', { signal })
    : api.get(port.url, { signal }), [api, entry, create, port]);
  const title = t(create ? 'config-task-add-port' : 'config-remove-port');
  const [readbackError, setReadbackError] = useState();
  const saved = async () => {
    try {
      const collection = await api.follow(entry, 'rpt:ports');
      onPortsReadback?.(await members(api, collection, undefined, true));
      onClose();
    } catch (error) {
      setReadbackError(error);
    }
  };
  return <SettingsModal title={title} t={t} onClose={onClose}>
    {readbackError ? <>
      <Feedback error={readbackError} t={t} />
      <button type="button" onClick={saved}>{t('config-stale-refresh')}</button>
    </> : result.data ? <SettingsEditor api={api} entry={entry} resource={result.data}
      scope={create ? 'site' : port.body.id} task="ports" title={title}
      t={t} label={label} onSaved={saved} create={create} removalOnly={!create} Heading="h3" />
      : <Progress result={result} t={t} />}
  </SettingsModal>;
}

function Accounts({ tasks, api, entry, owner, scope, t, label, active, onSaved }) {
  const [version, setVersion] = useState(0);
  const [opened, setOpened] = useState(null);
  useEffect(() => { if (!active) setOpened(null); }, [active]);
  const [retained, setRetained] = useState();
  const table = useRef(null);
  const restoreFocus = useRef(false);
  useEffect(() => {
    if (!opened && restoreFocus.current) {
      restoreFocus.current = false;
      table.current?.focus();
    }
  }, [opened]);
  const result = useRead(signal => Promise.all(tasks.map(async task => {
    const collection = await api.get(task.href, { signal });
    const [items, methods] = await Promise.all([members(api, collection, signal, true), api.methods(entry, collection)]);
    return { task, collection, items, canCreate: methods.has('POST') };
  })), [api, entry, tasks, version]);
  useEffect(() => { if (result.data) setRetained(result.data); }, [result.data]);
  const rows = result.data ?? retained;
  if (!rows) return <Progress result={result} t={t} />;
  const saved = (receipt, method) => {
    onSaved(receipt, method);
    restoreFocus.current = true;
    setOpened(null);
    setVersion(value => value + 1);
  };
  const portCallsign = owner.body.configuration?.callsign;
  const account = opened && rows.find(({ task }) => task.key === opened.task);
  const resource = opened?.resource;
  return <section aria-label={t('config-task-accounts')}>
    {result.error && <Progress result={result} t={t} />}
    <table className="status-table config-accounts-table" ref={table} tabIndex={-1}>
      <thead><tr>
        <th scope="col">{t('config-account-type')}</th>
        <th scope="col" className="config-account-number">{t('config-account-number')}</th>
        <th scope="col">{t('config-account-action')}</th>
      </tr></thead>
      <tbody>{rows.map(({ task, items, canCreate }) => <tr key={task.key}>
        <th scope="row">{task.title}</th>
        <td className="config-account-number">{items.map(({ body }) => {
          const { node_number, provider } = body.configuration ?? {};
          return node_number ?? (/^\+?[0-9]+$/.test(provider?.username || '') ? provider.username : undefined);
        })
          .filter(value => typeof value === 'string' || typeof value === 'number')
          .map(value => publicName(value)).filter(Boolean).join(', ') || '—'}</td>
        <td>{items.length ? items.map(item => <button type="button" key={item.url}
          onClick={() => setOpened({ task: task.key, resource: item })}>
          {t('config-edit-member', { name: items.length > 1 ? memberName(item, task.title) : task.title })}
        </button>) : canCreate && <button type="button" disabled={!result.data} onClick={() => setOpened({ task: task.key })}>
          {t('config-task-add-' + task.key)}
        </button>}</td>
      </tr>)}</tbody>
    </table>
    {active && account && <SettingsModal title={resource ? t('config-edit-member', { name: account.task.title })
      : t('config-task-add-' + account.task.key)} t={t} onClose={() => setOpened(null)}>
      {resource ? <SettingsResource api={api} entry={entry} resource={resource} scope={scope} task={account.task.key}
        title={account.task.title} t={t} label={label} onSaved={saved}
        onReadback={() => setVersion(value => value + 1)} Heading="h3" />
        : <SettingsEditor api={api} entry={entry} resource={account.collection} scope={scope} task={account.task.key}
          title={account.task.title} t={t} label={label} onSaved={saved} create Heading="h3"
          defaults={draft => {
            if (typeof portCallsign !== 'string' || !portCallsign || account.task.key === 'phone-patch') return draft;
            const callsign = account.task.key === 'echolink' ? portCallsign.replaceAll('/', '-')
              : portCallsign.replaceAll('-', '/');
            return { ...draft, configuration: { ...draft.configuration, callsign } };
          }} />}
    </SettingsModal>}
  </section>;
}

function ProtocolAccounts({ api, entry, owner, scope, t, label, active, onSaved }) {
  const pending = useRead(signal => api.follow(owner, 'rpt:protocols', { signal }), [api, owner]);
  const tasks = useMemo(() => taskOptions(api, entry, owner, scope, 'accounts', [...protocols], t, label, pending.data),
    [api, entry, owner, scope, t, label, pending.data]);
  return tasks.length ? <Accounts api={api} entry={entry} owner={owner} scope={scope} t={t}
    label={label} active={active} tasks={tasks} onSaved={onSaved} /> : <Progress result={pending} t={t} />;
}

export function ConfigurationTasks({ api, entry, owner, scope, t, label, activity, statusLocale,
  task = 'metadata', part, onParts, onSaved, onMetadataReadback, onPortsReadback }) {
  const menu = configurationMenu(api, entry, owner, scope, t, label);
  const selected = menu.some(group => group.choices.some(choice => choice.key === task)) ? task : 'metadata';
  const visited = useVisited(selected);
  const [savedOwnerName, setSavedOwnerName] = useState();
  const fallback = t(scope === 'site' ? 'config-task-site-settings' : 'config-task-port-settings');
  const ownerTitle = savedOwnerName ?? memberName(owner, fallback);
  function updateOwner(fresh) {
    setSavedOwnerName(memberName(fresh, fallback));
    onMetadataReadback?.(fresh);
  }
  return <>
    <p>{t('config-task-scope', { name: ownerTitle })}</p>
    {menu.flatMap(({ family, choices }) => choices.filter(choice => visited(choice.key)).map(choice => {
      const active = choice.key === selected;
      const editors = (choice.editors ?? [choice]).map(editor =>
        <TaskEditor key={editor.key} task={editor} api={api} entry={entry} owner={owner} scope={scope} t={t} label={label}
          onSaved={onSaved} active={active} part={active && editor.key === selected ? part : undefined} onParts={onParts}
          onReadback={editor.key === 'metadata' ? updateOwner : editor.key === 'ports' ? onMetadataReadback : undefined}
          onMembersReadback={editor.key === 'ports' ? onPortsReadback : undefined} />);
      return <div key={choice.key} hidden={!active}>
        {active && family === 'radio' && !part && activity &&
          <PortTuningReadout task={choice.key} status={activity} portId={scope} locale={statusLocale} t={t} />}
        {choice.key === 'accounts'
          ? <ProtocolAccounts active={active} api={api} entry={entry} owner={owner} scope={scope} t={t} label={label} onSaved={onSaved} />
          : choice.editors?.length > 1 ? <GeneralEditors t={t}>{editors}</GeneralEditors> : editors}
      </div>;
    }))}
  </>;
}
