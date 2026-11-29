import { useEffect, useId, useRef, useState } from 'react';
import { schemaNode } from './configuration/authoring.js';
import { Feedback, useRead } from './configuration/resource.jsx';
import { HalError } from './hal/client.js';
import { discoverOperationRequest, operationNeedsAttention, operationOwner, sameOperationOwner, submitPortOperation } from './hal/operations.js';

const visibleStates = new Set(['submitted', 'completed', 'rejected', 'indeterminate']);

export function RadioDtmf({ api, entry, portId, status, t, label }) {
  const title = useId();
  const input = useId();
  const help = useId();
  const pending = useRef(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);
  const [response, setResponse] = useState(null);
  const [receipt, setReceipt] = useState(null);
  const [freshOwner, setFreshOwner] = useState(null);
  useEffect(() => () => pending.current?.abort(), []);

  const { data: controls } = useRead(signal => status ? discoverOperationRequest(api, entry, signal) : undefined,
    [api, entry, status]);
  const owner = (freshOwner?.descriptor === status && freshOwner?.value) || operationOwner(status);
  const variant = controls?.actions.get('execute_dtmf')?.[0];
  if (!owner || !variant) return null;
  const digitsSchema = schemaNode(controls.schema, variant.properties?.digits);
  if (digitsSchema.type !== 'string') return null;

  async function send(event) {
    event.preventDefault();
    if (pending.current) return;
    const field = event.currentTarget.elements.namedItem('digits');
    if (!field.reportValidity()) return;
    const digits = field.value;
    const controller = new AbortController();
    const { signal } = controller;
    pending.current = controller;
    setBusy(true);
    setError(null);
    setReceipt(null);
    try {
      const active = operationOwner(await api.get(status.url, { signal }));
      setFreshOwner({ descriptor: status, value: active });
      if (!sameOperationOwner(owner, active)) throw new HalError('conflict', 409);
      field.value = '';
      await submitPortOperation(api, entry, controls.operations, {
        action: { action: 'execute_dtmf', digits },
        targets: [portId],
        expected_active_revision: active.active_revision,
      }, signal, result => {
        setReceipt(visibleStates.has(result?.state) ? result.state : null);
        const text = result?.outcomes?.find(row => row.target === portId)?.result?.text;
        if (typeof text === 'string' && text.trim()) setResponse(text);
      });
    } catch (error) {
      if (!signal.aborted) setError(error);
    } finally {
      if (!signal.aborted) {
        pending.current = null;
        setBusy(false);
      }
    }
  }

  return <section aria-labelledby={title}>
    <h2 id={title}>{t('radio-dtmf-title')}</h2>
    <Feedback error={error} t={t} />
    {receipt && <p role={operationNeedsAttention(receipt) ? 'alert' : undefined}>
      {t('connections-receipt', { state: label({ key: 'state', value: receipt }) ?? receipt })}
    </p>}
    <form onSubmit={send} aria-busy={busy}>
      <label htmlFor={input}>{t('radio-dtmf-sequence')}</label>{' '}
      <input id={input} name="digits" type="text" required readOnly={busy} autoComplete="off" autoCapitalize="none"
        spellCheck={false} aria-describedby={help} minLength={digitsSchema.minLength}
        maxLength={digitsSchema.maxLength} pattern={digitsSchema.pattern} />{' '}
      <button type="submit" aria-disabled={busy}>{t('radio-dtmf-send')}</button>
      <p id={help}>{t('radio-dtmf-help')}</p>
    </form>
    <section>
      <h3>{t('radio-last-response')}</h3>
      <p>{response ?? t('radio-no-response')}</p>
    </section>
  </section>;
}
