import { useRef } from 'react';
import { ControlIcon } from './icons.jsx';
import './configuration/workspace.css';
import './workspace.css';

export function Workspace({ t, back, query, setQuery, categories, children }) {
  const input = useRef(null);
  const disclosure = useRef(null);
  const content = useRef(null);
  function goBack() {
    if (!query) return back();
    setQuery('');
    input.current.focus();
  }
  return <div className="port-settings-workspace console-library">
    <div className="port-settings-header">
      <button type="button" onClick={goBack}><ControlIcon name="back" />{t('config-workspace-back')}</button>
      <input type="search" ref={input} aria-label={t('console-search-library')} placeholder={t('console-search-library')}
        value={query} onChange={event => setQuery(event.target.value)} />
    </div>
    <div className="port-settings-grid">
      <details className="port-settings-disclosure" ref={disclosure} open>
        <summary>{t('console-categories')}</summary>
        <nav aria-label={t('console-categories')} className="port-settings-categories" onClick={event => {
          if (!event.target.closest('a,button:not([aria-expanded])')) return;
          if (window.innerWidth < 768) disclosure.current.open = false;
          requestAnimationFrame(() => { if (!content.current?.contains(document.activeElement)) content.current?.focus(); });
        }}>{categories}</nav>
      </details>
      <div className="port-settings-content" tabIndex={-1} ref={content}>{children}</div>
    </div>
  </div>;
}
