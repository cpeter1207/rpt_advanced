import { useEffect, useId, useRef, useState } from 'react';
import { credentialFields, credentialPatch, draftPatch, fieldDefault, fieldsAt, pointer, rebaseDraft, setField, validCredentialValue } from './authoring.js';
import { FieldError, fieldErrorAttributes, ProfileFields } from './fields.jsx';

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

function Review({ patch, label, profile, t }) {
  return <section>
    <h3>{t('config-draft-review')}</h3>
    <ul>
      {patch.map(({ op, path, value }) => {
        const key = path.split('/').at(-1).replaceAll('~1', '/').replaceAll('~0', '~');
        const name = label({ profile, pointer: path, key }) ?? key;
        return <li key={path}>
          {t('config-review-field', { operation: t('config-' + op), field: name })}
          {value !== undefined && <pre>{JSON.stringify(value, null, 2)}</pre>}
        </li>;
      })}
    </ul>
  </section>;
}

function Difference({ rows, t }) {
  return <section>
    <h3>{t('config-stale-current')}</h3>
    {rows.length ? <dl>{rows.map(({ path, value }) => <div key={path}>
      <dt><code>{path}</code></dt>
      <dd>{value === undefined ? t('config-not-set') : <pre>{JSON.stringify(value, null, 2)}</pre>}</dd>
    </div>)}</dl> : <p>{t('config-stale-same')}</p>}
  </section>;
}

const ACTIVATION_CHECKS = 12;

function activationOutcome(status, accepted) {
  if (!status) return undefined;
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
  return <div>
    <div role="status">
      <p>{t('config-saved', { revision: accepted })}</p>
      {status && <p>{t('config-active', { revision: status.active_revision ?? t('config-not-set') })}</p>}
      {outcome !== 'active' && <p>{t(outcome)}</p>}
    </div>
    <button type="button" onClick={() => setRefresh(value => value + 1)}>{t('config-activation-refresh')}</button>
  </div>;
}

/** Read the authoring resource's active profile, schema, ETag, and effective projection. */
export async function editorData(api, entry, resource, signal, create = false) {
  const profile = await api.follow(resource, 'profile', { signal });
  const methods = await api.methods(entry, resource);
  const [schema, effective] = await Promise.all([
    create ? api.requestSchema(entry, resource, 'POST', { signal })
      : api.follow(profile, 'describedby', { signal }).then(result => result?.body),
    create ? undefined : api.follow(resource, 'rpt:effective', { signal }).catch(error => {
      if (error.status === 404 || error.status === 503) return undefined;
      throw error;
    }),
  ]);
  return { schema, methods, profile: profile?.body?.profile ?? schema?.title, effective };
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

export function Editor({ api, entry, initial, info, t, label, create = false, onSaved }) {
  const profile = create ? info.schema?.title?.replace(/-create$/, '').replace(/-collection$/, '') : info.profile;
  const secretFields = credentialFields(info.schema);
  const showSecrets = create || profile?.endsWith('-credentials');
  const localDocument = resource => publicAuthored(create ? fieldDefault(info.schema, info.schema) : sparse(resource), secretFields);
  const [resource, setResource] = useState(initial);
  const [baseline, setBaseline] = useState(() => localDocument(initial));
  const [draft, setDraft] = useState(baseline);
  const [effective, setEffective] = useState(info.effective);
  const [review, setReview] = useState(false);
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
  const action = useRef(null);
  const settings = useRef(null);
  const restoreFocus = useRef(false);
  useEffect(() => () => action.current?.abort(), []);
  useEffect(() => {
    if (!busy && !readbackRequired && restoreFocus.current) {
      restoreFocus.current = false;
      settings.current?.focus();
    }
  }, [busy, readbackRequired]);
  useEffect(() => {
    const document = settings.current?.ownerDocument;
    if (!document || !fieldErrors.length) return;
    const remaining = fieldErrors.filter(field => document.getElementById(field.id));
    if (remaining.length !== fieldErrors.length) {
      setFieldErrors(remaining);
      if (remaining.length === 0) setError(current => current?.code === 'invalid_fields' ? null : current);
    }
  }, [draft, fieldErrors]);
  const patch = showSecrets && !create ? [] : draftPatch(baseline, draft);
  const writeBlocked = stale || readbackRequired;
  const canWrite = Boolean(resource.etag);
  const canReplace = canWrite && info.methods.has('PUT') && !showSecrets;
  const canPatch = canWrite && info.methods.has('PATCH');
  const canRemove = canWrite && info.methods.has('DELETE') && !create;
  const writable = create ? canWrite && info.methods.has('POST') : canPatch || canReplace;
  const update = (path, value) => {
    setDraft(current => setField(current, path, value));
    setReview(false);
  };
  const readBack = async (target, signal) => {
    const fresh = await api.get(target, { signal });
    const projection = await api.follow(fresh, 'rpt:effective', { signal }).catch(error => {
      if (error.status === 404 || error.status === 503) return undefined;
      throw error;
    });
    return { fresh, local: localDocument(fresh), projection };
  };
  const syncAccepted = async signal => {
    try {
      const { fresh, local, projection } = await readBack(resource.url, signal);
      signal.throwIfAborted();
      setResource(fresh);
      setBaseline(local);
      setDraft(local);
      setEffective(projection);
      setFallback(!showSecrets && draftPatch(draft, local).length > 0);
      setReadbackRequired(false);
    } catch {
      if (signal.aborted) return;
      setReadbackRequired(true);
      setError({ code: 'readback_failed' });
    }
  };
  const readLatest = async signal => {
    try {
      const current = await readBack(resource.url, signal);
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
    if (stale) await readLatest(controller.signal);
    else await syncAccepted(controller.signal);
    if (!controller.signal.aborted) {
      restoreFocus.current = !stale && button.ownerDocument.activeElement === button;
      setBusy(false);
    }
  };
  const submit = async (method, form) => {
    const data = form ? new FormData(form) : undefined;
    const controller = new AbortController();
    action.current = controller;
    const { signal } = controller;
    setBusy(true);
    setError(null);
    setFieldErrors([]);
    setFallback(false);
    try {
      let body = method === 'DELETE' ? undefined : draft;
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
      const accepted = await api.write(entry, resource, method, { etag: resource.etag, body, signal });
      setReceipt(accepted);
      setReview(false);
      setLatest(null);
      setRemove(false);
      if (method === 'POST' || method === 'DELETE') {
        onSaved?.(accepted, method);
      } else {
        await syncAccepted(signal);
      }
    } catch (failure) {
      if (signal.aborted) return;
      setError(failure);
      if (showSecrets) setSecretVersion(version => version + 1);
      if (failure.status === 412) {
        setStale(true);
        await readLatest(signal);
      }
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  };
  const validateForm = event => {
    event.preventDefault();
    if (!writable || busy || writeBlocked) return;
    const form = event.currentTarget;
    if (showSecrets) {
      for (const field of secretFields) validateCredentialInput(form.elements.namedItem(field.path), field, t);
    }
    const invalid = [...form.elements].filter(input => input.willValidate && !input.validity.valid);
    if (invalid.length) {
      setError({ code: 'invalid_fields' });
      setFieldErrors(invalid.map(input => ({
        id: input.id,
        name: input.labels?.[0]?.textContent ?? t('config-invalid-field'),
        message: fieldMessage(input, t),
      })));
      return;
    }
    setError(null);
    setFieldErrors([]);
    if (!review) {
      setReview(true);
      return;
    }
    const method = create ? 'POST' : event.nativeEvent.submitter?.value === 'replace' || !canPatch ? 'PUT' : 'PATCH';
    void submit(method, form);
  };
  const updateFieldError = (id, input) => {
    if (!fieldMessages.has(id)) return;
    const remaining = fieldErrors.flatMap(field => {
      if (field.id !== id) return [field];
      return input && !input.validity.valid ? [{ ...field, message: fieldMessage(input, t) }] : [];
    });
    setFieldErrors(remaining);
    if (!remaining.length) setError(null);
  };
  const updateFieldErrors = event => {
    if (showSecrets) setReview(false);
    updateFieldError(event.target.id, event.target);
  };
  return <>
    <Feedback error={error} fields={fieldErrors} t={t} />
    {receipt && <Activation api={api} receipt={receipt} t={t} />}
    {readbackRequired && <button type="button" aria-disabled={busy} onClick={event => void refreshReadback(event)}>
      {t('config-readback-refresh')}
    </button>}
    {fallback && <p role="status">{t('config-fallback')}</p>}
    {latest && <Difference rows={draftPatch(baseline, latest.local)} t={t} />}
    {stale && <button type="button" aria-disabled={busy} onClick={event => {
      if (busy) return;
      if (!latest) {
        void refreshReadback(event);
        return;
      }
      setDraft(rebaseDraft(baseline, draft, latest.local));
      setBaseline(latest.local);
      setResource(latest.fresh);
      setEffective(latest.projection);
      setLatest(null);
      setStale(false);
      setError(null);
      setReview(false);
      settings.current?.focus();
    }}>{t(latest ? 'config-review-current' : 'config-stale-refresh')}</button>}
    <form noValidate onSubmit={validateForm} onChange={updateFieldErrors}>
      <fieldset ref={settings} tabIndex={-1} disabled={busy || readbackRequired}>
        <legend>{t(create ? 'config-create-fields' : 'config-settings')}</legend>
        {!showSecrets || create ? <ProfileFields key={`${resource.etag}:${draftVersion}`}
          schema={info.schema} draft={draft} effective={effective ? publicAuthored(sparse(effective, true), secretFields) : undefined}
          sources={effective?.body?.meta?.sources} profile={profile} t={t} label={label} api={api}
          base={resource.url} update={update} readOnly={!writable} fieldMessages={fieldMessages}
          clearFieldError={updateFieldError} /> : null}
        {showSecrets && <div key={secretVersion}>{secretFields.map(field => <SecretEdit key={field.path}
          field={field} flags={resource.body.meta?.credentials} create={create} t={t} fieldMessages={fieldMessages}
          clearFieldError={updateFieldError}
          name={label({ profile, pointer: pointer(field.tokens), key: field.key }) ?? t('config-credential')} />)}</div>}
        {review && (patch.length > 0 || showSecrets) && <Review patch={patch} t={t} label={label} profile={profile} />}
        {review && showSecrets && <p>{t('config-credential-confirm')}</p>}
        {review && <p>{t('config-change-impact')}</p>}
        {writable && <div>
          <button type="submit" disabled={writeBlocked || (!create && !showSecrets && patch.length === 0)}>
            {t(review ? create ? 'config-create' : 'config-saved-submit' : 'config-review')}
          </button>{' '}
          {review && canPatch && canReplace && <button type="submit" value="replace" disabled={writeBlocked}>
            {t('config-replace-resource')}
          </button>}{' '}
          <button type="button" onClick={() => {
            setDraft(baseline);
            setDraftVersion(version => version + 1);
            setSecretVersion(version => version + 1);
            setReview(false);
            setError(null);
            setFieldErrors([]);
          }}>{t('config-discard')}</button>
        </div>}
      </fieldset>
    </form>
    {canRemove && <div>
      {remove && <p>{t('config-delete-confirm')}</p>}
      <button type="button" disabled={busy || writeBlocked} onClick={() => {
        if (remove) void submit('DELETE');
        else setRemove(true);
      }}>{t(remove ? 'config-delete-confirm-button' : 'config-delete')}</button>
      {remove && <button type="button" onClick={() => setRemove(false)}>{t('config-cancel')}</button>}
    </div>}
  </>;
}
