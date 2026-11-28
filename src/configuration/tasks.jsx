import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { publicName } from '../display-names.js';
import { PortTuningReadout } from '../front-panel/index.jsx';
import { settingsRevisionMatches } from './authoring.js';
import { Editor, Feedback, editorData, scopeResource, useRead } from './resource.jsx';

const groups = [
  ['general', []],
  ['radio', ['radio', 'control', 'limits', 'power', 'interface', 'rx-signaling', 'tx-signaling',
    'rx-audio', 'tx-audio', 'peer-audio']],
  ['memories', ['memories', 'scan-lists']],
  ['accounts', ['allstarlink', 'echolink', 'phone-patch', 'permanent-groups']],
  ['automation', ['command', 'macros', 'events', 'mailboxes', 'messages', 'identifiers',
    'announcements', 'tails', 'courtesies', 'telemetry-settings']],
  ['equipment', ['sensors', 'inputs', 'outputs', 'alarms', 'fans']],
];
const collections = {
  ports: 'port', 'permanent-groups': 'permanent-group', macros: 'macro', events: 'event',
  mailboxes: 'mailbox', messages: 'message', identifiers: 'identifier', announcements: 'announcement',
  tails: 'tail', courtesies: 'courtesy', sensors: 'sensor', inputs: 'input', outputs: 'output',
  alarms: 'alarm', fans: 'fan',
};
const protocols = new Set(['allstarlink', 'echolink', 'phone-patch']);
const newMember = Symbol('new collection member');
const portOnlyTasks = new Set([...protocols, 'control', 'interface']);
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
const taskNames = {
  radio: 'config-task-radio-settings', control: 'config-task-rig-control',
  limits: 'config-task-frequency-limits', power: 'config-task-transmit-power',
  command: 'config-task-dtmf-settings', identifiers: 'config-task-identifiers',
  'phone-patch': 'config-task-phone-patch',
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

function useChoices(first) {
  const [selected, setSelected] = useState();
  const [visited, setVisited] = useState(() => new Set());
  const active = selected ?? first;
  function choose(next) {
    if (active !== undefined) setVisited(current => new Set(current).add(active));
    setSelected(next);
  }
  return { active, choose, visited: key => key === active || visited.has(key) };
}

function Choices({ choices, selection, caption, children }) {
  return <>
    {choices.length > 1 && <label>
      {caption}
      <select value={selection.active} onChange={event => selection.choose(event.target.value)}>
        {choices.map(({ key, title }) => <option key={key} value={key}>{title}</option>)}
      </select>
    </label>}
    {choices.filter(({ key }) => selection.visited(key)).map(choice =>
      <div key={choice.key} hidden={choice.key !== selection.active}>{children(choice)}</div>)}
  </>;
}

function taskOptions(api, entry, owner, scope, family, names, t, label, protocolRoot) {
  if (family === 'general') {
    const [ports] = scope === 'site' ? relations(api, entry, 'ports') : [];
    return [
      { key: 'metadata', title: t(scope === 'site' ? 'config-task-site-settings' : 'config-task-port-settings'),
        resource: owner },
      ...(ports ? [{ key: 'ports', title: t('config-ports'), href: ports, member: 'port' }] : []),
    ];
  }
  return names.flatMap(key => {
    const [href] = [...relations(api, owner, key), ...relations(api, protocolRoot, key)];
    if (!href) return [];
    const title = taskNames[key] ? t(taskNames[key]) : label({ key: 'rpt:' + key });
    return [{ key, title, href, member: collections[key] ?? (protocols.has(key) ? key : undefined) }];
  });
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
  const source = await api.follow(site, 'rpt:' + task, { signal });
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
  create = false, inherited, credential = false, previewActive, Heading = "h2" }) {
  const context = useMemo(() => {
    if (inherited) return { scope: 'port', inherited };
    return create || credential ? undefined : settingsContext(api, entry, resource, scope, task);
  }, [api, entry, resource, scope, task, create, inherited, credential]);
  const result = useRead(signal => editorData(api, entry, resource, signal, create, context),
    [api, entry, resource, create, context]);
  const info = result.data;
  return <section className="config-settings-editor">
    <Heading>{title}</Heading>
    {info?.schema && (info.schema.properties || !info.schema.readOnly)
      ? <Editor api={api} entry={entry} initial={resource} info={info} t={t} label={label}
        create={create} onSaved={onSaved} onReadback={onReadback} onDiscard={onDiscard}
        previewActive={previewActive && scope !== 'site' && !credential} DetailHeading={Heading === "h2" ? "h3" : "h4"} /> : <Progress result={result} t={t} />}
  </section>;
}

function SettingsResource({ resource, task, title, t, proxy = false, onReadback, previewActive, ...props }) {
  const [credentials] = relations(props.api, resource, 'credentials');
  const [proxyHref] = task === 'echolink' && !proxy ? relations(props.api, resource, 'proxy') : [];
  const choices = [
    { key: 'settings', title },
    ...(credentials ? [{ key: 'credentials', title: t('config-task-credentials'), href: credentials }] : []),
    ...(proxyHref ? [{ key: 'proxy', title: t('config-task-echo-proxy'), href: proxyHref }] : []),
  ];
  const selection = useChoices('settings');
  return <Choices caption={t('config-task-settings-part', { name: title })} choices={choices} selection={selection}>
    {choice => choice.key === 'settings'
      ? <SettingsEditor task={task} resource={resource} title={title} t={t} onReadback={onReadback}
          previewActive={previewActive && selection.active === choice.key} {...props} />
      : <RelatedSettings choice={choice} task={task} t={t} {...props} />}
  </Choices>;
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

function CollectionSettings({ resource, task, member, title, api, entry, t, scope, onSaved, onMembersReadback,
  onReadback, ...props }) {
  // Mailboxes shadow a complete identity, including its own PIN. They cannot be sparse overrides.
  const inheriting = scope !== 'site' && Object.hasOwn(collections, task) && task !== 'ports' && task !== 'mailboxes';
  const memberKey = item => inheriting && item.body.key ? item.body.key : item.url;
  const [version, setVersion] = useState(0);
  const [current, setCurrent] = useState();
  const [selection, setSelection] = useState(null);
  const [visited, setVisited] = useState(() => new Set());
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
  const active = selection === newMember || named.some(item => item.key === selection)
    || (inheriting && loaded.version !== version && selection !== null) ? selection : named[0]?.key;
  const activeUrl = named.find(item => item.key === active)?.resource.url ?? '';
  const addTitle = t('config-task-add-' + member);
  const activate = next => {
    if (active) setVisited(value => new Set(value).add(active));
    setSelection(next);
  };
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
    if (inheriting && target !== newMember) {
      // Keep the logical selection while the effective and authored member URLs change.
      if (active === target) setSelection(previous => previous ?? target);
    } else {
      setSelection(previous => previous === target ? null : previous);
      setVisited(previous => {
        const remaining = new Set(previous);
        remaining.delete(target);
        return remaining;
      });
    }
    setVersion(value => value + 1);
    if (active === target) (target === newMember ? add.current : heading.current)?.focus();
  };
  return <section className="config-collection">
    <h2 ref={heading} tabIndex={-1}>{title}</h2>
    {result.error && <Progress result={result} t={t} />}
    {loaded.inheritedUnavailable && <div>
      <p role="alert">{t('config-inherited-list-unavailable')}</p>
      <button type="button" disabled={loaded.version !== version} onClick={retryRoster}>
        {t('config-stale-refresh')}
      </button>
    </div>}
    {named.length > 0 && <label>
      {t('config-task-choose-member')}
      <select value={activeUrl} onChange={event => {
        const item = named.find(({ resource }) => resource.url === event.target.value);
        if (item) activate(item.key);
      }}>
        {!activeUrl && <option value="">{t('config-choose')}</option>}
        {named.map(({ resource, title }) => <option value={resource.url} key={resource.url}>{title}</option>)}
      </select>
    </label>}
    {canCreate && <button ref={add} type="button" onClick={() => activate(newMember)}>{addTitle}</button>}
    {(active === newMember || visited.has(newMember)) && <div hidden={active !== newMember}>
      <SettingsEditor key={version} api={api} entry={entry} resource={collection} scope={scope} task={task}
        title={addTitle} t={t} onSaved={changed(newMember)} {...props} Heading="h3" create />
    </div>}
    {named.filter(({ key }) => visited.has(key) || key === active)
      .map(({ resource, key, title, inherited: fromSite }) => <div key={resource.url} hidden={key !== active}>
        {fromSite
          ? <InheritedMemberSettings api={api} entry={entry} collection={collection} resource={resource}
            scope={scope} task={task} title={title} t={t} onSaved={changed(key)}
            onDiscard={() => reopen(key)} {...props} Heading="h3" />
          : <CollectionMemberSettings api={api} entry={entry} resource={resource} scope={scope} task={task} title={title}
            t={t} onSaved={changed(key)} onReadback={readMember} {...props} Heading="h3" />}
      </div>)}
    {!named.length && !canCreate && <p>{t('config-task-empty')}</p>}
  </section>;
}

function TaskEditor({ task, api, t, onMembersReadback, previewActive, ...props }) {
  const result = useRead(signal => task.resource ?? api.get(task.href, { signal }), [api, task.resource, task.href]);
  if (!result.data) return <Progress result={result} t={t} />;
  const common = { resource: result.data, task: task.key, title: task.title, api, t, ...props };
  return task.member ? <CollectionSettings {...common} member={task.member} onMembersReadback={onMembersReadback} />
    : <SettingsResource previewActive={previewActive} {...common} />;
}

function SettingsPanel({ family, names, api, entry, owner, scope, t, label, activity, statusLocale, active, onSaved, onOwnerReadback,
  onMetadataReadback, onPortsReadback }) {
  const pending = useRead(signal => family === 'accounts'
    ? api.follow(owner, 'rpt:protocols', { signal }) : undefined, [api, owner, family]);
  const tasks = taskOptions(api, entry, owner, scope, family, names, t, label, pending.data);
  const selection = useChoices(tasks[0]?.key);
  if (!tasks.length) return <Progress result={pending} t={t} />;
  return <Choices caption={t('config-task-choose-settings')} choices={tasks} selection={selection}>
    {task => <>
      {activity && task.key === selection.active &&
        <PortTuningReadout task={task.key} status={activity} portId={scope} locale={statusLocale} t={t} />}
      <TaskEditor task={task} api={api} entry={entry} scope={scope} t={t} label={label} onSaved={onSaved}
        previewActive={active && task.key === selection.active}
        onReadback={task.key === 'metadata' ? onOwnerReadback : task.key === 'ports' ? onMetadataReadback : undefined}
        onMembersReadback={task.key === 'ports' ? onPortsReadback : undefined} />
    </>}
  </Choices>;
}

/** Manual-activation tabs preserve visited task panels without exposing inactive controls. */
export function ConfigurationTasks({ api, entry, owner, scope, t, label, activity, statusLocale,
  onSaved, onMetadataReadback, onPortsReadback }) {
  const id = useId();
  const tabs = useRef(new Map());
  const selection = useChoices('general');
  const [focus, setFocus] = useState('general');
  const [savedOwnerName, setSavedOwnerName] = useState();
  const visible = groups
    .filter(([family]) => scope !== 'site' || family !== 'accounts')
    .map(([family, names]) => {
      if (scope !== 'site') return [family, names];
      const settings = names.filter(name => !portOnlyTasks.has(name));
      if (family === 'automation') settings.push('permanent-groups');
      return [family, settings];
    })
    .filter(([family, names]) => family === 'general'
      || (family === 'accounts' && relations(api, owner, 'protocols').length)
      || names.some(name => relations(api, owner, name).length));
  function moveFocus(event, index) {
    const last = visible.length - 1;
    let next;
    if (event.key === 'Home') next = 0;
    if (event.key === 'End') next = last;
    if (event.key === 'ArrowRight') next = index === last ? 0 : index + 1;
    if (event.key === 'ArrowLeft') next = index === 0 ? last : index - 1;
    if (next === undefined) return;
    event.preventDefault();
    tabs.current.get(visible[next][0])?.focus();
  }
  const fallback = t(scope === 'site' ? 'config-task-site-settings' : 'config-task-port-settings');
  const ownerTitle = savedOwnerName ?? memberName(owner, fallback);
  const updateOwner = fresh => {
    setSavedOwnerName(memberName(fresh, fallback));
    onMetadataReadback?.(fresh);
  };
  return <>
    <p>{t('config-task-scope', { name: ownerTitle })}</p>
    <div role="tablist" aria-label={t('config-task-tabs')} className="config-task-tabs"
      onBlur={event => {
        if (!event.currentTarget.contains(event.relatedTarget)) setFocus(selection.active);
      }}>
      {visible.map(([family], index) => <button key={family} type="button" role="tab"
        ref={node => { if (node) tabs.current.set(family, node); else tabs.current.delete(family); }}
        id={id + '-tab-' + family} aria-controls={id + '-panel-' + family}
        aria-selected={family === selection.active} tabIndex={family === focus ? 0 : -1}
        onFocus={() => setFocus(family)} onClick={() => selection.choose(family)}
        onKeyDown={event => moveFocus(event, index)}>{t('config-task-tab-' + family)}</button>)}
    </div>
    {visible.map(([family, names]) => <div key={family} id={id + '-panel-' + family} role="tabpanel"
      aria-labelledby={id + '-tab-' + family} hidden={family !== selection.active} tabIndex={0}>
      {selection.visited(family) && <SettingsPanel family={family} names={names} api={api} entry={entry}
        owner={owner} scope={scope} t={t} label={label} active={family === selection.active} onSaved={onSaved} onOwnerReadback={updateOwner}
        activity={family === 'radio' && family === selection.active ? activity : null} statusLocale={statusLocale}
        onMetadataReadback={onMetadataReadback} onPortsReadback={onPortsReadback} />}
    </div>)}
  </>;
}
