import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { base64Bytes } from './file-encoding.js';

export const messageProfiles = new Set(['message', 'announcement', 'identifier', 'tail', 'courtesy']);

export function MessageLocale({ locales, language, t, children }) {
  const [choice, choose] = useState('');
  const selected = [choice, language, 'en-US', locales[0]].find(tag => locales.includes(tag));
  const names = new Intl.DisplayNames(undefined, { type: 'language' });
  const languageName = tag => {
    try { return names.of(tag); }
    catch { return tag; }
  };
  return <>
    {locales.length > 1 && <label>{t('config-message-language')}{' '}
      <select value={selected} onChange={event => choose(event.target.value)}>
        {locales.map(tag => <option key={tag} value={tag}>{languageName(tag)}</option>)}
      </select>
    </label>}
    {children(selected, choose)}
  </>;
}

export function MessageSoundFile({ encoded, schema, update, t, readOnly, canRemove }) {
  const id = useId();
  const [preview, setPreview] = useState('');
  const [error, setError] = useState(null);
  const selection = useRef(0);
  const maxBytes = schema.maxLength * 3 / 4;
  useEffect(() => {
    if (!encoded) return;
    let url;
    try {
      const bytes = Uint8Array.from(atob(encoded), character => character.charCodeAt(0));
      url = URL.createObjectURL(new Blob([bytes]));
      setPreview(url);
    } catch {
      setError('config-message-file-invalid');
    }
    return () => { if (url) URL.revokeObjectURL(url); };
  }, [encoded]);

  const select = async event => {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = '';
    if (!file) return;
    const current = ++selection.current;
    setError(null);
    if (!file.size || 4 * Math.ceil(file.size / 3) > schema.maxLength) {
      setError(file.size > maxBytes ? 'config-message-file-size' : 'config-message-file-invalid');
      return;
    }
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      if (current !== selection.current) return;
      update(base64Bytes(bytes));
    } catch {
      if (current === selection.current) setError('config-message-file-invalid');
    }
  };

  return <div>
    {!readOnly && <>
      <label htmlFor={id}>{t('config-message-file-upload')}</label>{' '}
      <input id={id} type="file" accept=".wav,.flac,.ogg,.mp3" onChange={select} />
    </>}
    {encoded && preview && <div>
      <audio key={preview} controls aria-label={t('config-message-file-preview')} src={preview}
        onError={() => setError('config-message-file-preview-error')} />{' '}
      {canRemove && !readOnly && <button type="button" onClick={() => {
        selection.current += 1;
        setError(null);
        update(undefined);
      }}>{t('config-message-file-remove')}</button>}
    </div>}
    {error && <p role="alert">{t(error)}</p>}
  </div>;
}

const variables = [
  'node-name', 'node-key', 'node-callsign',
  'allstarlink-node-number', 'allstarlink-callsign', 'echolink-node-number', 'echolink-callsign',
  'date', 'time', 'time-with-seconds', 'day-of-week', 'greeting', 'link-status',
  'event-kind', 'peer-node-number', 'peer-callsign', 'peer-protocol', 'time-remaining',
];

export function MessageTemplateInput({ input, update, t, allowDeadline, customVariables = [] }) {
  const textarea = useRef(null);
  const caret = useRef(null);
  const [variable, setVariable] = useState('');
  const builtIn = variables.filter(key => allowDeadline || key !== 'time-remaining');
  const custom = customVariables.filter(key => !variables.includes(key));
  const selected = builtIn.includes(variable) || custom.includes(variable) ? variable : '';
  useLayoutEffect(() => {
    if (caret.current === null) return;
    textarea.current.focus();
    textarea.current.setSelectionRange(caret.current, caret.current);
    caret.current = null;
  });

  const insert = () => {
    const { selectionStart, selectionEnd, value } = textarea.current;
    const reference = '{ $' + selected + ' }';
    const next = value.slice(0, selectionStart) + reference + value.slice(selectionEnd);
    if (input.maxLength !== undefined && next.length > input.maxLength) {
      textarea.current.focus();
      textarea.current.setCustomValidity(t('config-message-text-too-long'));
      textarea.current.reportValidity();
      return;
    }
    textarea.current.setCustomValidity('');
    caret.current = selectionStart + reference.length;
    update(next);
    setVariable('');
  };

  return <>
    <textarea {...input} ref={textarea} onChange={event => {
      event.currentTarget.setCustomValidity('');
      input.onChange(event);
    }} />
    <div>
      <label htmlFor={input.id + '-variable'}>{t('config-message-insert-variable')}</label>{' '}
      <select id={input.id + '-variable'} value={selected} onChange={event => setVariable(event.target.value)}>
        <option value="">{t('config-choose')}</option>
        {builtIn.map(key => <option key={key} value={key}>{t('config-message-var-' + key)}</option>)}
        {custom.map(key => <option key={key} value={key}>{key}</option>)}
      </select>{' '}
      <button type="button" disabled={!selected} onClick={insert}>{t('config-message-insert')}</button>
    </div>
  </>;
}
