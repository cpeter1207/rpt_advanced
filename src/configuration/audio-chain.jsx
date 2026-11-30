import { useLayoutEffect, useRef, useState } from 'react';
import { fieldsAt, pointer, schemaNode } from './authoring.js';
import { SettingsModal } from './modal.jsx';

/** The adjustable stages are advertised by the profile. RX and TX also have fixed filters. */
export function processingStages(schema, context, path) {
  const { profile, root } = context;
  const processing = path.join('/') === (profile === 'peer-audio' ? 'configuration' : 'configuration/processing');
  if (!processing || !['rx-audio', 'tx-audio', 'peer-audio'].includes(profile)) return;
  const properties = schema.properties ?? {};
  const order = schemaNode(root, properties.stage_order);
  const movable = schemaNode(root, order.items).enum?.filter(key => properties[key]);
  if (!movable?.length) return;
  const before = profile === 'rx-audio' ? ['bandpass', 'ctcss_filter', 'rnnoise'] : [];
  const after = profile === 'tx-audio' ? ['bandpass', 'peak_limiter'] : ['peak_limiter'];
  return { movable, before: before.filter(key => properties[key]), after: after.filter(key => properties[key]) };
}

export function AudioChain({ layout, schema, path, value, effective, context, renderSettings }) {
  const { label, profile, root, t, readOnly, update } = context;
  const { before, movable, after } = layout;
  const [opened, setOpened] = useState(null);
  const host = useRef(null);
  const controls = useRef(null);
  const movedButton = useRef(null);
  const previousFilterMode = useRef(null);
  const orderPath = [...path, 'stage_order'];
  const current = value?.stage_order ?? effective?.stage_order;
  const initial = Array.isArray(current) ? current : schemaNode(root, schema.properties.stage_order).default ?? [];
  const ordered = [...new Set([...initial, ...movable])].filter(stage => movable.includes(stage));
  const title = key => label({ profile, key, pointer: pointer([...path, key]) });
  const actionName = (key, stage) => t('config-chain-' + key) + ' ' + title(stage);

  useLayoutEffect(() => {
    const button = movedButton.current;
    if (button) {
      movedButton.current = null;
      (button.disabled ? button.parentElement.querySelector('[data-move]:enabled') : button)?.focus();
    }
  });

  function move(stage, delta, button) {
    const next = [...ordered];
    const index = next.indexOf(stage);
    [next[index], next[index + delta]] = [next[index + delta], next[index]];
    if (button.ownerDocument.activeElement === button) movedButton.current = button;
    update(orderPath, next);
  }

  function edit(tokens, next, remove) {
    const [stage, field] = tokens.slice(path.length);
    if (field === 'enabled' && next === true && movable.includes(stage) && !initial.includes(stage)) {
      update(orderPath, ordered);
    }
    update(tokens, next, remove);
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

  return <div ref={host}>
    <table className="status-table config-audio-chain">
      <caption>{t('config-audio-processing-chain')}</caption>
      <thead><tr><th scope="col">{t('config-chain-stage')}</th><th scope="col">{t('config-chain-actions')}</th></tr></thead>
      <tbody>{[...before, ...ordered, ...after].map(stage => {
        const properties = schemaNode(root, schema.properties[stage]).properties ?? {};
        const enabledField = schemaNode(root, properties.enabled);
        const modeField = schemaNode(root, properties.mode);
        const enabledModes = modeField.enum?.filter(mode => mode !== 'disabled');
        const usesMode = stage === 'ctcss_filter' && modeField.enum?.includes('disabled') && enabledModes.length > 0;
        const field = usesMode ? 'mode' : 'enabled';
        const control = usesMode ? modeField : enabledField;
        const setting = fieldsAt(value, [stage, field]) ?? fieldsAt(effective, [stage, field]) ?? control.default;
        const enabled = usesMode ? setting !== 'disabled' : setting === true;
        const toggle = enabled ? 'disable' : 'enable';
        const index = ordered.indexOf(stage);
        return <tr key={stage}>
          <th scope="row">{title(stage)}</th>
          <td><div className="config-stage-actions">
            {index >= 0 && <>
              <button type="button" data-move disabled={readOnly || index === 0} aria-label={actionName('up', stage)}
                onClick={event => move(stage, -1, event.currentTarget)}>{t('config-chain-up')}</button>
              <button type="button" data-move disabled={readOnly || index === ordered.length - 1} aria-label={actionName('down', stage)}
                onClick={event => move(stage, 1, event.currentTarget)}>{t('config-chain-down')}</button>
            </>}
            <button type="button" aria-label={actionName('configure', stage)} onClick={() => setOpened(stage)}>
              {t('config-chain-configure')}
            </button>
            {(enabledField.type === 'boolean' || usesMode) && <button type="button" disabled={readOnly || control.readOnly}
              aria-label={actionName(toggle, stage)} onClick={() => {
                if (usesMode && enabled) previousFilterMode.current = setting;
                const nextMode = enabled ? 'disabled' : previousFilterMode.current ??
                  (enabledModes?.includes(modeField.default) ? modeField.default : enabledModes?.[0]);
                edit([...path, stage, field], usesMode ? nextMode : !enabled);
              }}>{t('config-chain-' + toggle)}</button>}
          </div></td>
        </tr>;
      })}</tbody>
    </table>
    {opened && <SettingsModal title={actionName('configure', opened)} container={host.current} onClose={close} t={t}>
      <div ref={controls} onKeyDown={event => {
        if (event.key === 'Enter' && event.target.tagName === 'INPUT') event.preventDefault();
      }}>{renderSettings(opened, edit)}</div>
    </SettingsModal>}
  </div>;
}
