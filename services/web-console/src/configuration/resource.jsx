import { ControlIcon } from "../icons.jsx";
import { useContext, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import {
  applySettingEdits, clearValidationError, credentialFields, credentialPatch, draftPatch, fieldDefault, fieldValidationMessage,
  fieldsAt, invalidSettingFields, isObject, pointer, portOnlySetting,
  rebaseDraft, recordSettingEdit, resetSettingPaths, schemaNode, setField, setNewEventField, settingsRevisionMatches, validCredentialValue,
} from './authoring.js';
import { isUuid } from '../display-names.js';
import { strongValidator } from '../hal/client.js';
import { operationNeedsAttention } from '../hal/operations.js';
import { readRigOptions } from '../rig-control/capabilities.js';
import { FieldError, fieldErrorAttributes, ProfileFields } from './fields.jsx';
import { messageProfiles } from './message-parts.jsx';
import { accountCreationDefaults, defaultPhonePort, isProtocolAccount, ProtocolAccountSections } from './protocol-accounts.jsx';
import { GeneralActions } from './general-actions.jsx';
import { SettingsModal } from './modal.jsx';
import { hasPortStationSettings } from './port-station.js';
import { publicSettingPreview, publicSettingText } from './presentation.js';
import { createSettingsPreview, interfaceLevelPreview, previewCollection } from './preview.js';

/** Abort reads when their view is retired and discard any late responses. */
export function useRead(read, deps) {
  const [result, setResult] = useState({});
  useEffect(() => {
    const controller = new AbortController();
    setResult({});
    Promise.resolve().then(() => read(controller.signal)).then(
      data => { if (!controller.signal.aborted) setResult({ data }); },
      error => { if (!controller.signal.aborted) setResult({ error }); },
    );
    return () => controller.abort();
  }, deps);
  return result;
}

export async function scopeResource(api, entry, scope, signal) {
  if (scope === 'site') return api.follow(entry, 'rpt:site', { signal });
  const ports = await api.follow(entry, 'rpt:ports', { signal });
  const link = api.links(ports, 'item').find(url => new URL(url).pathname.split('/').at(-2) === scope);
  if (!link) return undefined;
  const selected = await api.get(link, { signal });
  return selected.body.id === scope ? selected : undefined;
}

const metadataKeys = new Set(['_links', '_embedded', 'id', 'key', 'meta']);
function sparse(resource, effective = false) {
  if (Object.hasOwn(resource.body, effective ? 'effective' : 'configuration')) {
    return { configuration: resource.body[effective ? 'effective' : 'configuration'] };
  }
  return Object.fromEntries(Object.entries(resource.body).filter(([key]) => !metadataKeys.has(key)));
}

function publicAuthored(body, secrets) {
  return secrets.reduce((next, secret) => fieldsAt(next, secret.tokens) === undefined
    ? next : setField(next, secret.tokens, undefined), body);
}

const errorId = (error, denied) => {
  if (error?.code === 'configuration_activation_failed') return 'config-write-recovery';
  if (error?.code === 'readback_failed') return 'config-readback-error';
  if (error?.code === 'stale_readback_failed') return 'config-stale-read-error';
  if (error?.code === 'mailbox_full') return 'voice-mailbox-full';
  if (error?.code === 'account_exists') return 'access-account-exists-error';
  if (error?.code === 'last_account') return 'access-last-account-error';
  if (error?.code === 'invalid_fields') return 'config-client-invalid';
  if (error?.code === 'port_station_settings_unavailable') return 'config-single-port-settings-unavailable';
  if (error?.status === 403) return denied;
  if (error?.status === 404 || error?.status === 410) return 'config-missing';
  if (error?.status === 409) return 'config-conflict';
  if (error?.status === 412) return 'config-stale';
  if (error?.status === 422) return 'config-server-invalid';
  if (error?.code === 'credential_invalid') return 'config-credential-invalid';
  if (error?.code === 'durability_unknown') return 'config-durability-unknown';
  if (error?.status === 405 || error?.code === 'method_unavailable') return 'config-unavailable';
  return 'config-request-error';
};

/** Distinguish an activation recovery conflict from concurrent editing. */
export async function configurationConflict(api, entry, failure, signal) {
  if (failure.status !== 409) return failure;
  const health = await api.follow(entry, 'rpt:health', { signal }).catch(() => undefined);
  return ['failed', 'recovery_required'].includes(health?.body.status?.historical_activation)
    ? { code: 'configuration_activation_failed' } : failure;
}

function revealField(control) {
  for (let group = control?.closest('details'); group; group = group.parentElement?.closest('details')) {
    group.open = true;
  }
}

export function Feedback({ error, t, fields = [], denied = 'config-denied' }) {
  const heading = useRef(null);
  useEffect(() => {
    if (error) heading.current?.focus();
  }, [error]);
  if (!error) return null;
  return <div role="alert">
    <p tabIndex={-1} ref={heading}>{t(errorId(error, denied))}</p>
    {fields.length > 0 && <ul>{fields.map(({ id, name, message }) =>
      <li key={id}><button type="button" onClick={event => {
        const control = event.currentTarget.ownerDocument.getElementById(id);
        revealField(control);
        control?.focus();
      }}>{name}</button>{' · '}{message}</li>)}</ul>}
  </div>;
}

export function OperationReceipt({ state, t, label }) {
  if (!state) return null;
  return <p role={operationNeedsAttention(state) ? 'alert' : undefined}>
    {t('connections-receipt', { state: label({ key: 'state', value: state }) ?? state })}
  </p>;
}

function validateCredentialInput(input, field, t) {
  if (input && field.valueType === 'hash') {
    const invalid = input.value !== '' && !validCredentialValue(field, input.value);
    input.setCustomValidity(invalid ? t('config-credential-invalid') : '');
  }
}

/** Edit one supported write-only credential after its parent admits the field. */
export function SecretEdit({ field, flags, create, name, t, fieldMessages, clearFieldError }) {
  const id = useId();
  const valueId = id + '-value';
  const message = fieldMessages.get(valueId);
  const [mode, setMode] = useState('omit');
  const flag = field.key === 'password' ? 'password_configured' : field.key.replace('_hash', '_configured');
  return <fieldset>
    <legend>{name}</legend>
    {typeof flags?.[flag] === 'boolean' && <p>{t(flags[flag] ? 'config-credential-set' : 'config-credential-unset')}</p>}
    <label htmlFor={id}>{t('config-credential-choice', { name })}</label>{' '}
    <select id={id} name={field.path + ':mode'} value={mode} onChange={event => {
      setMode(event.target.value);
      if (event.target.value !== 'replace') clearFieldError(valueId);
    }}>
      <option value="omit">{t(create ? 'config-credential-omit' : 'config-credential-keep')}</option>
      <option value="replace">{t('config-credential-replace')}</option>
      {!create && field.key !== 'pin_hash' && <option value="clear">{t('config-credential-clear')}</option>}
    </select>
    {mode === 'replace' && <>
      <label htmlFor={valueId}>{name}</label>{' '}
      <input required id={valueId} name={field.path} type="password"
        autoComplete={field.valueType === 'password' ? 'new-password' : 'off'}
        maxLength={field.key === 'pin_hash' ? 256 : undefined}
        onChange={event => validateCredentialInput(event.currentTarget, field, t)}
        {...fieldErrorAttributes(valueId, message, field.valueType === 'hash' ? id + '-help' : undefined)} />
      {field.valueType === 'hash' && <p id={id + '-help'}>{t(
        field.key === 'pin_hash' ? 'config-pin-hash-help' : 'config-admin-hash-help',
      )}</p>}
      <FieldError id={valueId} message={message} />
    </>}
  </fieldset>;
}

const passwordPlaceholder = '••••••••';

function AccountPassword({ field, initial, intent, create, required, disabled, t, fieldMessages, onChange }) {
  const id = useId();
  const input = useRef(null);
  const message = fieldMessages.get(id);
  const pin = field.valueType === 'pin';
  return <div>
    <label htmlFor={id}>{t(pin ? 'config-mailbox-pin' : 'config-account-password')}</label>{' '}
    <input ref={input} type="password" id={id} name={field.path} defaultValue={initial}
      autoComplete="new-password" required={required || intent === 'replace' || pin && create} disabled={disabled}
      inputMode={pin ? 'numeric' : undefined} maxLength={pin ? field.maxLength ?? 32 : undefined}
      onChange={event => {
        const control = event.currentTarget;
        const value = control.value;
        const unchanged = value === initial || pin && !create && value === '';
        if (pin) control.setCustomValidity(!unchanged && !validCredentialValue(field, value)
          ? t('config-mailbox-pin-invalid', { min: field.minLength ?? 4, max: field.maxLength ?? 32 }) : '');
        onChange(unchanged ? null : 'replace');
      }}
      {...fieldErrorAttributes(id, message)} />
    {!pin && initial && !disabled && <button type="button" disabled={intent === 'clear'} onClick={() => {
      input.current.value = '';
      onChange('clear');
      input.current.focus();
    }}>{t('config-account-password-clear')}</button>}
    <FieldError id={id} message={message} />
  </div>;
}

function Difference({ rows, t, Heading, heading = 'config-stale-current' }) {
  const reference = t('config-controller-reference');
  return <section>
    <Heading>{t(heading)}</Heading>
    {rows.length ? <dl>{rows.map(({ op, path, value }) => <div key={path}>
      <dt><code>{path.split('/').map(token => publicSettingText(token, reference)).join('/')}</code></dt>
      <dd>{op === 'remove' ? t('config-stale-removed') : <pre>{publicSettingPreview(value, reference, 2)}</pre>}</dd>
    </div>)}</dl> : <p>{t('config-stale-same')}</p>}
  </section>;
}

const ACTIVATION_CHECKS = 12;

function activationOutcome(status, accepted) {
  if (!status) return undefined;
  // The controller publishes the accepted revision before its activation is confirmed.
  if (status.desired_revision === accepted && status.storage === 'interrupted'
      && status.historical_activation === 'pending') return 'config-pending-activation';
  if (status.storage && status.storage !== 'ready') return 'config-recovery';
  if (status.desired_revision && status.desired_revision !== accepted) return 'config-newer-revision';
  if (['failed', 'recovery_required'].includes(status.historical_activation)) return 'config-recovery';
  if (status.active_revision === accepted) return 'active';
  return 'config-pending-activation';
}

/** Follow save receipts until the running owner reports the revision or a later outcome. */
export function Activation({ api, receipt, t, onActive }) {
  const accepted = receipt?.body?.desired_revision;
  const [observation, setObservation] = useState();
  const [refresh, setRefresh] = useState(0);
  const { data: waitEnded, error } = useRead(async signal => {
    if (!accepted) return;
    for (let attempt = 0; attempt < ACTIVATION_CHECKS; attempt++) {
      const changes = await api.follow(receipt, 'rpt:changes', { signal });
      const status = changes?.body.status;
      if (!status) throw new Error('Save receipt has no activation status');
      signal.throwIfAborted();
      setObservation({ receipt, status });
      if (activationOutcome(status, accepted) !== 'config-pending-activation') return;
      if (attempt + 1 < ACTIVATION_CHECKS) {
        await new Promise(resolve => setTimeout(resolve, 500));
        signal.throwIfAborted();
      }
    }
    return true;
  }, [api, receipt, refresh]);
  const status = observation?.receipt === receipt ? observation.status : undefined;
  const outcome = error ? 'config-activation-unavailable' : waitEnded ? 'config-activation-wait-ended'
    : activationOutcome(status, accepted) ?? 'config-activation-reading';
  useEffect(() => {
    if (outcome === 'active') onActive?.();
  }, [outcome, onActive]);
  if (!accepted) return null;
  const warning = ['config-activation-unavailable', 'config-activation-wait-ended',
    'config-newer-revision', 'config-recovery'].includes(outcome);
  return <div>
    <div>
      <p>{isUuid(accepted) ? t('config-settings-saved') : t('config-saved', { revision: accepted })}</p>
      {status && <p>{isUuid(status.active_revision)
        ? t(status.active_revision === accepted ? 'config-settings-active' : 'config-other-settings-active')
        : t('config-active', { revision: status.active_revision ?? t('config-not-set') })}</p>}
      {outcome !== 'active' && <p role={warning ? 'alert' : undefined}>{t(outcome)}</p>}
    </div>
    <button type="button" onClick={() => setRefresh(value => value + 1)}><ControlIcon name="refresh" />{t('config-activation-refresh')}</button>
  </div>;
}

async function readSettings(api, resource, signal, context) {
  const inherited = context?.inherited;
  if (inherited) {
    const effective = settingsRevisionMatches(resource, inherited) ? inherited
      : await api.get(inherited.url, { signal }).catch(error => {
        if (error.status === 404 || error.status === 503) return undefined;
        throw error;
      });
    if (effective?.body?.key === inherited.body.key && api.links(effective, 'rpt:source').length
        && settingsRevisionMatches(resource, effective)) return { effective, siteEffective: effective };
    return { effective: inherited, comparisonBlocked: true };
  }
  const effective = await api.follow(resource, 'rpt:effective', { signal }).catch(error => {
    if (error.status === 404 || error.status === 503) return undefined;
    throw error;
  });
  if (context?.scope !== 'port' || !context.loadSiteResource) return { effective };
  try {
    const site = await context.loadSiteResource(signal);
    if (!site) return { effective };
    const siteEffective = await api.follow(site, 'rpt:effective', { signal });
    if (settingsRevisionMatches(resource, effective, site, siteEffective)) return { effective, siteEffective };
  } catch (error) {
    if (signal.aborted) throw error;
  }
  return { effective, comparisonBlocked: true };
}

/** Exclude derived, deferred and scope-owned values from inheritance comparisons. */
export function inheritSetting(path, profile, siteEffective) {
  if (profile === 'port' && pointer(path) === '/configuration/name') return false;
  const meta = siteEffective?.body?.meta;
  const relative = path[0] === 'configuration' ? path.slice(1) : path;
  if (meta?.deferred_relationships?.some(field => relative.includes(field))) return false;
  const target = pointer(relative);
  if (profile === 'courtesy' && target === '/level_db') {
    // A site-wide level displayed on a site tone is not a named tone override.
    const origin = meta?.sources?.[target] ?? meta?.sources?.['/configuration' + target];
    const named = siteEffective?.body?._links?.['rpt:source']?.href;
    if (origin?.kind === 'built-in' || (origin?.kind === 'resource' && named && origin.href !== named)) return false;
  }
  return Object.entries(meta?.sources ?? {}).every(([field, origin]) => {
    const source = field.split('/')[1] === 'configuration' ? field.slice('/configuration'.length) : field;
    return origin.kind !== 'derived' || (source !== target &&
      !source.startsWith(target + '/') && !target.startsWith(source + '/'));
  });
}

function canResetSetting(path, bindings, profile, siteEffective) {
  const field = pointer(path);
  const rigOptions = '/configuration/hamlib/options';
  if (profile === 'control' && field === rigOptions + '/xcat_band') return false;
  // Visit the Hamlib options to remove local overrides while preserving the device and model.
  const resetsRigOption = profile === 'control' && (field === '/configuration/hamlib' ||
    field === rigOptions || field.startsWith(rigOptions + '/'));
  if (!resetsRigOption && portOnlySetting(path, bindings)) return false;
  const needsItems = (profile === 'macro' && field === '/configuration/actions')
    || (profile === 'permanent-group' && field === '/configuration/remote_node');
  if (!needsItems) return true;
  // These lists may only be removed when the port can inherit nonempty site values.
  const inherited = siteEffective && inheritSetting(path, profile, siteEffective)
    ? fieldsAt(sparse(siteEffective, true), path) : undefined;
  return Array.isArray(inherited) && inherited.length > 0;
}

/** Read the authoring resource's active profile, schema, ETag, and effective projection. */
export async function editorData(api, entry, resource, signal, create, context) {
  const inherited = context?.inherited;
  const profile = await api.follow(inherited ?? resource, 'profile', { signal });
  const methods = await api.methods(entry, resource);
  const profileName = profile?.body?.profile;
  const [schema, readings, rigOptions] = await Promise.all([
    create && (!inherited || methods.has('POST')) ? api.requestSchema(entry, resource, 'POST', { signal })
      : api.follow(profile, 'describedby', { signal }).then(result => result?.body),
    create && !inherited ? undefined : readSettings(api, resource, signal, context),
    profileName === 'control' ? readRigOptions(api, entry, signal) : undefined,
  ]);
  return { schema, methods, profile: profileName ?? schema?.title, ...readings, context,
    rigControlOptions: rigOptions };
}

function useSettingsPreview({ api, entry, collection, form, payload, edit }) {
  const current = useRef(null);
  const previousEdit = useRef(edit);
  const [message, setMessage] = useState(null);
  useLayoutEffect(() => {
    setMessage(null);
    if (!collection) return;
    const document = form.current.ownerDocument;
    const session = createSettingsPreview({
      api, entry, collection,
      report: status => { if (current.current === session) setMessage(status); },
      canApply: () => !document.hidden && Boolean(form.current) && Array.from(form.current.elements)
        .every(control => !control.dataset.configIssue && (!control.willValidate || control.validity.valid)),
    });
    current.current = session;
    const pagehide = () => void session.clear();
    const visibility = () => { if (document.hidden) pagehide(); };
    document.addEventListener('visibilitychange', visibility);
    document.defaultView.addEventListener('pagehide', pagehide);
    return () => {
      current.current = null;
      document.removeEventListener('visibilitychange', visibility);
      document.defaultView.removeEventListener('pagehide', pagehide);
      void session.clear();
    };
  }, [api, entry, collection, form]);
  useLayoutEffect(() => {
    if (edit === previousEdit.current) return;
    previousEdit.current = edit;
    void current.current?.update(payload);
  }, [edit, payload]);
  return { session: current, message: collection ? message : null };
}

export function Editor({ api, entry, initial, info, t, label, create, onSaved, onReadback, onDiscard, onBusyChange,
  DetailHeading, previewActive, visiblePath, defaults, removalOnly, confirmRemoval, hideRemoval, eventReferences, extraAccountSection, namedMember, messageLanguage, equipment, rigModel, createLabel, portSetup,
  setupAccount, defaultCourtesyLevel,
}) {
  const general = useContext(GeneralActions);
  const profile = create ? info.schema?.title?.replace(/-create$/, '').replace(/-collection$/, '') : info.profile;
  const inherited = info.context?.inherited;
  const secretFields = credentialFields(info.schema);
  const allStarLink = profile === 'allstarlink';
  const protocolAccount = isProtocolAccount(profile);
  const genericCreate = create && !inherited && !protocolAccount && !namedMember;
  const nameId = useId();
  const messageProfile = messageProfiles.has(profile);
  const messageConfiguration = schemaNode(info.schema, info.schema?.properties?.configuration);
  const displayName = namedMember && (profile === 'event' && info.schema?.properties?.name ||
    messageProfile && messageConfiguration?.properties?.name);
  const displayNamePath = messageProfile ? ['configuration', 'name'] : ['name'];
  const mailbox = profile === 'mailbox';
  const inlinePassword = (protocolAccount || mailbox) && secretFields.find(field => field.key === (mailbox ? 'pin' : 'password'));
  const showSecrets = !inlinePassword && !mailbox && profile !== 'mailbox-credentials'
    && ((create && !inherited) || profile?.endsWith('-credentials'));
  const direct = Boolean(info.context && !showSecrets);
  const bindings = info.context?.portOnlyPaths ?? [];
  const showSetting = path => {
    if (path.at(-1) === 'inherit_from' || (portSetup && pointer(path) === '/configuration/enabled') || visiblePath?.(path) === false ||
        (profile === 'echolink' && path[0] === 'configuration' && ['rx', 'tx'].includes(path[1]))) return false;
    if (namedMember?.name && path[0] === 'key' ||
        displayName && (profile === 'event' || namedMember?.name) && pointer(path) === pointer(displayNamePath)) return false;
    if (inherited) return path[0] !== 'key';
    return info.context?.scope !== 'site' || !portOnlySetting(path, bindings);
  };
  const effectiveDocument = projection => projection && publicAuthored(sparse(projection, true), secretFields);
  const createDocument = () => {
    const draft = fieldDefault(info.schema, info.schema);
    return accountCreationDefaults(profile, info.schema, defaults?.(draft) ?? draft);
  };
  const localDocument = resource => inherited ? {
    key: inherited.body.key,
    ...(Object.hasOwn(info.schema?.properties ?? {}, 'configuration') && { configuration: {} }),
  }
    : publicAuthored(create ? createDocument() : sparse(resource), secretFields);
  const [resource, setResource] = useState(initial);
  const [baseline, setBaseline] = useState(() => localDocument(initial));
  const [draft, setDraft] = useState(baseline);
  const customPhonePort = useRef(false);
  const [edits, setEdits] = useState([]);
  const [readings, setReadings] = useState(info);
  const { effective, siteEffective, comparisonBlocked } = readings;
  const effectiveFields = effectiveDocument(effective);
  const siteFields = effectiveDocument(siteEffective);
  const formDraft = current => applySettingEdits(baseline, effectiveFields, siteFields, current,
    path => !portOnlySetting(path, bindings, true) && inheritSetting(path, profile, siteEffective));
  const settingsDraft = direct ? formDraft(edits) : { local: draft, display: draft };
  const localDraft = settingsDraft.local;
  const configurationSchema = schemaNode(info.schema, info.schema?.properties?.configuration);
  const factoryValues = info.context?.scope === 'site' ? configurationSchema['x-factory-defaults'] : undefined;
  const factorySettings = isObject(factoryValues) ? { configuration: factoryValues } : undefined;
  const resetPaths = direct ? [...new Map([baseline, factorySettings].filter(Boolean).flatMap(document =>
    resetSettingPaths(info.schema, document, profile, label, path => showSetting(path) &&
      canResetSetting(path, bindings, profile, siteEffective)).map(path => [pointer(path), path]),
  )).values()] : [];
  const [latest, setLatest] = useState(null);
  const [stale, setStale] = useState(false);
  const [receipt, setReceipt] = useState(null);
  const [fallback, setFallback] = useState(false);
  const [error, setError] = useState(null);
  const [fieldErrors, setFieldErrors] = useState([]);
  const fieldMessages = new Map(fieldErrors.map(({ id, message }) => [id, message]));
  const [busy, setBusy] = useState(false);
  const [modeConfirmation, setModeConfirmation] = useState(null);
  const [pendingRead, setPendingRead] = useState(null);
  const readbackRequired = Boolean(pendingRead);
  useLayoutEffect(() => { onBusyChange?.(busy || readbackRequired); }, [busy, readbackRequired, onBusyChange]);
  const [secretVersion, setSecretVersion] = useState(0);
  const [passwordIntent, setPasswordIntent] = useState(null);
  const [draftVersion, setDraftVersion] = useState(0);
  const [remove, setRemove] = useState(Boolean(confirmRemoval));
  const removeButton = useRef(null);
  const action = useRef(null);
  const settings = useRef(null);
  const editorForm = useRef(null);
  const [previewEdit, setPreviewEdit] = useState(0);
  const restoreFocus = useRef(false);
  useEffect(() => () => action.current?.abort(), []);
  useEffect(() => {
    if (!busy && !readbackRequired && restoreFocus.current) {
      restoreFocus.current = false;
      const fieldset = settings.current;
      if (fieldset && fieldset.ownerDocument.activeElement === fieldset.ownerDocument.body) fieldset.focus();
    }
  }, [busy, readbackRequired]);
  useEffect(() => {
    const document = settings.current?.ownerDocument;
    if (!document || !fieldErrors.length) return;
    const remaining = fieldErrors.filter(field => {
      const control = document.getElementById(field.id);
      return control && (control.dataset.configLabel === undefined || control.dataset.configIssue ||
        (control.willValidate && !control.validity.valid));
    });
    if (remaining.length !== fieldErrors.length) {
      setFieldErrors(remaining);
      if (remaining.length === 0) setError(clearValidationError);
    }
  }, [draft, edits, fieldErrors]);
  const patch = showSecrets && !create ? [] : draftPatch(baseline, localDraft);
  const disablingMultiport = baseline.configuration?.multiport === true && localDraft.configuration?.multiport !== true;
  const hasChanges = (create && !inherited) || showSecrets || passwordIntent || patch.length > 0;
  const lifecycleBlocked = stale || readbackRequired;
  const writeBlocked = lifecycleBlocked || comparisonBlocked;
  const canWrite = Boolean(resource.etag);
  const canReplace = canWrite && info.methods.has('PUT') && !showSecrets;
  const canPatch = canWrite && info.methods.has('PATCH');
  const canRemove = canWrite && info.methods.has('DELETE') && !create && !hideRemoval;
  const writable = create ? canWrite && info.methods.has('POST') : canPatch || canReplace;
  const collection = previewActive && writable && direct && !create && !secretFields.length && !writeBlocked
    ? previewCollection(api, resource) : undefined;
  const previewingRxSignaling = collection && profile === 'rx-signaling';
  const previewingInterface = collection && profile === 'interface';
  const savedConfiguration = baseline.configuration ?? {};
  const draftConfiguration = localDraft.configuration ?? {};
  let previewConfiguration = draftConfiguration;
  if (previewingRxSignaling) previewConfiguration = setField(draftConfiguration, ['dtmf'], savedConfiguration.dtmf);
  if (previewingInterface) previewConfiguration = interfaceLevelPreview(savedConfiguration, draftConfiguration);
  const previewHasChanges = previewingRxSignaling || previewingInterface
    ? draftPatch(savedConfiguration, previewConfiguration).length > 0 : hasChanges;
  const preview = useSettingsPreview({ api, entry, collection, form: editorForm, edit: previewEdit,
    payload: previewHasChanges && { base_etag: resource.etag, configuration: previewConfiguration } });
  const previewChanged = () => { if (collection) setPreviewEdit(edit => edit + 1); };
  const update = (path, value, remove) => {
    previewChanged();
    if (direct) setEdits(current => recordSettingEdit(current, formDraft(current).display, path, value, { remove, baseline }));
    else {
      const phoneProviderField = setupAccount && profile === 'phone-patch' && path[0] === 'configuration' && path[1] === 'provider'
        ? path[2] : undefined;
      if (phoneProviderField === 'port') customPhonePort.current = value !== undefined;
      const updatePhonePort = phoneProviderField === 'protocol' && !customPhonePort.current &&
        schemaNode(info.schema, messageConfiguration.properties?.provider).properties?.port;
      setDraft(current => {
        const next = create && profile === 'event' ? setNewEventField(current, path, value) : setField(current, path, value);
        return updatePhonePort ? setField(next, ['configuration', 'provider', 'port'], defaultPhonePort(value)) : next;
      });
    }
  };
  const readBack = async (target, signal, allowNoComparison = false) => {
    const fresh = await api.get(target, { signal });
    const next = await readSettings(api, fresh, signal, direct ? info.context : undefined);
    if (next.comparisonBlocked && !allowNoComparison) throw new Error('settings_defaults_unavailable');
    return { fresh, local: localDocument(fresh), readings: next };
  };
  const sameSettings = ({ local, readings: next }) => !draftPatch(baseline, local).length &&
    !draftPatch(effectiveFields, effectiveDocument(next.effective)).length &&
    !draftPatch(siteFields, effectiveDocument(next.siteEffective)).length;
  const syncAccepted = async (signal, focusSettings = false, saved = pendingRead ?? { local: localDraft }, accepted = receipt) => {
    try {
      const { fresh, local, readings: next } = await readBack(resource.url, signal);
      signal.throwIfAborted();
      restoreFocus.current = focusSettings;
      setResource(fresh);
      setBaseline(local);
      setDraft(local);
      setEdits(saved.retained ?? []);
      setReadings(next);
      // A scoped item save leaves unrelated controls and the invoking button mounted.
      if (!saved.retained) setDraftVersion(version => version + 1);
      const matchesDraft = !draftPatch(saved.local, local).length;
      setFallback(!showSecrets && !matchesDraft);
      setPendingRead(null);
      onReadback?.(fresh, next.effective, matchesDraft ? accepted : undefined);
    } catch {
      if (signal.aborted) return;
      setPendingRead(saved);
      setError({ code: 'readback_failed' });
    }
  };
  const readLatest = async (signal, allowNoComparison, read) => {
    try {
      const current = await (read ?? readBack(resource.url, signal, allowNoComparison));
      signal.throwIfAborted();
      setLatest(current);
    } catch {
      if (!signal.aborted) setError({ code: 'stale_readback_failed' });
    }
  };
  const refreshReadback = async event => {
    if (busy) return;
    const button = event.currentTarget;
    const controller = new AbortController();
    action.current = controller;
    setBusy(true);
    setError(null);
    const renew = stale || comparisonBlocked;
    if (renew) {
      setStale(true);
      await readLatest(controller.signal, remove);
    } else await syncAccepted(controller.signal);
    if (!controller.signal.aborted) {
      restoreFocus.current = !renew && button.ownerDocument.activeElement === button;
      setBusy(false);
    }
  };
  const confirmSinglePort = async controller => {
    const { signal } = controller;
    const cancel = () => controller.abort();
    window.addEventListener('popstate', cancel);
    try {
      const hasSettings = await hasPortStationSettings(api, entry, signal);
      signal.throwIfAborted();
      if (!hasSettings) return true;
      return await new Promise(resolve => {
        const settle = confirmed => {
          signal.removeEventListener('abort', abort);
          setModeConfirmation(null);
          resolve(confirmed);
        };
        const abort = () => settle(false);
        signal.addEventListener('abort', abort, { once: true });
        setModeConfirmation(() => settle);
      });
    } catch (error) {
      if (signal.aborted) return false;
      throw Object.assign(new Error('Could not check port Station settings', { cause: error }), {
        code: 'port_station_settings_unavailable',
      });
    } finally {
      window.removeEventListener('popstate', cancel);
    }
  };
  const submit = async (method, form, siblingRevision, selectedSave) => {
    const focusSettings = form?.contains(form.ownerDocument.activeElement);
    const data = form ? new FormData(form) : undefined;
    const controller = new AbortController();
    action.current = controller;
    const { signal } = controller;
    setBusy(true);
    setError(null);
    setFieldErrors([]);
    setFallback(false);
    let conflictRead;
    try {
      if (disablingMultiport && !await confirmSinglePort(controller)) return;
      let body = method === 'DELETE' ? undefined : selectedSave?.local ?? localDraft;
      if (method === 'PATCH') body = selectedSave ? draftPatch(baseline, selectedSave.local) : patch;
      if (data && (showSecrets || inlinePassword)) {
        const edits = credentialPatch(secretFields, key =>
          inlinePassword && key === inlinePassword.path + ':mode' ? passwordIntent : data.get(key));
        for (const key of [...data.keys()]) data.delete(key);
        if (method === 'PATCH') body = [...patch, ...edits];
        if (method === 'POST' || method === 'PUT') {
          body = edits.reduce((value, edit) => {
            const slot = secretFields.find(field => field.path === edit.path);
            return setField(value, slot.tokens, edit.value);
          }, body);
        }
        if (method === 'PATCH' && body.length === 0) return;
      }
      if (showSecrets || passwordIntent || mailbox && inlinePassword) clearSecrets();
      const write = async () => {
        let target = resource;
        if (siblingRevision && resource.body.meta?.configuration_revision !== siblingRevision) {
          // A successful sibling write can advance the shared ETag. Only use its exact
          // revision when the authored resource and its displayed defaults still match.
          const current = await readBack(resource.url, signal);
          if (current.fresh.body.meta?.configuration_revision === siblingRevision && sameSettings(current)) target = current.fresh;
        }
        const send = candidate => {
          signal.throwIfAborted();
          return api.write(entry, candidate, method, { etag: candidate.etag, body, signal });
        };
        try {
          return await send(target);
        } catch (failure) {
          if (signal.aborted || failure.status !== 412 || secretFields.length || disablingMultiport ||
              !['PATCH', 'PUT'].includes(method)) throw failure;
          // A controller revision change invalidates every resource validator. Replay
          // once only when the refreshed resource and all displayed settings match.
          conflictRead = readBack(resource.url, signal);
          const current = await conflictRead.catch(() => undefined);
          if (!current || !sameSettings(current)) throw failure;
          const { fresh, readings: { effective, siteEffective } } = current;
          const projections = [effective, siteEffective].filter(Boolean);
          if (!strongValidator.test(fresh.etag ?? '') || fresh.etag === target.etag ||
              fresh.body.id !== target.body.id || fresh.body.key !== target.body.key ||
              (!effective && api.links(fresh, 'rpt:effective').length > 0) ||
              (projections.length && !settingsRevisionMatches(fresh, ...projections))) throw failure;
          conflictRead = undefined;
          return send(fresh);
        }
      };
      const session = preview.session.current;
      const accepted = await (session ? session.save(write) : write());
      const membershipChange = method === 'POST' || method === 'DELETE';
      setReceipt(membershipChange && onSaved ? null : accepted);
      setLatest(null);
      setRemove(false);
      if (membershipChange) {
        if (inherited) setEdits([]);
        onSaved?.(accepted, method);
      } else {
        await syncAccepted(signal, focusSettings, selectedSave, accepted);
      }
      signal.throwIfAborted();
      return accepted.body?.desired_revision;
    } catch (failure) {
      if (signal.aborted) return;
      if (setupAccount && await setupAccount.onSaveFailure(failure, signal)) return;
      const feedback = await configurationConflict(api, entry, failure, signal);
      if (signal.aborted) return;
      setError(feedback);
      if (showSecrets) setSecretVersion(version => version + 1);
      if (failure.status === 412) {
        setStale(true);
        await readLatest(signal, method === 'DELETE', conflictRead);
      }
      if (selectedSave) throw failure;
    } finally {
      if (!signal.aborted || disablingMultiport) setBusy(false);
    }
  };
  const valid = form => {
    if (showSecrets) {
      for (const field of secretFields) validateCredentialInput(form.elements.namedItem(field.path), field, t);
    }
    const invalid = invalidSettingFields(form, t);
    if (invalid.length) {
      if (protocolAccount || profile === 'event' || profile === 'control') revealField(form.ownerDocument.getElementById(invalid[0].id));
      setError({ code: 'invalid_fields' });
      setFieldErrors(invalid);
      return false;
    }
    return true;
  };
  const method = create ? 'POST' : canPatch ? 'PATCH' : 'PUT';
  const flatList = profile === 'memories' || profile === 'scan-lists';
  const savesListItems = profile === 'command' || flatList;
  const collectionCommit = savesListItems ? {
    blocked: !writable || busy || writeBlocked,
    async save(path, changes) {
      const withinSelection = edit => path.every((token, index) => edit.path[index] === token);
      const selectedEdits = changes.reduce((current, change) => recordSettingEdit(
        current, formDraft(current).display, change.path, change.value, { baseline, remove: change.value === undefined },
      ), edits.filter(withinSelection));
      const local = formDraft(selectedEdits).local;
      if (draftPatch(baseline, local).length) {
        await submit(method, undefined, undefined, { local, retained: edits.filter(edit => !withinSelection(edit)) });
      }
    },
    invalid: form => invalidSettingFields(form, t),
    feedback: (error, fields) => <Feedback error={error} fields={fields} t={t} />,
  } : undefined;
  const validateForm = event => {
    event.preventDefault();
    if (general) void general.save();
    else if (writable && !busy && !writeBlocked && hasChanges && valid(event.currentTarget)) {
      void submit(method, event.currentTarget);
    }
  };
  const clearSecrets = () => {
    setPasswordIntent(null);
    setSecretVersion(version => version + 1);
  };
  const reset = () => {
    if (inlinePassword) clearSecrets();
    previewChanged();
    if (create && protocolAccount) {
      customPhonePort.current = false;
      setDraft(baseline);
    }
    else setEdits(resetPaths.map(path => ({ path, value: fieldsAt(factorySettings, path), reset: true })));
    setDraftVersion(version => version + 1);
    setError(null);
    setFieldErrors([]);
  };
  const discard = () => {
    if (namedMember) {
      if (inherited && writeBlocked) onDiscard?.();
      namedMember.dismiss();
      return;
    }
    void preview.session.current?.clear();
    setDraft(baseline);
    setEdits([]);
    setDraftVersion(version => version + 1);
    clearSecrets();
    setError(null);
    setFieldErrors([]);
    if (inherited && writeBlocked) onDiscard?.();
  };
  const canReset = !writeBlocked && (protocolAccount && (create || Boolean(passwordIntent)) ||
    direct && (resetPaths.length > 0 || edits.length > 0));
  const actions = useRef();
  const register = general?.register;
  useLayoutEffect(() => {
    actions.current = { dirty: hasChanges, blocked: busy || writeBlocked, canReset, reset, discard,
      order: disablingMultiport ? -1 : Number(profile === 'radio'),
      url: resource.url, validate: () => valid(editorForm.current),
      save: revision => submit(method, editorForm.current, revision) };
  });
  useLayoutEffect(() => {
    if (register && writable) return register(profile, actions);
  }, [register, writable, profile, hasChanges, busy, writeBlocked, canReset]);
  const updateFieldError = (id, input) => {
    if (input?.dataset.configLabel !== undefined || !fieldMessages.has(id)) return;
    const remaining = fieldErrors.flatMap(field => {
      if (field.id !== id) return [field];
      return input && !input.validity.valid ? [{ ...field, message: fieldValidationMessage(input, t) }] : [];
    });
    setFieldErrors(remaining);
    if (!remaining.length) setError(clearValidationError);
  };
  const updateFieldErrors = event => {
    updateFieldError(event.target.id, event.target);
    previewChanged();
  };
  const removal = canRemove && <>
    {remove && (protocolAccount ? <span>{t('config-delete-confirm')}</span> : <p>{t('config-delete-confirm')}</p>)}
    <button ref={removeButton} type="button" disabled={busy || lifecycleBlocked || general?.saving}
      onKeyDown={event => {
        if (event.key === 'Enter' && event.repeat) event.preventDefault();
      }} onClick={() => {
        if (remove) void submit('DELETE');
        else setRemove(true);
      }}><ControlIcon name="remove" />{t(remove ? 'config-delete-confirm-button' : 'config-delete')}</button>
    {remove && <button type="button" onClick={() => {
      setRemove(false);
      removeButton.current?.focus();
    }}>{t('config-cancel')}</button>}
  </>;

  const nameField = namedMember && create && !inherited && info.schema?.properties?.key;
  const schema = nameField ? { ...info.schema, properties: { key: nameField, ...info.schema.properties } } : info.schema;
  const fieldsVersion = savesListItems ? draftVersion : `${resource.etag}:${draftVersion}`;
  const profileFields = {
    schema, draft: settingsDraft.display, effective: effectiveFields, direct, authored: localDraft,
    sources: effective?.body?.meta?.sources, profile, t, api, entry, base: resource.url, update, defaultCourtesyLevel,
    label: args => {
      if (allStarLink && args.key === 'directory_file') return t('config-asl-file-path');
      if (messageProfile) {
        if (args.pointer === '/key') return t('config-message-id');
        const labels = {
          '/configuration/name': 'name', '/configuration/content': 'text', '/configuration/dtmf_id': 'dtmf-id',
          '/configuration/speech/text': 'speech-text', '/configuration/morse/text': 'morse-text',
          '/configuration/playback/repeat': 'repeat', '/configuration/speech/model': 'speech-model',
          '/configuration/file_contents': 'file-upload',
        };
        if (labels[args.pointer]) return t('config-message-' + labels[args.pointer]);
      }
      return label(args);
    },
    readOnly: !writable, creating: create && !inherited, fieldMessages, showSetting, eventReferences,
    automation: Boolean(namedMember), collectionCommit, messageLanguage, equipment, portSetup, setupAccount: Boolean(setupAccount),
    clearFieldError: updateFieldError,
    rigControlOptions: info.rigControlOptions, rigModel,
  };
  const directoryPath = ['configuration', 'directory_file_contents'];
  const configuration = allStarLink && schemaNode(info.schema, info.schema?.properties?.configuration);
  const fileSchema = configuration && schemaNode(info.schema, configuration.properties?.directory_file_contents);
  const directory = fileSchema?.type === 'string' && {
    value: fieldsAt(settingsDraft.display, directoryPath),
    limit: fileSchema.maxLength ?? 524288,
    update: (value, remove) => update(directoryPath, value, remove),
    readOnly: !writable,
  };
  const setListForm = form => {
    editorForm.current = form;
    settings.current = form;
  };
  return <>
    {modeConfirmation && <SettingsModal title={t('config-single-port-confirm-title')} t={t}
      showClose={false} onClose={() => modeConfirmation(false)}>
      <p>{t('config-single-port-confirm-warning')}</p>
      <button type="button" onClick={() => modeConfirmation(false)}>{t('config-cancel')}</button>{' '}
      <button type="button" onClick={() => modeConfirmation(true)}>{t('config-single-port-confirm-button')}</button>
    </SettingsModal>}
    <Feedback error={error} fields={fieldErrors} t={t} />
    {receipt && <Activation api={api} receipt={receipt} t={t} />}
    {readbackRequired && <button type="button" aria-disabled={busy} onClick={event => void refreshReadback(event)}>
      {t('config-readback-refresh')}
    </button>}
    {fallback && <p role="alert">{t('config-fallback')}</p>}
    {comparisonBlocked && !stale && <p role="alert">{t('config-defaults-unavailable')}</p>}
    {latest && <Difference Heading={DetailHeading} rows={draftPatch(baseline, latest.local).filter(({ path }) =>
      info.context?.scope !== 'site' || !portOnlySetting(path, bindings, true))} t={t} />}
    {latest && siteEffective && latest.readings.siteEffective &&
      <Difference Heading={DetailHeading} rows={draftPatch(siteFields, effectiveDocument(latest.readings.siteEffective))
        .filter(({ path }) => !portOnlySetting(path, bindings, true))}
        heading="config-stale-site-defaults" t={t} />}
    {(stale || comparisonBlocked) && <button type="button" aria-disabled={busy} onClick={event => {
      if (busy) return;
      if (!latest) {
        void refreshReadback(event);
        return;
      }
      if (direct) setEdits(current => current.filter(({ path, reset }) =>
        !reset || canResetSetting(path, bindings, profile, latest.readings.siteEffective)));
      else setDraft(rebaseDraft(baseline, draft, latest.local));
      setBaseline(latest.local);
      setResource(latest.fresh);
      setReadings(latest.readings);
      setDraftVersion(version => version + 1);
      setLatest(null);
      setStale(false);
      setError(null);
      settings.current?.focus();
    }}>{t(latest ? 'config-review-current' : 'config-stale-refresh')}</button>}
    {!removalOnly && <form ref={flatList ? setListForm : editorForm} tabIndex={flatList ? -1 : undefined}
      noValidate onSubmit={validateForm} onChange={updateFieldErrors}>
      <fieldset ref={flatList ? undefined : settings} tabIndex={flatList ? undefined : -1}
        role={flatList ? 'presentation' : undefined} className={flatList ? 'config-flat-list' : undefined}
        aria-label={profile === 'telemetry-settings' ? t('config-general-telemetry') : undefined}
        disabled={busy || readbackRequired || general?.saving}>
        {!flatList && profile !== 'telemetry-settings' && <legend>{t(portSetup ? 'config-port-settings' : genericCreate ? 'config-create-fields' : 'config-settings')}</legend>}
        {previewingInterface && <p>{t('config-interface-level-preview')}</p>}
        {inherited && <p>{t(messageProfile ? 'config-message-inherited-edit' : 'config-inherited-resource')}</p>}
        {namedMember?.name && <div>
          <label>{t(mailbox ? 'config-mailbox-number' : 'config-collection-column-name')}
            <input id={nameId} type="text"
              value={fieldsAt(settingsDraft.display, displayNamePath) ?? namedMember.name}
              readOnly={!displayName || !writable} required={Boolean(displayName && writable)}
              maxLength={schemaNode(info.schema, displayName)?.maxLength}
              onChange={event => update(displayNamePath, event.target.value)} />
          </label>
        </div>}
        {protocolAccount ? <ProtocolAccountSections
          profile={profile} directory={directory} extra={extraAccountSection} fieldsVersion={fieldsVersion} setupAccount={setupAccount} t={t}
          render={(configurationFields, configurationParent) => <ProfileFields {...profileFields}
            configurationFields={configurationFields} configurationParent={configurationParent} />}
          password={inlinePassword && <AccountPassword key={secretVersion} field={inlinePassword}
            initial={!create && resource.body.meta?.credentials?.password_configured ? passwordPlaceholder : ''}
            intent={passwordIntent} required={Boolean(setupAccount)} disabled={!writable} t={t} fieldMessages={fieldMessages}
            onChange={setPasswordIntent} />} />
          : (!showSecrets || create) && <ProfileFields key={fieldsVersion} {...profileFields} />}
        {mailbox && inlinePassword && <AccountPassword key={secretVersion} field={inlinePassword}
          initial={!create && resource.body.meta?.credentials?.pin_configured ? passwordPlaceholder : ''}
          intent={passwordIntent} create={create} disabled={!writable} t={t} fieldMessages={fieldMessages}
          onChange={setPasswordIntent} />}
        {showSecrets && <div key={secretVersion}>{secretFields.map(field => <SecretEdit key={field.path}
          field={field} flags={resource.body.meta?.credentials} create={create} t={t} fieldMessages={fieldMessages}
          clearFieldError={updateFieldError}
          name={label({ profile, pointer: pointer(field.tokens), key: field.key }) ?? t('config-credential')} />)}</div>}
        {edits.some(edit => edit.reset) && <p>{t('config-reset-defaults-staged')}</p>}
        {general && writable && <button type="submit" hidden>{t('config-saved-submit')}</button>}
        {!flatList && !general && (writable || namedMember) && <div className={protocolAccount || namedMember ? 'config-account-actions' : undefined}>
          {writable && <>
            <button type="submit" disabled={writeBlocked || !hasChanges}>
              <ControlIcon name={genericCreate ? 'add' : 'save'} />{createLabel ?? t(genericCreate ? 'config-create' : 'config-saved-submit')}
            </button>{' '}
            {(direct || protocolAccount) && <button type="button" disabled={!canReset} onClick={reset}><ControlIcon name="reset" />{t('config-reset-defaults')}</button>}{' '}
            {protocolAccount && removal}
          </>}
          {!setupAccount && <button type="button" onClick={discard}><ControlIcon name="discard" />{t(namedMember ? 'config-dialog-discard' : 'config-discard')}</button>}
        </div>}
        {preview.message === 'config-preview-active' && <p>{t(preview.message)}</p>}
        {collection && <div role="status">{preview.message && preview.message !== 'config-preview-active'
          && <p>{t(preview.message)}</p>}</div>}
      </fieldset>
    </form>}
    {removal && (general ? general.removalHost && createPortal(<div>{removal}</div>, general.removalHost)
      : (!protocolAccount || !writable || removalOnly) && <div>{removal}</div>)}
  </>;
}
