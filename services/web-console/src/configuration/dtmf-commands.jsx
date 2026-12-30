import { useMemo, useRef, useState } from 'react';
import { ActionMenu } from './action-menu.jsx';
import { actionVariants, draftPatch, fieldsAt, objectProperties, pendingSettingDefault, schemaNode, setField } from './authoring.js';
import { SettingsModal } from './modal.jsx';
import { publicSettingText } from './presentation.js';

const digitOrder = '0123456789ABCD*#';

function compareCommands(left, right) {
  if (!left) return right ? 1 : 0;
  if (!right) return -1;
  const sharedLength = Math.min(left.length, right.length);
  for (let index = 0; index < sharedLength; index++) {
    const order = digitOrder.indexOf(left[index]) - digitOrder.indexOf(right[index]);
    if (order !== 0) return order;
  }
  return left.length - right.length;
}

function CommandEditor({ editor, schema, bindingProperties, mappings, path, context, renderFields, apply, close, returnFocusFallback }) {
  const { root, t, collectionCommit } = context;
  const initialName = publicSettingText(editor.binding?.binding_name ?? editor.key ?? '', t('config-controller-reference'));
  const [name, setName] = useState(initialName);
  const [draft, setDraft] = useState(() => editor.enable && editor.canToggle
    ? { ...editor.binding, binding_enabled: true } : editor.binding ?? {});
  const [error, setError] = useState(null);
  const [failure, setFailure] = useState(null);
  const [saving, setSaving] = useState(false);
  const adding = editor.key === undefined;
  const canRename = Boolean(bindingProperties.binding_name);
  const nameLimit = schemaNode(root, bindingProperties.binding_name).maxLength
    ?? schemaNode(root, schema.propertyNames).maxLength ?? 63;
  const enteredName = name.trim();
  const renamed = canRename && enteredName !== initialName;
  const key = adding ? enteredName : editor.key;
  const descriptor = objectProperties(schema, [key]).get(key);
  const title = t(adding ? 'config-dtmf-add' : 'config-dtmf-edit');
  const changed = adding || renamed || draftPatch(editor.binding, draft).length > 0;
  const update = (tokens, next) => {
    setError(null);
    setFailure(null);
    setDraft(current => setField(current, tokens.slice(path.length + 1), next));
  };
  return <SettingsModal {...{ title, t, returnFocusFallback }} onClose={() => { if (!saving) close(); }} showClose={false}>
    {failure && collectionCommit.feedback(failure)}
    <form onSubmit={async event => {
      event.preventDefault();
      if (saving || collectionCommit.blocked || !changed) return;
      if ((adding || canRename) && (!enteredName || [...enteredName].length > nameLimit || /\p{Cc}/u.test(enteredName))) {
        setError(enteredName ? 'config-dtmf-name-invalid' : 'config-dtmf-name-required');
        return;
      }
      if (adding && Object.hasOwn(mappings, key)) {
        setError('config-dtmf-name-used');
        return;
      }
      if ((adding || editor.enable) && !draft.command) {
        setError('config-dtmf-digits-required');
        return;
      }
      if (!draft.action) return;
      setSaving(true);
      setFailure(null);
      try {
        const binding = adding ? { protected: false, ...draft } : { ...draft };
        if (!adding && renamed) binding.binding_name = enteredName;
        await apply(key, binding, editor.binding);
        close();
      } catch (failure) {
        setFailure(failure);
      } finally {
        setSaving(false);
      }
    }}>
      <fieldset disabled={saving}>
        <legend>{t('config-settings')}</legend>
        <label>
          {t('config-dtmf-command-name')}
          <input type="text" required={adding || canRename} readOnly={!adding && !canRename}
            value={name} onChange={event => {
              setName(event.target.value);
              setError(null);
              setFailure(null);
            }} />
        </label>
        {descriptor && renderFields(descriptor, [...path, key], draft, update)}
        {error && <p role="alert">{t(error, { limit: nameLimit })}</p>}
        <div className="config-account-actions">
          <button type="submit" disabled={collectionCommit.blocked || !changed}>{t('config-saved-submit')}</button>
          <button type="button" onClick={close}>{t('config-dialog-discard')}</button>
        </div>
      </fieldset>
    </form>
  </SettingsModal>;
}

export function DtmfCommands({ schema, value, path, context, renderFields }) {
  const { root, t, update, authored, readOnly } = context;
  const [editor, setEditor] = useState(null);
  const add = useRef(null);
  const bindingProperties = useMemo(() => {
    const variants = actionVariants(root, schema.additionalProperties);
    return [...variants.values()].flat().find(variant => variant.properties.binding_enabled)?.properties ?? {};
  }, [root, schema.additionalProperties]);
  const apply = (key, binding, before) => {
    const tokens = [...path, key];
    const changes = before ? [...new Set([...Object.keys(before), ...Object.keys(binding)])].flatMap(field => {
      const value = fieldsAt(binding, [field]);
      return draftPatch(fieldsAt(before, [field]), value).length ? [{ path: [...tokens, field], value }] : [];
    }) : [{ path: tokens, value: binding }];
    return context.collectionCommit.save(tokens, changes);
  };
  const mappings = value ?? {};
  const rows = Object.entries(mappings).sort(([, left], [, right]) => compareCommands(left?.command, right?.command));
  return <>
    {!readOnly && <button type="button" ref={add} aria-haspopup="dialog" onClick={() => setEditor({})}>
      {t('config-dtmf-add')}
    </button>}
    <table className="status-table config-collection-table">
      <caption className="status-table-caption">{t('config-task-dtmf-settings')}</caption>
      <thead><tr>
        <th scope="col">{t('config-dtmf-name-column')}</th>
        <th scope="col">{t('config-dtmf-digits-column')}</th>
        <th scope="col">{t('config-account-actions')}</th>
      </tr></thead>
      <tbody>{rows.map(([key, binding]) => {
        const name = publicSettingText(binding?.binding_name ?? key, t('config-controller-reference'));
        const restoring = binding === pendingSettingDefault;
        const enabled = Boolean(binding?.command) && binding.binding_enabled !== false;
        const canToggle = Boolean(bindingProperties.binding_enabled) || typeof binding?.binding_enabled === 'boolean';
        const tokens = [...path, key];
        return <tr key={key}>
          <th scope="row">{name}</th>
          <td>{restoring ? t('config-default-pending') : <>
            {binding?.command ?? t('config-not-set')}
            {!enabled && <span>{binding?.command && ' · '}{t('config-dtmf-disabled')}</span>}
          </>}</td>
          <td>{!readOnly && !restoring && <ActionMenu title={t('config-account-actions-for', { name })} t={t} items={[
            { key: 'toggle', label: t(enabled ? 'config-dtmf-disable' : 'config-dtmf-enable'),
              disabled: !canToggle && Boolean(binding?.command),
              activate: () => {
                if (binding?.command) update([...tokens, 'binding_enabled'], !enabled);
                else setEditor({ key, binding, enable: true, canToggle });
              } },
            { key: 'edit', label: t('config-account-edit'), activate: () => setEditor({ key, binding }) },
            { key: 'remove', label: t('config-dtmf-remove'), disabled: fieldsAt(authored, tokens) === undefined,
              activate: () => {
                add.current?.focus();
                update(tokens, undefined, 'controller-default');
              } },
          ]} />}</td>
        </tr>;
      })}</tbody>
    </table>
    {editor && <CommandEditor {...{ editor, schema, bindingProperties, mappings, path, context, renderFields, apply }}
      close={() => setEditor(null)} returnFocusFallback={add} />}
  </>;
}
