import { accessCapability } from '../account/service.js';
import { VoiceRecordingDialog } from '../account/voice-recording.jsx';
import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import { publicName } from '../display-names.js';
import { canChooseRigMode, readEffectiveRigControl, readRigOptions, rigModelCapabilities } from '../rig-control/capabilities.js';
import { PortTuningReadout } from '../front-panel/index.jsx';
import { collections, configurationMenu, portOnlyTasks, protocols, relationName, taskOptions } from './navigation.js';
import { credentialFields, pendingSettingDefault, schemaNode, setField, settingsRevisionMatches } from './authoring.js';
import { Editor, Feedback, editorData, scopeResource, useRead } from './resource.jsx';
import { collectionColumns, ConfigurationCollectionTable } from './collection-table.jsx';
import { DefaultCourtesyRow, readDefaultCourtesy } from './default-courtesy.jsx';
import { GeneralEditors } from './general-actions.jsx';
import { ActionMenu } from './action-menu.jsx';
import { SettingsModal } from './modal.jsx';
import { DeviceTable, deviceDefaults, deviceRows, deviceSettingsField, discoveredDevices } from './equipment.jsx';
import { setupAccountSchema } from './protocol-accounts.jsx';
import { PortSetupWizard } from './setup-radio.jsx';
import { SetupServices } from './setup-services.jsx';
import {
  AccountConnectionDialog, AccountOperationFeedback,
  accountConnectionOptions, accountStatus, useAccountLinkActions,
} from './account-connections.jsx';

const rigCapabilitiesTasks = new Set(['rig-settings', 'memories', 'scanning']);
const networkHubProfile = 'network-hub';
const networkHubFields = path => path.at(-1) !== 'factory_profile';
const focusNetworkHubHeading = heading => heading?.focus();
const onlyRadioFields = (fields, timings = []) => path => path.length === 1 || fields.includes(path[1])
  || timings.length > 0 && path[1] === 'timing' && (path.length === 2 || timings.includes(path[2]));
const txOutputFields = ['output_a_assignment', 'output_b_assignment'];
const isOutputAssignment = path => path[0] === 'configuration' && txOutputFields.includes(path[1]);
const isHangtime = path => path[0] === 'configuration' && ['ptt', 'ctcss'].includes(path[1])
  && path[2] === 'timing' && path[3] === 'hang_ms';
const onlyHangtimes = path => path.length === 1 || ['ptt', 'ctcss'].includes(path[1])
  && (path.length === 2 || path[2] === 'timing' && (path.length === 3 || isHangtime(path)));
const sharedInterfaceFields = path => path.length === 1 || ['audio', 'keyboard'].includes(path[1])
  || ['parallel', 'serial'].includes(path[1]) && (path.length === 2 || path[2] === 'device');
const rfBindings = {
  'rx-signaling': {
    squelch: ['source', 'pin', 'inverted', 'scancode'], ctcss: ['source', 'pin', 'inverted'], dcs: ['source'],
  },
  'tx-signaling': {
    ptt: ['source', 'pin', 'inverted'], ctcss: ['source', 'output'], dcs: ['source', 'output'],
  },
};
const rfBindingFields = profile => path => path[0] === 'configuration' &&
  (path.length === 1 || Object.hasOwn(rfBindings[profile], path[1]) &&
    (path.length === 2 || rfBindings[profile][path[1]].includes(path[2])));
const settingsFieldFilters = {
  'allstarlink-codecs': path => path[0] === 'configuration' && (path.length === 1 || path[1] === 'iax' &&
    (path.length === 2 || path[2] === 'codecs')),
  'rx-bindings': rfBindingFields('rx-signaling'),
  'tx-bindings': rfBindingFields('tx-signaling'),
  'tx-signaling': path => !isHangtime(path),
  'tx-hangtimes': onlyHangtimes,
  radio: onlyRadioFields(['duplex_mode', 'parrot']),
  'rig-timing': onlyRadioFields(['offset_magnitude_mhz'], ['status_snapshot_interval_ms', 'tune_duration_ms']),
  'memory-settings': onlyRadioFields(['startup_memory']),
  'scan-timing': onlyRadioFields([], ['scan_fast_ms', 'scan_medium_ms', 'scan_slow_ms']),
  'output-assignments': path => path.length === 1 || isOutputAssignment(path),
};
const withoutOutputAssignments = path => !isOutputAssignment(path);

/** Apply the same fixed projections to port editors and the settings search index. */
export function settingPathFilter(task, { hasInterface, hasSharedDevices }) {
  if (task.radioMetadata) return path => path[0] === 'configuration' &&
    (path.length === 1 || ['name', 'enabled'].includes(path[1]));
  const base = settingsFieldFilters[task.key];
  if (task.sharedInterface) return sharedInterfaceFields;
  if (hasInterface && task.key === 'tx-audio') return withoutOutputAssignments;
  if (hasInterface && hasSharedDevices && Object.hasOwn(rfBindings, task.key)) {
    const binding = rfBindingFields(task.key);
    return path => (path.length < 3 || !binding(path)) && base?.(path) !== false;
  }
  return base;
}
const newMember = Symbol('new collection member');
const portOnlyPaths = {
  interface: ['/configuration'],
  control: ['/configuration/backend', '/configuration/hamlib', '/configuration/parallel', '/configuration/access', '/configuration/enabled'],
  allstarlink: ['/configuration/callsign', '/configuration/node_number'],
  echolink: ['/configuration/callsign', '/configuration/node_number'],
  'echolink-proxy': ['/configuration/host', '/configuration/port'],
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
  'tx-audio': txOutputFields.map(key => '/configuration/' + key),
};
const relations = (api, resource, name) => api.links(resource, 'rpt:' + name);

const internalUri = /^(?:[a-z][a-z\d+.-]*:\/\/|urn:|file:|\.{0,2}\/)/i;

function memberName(resource, fallback, effective = resource.body.effective) {
  const identity = resource.body.configuration ? { ...effective, ...resource.body.configuration } : effective ?? resource.body;
  const { name, label, callsign, node_number } = identity;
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
  const assignments = task === 'output-assignments';
  const bindings = portOnlyPaths[relationName(task)];
  const settings = bindings ? { portOnlyPaths: bindings } : {};
  if (scope === 'site' && task !== 'ports') return { scope: 'site', ...settings };
  if (assignments || task === 'mailboxes' || portOnlyTasks.has(task)) return { scope: 'port', ...settings };
  return {
    scope: 'port',
    ...settings,
    loadSiteResource: signal => siteDefaults(api, entry, task === 'ports' ? 'metadata' : task, resource.body.key, signal),
  };
}

function SettingsEditor({ api, entry, resource, scope, task, title, t, label, onSaved, onReadback, onDiscard, onBusyChange,
  create = false, inherited, credential = false, previewActive, defaults, removalOnly, confirmRemoval, hideRemoval, eventReferences,
  extraAccountSection, namedMember, equipment, rigModel, createLabel, setupHeading, setupAccount, setupAccountCallsign, networkHub,
  visiblePath = settingsFieldFilters[task], Heading = "h2", messageLanguage, defaultCourtesyLevel }) {
  const context = useMemo(() => {
    if (inherited) return { scope: 'port', inherited };
    return create || credential ? undefined : settingsContext(api, entry, resource, scope, task);
  }, [api, entry, resource, scope, task, create, inherited, credential]);
  const result = useRead(signal => editorData(api, entry, resource, signal, create, context),
    [api, entry, resource, create, context]);
  const info = result.data;
  const headingId = useId();
  const setupEditor = useRef(null);
  const ready = Boolean(info?.schema && (info.schema.properties || !info.schema.readOnly));
  useEffect(() => {
    const openingHeading = setupHeading?.current;
    if (ready && openingHeading?.ownerDocument.activeElement === openingHeading) {
      setupEditor.current?.querySelector('form input:not([type="hidden"]):not(:disabled), form select:not(:disabled)')?.focus();
    }
  }, [ready, setupHeading]);
  const fieldsLabel = args => {
    if (setupHeading && args.pointer === '/key') return t('config-port-id');
    if (task === 'ports' && create && args.pointer === '/configuration/factory_profile') {
      if (args.value === undefined) return t('config-port-factory-profile');
      const name = {
        simplex: 'simplex', repeater: 'repeater', 'sa818-simplex': 'sa818',
        'usb-simplex': 'usb-simplex', 'usb-repeater': 'usb-repeater', [networkHubProfile]: networkHubProfile,
      }[args.value];
      if (name) return t('config-port-factory-' + name);
    }
    if (task === 'interface' && args.pointer === '/configuration/audio/backend' && args.value === 'network_hub') {
      return t('config-port-factory-network-hub');
    }
    if (task === 'tx-hangtimes' && args.key === 'hang_ms') {
      return t(args.pointer.startsWith('/configuration/ptt/') ? 'config-ptt-hangtime' : 'config-ctcss-encode-hangtime');
    }
    if (namedMember && args.pointer === '/key') {
      return t(task === 'mailboxes' ? 'config-mailbox-number' : 'config-collection-column-name');
    }
    return label(args);
  };
  const configuration = schemaNode(info?.schema, info?.schema?.properties?.configuration);
  const preferredProfile = task === 'ports' && create && (networkHub ? networkHubProfile
    : schemaNode(info?.schema, configuration.properties?.factory_profile).default);
  const creationDefaults = draft => {
    let configured = defaults?.(draft) ?? draft;
    if (preferredProfile) configured = setField(configured, ['configuration', 'factory_profile'], preferredProfile);
    if (setupHeading) configured = setField(configured, ['configuration', 'enabled'], true);
    if (setupAccount && task !== 'phone-patch') configured = setField(configured, ['configuration', 'node_number'], undefined);
    if (setupAccount && task === 'allstarlink' && setupAccountCallsign && configuration.properties?.callsign) {
      configured = setField(configured, ['configuration', 'callsign'], setupAccountCallsign.replaceAll('-', '/'));
    }
    return configured;
  };
  const unsupportedCreate = task === 'mailboxes' && create && info?.schema && !credentialFields(info.schema).some(field => field.key === 'pin');
  return <section ref={setupHeading ? setupEditor : undefined} className="config-settings-editor" aria-labelledby={Heading ? headingId : undefined}>
    {Heading && <Heading id={headingId} ref={networkHub ? focusNetworkHubHeading : undefined} tabIndex={networkHub ? -1 : undefined}>
      {networkHub ? t('config-port-factory-network-hub') : setupHeading ? t('config-port-details') : title}
    </Heading>}
    {unsupportedCreate ? <>
      <p role="alert">{t('config-mailbox-create-unavailable')}</p>
      <button type="button" onClick={namedMember.dismiss}>{t('config-dialog-discard')}</button>
    </> : ready
      ? <Editor api={api} entry={entry} initial={resource}
        info={task === 'allstarlink-codecs' ? { ...info, profile: task }
          : setupAccount ? { ...info, schema: setupAccountSchema(info.schema, task) } : info} t={t} label={fieldsLabel}
        create={create} createLabel={createLabel} portSetup={Boolean(setupHeading)} onSaved={onSaved} onReadback={onReadback} onDiscard={onDiscard} onBusyChange={onBusyChange} defaults={creationDefaults}
        removalOnly={removalOnly} confirmRemoval={confirmRemoval} hideRemoval={hideRemoval} eventReferences={eventReferences} extraAccountSection={extraAccountSection}
        visiblePath={networkHub ? networkHubFields : visiblePath} namedMember={namedMember} messageLanguage={messageLanguage} equipment={equipment} rigModel={rigModel} setupAccount={setupAccount}
        defaultCourtesyLevel={defaultCourtesyLevel}
        previewActive={previewActive && scope !== 'site' && !credential} DetailHeading={Heading === "h3" ? "h4" : "h3"} /> : <>
        <Progress result={result} t={t} />
        {namedMember && <button type="button" onClick={namedMember.dismiss}>{t('config-dialog-discard')}</button>}
      </>}
  </section>;
}

function SettingsResource({ resource, task, title, t, onReadback, previewActive, active, part, onParts, ...props }) {
  const [credentials] = task === 'allstarlink-codecs' ? [] : relations(props.api, resource, 'credentials');
  const credentialTitle = t('config-task-credentials');
  const choices = [
    { key: 'settings', title },
    ...(credentials ? [{ key: 'credentials', title: credentialTitle, href: credentials }] : []),
  ];
  const selected = choices.some(choice => choice.key === part) ? part : 'settings';
  const visited = useVisited(active ? selected : undefined);
  useEffect(() => {
    onParts?.(props.scope, task, credentials ? [{ key: 'credentials', title: credentialTitle }] : []);
  }, [onParts, props.scope, task, credentials, credentialTitle]);

  return choices.filter(choice => visited(choice.key)).map(choice =>
    <div key={choice.key} hidden={selected !== choice.key}>
      {choice.key === 'settings'
        ? <SettingsEditor task={task} resource={resource} title={title} t={t} onReadback={onReadback}
            previewActive={previewActive && selected === choice.key} {...props} />
        : <RelatedSettings choice={choice} task={task} t={t} {...props} />}
    </div>);
}

function RelatedSettings({ choice, task, api, t, ...props }) {
  const result = useRead(signal => api.get(choice.href, { signal }), [api, choice.href]);
  if (!result.data) return <Progress result={result} t={t} />;
  return <SettingsEditor resource={result.data} task={task} api={api} t={t} title={choice.title} {...props} credential />;
}

function CollectionMemberSettings({ resource, ...props }) {
  // A roster refresh can discover a newer version without replacing an open draft.
  const [openedResource] = useState(resource);
  return <SettingsEditor resource={openedResource} {...props} />;
}

function InheritedMemberSettings({ collection, resource, ...props }) {
  // Reopening a settings editor starts a new draft. A sibling save does not.
  const [opened] = useState(() => ({ collection, resource }));
  return <SettingsEditor resource={opened.collection} inherited={opened.resource} {...props} create />;
}

async function projectedMembers(api, collection, signal) {
  try {
    const effective = await api.follow(collection, 'rpt:effective', { signal });
    if (!effective) return [];
    const projected = await members(api, effective, signal);
    if (!settingsRevisionMatches(collection, effective, ...projected)) {
      throw new Error('Inherited settings have a different configuration revision');
    }
    return projected;
  } catch (error) {
    if (error.status === 403) return [];
    throw error;
  }
}

/** Apply a member edit to the latest roster, starting from the visible readback. */
export function updateCollectionRoster(current, visible, change) {
  const roster = current ?? visible;
  return { ...roster, ...change(roster) };
}

function CollectionSettings({ resource, task, member, title, api, entry, t, label, scope, visible, onSaved, onMembersReadback,
  onReadback, defaultCourtesy, ...props }) {
  // Mailboxes shadow a complete identity, including its own PIN. They cannot be sparse overrides.
  const inheriting = scope !== 'site' && Object.hasOwn(collections, task) && task !== 'ports' && task !== 'mailboxes';
  const columns = collectionColumns[task];
  const memberKey = item => inheriting && item.body.key ? item.body.key : item.url;
  const [version, setVersion] = useState(0);
  const [current, setCurrent] = useState();
  const [selection, setSelection] = useState(null);
  const [opened, setOpened] = useState(null);
  const [removeTarget, setRemoveTarget] = useState(null);
  const [uploadSaving, setUploadSaving] = useState(false);
  useEffect(() => {
    if (!visible) {
      setOpened(null);
      setRemoveTarget(null);
      setUploadSaving(false);
    }
  }, [visible]);
  const heading = useRef(null);
  const result = useRead(async signal => {
    const collection = version ? await api.get(resource.url, { signal }) : resource;
    const [items, methods] = await Promise.all([members(api, collection, signal, true), api.methods(entry, collection)]);
    const rowMethods = columns ? new Map(await Promise.all(items.map(async item => [item.url, await api.methods(entry, item)]))) : undefined;
    const roster = { version, collection, items, inherited: [], projected: [], rowMethods, canCreate: methods.has('POST') };
    if (!inheriting && !columns) return roster;
    try {
      const projected = await projectedMembers(api, collection, signal);
      const keys = new Set(items.map(({ body }) => body.key));
      const inherited = inheriting ? projected.filter(item => typeof item.body.key === 'string' && item.body.key
        && !keys.has(item.body.key) && api.links(item, 'rpt:source').length) : [];
      return { ...roster, inherited, projected };
    } catch {
      signal.throwIfAborted();
      return { ...roster, inheritedUnavailable: true };
    }
  }, [api, entry, resource, version, inheriting, columns]);
  // The previous read can still be rendered before the next request starts.
  const refreshed = result.data?.version === version ? result.data : undefined;
  useEffect(() => {
    if (!refreshed) return;
    setCurrent(previous => {
      if (!refreshed.inheritedUnavailable || !previous) return refreshed;
      const authored = new Set(refreshed.items.map(item => item.body.key));
      return { ...refreshed, projected: previous.projected,
        inherited: previous.inherited.filter(item => !authored.has(item.body.key)) };
    });
    if (refreshed.version) onMembersReadback?.(refreshed.items);
  }, [refreshed, onMembersReadback]);
  const loaded = current?.version === version || (refreshed?.inheritedUnavailable && current)
    ? current : refreshed ?? current;
  if (!loaded) return <Progress result={result} t={t} />;
  const readMember = (onReadback || columns) && ((fresh, effective, accepted) => {
    setCurrent(previous => updateCollectionRoster(previous, loaded, roster => {
      const projected = roster.projected.filter(item => item.body.key !== fresh.body.key);
      if (effective) projected.push(effective);
      return { projected, items: roster.items.map(item => item.url === fresh.url ? fresh : item) };
    }));
    onReadback?.(fresh);
    if (task === 'courtesies' && accepted) {
      onSaved(accepted);
      close();
    }
  });
  const { collection, items, inherited, projected, rowMethods, canCreate } = loaded;
  const resolved = new Map(projected.map(resource => [resource.body.key, resource.body.effective]));
  const named = [...items, ...inherited].map((resource, index) => ({
    resource, key: memberKey(resource), inherited: inherited.includes(resource),
    title: task === 'mailboxes' && publicName(resource.body.key) ||
      memberName(resource, t('config-task-unnamed', { number: index + 1 }), resolved.get(resource.body.key)),
    methods: rowMethods?.get(resource.url),
    summary: resolved.get(resource.body.key) ?? resource.body.effective ?? resource.body.configuration ?? resource.body,
  }));
  const active = named.find(item => item.key === selection) ?? named[0];
  const addTitle = t(task === 'messages' ? 'config-collection-add-message-part' : 'config-task-add-' + member);
  const close = () => {
    setOpened(null);
    setRemoveTarget(null);
    setUploadSaving(false);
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
    if (method === 'DELETE') {
      setCurrent(previous => updateCollectionRoster(previous, loaded, roster => ({
        items: roster.items.filter(item => memberKey(item) !== target),
      })));
    }
    if (target !== newMember && active?.key === target && inheriting) setSelection(target);
    close();
    setVersion(value => value + 1);
    if (method === 'DELETE') heading.current?.focus();
  };
  const selected = named.find(item => item.key === opened);
  const removing = named.find(item => item.key === removeTarget);
  const canRemove = item => !item.inherited && item.methods?.has('DELETE');
  const creating = opened === newMember;
  const memberTitle = creating ? addTitle : selected?.title;
  const memberEditorProps = {
    ...props, api, entry, scope, task, title: memberTitle, t, label,
    Heading: columns ? null : 'h3',
    namedMember: columns ? { name: selected?.title, dismiss: close } : undefined,
  };
  const announcementCapture = task === 'announcements' && api.links(entry, 'rpt:recorded-announcements')[0];
  const mayAdd = canCreate || Boolean(announcementCapture);
  const addButton = mayAdd && <button type="button" aria-haspopup="dialog"
    onClick={() => setOpened(newMember)}>{addTitle}</button>;
  const defaultRow = defaultCourtesy &&
    <DefaultCourtesyRow key={defaultCourtesy.settings.url} tone={defaultCourtesy} {...{ api, entry, t, onSaved }} returnFocusFallback={heading} />;
  const newEditor = creating && canCreate && <SettingsEditor {...memberEditorProps} resource={collection}
    onSaved={changed(newMember)} onBusyChange={announcementCapture ? setUploadSaving : undefined} create />;
  return <section className="config-collection">
    <h2 ref={heading} tabIndex={-1}>{title}</h2>
    {result.error && <Progress result={result} t={t} />}
    {loaded.inheritedUnavailable && <div>
      <p role="alert">{t('config-inherited-list-unavailable')}</p>
      <button type="button" disabled={loaded.version !== version} onClick={retryRoster}>
        {t('config-stale-refresh')}
      </button>
    </div>}
    {columns && addButton}
    {columns ? <ConfigurationCollectionTable {...{ title, columns, canCreate, canRemove, t, label }} rows={named}
        nameColumn={task === 'mailboxes' ? t('config-mailbox-number') : undefined}
        open={setOpened} remove={setRemoveTarget} leadingRow={defaultRow} />
      : named.length > 0 && <>
      <label>
        {t('config-task-choose-member')}
        <select value={active.resource.url} onChange={event => {
          setSelection(named.find(({ resource }) => resource.url === event.target.value)?.key);
        }}>
          {named.map(({ resource, title }) => <option value={resource.url} key={resource.url}>{title}</option>)}
        </select>
      </label>
      <button type="button" onClick={() => setOpened(active.key)}>{t('config-edit-member', { name: active.title })}</button>
    </>}
    {!columns && addButton}
    {visible && creating && announcementCapture ? <VoiceRecordingDialog title={addTitle} submitLabel={t('config-saved-submit')}
      t={t} alternate={newEditor} alternateBusy={uploadSaving} close={saved => { close(); if (saved) setVersion(value => value + 1); }}
      prepareCapture={async () => {
        const schema = await api.requestSchema(entry, announcementCapture, 'POST');
        return { sampleRate: Object.hasOwn(schema?.properties ?? {}, 'pcm_s16le_48000') ? 48000 : 8000, unprocessed: true };
      }}
      submit={(fields, { pcm, sampleRate }) => api.write(entry, announcementCapture, 'POST', { body: {
        ...(scope !== 'site' && { port: scope }), member: fields.get('announcement') || undefined,
        minutes: Number(fields.get('minutes')), ['pcm_s16le_' + sampleRate]: pcm,
      } })}>
      <label>{t('voice-announcement')}<select name="announcement">
        <option value="">{t('voice-new-announcement')}</option>
        {named.filter(row => !row.inherited).map(row =>
          <option key={row.key} value={row.resource.body.id}>{row.title}</option>)}
      </select></label>
      <label>{t('voice-announcement-minutes')}<input name="minutes" type="number" min="1" required /></label>
    </VoiceRecordingDialog> : visible && memberTitle && <SettingsModal title={memberTitle} t={t} onClose={close}
      returnFocusFallback={heading} showClose={!columns}>
      {creating
        ? newEditor
        : selected.inherited
          ? <InheritedMemberSettings {...memberEditorProps} collection={collection} resource={selected.resource}
            onSaved={changed(selected.key)} onDiscard={() => reopen(selected.key)} />
          : <CollectionMemberSettings {...memberEditorProps} resource={selected.resource}
            onSaved={changed(selected.key)} onReadback={readMember} hideRemoval={Boolean(columns)} />}
    </SettingsModal>}
    {visible && removing && <SettingsModal title={t('config-collection-remove-name', { name: removing.title })}
      t={t} onClose={close} returnFocusFallback={heading}>
      <SettingsEditor api={api} entry={entry} resource={removing.resource} scope={scope} task={task}
        title={removing.title} t={t} label={label} onSaved={changed(removing.key)} {...props}
        Heading="h3" removalOnly confirmRemoval />
    </SettingsModal>}
    {!defaultRow && !named.length && !mayAdd && <p>{t('config-task-empty')}</p>}
  </section>;
}

function useAutomationReferences(task, api, entry, owner, scope, t, label, onSaved) {
  const [version, setVersion] = useState(0);
  const [loaded, setLoaded] = useState();
  const loadTelemetryOptions = useCallback(async (kind, signal) => {
    const relation = { identifier: 'identifiers', announcement: 'announcements', tail: 'tails' }[kind];
    const collection = relation && await api.follow(owner, 'rpt:' + relation, { signal });
    if (!collection) return [];
    const effective = scope !== 'site' && await api.follow(collection, 'rpt:effective', { signal });
    const items = await members(api, effective || collection, signal, true);
    return items.filter(({ body }) => typeof body.key === 'string' && body.key).map((item, index) => ({
      key: item.body.key, title: memberName(item, t('config-task-unnamed', { number: index + 1 })),
    })).sort((left, right) => left.title.localeCompare(right.title));
  }, [api, owner, scope, t]);
  const result = useRead(async signal => {
    const kinds = task === 'events' ? ['macros', 'messages', 'permanent-groups'] : task === 'command' ? ['macros'] : [];
    if (!kinds.length) return;
    return Object.fromEntries(await Promise.all(kinds.map(async kind => {
      const collection = await api.follow(owner, 'rpt:' + kind, { signal });
      if (!collection) return [kind, undefined];
      const [effective, methods] = await Promise.all([
        scope === 'site' ? null : api.follow(collection, 'rpt:effective', { signal }),
        task === 'events' && kind !== 'permanent-groups' ? api.methods(entry, collection) : undefined,
      ]);
      const items = await members(api, effective ?? collection, signal);
      return [kind, { collection, items, canCreate: methods?.has('POST') }];
    })));
  }, [task, api, entry, owner, scope, version]);
  useEffect(() => { if (result.data) setLoaded(result.data); }, [result.data]);
  const references = result.data ?? loaded;
  if (task === 'macros' || (task === 'command' && !references?.macros)) return { loadTelemetryOptions };
  if (!references) return;
  function key(resource) {
    return resource.body.key;
  }
  function options(kind) {
    return (references[kind]?.items ?? []).filter(item => typeof key(item) === 'string' && key(item)).map((item, index) => {
      const groupName = kind === 'permanent-groups' ? publicName(settings(item)?.group_name) : undefined;
      const title = groupName ?? memberName(item, t('config-task-unnamed', { number: index + 1 }));
      return { key: key(item), title, resource: item };
    });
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
  const groups = options('permanent-groups');
  if (!references.macros) return groups.length ? { groups } : undefined;
  const macros = options('macros');
  if (task === 'command') return { macros, loadTelemetryOptions };
  const messages = options('messages');
  const creatable = new Map(Object.entries(references).filter(([, source]) => source?.canCreate));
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
    macros, groups, currentMessage, configureWarning,
    messages: creatable.has('macros') ? messages : messages.filter(message =>
      macros.some(macro => uses(macro, warningAction(message)))),
    create(kind, close, select, fail) {
      const source = creatable.get(kind);
      const title = t(kind === 'macros' ? 'config-task-add-macro' : 'config-task-add-message');
      return source && <SettingsModal title={title} t={t} onClose={close} showClose={false}>
        <SettingsEditor api={api} entry={entry} resource={source.collection} scope={scope} task={kind}
          title={title} t={t} label={label} create Heading={null} namedMember={{ dismiss: close }} onSaved={async (receipt, method) => {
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
    canCreate(kind) { return creatable.has(kind) && (kind !== 'messages' || creatable.has('macros')); },
  };
}

function DeviceSettings({ resource, api, entry, t, label, active, title, onSaved }) {
  const [version, setVersion] = useState(0);
  const [opened, setOpened] = useState(null);
  const [lastRoster, setLastRoster] = useState();
  const heading = useRef(null);
  useEffect(() => {
    if (!active) setOpened(null);
  }, [active]);
  const result = useRead(async signal => {
    const collection = version ? await api.get(resource.url, { signal }) : resource;
    const [items, supports] = await Promise.all([members(api, collection, signal, true), api.methods(entry, collection)]);
    const methods = new Map(await Promise.all(items.map(async item => [item.url, await api.methods(entry, item)])));
    return { collection, rows: deviceRows(collection, items), methods, canCreate: supports.has('POST') };
  }, [api, entry, resource, version]);
  useEffect(() => {
    if (result.data) setLastRoster(result.data);
  }, [result.data]);
  const data = result.data ?? lastRoster;
  if (!data) return <Progress result={result} t={t} />;
  const dismiss = () => setOpened(null);
  const deviceTitle = opened && t('config-equipment-configure-device', {
    name: publicName(opened.name, opened.device) ?? title,
  });
  return <section className="config-collection">
    <h2 tabIndex={-1} ref={heading}>{title}</h2>
    {result.error && <Progress result={result} t={t} />}
    <DeviceTable {...data} title={title} open={setOpened} t={t} />
    {!data.rows.length && <p>{t('config-equipment-no-devices')}</p>}
    {active && opened && <SettingsModal title={deviceTitle} {...{ t }} onClose={dismiss}
      returnFocusFallback={heading} showClose={false}>
      <SettingsEditor {...{ api, entry, t, label }} scope="site" task="devices" title={deviceTitle}
        Heading={null} resource={opened.resource ?? data.collection} create={!opened.resource}
        hideRemoval namedMember={{ dismiss }} visiblePath={deviceSettingsField(opened.type)}
        defaults={draft => deviceDefaults(opened, draft)} onSaved={(receipt, method) => {
          onSaved(receipt, method);
          dismiss();
          setVersion(current => current + 1);
        }} />
    </SettingsModal>}
  </section>;
}

function TaskEditor({ task, api, t, onMembersReadback, active, part, onParts, owner, site, portResources, rigModel, ...props }) {
  const eventReferences = useAutomationReferences(task.key, api, props.entry, owner, props.scope, t, props.label, props.onSaved);
  const result = useRead(signal => task.resource ?? api.get(task.href, { signal }), [api, task.resource, task.href]);
  const { data: effectiveOwner } = useRead(signal => active && task.key === 'messages'
    ? api.follow(owner, 'rpt:effective', { signal }) : undefined, [active, task.key, api, owner]);
  const telemetryUrl = active && task.key === 'courtesies' ? relations(api, owner, 'telemetry-settings')[0] : undefined;
  const courtesyLevel = useRead(async signal => {
    if (!telemetryUrl) return;
    const tone = await readDefaultCourtesy(api, telemetryUrl, signal);
    const methods = tone.sequence ? await api.methods(props.entry, tone.settings) : undefined;
    return { ...tone, url: telemetryUrl, canRemove: methods?.has('PATCH') };
  }, [api, props.entry, telemetryUrl]);
  const defaultCourtesyLevel = !telemetryUrl || courtesyLevel.error ? undefined
    : courtesyLevel.data?.url === telemetryUrl ? courtesyLevel.data.level : pendingSettingDefault;
  const defaultCourtesy = telemetryUrl && courtesyLevel.data?.url === telemetryUrl &&
    typeof courtesyLevel.data.sequence === 'string' && courtesyLevel.data.sequence.trim() ? courtesyLevel.data : undefined;
  const [deviceCollection] = relations(api, site, 'devices');
  const isSharedIo = task.scope === 'site' && ['inputs', 'outputs'].includes(task.key);
  const deviceResult = useRead(signal => isSharedIo && deviceCollection
    ? api.get(deviceCollection, { signal }) : undefined, [api, deviceCollection, isSharedIo]);
  const equipment = isSharedIo ? {
    ports: portResources.filter(resource => resource.body.key).map((resource, index) => ({
      key: resource.body.key, title: memberName(resource, t('config-task-unnamed', { number: index + 1 })),
    })),
    devices: deviceResult.data ? discoveredDevices(deviceResult.data) : undefined,
  } : undefined;
  const messageLanguage = effectiveOwner?.body.effective?.language ?? owner.body.configuration?.language;
  if (!result.data) return <Progress result={result} t={t} />;
  const hasInterface = props.scope !== 'site' && relations(api, owner, 'interface').length > 0;
  let visiblePath = settingPathFilter(task, { hasInterface, hasSharedDevices: Boolean(deviceCollection) });
  if (rigModel && ['limits', 'rig-timing', 'memories'].includes(task.key)) {
    const otherFields = visiblePath;
    visiblePath = path => {
      const field = path[1];
      if (task.key === 'limits') {
        if (field === 'modes') return canChooseRigMode(rigModel);
        if (field?.endsWith('_ranges_mhz')) return rigModel.frequency !== false;
      }
      if (task.key === 'rig-timing' && field === 'offset_magnitude_mhz') return rigModel.offset !== false;
      if (task.key === 'memories' && path.length === 4) {
        const setting = path[3];
        if (setting === 'mode') return canChooseRigMode(rigModel);
        if (setting === 'offset') return rigModel.offset !== false;
        if (setting === 'tx_ctcss') return rigModel.ctcss_encode !== false;
        if (setting === 'rx_ctcss') return rigModel.ctcss_decode !== false;
      }
      return otherFields?.(path) !== false;
    };
  }
  const common = { resource: result.data, task: task.key, title: task.title, api, t, eventReferences, visiblePath,
    messageLanguage, equipment, rigModel, defaultCourtesyLevel, ...props };
  if (task.key === 'devices') return <DeviceSettings {...common} active={active} />;
  return task.member ? <CollectionSettings {...common} visible={active} member={task.member}
    onMembersReadback={onMembersReadback} defaultCourtesy={defaultCourtesy} />
    : <SettingsResource active={active} part={part} onParts={onParts} previewActive={active} {...common} />;
}

/** Reuse port authoring in the home screen's create and remove dialogs. */
export function PortHomeAction({ action, port, api, entry, t, label, onPortsReadback, onMetadataReadback, onClose, setup, fromSettings, returnFocusFallback }) {
  const create = action === 'add';
  const [portRound, setPortRound] = useState(0);
  const result = useRead(async signal => ({ round: portRound, resource: create
    ? await api.follow(entry, 'rpt:ports', { signal }) : await api.get(port.url, { signal }) }),
  [api, entry, create, port, portRound]);
  const resource = result.data?.round === portRound ? result.data.resource : undefined;
  const advertised = create && api.links(entry, 'rpt:commissioning').length > 0;
  const commissioning = useRead(async signal => {
    if (!advertised) return;
    const collection = await api.follow(entry, 'rpt:commissioning', { signal });
    if (Array.isArray(collection?.body.interfaces) && (await api.methods(entry, collection)).has('POST')) {
      return { round: portRound, collection };
    }
    return { round: portRound };
  }, [api, entry, advertised, portRound]);
  const discovery = commissioning.data?.round === portRound ? commissioning.data.collection : undefined;
  const waitingForDiscovery = advertised && !commissioning.error && commissioning.data?.round !== portRound;
  const canCreateNetworkHub = useRead(async signal => {
    if (!discovery || !resource) return false;
    const schema = await api.requestSchema(entry, resource, 'POST', { signal });
    const configuration = schemaNode(schema, schema?.properties?.configuration);
    return schemaNode(schema, configuration.properties?.factory_profile).enum?.includes(networkHubProfile);
  }, [api, entry, discovery, resource]);
  const [networkHub, setNetworkHub] = useState(false);
  const setupHeading = useRef(null);
  const closeWizard = useRef(null);
  const addTitle = setup ? 'console-setup-port' : 'config-task-add-port';
  const title = t(fromSettings ? 'console-add-port' : create ? addTitle : 'config-remove-port');
  const [readbackError, setReadbackError] = useState();
  const [receipt, setReceipt] = useState(null);
  const [servicePort, setServicePort] = useState(null);
  const [serviceBusy, setServiceBusy] = useState(false);
  const dismiss = useCallback(() => {
    if (closeWizard.current) void closeWizard.current();
    else if (!serviceBusy) onClose();
  }, [onClose, serviceBusy]);
  useEffect(() => {
    if (!fromSettings) return;
    window.addEventListener('popstate', dismiss);
    return () => window.removeEventListener('popstate', dismiss);
  }, [fromSettings, dismiss]);
  const [commissionedMode, setCommissionedMode] = useState(null);
  const [commissioningComplete, setCommissioningComplete] = useState(false);
  const readSaved = async (accepted, multiple = commissionedMode) => {
    try {
      const collection = await api.follow(entry, 'rpt:ports');
      const ports = await members(api, collection, undefined, true);
      onPortsReadback?.(ports);
      const targets = [accepted?.location, ...api.links(accepted, 'self')];
      const created = create ? ports.find(resource => targets.includes(resource.url)) : undefined;
      if (multiple !== null) {
        if (!created) throw { code: 'readback_failed' };
        const site = await api.follow(entry, 'rpt:site');
        if (site) onMetadataReadback?.(site);
        setReadbackError(undefined);
      }
      const enabled = created?.body.configuration?.enabled;
      const hasServices = created && enabled !== false && ['protocols', ...protocols].some(name => relations(api, created, name).length);
      const effective = hasServices && enabled === undefined ? await api.follow(created, 'rpt:effective') : undefined;
      if (hasServices && effective?.body.effective?.enabled !== false) {
        setReadbackError(undefined);
        setServicePort(created);
      } else if (multiple !== null) setCommissioningComplete(true);
      else onClose();
    } catch (error) {
      setReadbackError(error);
    }
  };
  const saved = accepted => {
    setReceipt(accepted);
    void readSaved(accepted);
  };
  const wizardSaved = (accepted, multiple) => {
    setCommissionedMode(multiple);
    setReceipt(accepted);
    void readSaved(accepted, multiple);
  };
  const addAnother = () => {
    setPortRound(round => round + 1);
    setNetworkHub(false);
    setReceipt(null);
    setServicePort(null);
    setCommissionedMode(null);
    setCommissioningComplete(false);
    setupHeading.current?.focus();
  };
  const anotherPort = (commissionedMode ?? !setup) ? addAnother : undefined;
  return <SettingsModal title={title} t={t} onClose={dismiss} returnFocusFallback={returnFocusFallback}
    headingRef={create ? setupHeading : undefined}>
    {servicePort ? <SetupServices {...{ api, entry, receipt, t, label, onClose }} port={servicePort}
      Editor={SettingsEditor} busy={serviceBusy} setBusy={setServiceBusy} onAnotherPort={anotherPort}
      verifiedActive={commissionedMode !== null}
      onNoServices={commissionedMode === null ? onClose : () => { setServicePort(null); setCommissioningComplete(true); }} /> : readbackError ? <>
      <Feedback error={readbackError} t={t} />
      <button type="button" onClick={() => void readSaved(receipt)}>{t('config-stale-refresh')}</button>
    </> : commissioningComplete ? <>
      <p role="status">{t('config-radio-setup-saved-active')}</p>
      {anotherPort && <button type="button" onClick={anotherPort}>{t('config-setup-service-another-port')}</button>}{' '}
      <button type="button" onClick={onClose}>{t('config-radio-setup-finish')}</button>
    </> : resource && discovery && !networkHub ? <PortSetupWizard {...{ api, entry, t, onClose }} collection={discovery}
      existingPorts={resource.body.configuration?.members?.length ?? api.links(resource, 'item').length}
      onNetworkHub={canCreateNetworkHub.data ? () => setNetworkHub(true) : undefined}
      backAtStart={fromSettings} closeRequest={closeWizard} onSaved={wizardSaved} />
      : commissionedMode !== null || waitingForDiscovery ? <p>{t('config-loading')}</p>
        : resource ? <SettingsEditor api={api} entry={entry} resource={resource}
      scope={create ? 'site' : port.body.id} task="ports" title={title}
      t={t} label={label} onSaved={saved} create={create} removalOnly={!create} Heading="h3" networkHub={networkHub}
      createLabel={setup && create ? t('config-create-first-port') : undefined}
      setupHeading={setup && create ? setupHeading : undefined} />
      : <Progress result={result.data?.round === portRound || result.error ? result : {}} t={t} />}
  </SettingsModal>;
}

function ProxyAccount({ href, api, t, ...props }) {
  const result = useRead(signal => api.get(href, { signal }), [api, href]);
  return result.data ? <SettingsEditor {...props} api={api} t={t} resource={result.data} task="echolink-proxy"
    title={t('config-task-echo-proxy')} Heading="h3" /> : <Progress result={result} t={t} />;
}

function Accounts({ tasks, api, entry, owner, scope, t, label, active, onSaved, activity, statusLocale }) {
  const actions = useAccountLinkActions({ api, entry, owner, active, activity });
  const port = (activity?.latestCut ?? activity?.cut)?.status?.ports?.[scope];
  const [version, setVersion] = useState(0);
  const [opened, setOpened] = useState(null);
  const [proxyOpen, setProxyOpen] = useState(false);
  useEffect(() => {
    if (!active) {
      setOpened(null);
      setProxyOpen(false);
    }
  }, [active]);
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
  const editing = opened?.dialog.kind === 'edit';
  const [proxyHref] = editing && resource && account?.task.key === 'echolink' ? relations(api, resource, 'proxy') : [];
  const proxySection = proxyHref && <details>
    <summary>{t('config-account-section-proxy')}</summary>
    <div><button type="button" aria-haspopup="dialog" onClick={() => setProxyOpen(true)}>
      {t('config-account-edit-proxy')}
    </button></div>
  </details>;
  return <section aria-label={t('config-task-accounts')}>
    {result.error && <Progress result={result} t={t} />}
    {!opened && active && <AccountOperationFeedback {...{ actions, t, label }} />}
    <table className="status-table config-accounts-table" ref={table} tabIndex={-1}>
      <caption className="status-table-caption">{t('config-task-accounts')}</caption>
      <thead><tr>
        <th scope="col">{t('config-account-type')}</th>
        <th scope="col" className="config-account-number">{t('config-account-number')}</th>
        <th scope="col">{t('config-account-registered')}</th>
        <th scope="col">{t('config-account-link-status')}</th>
        <th scope="col">{t('config-account-action')}</th>
      </tr></thead>
      <tbody>{rows.flatMap(({ task, items, canCreate }) =>
        (items.length ? items : [null]).map(item => {
          const { node_number, provider } = item?.body.configuration ?? {};
          const number = publicName(node_number, /^[+]?[0-9]+$/.test(provider?.username || '') ? provider.username : undefined);
          const title = items.length > 1 ? memberName(item, task.title) : task.title;
          const status = item && accountStatus(port, task.key, item.body.id);
          const open = dialog => {
            if (dialog.kind === 'connections') actions.reset();
            setOpened({ task: task.key, resource: item, title, dialog });
          };
          const counts = status && port && t('config-account-link-counts', {
            temporary: status.temporary, permanent: status.permanent,
          });
          return <tr key={item?.url ?? task.key}>
            <th scope="row">{title}</th>
            <td className="config-account-number">{number ?? '—'}</td>
            <td>{status?.registered === undefined || status.registered === null ? '—'
              : t(status.registered ? 'status-yes' : 'status-no')}</td>
            <td>{counts || '—'}</td>
            <td>{item ? <ActionMenu title={t('config-account-menu-title', { name: title })} t={t}
              items={accountConnectionOptions(task.key, status, actions, open, t)} />
              : canCreate && <button type="button" disabled={!result.data} onClick={() => open({ kind: 'edit' })}>
                {t('config-task-add-' + task.key)}
              </button>}</td>
          </tr>;
        }))}</tbody>
    </table>
    {active && account && !editing && <AccountConnectionDialog {...{ api, entry, owner }} dialog={opened.dialog} title={opened.title}
      family={account.task.key} status={accountStatus(port, account.task.key, resource.body.id)} actions={actions}
      onClose={() => setOpened(null)} t={t} label={label} locale={statusLocale} />}
    {active && account && editing && <SettingsModal title={resource ? t('config-edit-member', { name: opened.title })
      : t('config-task-add-' + account.task.key)} t={t} onClose={() => setOpened(null)}>
      {resource ? <SettingsEditor api={api} entry={entry} resource={resource} scope={scope} task={account.task.key}
        title={account.task.title} t={t} label={label} onSaved={saved} extraAccountSection={proxySection}
        onReadback={() => setVersion(value => value + 1)} Heading="h3" />
        : <SettingsEditor api={api} entry={entry} resource={account.collection} scope={scope} task={account.task.key}
          title={account.task.title} t={t} label={label} onSaved={saved} create Heading="h3"
          defaults={draft => {
            if (typeof portCallsign !== 'string' || !portCallsign || account.task.key === 'phone-patch') return draft;
            const callsign = account.task.key === 'echolink' ? portCallsign.replaceAll('/', '-')
              : portCallsign.replaceAll('-', '/');
            return { ...draft, configuration: { ...draft.configuration, callsign } };
          }} />}
      {proxyHref && proxyOpen && <SettingsModal title={t('config-account-edit-proxy')} t={t}
        onClose={() => setProxyOpen(false)}>
        <ProxyAccount href={proxyHref} api={api} entry={entry} scope={scope} t={t} label={label} onSaved={onSaved} />
      </SettingsModal>}
    </SettingsModal>}
  </section>;
}

function ProtocolAccounts({ api, entry, owner, scope, t, label, active, onSaved, activity, statusLocale }) {
  const pending = useRead(signal => api.follow(owner, 'rpt:protocols', { signal }), [api, owner]);
  const tasks = useMemo(() => taskOptions(api, entry, owner, scope, 'accounts', [...protocols], t, label, pending.data),
    [api, entry, owner, scope, t, label, pending.data]);
  return tasks.length ? <Accounts api={api} entry={entry} owner={owner} scope={scope} t={t}
    label={label} active={active} tasks={tasks} onSaved={onSaved} activity={activity} statusLocale={statusLocale} /> : <Progress result={pending} t={t} />;
}

function ExistingPortSetup({ api, entry, owner, href, t, onSaved, onReadback }) {
  const closeRequest = useRef(null);
  const rerun = useRef(null);
  const completion = useId();
  const [round, setRound] = useState(0);
  const [complete, setComplete] = useState(false);
  useEffect(() => { if (complete) rerun.current?.focus(); }, [complete]);
  const result = useRead(async signal => {
    const [collection, metadata, radio] = await Promise.all([
      api.get(href, { signal }), api.follow(owner, 'rpt:effective', { signal }),
      api.follow(owner, 'rpt:radio', { signal }),
    ]);
    const effective = radio && (await api.follow(radio, 'rpt:effective', { signal }))?.body.effective;
    const fields = metadata?.body.effective ?? owner.body.configuration;
    const mode = effective?.duplex_mode === 'full' ? 'repeater'
      : effective?.parrot?.enabled && effective.parrot.unlinked_only ? 'simplex_repeater' : 'simplex';
    return { collection, identity: { callsign: fields?.callsign ?? '', name: fields?.name ?? '', mode } };
  }, [api, owner, href, round]);
  if (complete) return <>
    <p id={completion} role="status">{t('config-radio-setup-saved-active')}</p>
    <button type="button" ref={rerun} aria-describedby={completion} onClick={() => { setRound(value => value + 1); setComplete(false); }}>
      {t('config-radio-setup-rerun')}
    </button>
  </>;
  if (!result.data) return <Progress {...{ result, t }} />;
  return <PortSetupWizard {...{ api, entry, t, closeRequest }} collection={result.data.collection}
    existingPort={{ id: owner.body.id, identity: result.data.identity }} existingPorts={1}
    onClose={() => setRound(value => value + 1)} onSaved={async receipt => {
      setComplete(true);
      onSaved(receipt, 'POST');
      try { onReadback(await api.get(owner.url)); } catch { /* The activation receipt already confirmed the port. */ }
    }} />;
}

export function ConfigurationTasks({ api, entry, owner, scope, site, portResources, t, label, activity, statusLocale,
  task, part, visible, onParts, onSaved, onMetadataReadback, onPortsReadback, singlePort }) {
  const menu = configurationMenu(api, entry, owner, scope, t, label, site);
  const selected = menu.some(group => group.choices.some(choice => choice.key === task)) ? task : 'metadata';
  const visited = useVisited(selected);
  const [savedOwnerName, setSavedOwnerName] = useState();
  const [rigVersion, setRigVersion] = useState(0);
  const [lastRig, setLastRig] = useState();
  const canReadRig = (rigCapabilitiesTasks.has(selected) || Boolean(lastRig)) && scope !== 'site'
    && relations(api, owner, 'control').length > 0
    && relations(api, entry, 'rig-control-options').length > 0;
  const revision = (activity?.latestCut ?? activity?.cut)?.active_revision;
  const rig = useRead(async signal => {
    if (!canReadRig) return;
    const [control, options] = await Promise.all([
      readEffectiveRigControl(api, owner, signal), readRigOptions(api, entry, signal),
    ]);
    return { owner, model: rigModelCapabilities(options, control) };
  }, [api, entry, owner, canReadRig, rigVersion, revision]);
  useEffect(() => { if (rig.data) setLastRig(rig.data); }, [rig.data]);
  const model = rig.data ?? lastRig;
  const rigModel = model?.owner === owner ? model.model : undefined;
  const fallback = t(scope === 'site' ? 'config-task-site-settings' : 'config-task-port-settings');
  const ownerTitle = savedOwnerName ?? memberName(owner, fallback);
  function updateOwner(fresh) {
    setSavedOwnerName(memberName(fresh, fallback));
    onMetadataReadback?.(fresh);
  }
  const scopeTitle = site && menu.some(group => group.choices.some(choice => choice.key === selected && choice.scope === 'site'))
    ? memberName(site, t('config-task-site-settings')) : ownerTitle;
  return <>
    <p>{t('config-task-scope', { name: scopeTitle })}</p>
    {menu.flatMap(({ family, choices }) => choices.filter(choice => visited(choice.key)).map(choice => {
      const active = visible && choice.key === selected;
      if (choice.key === 'setup-wizard') return active && <ExistingPortSetup key={choice.key}
        {...{ api, entry, owner, t, onSaved }} href={choice.href} onReadback={updateOwner} />;
      const definitions = choice.editors ?? [choice];
      const rigTask = rigCapabilitiesTasks.has(choice.key);
      const unavailable = choice.key === 'scanning' && rigModel?.scan === false ? 'config-rig-no-scanning'
        : choice.key === 'memories' && rigModel?.frequency === false ? 'config-rig-no-memories' : undefined;
      if (active && rigTask && canReadRig && model?.owner !== owner && !rig.error) return <Progress key={choice.key} result={rig} t={t} />;
      const editors = definitions.filter(editor =>
        (editor.key !== 'power' || rigModel?.power !== false) &&
        (editor.key !== 'limits' || rigModel?.frequency !== false || canChooseRigMode(rigModel)),
      ).map((editor, index) => {
        const content = <TaskEditor key={editor.radioMetadata ? 'radio-metadata' : editor.key}
          task={editor} api={api} entry={entry} owner={editor.owner ?? owner} scope={editor.scope ?? scope} t={t} label={label}
          portResources={portResources} site={site} rigModel={rigModel}
          Heading={choice.collapsible || editor.key === 'telemetry-settings' ? null : undefined}
          onSaved={onSaved} active={active} part={active && editor.key === selected ? part : undefined} onParts={onParts}
          onReadback={editor.key === 'metadata' ? updateOwner : editor.key === 'ports' ? onMetadataReadback
            : editor.key === 'control' ? () => setRigVersion(version => version + 1) : undefined}
          hideRemoval={editor.key === 'metadata' && (editor.scope ?? scope) !== 'site'
            && (singlePort || !accessCapability(entry, 'port_management'))}
          onMembersReadback={editor.key === 'ports' ? onPortsReadback : undefined} />;
        return choice.collapsible ? <details key={editor.key} open={index === 0}>
          <summary>{editor.key === 'limits' && !canChooseRigMode(rigModel) ? t('config-rig-frequency-limits') : editor.title}</summary>
          {content}
        </details> : content;
      });
      return <div key={choice.key} hidden={!active}>
        {active && family === 'radio' && !part && activity &&
          <PortTuningReadout task={choice.key} status={activity} portId={scope} locale={statusLocale} t={t} />}
        {choice.key === 'accounts'
          ? <ProtocolAccounts active={active} api={api} entry={entry} owner={owner} scope={scope} t={t} label={label}
              onSaved={onSaved} activity={activity} statusLocale={statusLocale} />
            : unavailable ? <p>{t(unavailable)}</p> : editors.length > 1 ? <GeneralEditors t={t}>{editors}</GeneralEditors> : editors}
      </div>;
    }))}
  </>;
}
