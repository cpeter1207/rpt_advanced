import { useId, useLayoutEffect, useRef, useState } from 'react';
import { CodecOrder } from './codec-order.jsx';

const nodeNumber = /^[0-9]{1,63}$/;
const fields = ['number', 'host', 'port', 'source'];

function sourceAddress(value) {
  if (typeof value !== 'string') return false;
  if (value.includes(':')) return /^[0-9a-f:.]+$/i.test(value) && URL.canParse('http://[' + value + ']/');
  const parts = value.split('.');
  return parts.length === 4 && parts.every(part => /^(?:0|[1-9][0-9]{0,2})$/.test(part) && Number(part) <= 255);
}

/** Edit complete directory entries before publishing the replacement table into the account draft. */
export function StaticNodes({ name, value, update, context, codecSchema }) {
  const { t, readOnly, fieldMessages } = context;
  const id = useId();
  const [entries, setEntries] = useState(() => Object.keys(value ?? {}).map((number, id) => ({ number, id })));
  const rows = entries.map(entry => ({ ...value?.[entry.number], ...entry }));
  const nextId = useRef(entries.length);
  const focusNext = useRef(null);
  const addButton = useRef(null);
  useLayoutEffect(() => {
    if (focusNext.current === null) return;
    const target = focusNext.current === 'add' ? addButton.current
      : document.getElementById(id + '-' + focusNext.current + '-number');
    target?.focus();
    focusNext.current = null;
  }, [id, entries]);

  function change(next) {
    const numbers = new Set(next.map(row => row.number));
    if (numbers.size !== next.length || next.some(row => !nodeNumber.test(row.number) || !row.host ||
      !Number.isInteger(Number(row.port)) || Number(row.port) < 1 || Number(row.port) > 65535 || !sourceAddress(row.source))) {
      setEntries(next);
      return;
    }
    // Complete values now belong to the enclosing account draft. Keep stable row identities for focus.
    setEntries(next.map(({ number, id }) => ({ number, id })));
    if (next.length || Object.keys(value ?? {}).length) {
      update(Object.fromEntries(next.map(({ number, host, port, source, codecs }) => [number,
        { host, port: Number(port), source, ...(codecs !== undefined && { codecs }) }])));
    }
  }

  return <fieldset>
    <legend>{name}</legend>
    {rows.map((row, index) => {
      const title = row.number ? t('config-static-node-title', { number: row.number }) : t('config-static-node-new');
      return <fieldset key={row.id}>
        <legend>{title}</legend>
        {fields.map(field => {
          const inputId = id + '-' + row.id + '-' + field;
          const message = fieldMessages?.get(inputId);
          const duplicate = field === 'number' && row.number && rows.slice(0, index).some(other => other.number === row.number);
          const invalidSource = field === 'source' && row.source && !sourceAddress(row.source);
          const issue = duplicate ? t('config-static-node-duplicate') : invalidSource ? t('config-static-node-invalid-source') : '';
          return <div key={field}>
            <label htmlFor={inputId}>{t('config-static-node-' + field)}</label>{' '}
            <input id={inputId} required readOnly={readOnly} value={row[field]} type={field === 'port' ? 'number' : 'text'}
              inputMode={field === 'number' || field === 'port' ? 'numeric' : undefined}
              pattern={field === 'number' ? '[0-9]{1,63}' : undefined} min={field === 'port' ? 1 : undefined}
              max={field === 'port' ? 65535 : undefined} aria-invalid={message ? true : undefined}
              aria-describedby={message ? inputId + '-error' : undefined}
              ref={el => { if (el) el.setCustomValidity(issue); }}
              onChange={event => change(rows.map(other => other.id === row.id
                ? { ...row, [field]: event.target.value } : other))} />
            {message && <p id={inputId + '-error'} className="config-field-error">{message}</p>}
          </div>;
        })}
        {codecSchema.type === 'array' && <CodecOrder schema={codecSchema} value={row.codecs} context={context} optional
          update={codecs => change(rows.map(other => other.id === row.id ? { ...row, codecs } : other))} />}
        {!readOnly && <button type="button" onClick={() => {
          focusNext.current = rows[index + 1]?.id ?? rows[index - 1]?.id ?? 'add';
          change(rows.filter(other => other.id !== row.id));
        }}>{t('config-static-node-remove', { name: title })}</button>}
      </fieldset>;
    })}
    {!readOnly && <button type="button" ref={addButton} onClick={() => {
      const rowId = nextId.current++;
      focusNext.current = rowId;
      setEntries([...entries, { id: rowId, number: '', host: '', port: '', source: '' }]);
    }}>{t('config-static-node-add')}</button>}
  </fieldset>;
}
