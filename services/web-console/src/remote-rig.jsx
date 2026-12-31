import { useEffect, useRef, useState } from 'react';
import { schemaNode } from './configuration/authoring.js';
import { Feedback, OperationReceipt, useRead } from './configuration/resource.jsx';
import { HalError } from './hal/client.js';
import { canChooseRigMode, readEffectiveRigControl, readRigOptions, rigModelCapabilities, rigModes } from './rig-control/capabilities.js';
import { discoverOperationRequest, operationOwner, sameOperationOwner, submitPortOperation } from './hal/operations.js';

const modes = ['FM', 'AM', 'USB', 'LSB'];

export function RemoteRig({ api, entry, port, status, revision, t, label }) {
  const [receipt, setReceipt] = useState(null);
  const [freshOwner, setFreshOwner] = useState(null);
  const [error, setError] = useState(null);
  const [busy, setBusy] = useState(false);
  const pending = useRef(null);
  useEffect(() => () => pending.current?.abort(), []);
  const { data } = useRead(async signal => {
    if (!status || !api.links(port, 'rpt:control').length) return;
    const [control, options] = await Promise.all([
      readEffectiveRigControl(api, port, signal), readRigOptions(api, entry, signal),
    ]);
    if (control?.enabled !== true) return;
    const model = rigModelCapabilities(options, control);
    const [request, limits] = await Promise.all([
      discoverOperationRequest(api, entry, signal),
      api.follow(port, 'rpt:limits', { signal }).then(doc => api.follow(doc, 'rpt:effective', { signal })),
    ]);
    const variants = request?.actions.get('radio') ?? [];
    const byName = new Map(variants.map(v => [schemaNode(request.schema, v.properties.operation).const, v]));
    const modeNames = limits?.body.effective?.modes;
    const allowedModes = Array.isArray(modeNames)
      ? modes.filter(mode => modeNames.some(name => String(name).toUpperCase() === mode)) : model ? modes : [];
    const supportedModes = rigModes(model, allowedModes);
    return { request,
      frequency: model?.frequency !== false && byName.get('set_frequency'),
      offset: model?.offset !== false,
      mode: byName.has('set_mode') && canChooseRigMode(model)
        && (!model || supportedModes.length > 1) && supportedModes,
    };
  }, [api, entry, port, status, revision]);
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
      frequency_mhz: Number(fields.get('frequency')), offset_direction: fields.get('offset') ?? 'simplex',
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
    <OperationReceipt state={receipt} t={t} label={label} />
    {offsets?.length > 0 && <form onSubmit={submit} aria-busy={busy}>
      <label>{t('radio-rig-frequency')} <input name="frequency" type="number" inputMode="decimal" required
        min={schemaNode(data.request.schema, data.frequency.properties.frequency_mhz).multipleOf}
        step={schemaNode(data.request.schema, data.frequency.properties.frequency_mhz).multipleOf} /></label>
      {data.offset && <label>{t('radio-rig-offset')} <select name="offset" defaultValue="simplex">
        {offsets.map(value => <option key={value} value={value}>{t('radio-rig-' + value)}</option>)}
      </select></label>}
      <button aria-disabled={busy}>{t(data.offset ? 'radio-rig-apply-frequency' : 'radio-rig-apply-simplex')}</button>
    </form>}
    {data.mode?.length > 0 && <form onSubmit={submit} aria-busy={busy}>
      <label>{t('radio-rig-mode')} <select name="mode">
        {data.mode.map(mode => <option key={mode}>{mode}</option>)}
      </select></label>
      <button aria-disabled={busy}>{t('radio-rig-apply-mode')}</button>
    </form>}
  </section>;
}
