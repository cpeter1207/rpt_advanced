import { useEffect, useRef, useState } from 'react';
import { schemaNode } from './configuration/authoring.js';
import { Feedback, useRead } from './configuration/resource.jsx';
import { HalError } from './hal/client.js';
import { discoverOperationRequest, operationNeedsAttention, operationOwner, sameOperationOwner, submitPortOperation } from './hal/operations.js';

const modes = ['FM', 'AM', 'USB', 'LSB'];

export function RemoteRig({ api, entry, port, status, t, label }) {
  const [receipt, setReceipt] = useState(null);
  const [freshOwner, setFreshOwner] = useState(null);
  const [error, setError] = useState(null);
  const [busy, setBusy] = useState(false);
  const pending = useRef(null);
  useEffect(() => () => pending.current?.abort(), []);
  const { data } = useRead(async signal => {
    if (!status || !api.links(port, 'rpt:control').length) return;
    const control = await api.follow(port, 'rpt:control', { signal });
    const effective = await api.follow(control, 'rpt:effective', { signal });
    if (effective?.body.effective?.enabled !== true) return;
    const [request, limits] = await Promise.all([
      discoverOperationRequest(api, entry, signal),
      api.follow(port, 'rpt:limits', { signal }).then(doc => api.follow(doc, 'rpt:effective', { signal })),
    ]);
    const variants = request?.actions.get('radio') ?? [];
    const byName = new Map(variants.map(v => [schemaNode(request.schema, v.properties.operation).const, v]));
    const modeNames = limits?.body.effective?.modes;
    const allowedModes = Array.isArray(modeNames)
      ? modes.filter(mode => modeNames.some(name => String(name).toUpperCase() === mode)) : [];
    return { request, frequency: byName.get('set_frequency'), mode: byName.has('set_mode') && allowedModes };
  }, [api, entry, port, status]);
  const owner = freshOwner && freshOwner.descriptor === status ? freshOwner.value : operationOwner(status);
  const offsets = data?.frequency && schemaNode(data.request.schema, data.frequency.properties.offset_direction).enum;
  if (!owner || (!offsets?.length && !data?.mode?.length)) return null;

  async function submit(event) {
    event.preventDefault();
    if (pending.current) return;
    const form = event.currentTarget;
    const fields = new FormData(form);
    const action = fields.has('frequency') ? {
      action: 'radio', operation: 'set_frequency',
      frequency_mhz: Number(fields.get('frequency')), offset_direction: fields.get('offset'),
    } : { action: 'radio', operation: 'set_mode', selector: modes.indexOf(fields.get('mode')) + 1 };
    const controller = new AbortController();
    pending.current = controller;
    setBusy(true);
    setError(null);
    setReceipt(null);
    try {
      const current = operationOwner(await api.get(status.url, { signal: controller.signal }));
      setFreshOwner({ descriptor: status, value: current });
      if (!sameOperationOwner(current, owner)) throw new HalError('conflict', 409);
      await submitPortOperation(api, entry, data.request.operations, {
        action, targets: [port.body.id], expected_active_revision: current.active_revision,
      }, controller.signal, next => setReceipt(next?.state));
    } catch (error) {
      if (!controller.signal.aborted) setError(error);
    } finally {
      if (!controller.signal.aborted) {
        pending.current = null;
        setBusy(false);
      }
    }
  }
  return <section>
    <h2>{t('radio-rig')}</h2>
    <Feedback error={error} t={t} />
    {receipt && <p role={operationNeedsAttention(receipt) ? 'alert' : undefined}>
      {t('connections-receipt', { state: label({ key: 'state', value: receipt }) ?? receipt })}
    </p>}
    {offsets?.length > 0 && <form onSubmit={submit} aria-busy={busy}>
      <label>{t('radio-rig-frequency')} <input name="frequency" type="number" inputMode="decimal" required
        min={schemaNode(data.request.schema, data.frequency.properties.frequency_mhz).multipleOf}
        step={schemaNode(data.request.schema, data.frequency.properties.frequency_mhz).multipleOf} /></label>
      <label>{t('radio-rig-offset')} <select name="offset" defaultValue="simplex">
        {offsets.map(value => <option key={value} value={value}>{t('radio-rig-' + value)}</option>)}
      </select></label>
      <button aria-disabled={busy}>{t('radio-rig-apply-frequency')}</button>
    </form>}
    {data.mode?.length > 0 && <form onSubmit={submit} aria-busy={busy}>
      <label>{t('radio-rig-mode')} <select name="mode">
        {data.mode.map(mode => <option key={mode}>{mode}</option>)}
      </select></label>
      <button aria-disabled={busy}>{t('radio-rig-apply-mode')}</button>
    </form>}
  </section>;
}
