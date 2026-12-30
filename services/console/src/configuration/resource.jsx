import { useContext, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import {
  applySettingEdits, credentialFields, credentialPatch, draftPatch, fieldDefault, fieldsAt, pointer, portOnlySetting,
  rebaseDraft, recordSettingEdit, resetSettingPaths, setField, settingsRevisionMatches, validCredentialValue,
} from './authoring.js';
import { isUuid } from '../display-names.js';
import { FieldError, fieldErrorAttributes, ProfileFields } from './fields.jsx';
import { GeneralActions } from './general-actions.jsx';
import { publicSettingPreview, publicSettingText } from './presentation.js';
import { createSettingsPreview, previewCollection } from './preview.js';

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

const errorId = error => {
  if (error?.code === 'readback_failed') return 'config-readback-error';
  if (error?.code === 'stale_readback_failed') return 'config-stale-read-error';
  if (error?.code === 'invalid_fields') return 'config-client-invalid';
  if (error?.status === 403) return 'config-denied';
  if (error?.status === 404 || error?.status === 410) return 'config-missing';
  if (error?.status === 409) return 'config-conflict';
  if (error?.status === 412) return 'config-stale';
  if (error?.status === 422) return 'config-server-invalid';
  if (error?.code === 'credential_invalid') return 'config-credential-invalid';
  if (error?.code === 'durability_unknown') return 'config-durability-unknown';
  if (error?.status === 405 || error?.code === 'method_unavailable') return 'config-unavailable';
  return 'config-request-error';
};

export function Feedback({ error, t, fields = [] }) {
  const heading = useRef(null);
  useEffect(() => {
    if (error) heading.current?.focus();
  }, [error]);
  if (!error) return null;
  return <div role="alert">
    <p tabIndex={-1} ref={heading}>{t(errorId(error))}</p>
    {fields.length > 0 && <ul>{fields.map(({ id, name, message }) =>
      <li key={id}><a href={'#' + id} onClick={event => {
        const input = event.currentTarget.ownerDocument.getElementById(id);
        if (input) {
          event.preventDefault();
          input.focus();
        }
      }}>{name}</a>{' · '}{message}</li>)}</ul>}
  </div>;
}

function validateCredentialInput(input, field, t) {
  if (input && field.valueType === 'hash') {
    const invalid = input.value !== '' && !validCredentialValue(field, input.value);
    input.setCustomValidity(invalid ? t('config-credential-invalid') : '');
  }
}

function SecretEdit({ field, flags, create, name, t, fieldMessages, clearFieldError }) {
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
export function Activation({ api, receipt, t }) {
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
  if (!accepted) return null;
  const status = observation?.receipt === receipt ? observation.status : undefined;
  const outcome = error ? 'config-activation-unavailable' : waitEnded ? 'config-activation-wait-ended'
    : activationOutcome(status, accepted) ?? 'config-activation-reading';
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
    <button type="button" onClick={() => setRefresh(value => value + 1)}>{t('config-activation-refresh')}</button>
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
function inheritSetting(path, profile, siteEffective) {
  if (profile === 'port' && pointer(path) === '/configuration/name') return false;
  const meta = siteEffective?.body?.meta;
  const relative = path[0] === 'configuration' ? path.slice(1) : path;
  if (meta?.deferred_relationships?.some(field => relative.includes(field))) return false;
  const target = pointer(relative);
  return Object.entries(meta?.sources ?? {}).every(([field, origin]) => {
    const source = field.split('/')[1] === 'configuration' ? field.slice('/configuration'.length) : field;
    return origin.kind !== 'derived' || (source !== target &&
      !source.startsWith(target + '/') && !target.startsWith(source + '/'));
  });
}

function canResetSetting(path, bindings, profile, siteEffective) {
  if (portOnlySetting(path, bindings)) return false;
  const field = pointer(path);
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
  const [schema, readings] = await Promise.all([
    create && (!inherited || methods.has('POST')) ? api.requestSchema(entry, resource, 'POST', { signal })
      : api.follow(profile, 'describedby', { signal }).then(result => result?.body),
    create && !inherited ? undefined : readSettings(api, resource, signal, context),
  ]);
  return { schema, methods, profile: profile?.body?.profile ?? schema?.title, ...readings, context };
}

function fieldMessage(input, t) {
  const { validity } = input;
  if (validity.valueMissing) return t('config-required-value');
  if (validity.customError) return input.validationMessage;
  if (validity.rangeUnderflow || validity.rangeOverflow || validity.badInput) {
    return t('config-invalid-number');
  }
  if (validity.stepMismatch) return t('config-invalid-step', { step: Number(input.step) || 1 });
  if (validity.tooShort) return t('config-invalid-short', { length: input.minLength });
  if (validity.tooLong) return t('config-invalid-long', { length: input.maxLength });
  return t('config-invalid-format');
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

export function Editor({ api, entry, initial, info, t, label, create, onSaved, onReadback, onDiscard,
  DetailHeading, previewActive, visiblePath, defaults, removalOnly, eventReferences }) {
  const general = useContext(GeneralActions);
  const profile = create ? info.schema?.title?.replace(/-create$/, '').replace(/-collection$/, '') : info.profile;
  const inherited = info.context?.inherited;
  const secretFields = credentialFields(info.schema);
  const showSecrets = (create && !inherited) || profile?.endsWith('-credentials');
  const direct = Boolean(info.context && !showSecrets);
  const bindings = info.context?.portOnlyPaths ?? [];
  const showSetting = path => {
    if (path.at(-1) === 'inherit_from' || visiblePath?.(path) === false) return false;
    if (inherited) return path[0] !== 'key';
    return info.context?.scope !== 'site' || !portOnlySetting(path, bindings);
  };
  const effectiveDocument = projection => projection && publicAuthored(sparse(projection, true), secretFields);
  const localDocument = resource => inherited ? {
    key: inherited.body.key,
    ...(Object.hasOwn(info.schema?.properties ?? {}, 'configuration') && { configuration: {} }),
  }
    : publicAuthored(create ? (defaults?.(fieldDefault(info.schema, info.schema)) ?? fieldDefault(info.schema, info.schema))
      : sparse(resource), secretFields);
  const [resource, setResource] = useState(initial);
  const [baseline, setBaseline] = useState(() => localDocument(initial));
  const [draft, setDraft] = useState(baseline);
  const [edits, setEdits] = useState([]);
  const [readings, setReadings] = useState(info);
  const { effective, siteEffective, comparisonBlocked } = readings;
  const effectiveFields = effectiveDocument(effective);
  const siteFields = effectiveDocument(siteEffective);
  const formDraft = current => applySettingEdits(baseline, effectiveFields, siteFields, current,
    path => !portOnlySetting(path, bindings, true) && inheritSetting(path, profile, siteEffective));
  const settingsDraft = direct ? formDraft(edits) : { local: draft, display: draft };
  const localDraft = settingsDraft.local;
  const resetPaths = direct
    ? resetSettingPaths(info.schema, baseline, profile, label, path => showSetting(path) &&
      canResetSetting(path, bindings, profile, siteEffective))
    : [];
  const [latest, setLatest] = useState(null);
  const [stale, setStale] = useState(false);
  const [receipt, setReceipt] = useState(null);
  const [fallback, setFallback] = useState(false);
  const [error, setError] = useState(null);
  const [fieldErrors, setFieldErrors] = useState([]);
  const fieldMessages = new Map(fieldErrors.map(({ id, message }) => [id, message]));
  const [busy, setBusy] = useState(false);
  const [readbackRequired, setReadbackRequired] = useState(false);
  const [secretVersion, setSecretVersion] = useState(0);
  const [draftVersion, setDraftVersion] = useState(0);
  const [remove, setRemove] = useState(false);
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
      if (remaining.length === 0) setError(current => current?.code === 'invalid_fields' ? null : current);
    }
  }, [draft, edits, fieldErrors]);
  const patch = showSecrets && !create ? [] : draftPatch(baseline, localDraft);
  const hasChanges = (create && !inherited) || showSecrets || patch.length > 0;
  const lifecycleBlocked = stale || readbackRequired;
  const writeBlocked = lifecycleBlocked || comparisonBlocked;
  const canWrite = Boolean(resource.etag);
  const canReplace = canWrite && info.methods.has('PUT') && !showSecrets;
  const canPatch = canWrite && info.methods.has('PATCH');
  const canRemove = canWrite && info.methods.has('DELETE') && !create;
  const writable = create ? canWrite && info.methods.has('POST') : canPatch || canReplace;
  const collection = previewActive && writable && direct && !create && !secretFields.length && !writeBlocked
    ? previewCollection(api, resource) : undefined;
  const preview = useSettingsPreview({ api, entry, collection, form: editorForm, edit: previewEdit,
    payload: hasChanges && { base_etag: resource.etag, configuration: localDraft.configuration ?? {} } });
  const previewChanged = () => { if (collection) setPreviewEdit(edit => edit + 1); };
  const update = (path, value, remove) => {
    previewChanged();
    if (direct) setEdits(current => recordSettingEdit(current, formDraft(current).display, path, value, { remove, baseline }));
    else setDraft(current => {
      const clearingEnd = create && profile === 'event' && path[0] === 'end'
        && (value === '' || value === undefined);
      if (!clearingEnd) return setField(current, path, value);
      const next = setField(current, path, undefined);
      return Object.keys(next.end ?? {}).length ? next : setField(next, ['end'], undefined);
    });
  };
  const readBack = async (target, signal, allowNoComparison = false) => {
    const fresh = await api.get(target, { signal });
    const next = await readSettings(api, fresh, signal, direct ? info.context : undefined);
    if (next.comparisonBlocked && !allowNoComparison) throw new Error('settings_defaults_unavailable');
    return { fresh, local: localDocument(fresh), readings: next };
  };
  const syncAccepted = async (signal, focusSettings = false) => {
    try {
      const { fresh, local, readings: next } = await readBack(resource.url, signal);
      signal.throwIfAborted();
      restoreFocus.current = focusSettings;
      setResource(fresh);
      setBaseline(local);
      setDraft(local);
      setEdits([]);
      setReadings(next);
      setDraftVersion(version => version + 1);
      setFallback(!showSecrets && draftPatch(localDraft, local).length > 0);
      setReadbackRequired(false);
      onReadback?.(fresh);
    } catch {
      if (signal.aborted) return;
      setReadbackRequired(true);
      setError({ code: 'readback_failed' });
    }
  };
  const readLatest = async (signal, allowNoComparison) => {
    try {
      const current = await readBack(resource.url, signal, allowNoComparison);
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
  const submit = async (method, form, siblingRevision) => {
    const focusSettings = form?.contains(form.ownerDocument.activeElement);
    const data = form ? new FormData(form) : undefined;
    const controller = new AbortController();
    action.current = controller;
    const { signal } = controller;
    setBusy(true);
    setError(null);
    setFieldErrors([]);
    setFallback(false);
    try {
      let body = method === 'DELETE' ? undefined : localDraft;
      if (method === 'PATCH') body = patch;
      if (data && showSecrets) {
        const edits = credentialPatch(secretFields, key => data.get(key));
        for (const key of [...data.keys()]) data.delete(key);
        if (method === 'PATCH') body = [...patch, ...edits];
        if (method === 'POST') {
          body = edits.reduce((value, edit) => {
            const slot = secretFields.find(field => field.path === edit.path);
            return setField(value, slot.tokens, edit.value);
          }, body);
        }
        if (method === 'PATCH' && body.length === 0) return;
      }
      if (showSecrets) setSecretVersion(version => version + 1);
      const write = async () => {
        let target = resource;
        if (siblingRevision && resource.body.meta?.configuration_revision !== siblingRevision) {
          // A successful sibling write can advance the shared ETag. Only use its exact
          // revision when the authored resource and its displayed defaults still match.
          const current = await readBack(resource.url, signal);
          if (current.fresh.body.meta?.configuration_revision === siblingRevision &&
              !draftPatch(baseline, current.local).length &&
              !draftPatch(effectiveFields, effectiveDocument(current.readings.effective)).length &&
              !draftPatch(siteFields, effectiveDocument(current.readings.siteEffective)).length) target = current.fresh;
        }
        signal.throwIfAborted();
        return api.write(entry, target, method, { etag: target.etag, body, signal });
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
        await syncAccepted(signal, focusSettings);
      }
      signal.throwIfAborted();
      return accepted.body?.desired_revision;
    } catch (failure) {
      if (signal.aborted) return;
      setError(failure);
      if (showSecrets) setSecretVersion(version => version + 1);
      if (failure.status === 412) {
        setStale(true);
        await readLatest(signal, method === 'DELETE');
      }
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  };
  const valid = form => {
    if (showSecrets) {
      for (const field of secretFields) validateCredentialInput(form.elements.namedItem(field.path), field, t);
    }
    const invalid = [];
    for (const input of form.elements) {
      const { configLabel, configIssue } = input.dataset;
      if (configIssue) {
        invalid.push({ id: input.id, name: configLabel, message: configIssue });
      } else if (input.willValidate && !input.validity.valid) {
        invalid.push({
          id: input.id,
          name: input.labels?.[0]?.textContent ?? t('config-invalid-field'),
          message: fieldMessage(input, t),
        });
      }
    }
    if (invalid.length) {
      setError({ code: 'invalid_fields' });
      setFieldErrors(invalid);
      return false;
    }
    return true;
  };
  const method = create ? 'POST' : canPatch ? 'PATCH' : 'PUT';
  const validateForm = event => {
    event.preventDefault();
    if (general) void general.save();
    else if (writable && !busy && !writeBlocked && hasChanges && valid(event.currentTarget)) {
      void submit(method, event.currentTarget);
    }
  };
  const reset = () => {
    previewChanged();
    setEdits(resetPaths.map(path => ({ path, reset: true })));
    setDraftVersion(version => version + 1);
    setError(null);
    setFieldErrors([]);
  };
  const discard = () => {
    void preview.session.current?.clear();
    setDraft(baseline);
    setEdits([]);
    setDraftVersion(version => version + 1);
    setSecretVersion(version => version + 1);
    setError(null);
    setFieldErrors([]);
    if (inherited && writeBlocked) onDiscard?.();
  };
  const canReset = direct && !writeBlocked && (resetPaths.length > 0 || edits.length > 0);
  const actions = useRef();
  const register = general?.register;
  useLayoutEffect(() => {
    actions.current = { dirty: hasChanges, blocked: busy || writeBlocked, canReset, reset, discard,
      radio: profile === 'radio', url: resource.url, validate: () => valid(editorForm.current),
      save: revision => submit(method, editorForm.current, revision) };
  });
  useLayoutEffect(() => {
    if (register && writable) return register(profile, actions);
  }, [register, writable, profile, hasChanges, busy, writeBlocked, canReset]);
  const updateFieldError = (id, input) => {
    if (input?.dataset.configLabel !== undefined || !fieldMessages.has(id)) return;
    const remaining = fieldErrors.flatMap(field => {
      if (field.id !== id) return [field];
      return input && !input.validity.valid ? [{ ...field, message: fieldMessage(input, t) }] : [];
    });
    setFieldErrors(remaining);
    if (!remaining.length) setError(null);
  };
  const updateFieldErrors = event => {
    updateFieldError(event.target.id, event.target);
    previewChanged();
  };
  return <>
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
    {!removalOnly && <form ref={editorForm} noValidate onSubmit={validateForm} onChange={updateFieldErrors}>
      <fieldset ref={settings} tabIndex={-1} disabled={busy || readbackRequired || general?.saving}>
        <legend>{t(create && !inherited ? 'config-create-fields' : 'config-settings')}</legend>
        {inherited && <p>{t('config-inherited-resource')}</p>}
        {!showSecrets || create ? <ProfileFields key={`${resource.etag}:${draftVersion}`}
          schema={info.schema} draft={settingsDraft.display} effective={effectiveFields} direct={direct} authored={localDraft}
          sources={effective?.body?.meta?.sources} profile={profile} t={t} label={label} api={api}
          base={resource.url} update={update} readOnly={!writable} creating={create && !inherited}
          fieldMessages={fieldMessages} showSetting={showSetting} eventReferences={eventReferences}
          clearFieldError={updateFieldError} /> : null}
        {showSecrets && <div key={secretVersion}>{secretFields.map(field => <SecretEdit key={field.path}
          field={field} flags={resource.body.meta?.credentials} create={create} t={t} fieldMessages={fieldMessages}
          clearFieldError={updateFieldError}
          name={label({ profile, pointer: pointer(field.tokens), key: field.key }) ?? t('config-credential')} />)}</div>}
        {edits.some(edit => edit.reset) && <p>{t('config-reset-defaults-staged')}</p>}
        {general && writable && <button type="submit" hidden>{t('config-saved-submit')}</button>}
        {writable && !general && <div>
          <button type="submit" disabled={writeBlocked || !hasChanges}>
            {t(create && !inherited ? 'config-create' : 'config-saved-submit')}
          </button>{' '}
          {direct && <button type="button" disabled={!canReset} onClick={reset}>{t('config-reset-defaults')}</button>}{' '}
          <button type="button" onClick={discard}>{t('config-discard')}</button>
        </div>}
        {preview.message === 'config-preview-active' && <p>{t(preview.message)}</p>}
        {collection && <div role="status">{preview.message && preview.message !== 'config-preview-active'
          && <p>{t(preview.message)}</p>}</div>}
      </fieldset>
    </form>}
    {canRemove && <div>
      {remove && <p>{t('config-delete-confirm')}</p>}
      <button ref={removeButton} type="button" disabled={busy || lifecycleBlocked}
        onKeyDown={event => {
          if (event.key === 'Enter' && event.repeat) event.preventDefault();
        }} onClick={() => {
          if (remove) void submit('DELETE');
          else setRemove(true);
        }}>{t(remove ? 'config-delete-confirm-button' : 'config-delete')}</button>
      {remove && <button type="button" onClick={() => {
        setRemove(false);
        removeButton.current?.focus();
      }}>{t('config-cancel')}</button>}
    </div>}
  </>;
}
