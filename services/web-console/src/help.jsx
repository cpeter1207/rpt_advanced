import { createElement, useEffect, useRef, useState } from 'react';
import { Workspace } from './workspace.jsx';
import './help.css';

// The documentation package checks the manual's relative links at build time.
// Import only its text, document structure and chapter references.
async function readPage(file, signal) {
  const response = await fetch('/help/' + file, { signal, cache: 'no-store', mode: 'same-origin', redirect: 'error' });
  if (!response.ok) throw new Error();
  return new DOMParser().parseFromString(await response.text(), 'text/html');
}

async function readManual(signal) {
  const index = await readPage('', signal);
  const groups = [];
  const pages = [];
  for (const item of index.querySelectorAll('nav[aria-label="Manual"] > *')) {
    if (item.matches('h2')) groups.push({ title: item.textContent, pages: [] });
    else {
      const file = item.getAttribute('href');
      const chapter = { file, title: item.textContent };
      groups.at(-1).pages.push(chapter);
      pages.push(chapter);
    }
  }
  if (!pages.length) throw new Error();
  await Promise.all(pages.map(async chapter => {
    const doc = chapter.file === 'index.html' ? index : await readPage(chapter.file, signal);
    chapter.body = doc.querySelector('main');
    chapter.body.querySelector('footer').remove();
    chapter.sections = [...chapter.body.querySelectorAll('h2')];
    chapter.search = (chapter.title + ' ' + chapter.body.textContent).toLocaleLowerCase();
  }));
  return groups;
}

const structure = new Set('p ul ol li strong em code pre blockquote dl dt dd table caption thead tbody tr th td br hr span div sub sup'.split(' '));

function renderNode(node, file, select, key) {
  if (node.nodeType === Node.TEXT_NODE) return node.textContent;
  const tag = node.localName;
  const children = Array.from(node.childNodes, (child, i) => renderNode(child, file, select, i));
  if (tag === 'a') {
    const [target, anchor] = node.getAttribute('href').split('#');
    return <button className="manual-link" type="button" key={key}
      onClick={() => select(target || file, anchor)}>{children}</button>;
  }
  if (/^h[1-6]$/.test(tag)) {
    return createElement('h' + Math.min(6, Number(tag[1]) + 1), { key, tabIndex: -1, id: 'manual-' + node.id }, children);
  }
  if (!structure.has(tag)) return children;
  return createElement(tag, { key }, tag === 'br' || tag === 'hr' ? undefined : children);
}

export default function Help({ t, back }) {
  const [query, setQuery] = useState('');
  const [groups, setGroups] = useState();
  const [selection, setSelection] = useState({ file: 'index.html' });
  const article = useRef(null);
  useEffect(() => {
    const request = new AbortController();
    readManual(request.signal).then(setGroups, () => setGroups(null));
    return () => request.abort();
  }, []);
  useEffect(() => {
    if (article.current) {
      const target = selection.anchor
        ? document.getElementById('manual-' + selection.anchor) : article.current.querySelector('h2');
      target.focus();
    }
  }, [selection]);
  function select(file, anchor) {
    setSelection({ file, anchor });
  }
  const search = query.trim().toLocaleLowerCase();
  const current = groups?.flatMap(group => group.pages).find(page => page.file === selection.file);
  const categories = groups?.map(group => {
    const matches = group.pages.filter(page => page.search.includes(search));
    if (!matches.length) return null;
    return <details key={group.title} className="port-settings-category" open>
      <summary><h2>{group.title}</h2></summary>
      {matches.map(page => <details key={page.file} className="port-settings-subcategory"
        open={!!search || page === current}>
        <summary><h3>{page.title}</h3></summary>
        <ul className="port-settings-choices">
          <li><button type="button" onClick={() => select(page.file)}
            aria-current={page === current && !selection.anchor ? 'page' : undefined}>{page.title}</button></li>
          {page.sections.map(section => <li key={section.id}>
            <button type="button" onClick={() => select(page.file, section.id)}
              aria-current={page === current && section.id === selection.anchor ? 'location' : undefined}>{section.textContent}</button>
          </li>)}
        </ul>
      </details>)}
    </details>;
  });
  return <Workspace {...{ t, back, query, setQuery }} categories={<div className="manual-navigation">
    {categories}
    {groups && !categories.some(Boolean) && <p role="status">{t('help-no-matches')}</p>}
  </div>}>
    {groups === undefined && <p role="status">{t('help-loading')}</p>}
    {groups === null && <p role="alert">{t('help-unavailable')}</p>}
    {current && <article ref={article} className="operator-manual">
      {Array.from(current.body.childNodes, (node, i) => renderNode(node, current.file, select, i))}
    </article>}
  </Workspace>;
}
