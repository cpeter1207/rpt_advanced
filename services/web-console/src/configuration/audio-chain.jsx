import { useLayoutEffect, useRef, useState } from 'react';
import { fieldsAt, isObject, pointer, schemaNode } from './authoring.js';
import { SettingsModal } from './modal.jsx';

const gainKeys = ['input_gain_db', 'output_gain_db'];
const scalarTypes = new Set(['boolean', 'integer', 'number', 'string']);

function preventFieldSubmit(event) {
  if (event.key === 'Enter' && event.target.tagName === 'INPUT') event.preventDefault();
}

/** Map adjustable signal stages to the controller's actual RX, TX and link order. */
export function processingStages(schema, { profile, root, showSetting }, path, value) {
  if (path.length !== 1 || path[0] !== 'configuration' || !['rx-audio', 'tx-audio', 'peer-audio'].includes(profile)) return;
  const peer = profile === 'peer-audio';
  const group = peer ? schema : schemaNode(root, schema.properties?.processing);
  const order = schemaNode(root, group.properties?.stage_order);
  const orderPath = peer ? ['stage_order'] : ['processing', 'stage_order'];
  const fixed = (key, rootLevel = peer) => {
    const tokens = rootLevel ? [key] : ['processing', key];
    const node = (rootLevel ? schema : group).properties?.[key];
    return node && showSetting?.([...path, ...tokens]) !== false ? { key, tokens, node } : undefined;
  };
  const movable = schemaNode(root, order.items).enum?.map(key => fixed(key)).filter(Boolean);
  if (!movable?.length) return;

  const receive = profile === 'rx-audio';
  const transmit = profile === 'tx-audio';
  const fallbackGains = receive && !isObject(value?.processing);
  const before = [
    receive && fixed('deemphasis', true),
    fixed('input_gain_db', peer || fallbackGains),
    ...(receive ? ['bandpass', 'ctcss_filter', 'rnnoise'].map(key => fixed(key)) : []),
    !peer && fixed('enabled'),
  ].filter(Boolean);
  const outputGain = fixed('output_gain_db', peer || fallbackGains);
  const peakLimiter = fixed('peak_limiter');
  const after = (transmit
    ? [fixed('preemphasis', true), outputGain, fixed('bandpass'), peakLimiter]
    : [peakLimiter, outputGain]).filter(Boolean);
  const handled = new Set([orderPath[0], ...[...before, ...movable, ...after].map(stage => stage.tokens[0])]);
  if (receive) gainKeys.forEach(key => handled.add(key));
  return { order, orderPath, movable, before, after, handled, fallbackGains };
}

export function AudioChain({ layout, path, value, effective, context, renderSettings }) {
  const { label, profile, root, t, readOnly, update } = context;
  const { before, movable, after, orderPath } = layout;
  const [opened, setOpened] = useState(null);
  const host = useRef(null);
  const controls = useRef(null);
  const movedButton = useRef(null);
  const previousFilterMode = useRef(null);
  const current = fieldsAt(value, orderPath) ?? fieldsAt(effective, orderPath);
  const initial = Array.isArray(current) ? current : layout.order.default ?? [];
  const ordered = [...new Set([...initial, ...movable.map(stage => stage.key)])]
    .map(key => movable.find(stage => stage.key === key)).filter(Boolean);
  const stages = [...before, ...ordered, ...after];
  const title = ({ key, tokens }) => key === 'enabled' && tokens[0] === 'processing'
    ? t('config-chain-processing-stages') : label({ profile, key, pointer: pointer([...path, ...tokens]) });
  const stageId = ({ tokens }) => pointer(tokens);
  const actionName = (key, stage) => t('config-chain-' + key) + ' ' + title(stage);

  useLayoutEffect(() => {
    const button = movedButton.current;
    if (button) {
      movedButton.current = null;
      (button.disabled ? button.parentElement.querySelector('[data-move]:enabled') : button)?.focus();
    }
  });

  function updateStage(tokens, next, remove) {
    if (layout.fallbackGains && tokens[0] === 'processing') {
      // Creating RX processing transfers gain ownership to the processing profile.
      for (const key of gainKeys) {
        const gain = value?.[key] ?? effective?.[key];
        if (Number.isFinite(gain)) update([...path, 'processing', key], gain);
      }
    }
    update([...path, ...tokens], next, remove);
  }

  function move(index, delta, button) {
    const next = ordered.map(stage => stage.key);
    [next[index], next[index + delta]] = [next[index + delta], next[index]];
    if (button.ownerDocument.activeElement === button) movedButton.current = button;
    updateStage(orderPath, next);
  }

  function edit(tokens, next, remove) {
    const relative = tokens.slice(path.length);
    const [stage, field] = relative.slice(orderPath.length - 1);
    if (field === 'enabled' && next === true && movable.some(item => item.key === stage) && !initial.includes(stage)) {
      updateStage(orderPath, ordered.map(item => item.key));
    }
    updateStage(relative, next, remove);
  }

  function close() {
    const invalid = controls.current?.querySelector('input:invalid,select:invalid,textarea:invalid,[data-config-issue]:not([data-config-issue=""])');
    if (invalid) {
      invalid.focus();
      invalid.reportValidity();
      return;
    }
    setOpened(null);
  }

  const selected = stages.find(stage => stageId(stage) === opened);
  return <div ref={host}>
    <table className="status-table config-audio-chain">
      <caption>{t('config-audio-processing-chain')}</caption>
      <thead><tr><th scope="col">{t('config-chain-stage')}</th><th scope="col">{t('config-chain-actions')}</th></tr></thead>
      <tbody>{stages.map(stage => {
        const descriptor = schemaNode(root, stage.node);
        const properties = descriptor.properties ?? {};
        const object = descriptor.type === 'object' || descriptor.properties;
        const scalarToggle = descriptor.type === 'boolean';
        const enabledField = schemaNode(root, properties.enabled);
        const parameters = Object.entries(properties).filter(([key, node]) => {
          const parameter = schemaNode(root, node);
          return node !== false && !(key === 'enabled' && enabledField.type === 'boolean')
            && !parameter.readOnly && !parameter.writeOnly && parameter.const === undefined
            && context.showSetting?.([...path, ...stage.tokens, key]) !== false;
        });
        const inline = object
          ? parameters.length <= 2 && parameters.every(([, node]) => scalarTypes.has(schemaNode(root, node).type))
          : scalarTypes.has(descriptor.type);
        const modeField = schemaNode(root, properties.mode);
        const enabledModes = modeField.enum?.filter(mode => mode !== 'disabled');
        const usesMode = stage.key === 'ctcss_filter' && modeField.enum?.includes('disabled') && enabledModes.length > 0;
        const field = usesMode ? 'mode' : 'enabled';
        const control = scalarToggle ? descriptor : usesMode ? modeField : enabledField;
        const tokens = scalarToggle ? stage.tokens : [...stage.tokens, field];
        const setting = fieldsAt(value, tokens) ?? fieldsAt(effective, tokens) ?? control.default;
        const enabled = usesMode ? enabledModes.includes(setting) : setting === true;
        const toggle = enabled ? 'disable' : 'enable';
        const index = ordered.indexOf(stage);
        return <tr key={stageId(stage)}>
          <th scope="row">{title(stage)}</th>
          <td><div className="config-stage-actions">
            {index >= 0 && <>
              <button type="button" data-move disabled={readOnly || index === 0} aria-label={actionName('up', stage)}
                onClick={event => move(index, -1, event.currentTarget)}>{t('config-chain-up')}</button>
              <button type="button" data-move disabled={readOnly || index === ordered.length - 1} aria-label={actionName('down', stage)}
                onClick={event => move(index, 1, event.currentTarget)}>{t('config-chain-down')}</button>
            </>}
            {!inline && <button type="button" aria-label={actionName('configure', stage)} onClick={() => setOpened(stageId(stage))}>
              {t('config-chain-configure')}
            </button>}
            {(scalarToggle || enabledField.type === 'boolean' || usesMode) && <button type="button" disabled={readOnly || control.readOnly}
              aria-label={actionName(toggle, stage)} onClick={() => {
                if (usesMode && enabled) previousFilterMode.current = setting;
                const nextMode = enabled ? 'disabled' : previousFilterMode.current ??
                  (enabledModes?.includes(modeField.default) ? modeField.default : enabledModes?.[0]);
                edit([...path, ...tokens], usesMode ? nextMode : !enabled);
              }}>{t('config-chain-' + toggle)}</button>}
            {inline && !scalarToggle && (!object || parameters.length > 0) && <div className="config-stage-settings"
              role={object ? 'group' : undefined} aria-label={object ? title(stage) : undefined} onKeyDown={preventFieldSubmit}>
              {renderSettings(stage, title(stage), edit, object ? Object.fromEntries(parameters) : undefined)}
            </div>}
          </div></td>
        </tr>;
      })}</tbody>
    </table>
    {selected && <SettingsModal title={actionName('configure', selected)} container={host.current} onClose={close} t={t}>
      <div ref={controls} onKeyDown={preventFieldSubmit}>{renderSettings(selected, title(selected), edit)}</div>
    </SettingsModal>}
  </div>;
}
