import { useLayoutEffect, useRef, useState } from 'react';
import { ActionMenu } from './action-menu.jsx';
import { fieldDefault, schemaNode, setField } from './authoring.js';
import { rigModes } from '../rig-control/capabilities.js';
import { SettingsModal } from './modal.jsx';

const invalidFields = { code: 'invalid_fields' };

function MemoryDialog({ editor, path, value, schema, context, renderFields, save, close, saving,
  failure, returnFocusFallback }) {
  const { t, root, readOnly, collectionCommit } = context;
  const { adding, remove: removing } = editor;
  const [draft, setDraft] = useState(() => {
    if (!adding) return value[editor.index];
    const initial = fieldDefault(root, schema.items);
    const mode = schemaNode(root, schemaNode(root, schema.items).properties?.mode);
    const available = rigModes(context.rigModel, mode.enum);
    if (available?.length && !available.includes(initial.mode)) initial.mode = available[0];
    return initial;
  });
  const [issues, setIssues] = useState([]);
  const number = editor.index + 1;
  const name = t('config-memory-number', { number });
  const title = removing ? t('config-collection-remove-name', { name })
    : adding ? t('config-memory-add') : t(readOnly ? 'config-memory-view' : 'config-memory-edit', { number });
  const update = (tokens, next) => {
    setDraft(current => setField(current, tokens.slice(path.length + 1), next));
    setIssues(current => current.length ? [] : current);
  };
  const fields = renderFields([...path, editor.index], draft, {
    update, clearFieldError: undefined, fieldMessages: new Map(issues.map(({ id, message }) => [id, message])),
  });
  return <SettingsModal {...{ title, t, returnFocusFallback }} onClose={close} showClose={readOnly}>
    {issues.length > 0 ? collectionCommit.feedback(invalidFields, issues) : failure && collectionCommit.feedback(failure)}
    {readOnly ? fields : <form noValidate onSubmit={async event => {
      event.preventDefault();
      if (saving || collectionCommit.blocked) return;
      if (!removing) {
        const invalid = collectionCommit.invalid(event.currentTarget);
        setIssues(invalid);
        if (invalid.length) return;
      }
      const next = [...value];
      if (removing) next.splice(editor.index, 1);
      else next[editor.index] = draft;
      if (await save(next)) close();
    }}>
      <fieldset role="presentation" className="config-flat-list" disabled={saving}>
        {!removing && fields}
        <div className="config-account-actions">
          <button type="submit" disabled={collectionCommit.blocked}>{t(removing ? 'config-collection-remove' : 'config-saved-submit')}</button>
          <button type="button" onClick={close}>{t(removing ? 'config-cancel' : 'config-dialog-discard')}</button>
        </div>
      </fieldset>
    </form>}
  </SettingsModal>;
}

/** Preserve the one-based positions of memories throughout an ordered, atomic update. */
export function MemoryTable({ value, schema, path, required, context, renderFields }) {
  const { t, label, readOnly, collectionCommit } = context;
  const add = useRef(null);
  const table = useRef(null);
  const movedRow = useRef(null);
  const [editor, setEditor] = useState(null);
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState(null);
  const blocked = saving || collectionCommit.blocked;
  useLayoutEffect(() => {
    if (blocked || !movedRow.current) return;
    const { invoker, destination, cancelled } = movedRow.current;
    movedRow.current = null;
    const owner = invoker?.ownerDocument;
    if (!cancelled && invoker?.isConnected && (owner.activeElement === invoker || owner.activeElement === owner.body)) {
      table.current?.tBodies[0]?.rows[destination]?.querySelector('button')?.focus();
    }
  }, [blocked]);
  const minimum = schema.minItems ?? 0;
  const maximum = schema.maxItems ?? Infinity;
  const number = new Intl.NumberFormat(document.documentElement.lang, { maximumFractionDigits: 6, useGrouping: false });
  const frequency = amount => Number.isFinite(amount) ? number.format(amount) : t('config-not-set');
  const open = (index, remove = false) => {
    setFailure(null);
    setEditor({ index, remove, adding: index === value.length });
  };
  const close = () => {
    if (!saving) setEditor(null);
  };
  const save = async (rows, focus = null) => {
    setSaving(true);
    setFailure(null);
    try {
      const value = !required && minimum > 0 && !rows.length ? undefined : rows;
      await collectionCommit.save(path, [{ path, value }]);
      movedRow.current = focus;
      return true;
    } catch (error) {
      setFailure(error);
      return false;
    } finally {
      setSaving(false);
    }
  };
  const move = async (from, to) => {
    const rows = [...value];
    [rows[from], rows[to]] = [rows[to], rows[from]];
    const owner = table.current.ownerDocument;
    const focus = { invoker: owner.activeElement, destination: to, cancelled: false };
    const tracking = new AbortController();
    // Disabling the form while saving may blur the invoker. Only give focus
    // back if the operator did not move it or click somewhere else.
    const cancelFocus = event => {
      if (event.target !== focus.invoker && (event.type !== 'focusin' || event.target !== owner.body)) focus.cancelled = true;
    };
    owner.addEventListener('focusin', cancelFocus, { signal: tracking.signal });
    owner.addEventListener('pointerdown', cancelFocus, { signal: tracking.signal });
    try {
      await save(rows, focus);
    } finally {
      tracking.abort();
    }
  };
  return <>
    {!readOnly && <button ref={add} type="button" aria-haspopup="dialog"
      disabled={blocked || value.length >= maximum} onClick={() => open(value.length)}>{t('config-memory-add')}</button>}
    <table ref={table} className="status-table config-collection-table">
      <caption className="status-table-caption">{t('config-memory-table')}</caption>
      <thead><tr>
        <th scope="col">{t('config-memory-column')}</th>
        <th scope="col">{t('config-memory-frequency-column')}</th>
        <th scope="col">{label({ key: 'mode' })}</th>
        <th scope="col">{t('config-memory-offset-column')}</th>
        <th scope="col">{t('config-account-actions')}</th>
      </tr></thead>
      <tbody>{value.map((memory, index) => {
        const name = t('config-memory-number', { number: index + 1 });
        return <tr key={index}>
          <th scope="row">{number.format(index + 1)}</th>
          <td>{frequency(memory.frequency)}</td>
          <td>{label({ key: 'mode', value: memory.mode }) ?? t('config-not-set')}</td>
          <td>{memory.offset?.enabled ? frequency(
            memory.offset.frequency * (memory.offset.direction === 'minus' ? -1 : 1),
          ) : t('config-off')}</td>
          <td><ActionMenu title={t('config-account-actions-for', { name })} t={t} items={[
            { key: 'edit', label: t(readOnly ? 'config-collection-view' : 'config-account-edit'), dialog: true,
              disabled: !readOnly && blocked, activate: () => open(index) },
            ...(!readOnly ? [
              { key: 'up', label: t('config-chain-up'), disabled: blocked || index === 0,
                activate: () => move(index, index - 1) },
              { key: 'down', label: t('config-chain-down'), disabled: blocked || index + 1 === value.length,
                activate: () => move(index, index + 1) },
              { key: 'remove', label: t('config-collection-remove'), dialog: true,
                disabled: blocked || required && value.length <= minimum, activate: () => open(index, true) },
            ] : []),
          ]} /></td>
        </tr>;
      })}</tbody>
    </table>
    {editor && <MemoryDialog {...{ editor, path, value, schema, context, renderFields, save, close, saving, failure }}
      returnFocusFallback={add} />}
  </>;
}
