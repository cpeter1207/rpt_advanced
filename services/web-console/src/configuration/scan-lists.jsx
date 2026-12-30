import { useId, useRef, useState } from 'react';
import { ConfigurationCollectionTable } from './collection-table.jsx';
import { draftPatch, fieldDefault, fieldsAt, objectProperties, pointer, schemaNode, setField } from './authoring.js';
import { SettingsModal } from './modal.jsx';
import { publicSettingText } from './presentation.js';

const columns = ['selector', 'members', 'priority'];
const invalidFieldsError = { code: 'invalid_fields' };

function ScanListEditor({ editor, schema, value, effective, path, context, renderFields, close, fallback }) {
  const { collectionCommit, readOnly, root, t } = context;
  const adding = editor.mode === 'add';
  const removing = editor.mode === 'remove';
  const [name, setName] = useState('');
  const key = adding ? name : editor.key;
  const tokens = [...path, key];
  const descriptor = objectProperties(schema, [key]).get(key);
  const memberSchema = schemaNode(root, descriptor);
  const initial = fieldsAt(value, [editor.key]);
  const [draft, setDraft] = useState(() => adding ? { ...fieldDefault(root, descriptor), members: [null] } : initial);
  const [changes, setChanges] = useState(new Map());
  const [invalid, setInvalid] = useState([]);
  const [failure, setFailure] = useState(null);
  const [saving, setSaving] = useState(false);
  const nameId = useId();
  const keySchema = schemaNode(root, schema.propertyNames);
  const label = publicSettingText(key, t('config-controller-reference'));
  const title = t(adding ? 'config-scan-list-add' : removing ? 'config-collection-remove-name'
    : readOnly ? 'config-scan-list-view' : 'config-edit-member', { name: label });
  const dismiss = () => { if (!saving) close(); };
  const clearFieldError = id => setInvalid(current =>
    current.some(field => field.id === id) ? current.filter(field => field.id !== id) : current);
  const update = (setting, next) => {
    const relative = setting.slice(tokens.length);
    setDraft(current => setField(current, relative, next));
    setChanges(current => {
      const nextChanges = new Map(current);
      const identity = pointer(setting);
      if (draftPatch(fieldsAt(initial, relative), next).length) nextChanges.set(identity, { path: setting, value: next });
      else nextChanges.delete(identity);
      return nextChanges;
    });
  };
  const submit = async event => {
    event.preventDefault();
    if (readOnly || collectionCommit.blocked || saving) return;
    const invalidFields = collectionCommit.invalid(event.currentTarget);
    if (invalidFields.length) {
      setInvalid(invalidFields);
      return;
    }
    setInvalid([]);
    setFailure(null);
    setSaving(true);
    try {
      const edits = adding || removing ? [{ path: tokens, value: removing ? undefined : draft }] : [...changes.values()];
      await collectionCommit.save(adding ? path : tokens, edits);
      close();
    } catch (error) {
      setFailure(error);
    } finally {
      setSaving(false);
    }
  };
  const updateName = input => {
    const next = input.value;
    input.setCustomValidity(fieldsAt(value, [next]) !== undefined ? t('config-scan-list-name-used')
      : keySchema.not?.enum?.includes(next) ? t('config-map-key-reserved') : '');
    setName(next);
  };
  const refreshValidation = event => {
    setFailure(null);
    const input = event.target;
    if (!invalid.some(field => field.id === input.id)) return;
    const issue = collectionCommit.invalid(event.currentTarget).find(field => field.id === input.id);
    if (issue) setInvalid(current => current.map(field => field.id === input.id ? issue : field));
    else clearFieldError(input.id);
  };
  const fieldMessages = new Map(invalid.map(field => [field.id, field.message]));
  const memberFields = adding ? { ...memberSchema, required: [...new Set([...memberSchema.required ?? [], 'members'])] }
    : memberSchema;
  return <SettingsModal {...{ title, t }} onClose={dismiss} returnFocusFallback={fallback} showClose={readOnly}>
    {failure && collectionCommit.feedback(failure)}
    {invalid.length > 0 && collectionCommit.feedback(invalidFieldsError, invalid)}
    <form noValidate onSubmit={submit} onChange={refreshValidation}>
      <fieldset role="presentation" disabled={saving} className="config-flat-list">
        {removing ? <p>{t('config-delete-confirm')}</p> : <>
          <label htmlFor={nameId}>{t('config-scan-list-name')}</label>{' '}
          <input type="text" id={nameId} readOnly={!adding} required={adding}
            value={adding ? name : label} minLength={keySchema.minLength} maxLength={keySchema.maxLength}
            pattern={keySchema.pattern} onChange={event => updateName(event.currentTarget)}
            aria-invalid={fieldMessages.has(nameId) || undefined}
            aria-describedby={fieldMessages.has(nameId) ? nameId + '-error' : undefined} />
          {fieldMessages.has(nameId) && <p id={nameId + '-error'} className="config-field-error">{fieldMessages.get(nameId)}</p>}
          {descriptor && renderFields(memberFields, tokens, draft, adding ? undefined : fieldsAt(effective, [key]), {
            creating: adding, update, fieldMessages, clearFieldError,
          })}
        </>}
        {!readOnly && <div className="config-account-actions">
          <button type="submit" disabled={collectionCommit.blocked}>
            {t(removing ? 'config-collection-remove' : 'config-saved-submit')}
          </button>
          <button type="button" onClick={dismiss}>{t(removing ? 'config-cancel' : 'config-dialog-discard')}</button>
        </div>}
      </fieldset>
    </form>
  </SettingsModal>;
}

export function ScanLists({ schema, value, effective, path, context, renderFields }) {
  const { authored, readOnly, t } = context;
  const [editor, setEditor] = useState(null);
  const add = useRef(null);
  const rows = Object.entries(value ?? {}).map(([key, summary]) => ({
    key, summary, editable: !readOnly, title: publicSettingText(key, t('config-controller-reference')),
  }));
  return <>
    {!readOnly && <button type="button" ref={add} aria-haspopup="dialog" onClick={() => setEditor({ mode: 'add' })}>
      {t('config-scan-list-add')}
    </button>}
    <ConfigurationCollectionTable title={t('config-scan-list-title')} columns={columns} rows={rows} t={t}
      canRemove={({ key }) => !readOnly && fieldsAt(authored, [...path, key]) !== undefined}
      open={key => setEditor({ mode: 'edit', key })} remove={key => setEditor({ mode: 'remove', key })} />
    {editor && <ScanListEditor {...{ editor, schema, value, effective, path, context, renderFields }}
      close={() => setEditor(null)} fallback={add} />}
  </>;
}
