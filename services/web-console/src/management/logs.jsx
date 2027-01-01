import { useEffect, useRef, useState } from 'react';
import { SettingsModal } from '../configuration/modal.jsx';
import { ControlIcon } from '../icons.jsx';
import { observeNavigationRead } from '../navigation.js';
import { message, useDocument } from './service.js';
import './logs.css';

// Stop at the original file length, even when a daemon continues writing.
// Keep the original bytes for download, including compressed or binary logs.
async function snapshot(api, url, signal) {
  const parts = [];
  while (url) {
    const page = await api.get(url, { signal });
    parts.push(Uint8Array.from(atob(page.body.data), byte => byte.charCodeAt(0)));
    [url] = api.links(page, 'next');
  }
  const blob = new Blob(parts, { type: 'application/octet-stream' });
  return { blob, text: await blob.text() };
}

// In read-only text areas some browser/AT combinations scroll the box but
// leave the reading cursor behind. Move the caret by logical line in that case.
const characters = new Intl.Segmenter();

function readLine(event) {
  const area = event.currentTarget;
  if (event.ctrlKey && !event.shiftKey && ['Home', 'End'].includes(event.key)) {
    const position = event.key === 'Home' ? 0 : area.value.length;
    event.preventDefault();
    area.setSelectionRange(position, position);
    area.scrollTop = position ? area.scrollHeight : 0;
    return;
  }
  if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey ||
      !['ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight'].includes(event.key)) return;
  const { selectionStart: caret, value } = area;
  if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
    const segment = characters.segment(value);
    const position = event.key === 'ArrowLeft'
      ? segment.containing(caret - 1)?.index ?? 0
      : caret + (segment.containing(caret)?.segment.length ?? 0);
    event.preventDefault();
    area.setSelectionRange(position, position);
    return;
  }
  const start = caret === 0 ? 0 : value.lastIndexOf('\n', caret - 1) + 1;
  const end = value.indexOf('\n', caret);
  const down = event.key === 'ArrowDown';
  event.preventDefault();
  if (down ? end === -1 : start === 0) return;
  const next = down ? end + 1 : start === 1 ? 0 : value.lastIndexOf('\n', start - 2) + 1;
  const limit = down ? value.indexOf('\n', next) : start - 1;
  const position = Math.min(next + caret - start, limit === -1 ? value.length : limit);
  area.setSelectionRange(position, position);
  const height = parseFloat(getComputedStyle(area).lineHeight);
  const y = value.slice(0, next).split('\n').length * height;
  if (y > area.scrollTop + area.clientHeight) area.scrollTop = y - area.clientHeight + height;
  if (y - height < area.scrollTop) area.scrollTop = y - height;
}
function LogFile({ api, file, t, onDenied, close }) {
  const [view, setView] = useState({});
  const [query, search] = useState('');
  useEffect(() => {
    const request = new AbortController();
    const { signal } = request;
    let link;
    void observeNavigationRead(snapshot(api, file.url, signal), signal,
      ({ blob, text }) => {
        link = URL.createObjectURL(blob);
        setView({ link, text });
      }, error => {
        if (error.status === 403) onDenied();
        else setView({ error });
      });
    return () => {
      request.abort();
      if (link) URL.revokeObjectURL(link);
    };
  }, [api, file.url, onDenied]);
  const needle = query.toLowerCase();
  const matches = needle && view.text.split('\n').filter(line => line.toLowerCase().includes(needle));
  return <SettingsModal title={file.name} t={t} onClose={close}>
    {view.error ? <p role="alert">{t(message(view.error))}</p> : view.link ? <>
      <div className="log-tools">
        <label>{t('management-log-search')}
          <input type="search" value={query} onChange={event => search(event.target.value)} />
        </label>
        <a href={view.link} download={file.name}><ControlIcon name="download" />{t('management-log-download')}</a>
      </div>
      <p role="status">{matches && t('management-log-matches', { count: matches.length })}</p>
      <textarea className="log-snapshot" readOnly autoFocus spellCheck={false} wrap="off" onKeyDown={readLine} aria-label={file.name}
        value={matches ? matches.join("\n") : view.text} />
    </> : <p role="status">{t('management-log-loading')}</p>}
  </SettingsModal>;
}

export default function Logs(props) {
  const { t, api, entry, revision, locale, onDenied } = props;
  const [root] = api.links(entry, 'rpt:logs');
  const [folders, navigate] = useState([{ name: '/var/log', url: root }]);
  const [file, open] = useState(null);
  const heading = useRef(null);
  const { document, error } = useDocument(props, 'logs', revision, folders.at(-1).url);
  function move(path) {
    navigate(path);
    heading.current.focus();
  }
  return <section className="console-panel">
    <h2 tabIndex={-1} ref={heading}>{t('management-logs')}</h2>
    <nav aria-label={t('management-log-path')} className="management-row">
      {folders.map(({ name, url }, i) => i === folders.length - 1
        ? <strong key={url} aria-current="location"><bdi>{name}</bdi></strong>
        : <button type="button" key={url} onClick={() => move(folders.slice(0, i + 1))}><bdi>{name}</bdi> /</button>)}
    </nav>
    {error ? <p role="alert">{t(message(error))}</p> : !document ? <p role="status">{t('management-loading')}</p> :
      <ul className="log-files">
        {[...document.body.entries].sort((a, b) => Number(b.directory) - Number(a.directory) || a.name.localeCompare(b.name, locale))
          .map(({ name, id, directory, size }) => {
            const item = { name, url: root + '?path=' + id };
            return <li key={id}>
              <button type="button" aria-haspopup={directory ? undefined : 'dialog'}
                onClick={() => directory ? move([...folders, item]) : open(item)}>
                {directory && <ControlIcon name="folder" />}<bdi>{name}</bdi>
                <span>{directory ? t('management-log-folder') : t('management-log-size', { size })}</span>
              </button>
            </li>;
          })}
      </ul>}
    {file && <LogFile {...{ api, file, t, onDenied }} close={() => open(null)} />}
  </section>;
}
