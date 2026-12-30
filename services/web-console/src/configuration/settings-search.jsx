import { useId, useMemo, useState } from 'react';
import './settings-search.css';
import { ControlIcon } from '../icons.jsx';
import { Feedback, useRead } from './resource.jsx';
import { protocols, relationName, taskOptions } from './navigation.js';
import { settingPathFilter } from './tasks.jsx';
import { schemaSettings, searchSettings } from './settings-search.js';

function trail(...titles) {
  return titles.flat().filter((title, index, all) => title && title !== all[index - 1]);
}

function pages(sections, parts, t) {
  return sections.flatMap(section => section.choices.map(choice => {
    const parents = trail(section.title, choice.group && t('config-group-' + choice.group));
    return { choice, parents, parts: choice.parts ?? parts?.[choice.key] ?? [] };
  }));
}

function pageMatches(items) {
  return items.flatMap(({ choice, parents, parts }) => {
    const target = choice.target ?? { task: choice.key };
    return [
      { title: choice.title, trail: parents, aliases: [choice.key], target },
      ...parts.map(part => ({
        title: part.title, trail: trail(parents, choice.title), aliases: [part.key],
        target: { ...target, part: part.key },
      })),
      ...(choice.searchLabels ?? []).map(title => ({
        title, trail: trail(parents, choice.title), aliases: [], target,
      })),
    ];
  });
}

function schemasFor(items) {
  return items.flatMap(({ choice, parents }) => (choice.editors ?? [choice]).map(editor => ({
    editor,
    owner: choice.owner,
    trail: trail(parents, choice.title, editor.title),
    target: choice.target ?? { task: choice.key },
  })));
}

async function readSchema(api, entry, editor, url, signal) {
  const declared = await api.requestSchema(entry, url, editor.member ? 'POST' : 'PUT', { signal });
  if (declared) return declared;
  if (editor.member) return undefined;
  const resource = editor.resource ?? await api.get(url, { signal });
  const profile = await api.follow(resource, 'profile', { signal });
  return (await api.follow(profile, 'describedby', { signal }))?.body;
}

async function readSchemas(api, entry, owner, site, scope, sources, menu, label, t, signal) {
  const accounts = menu.find(({ choice }) => choice.key === 'accounts' && !choice.target?.view);
  let accountSources = [];
  let unavailable = false;
  if (accounts) {
    try {
      const accountOwner = accounts.choice.owner ?? owner;
      const target = accounts.choice.target ?? { task: accounts.choice.key };
      const protocolRoot = await api.follow(accountOwner, 'rpt:protocols', { signal });
      accountSources = taskOptions(api, entry, accountOwner, target.scope ?? scope, 'accounts', [...protocols], t, label, protocolRoot, site)
        .map(editor => ({
          editor, owner: accountOwner, trail: trail(accounts.parents, accounts.choice.title, editor.title), target,
        }));
    } catch {
      signal.throwIfAborted();
      unavailable = true;
    }
  }
  const settings = [...sources, ...accountSources].filter(({ editor }) => editor.href || editor.resource?.url);
  const results = [];
  const cached = new Map();
  for (let offset = 0; offset < settings.length; offset += 5) {
    signal.throwIfAborted();
    const batch = await Promise.allSettled(settings.slice(offset, offset + 5).map(async source => {
      const { editor } = source;
      const url = editor.href || editor.resource.url;
      const key = (editor.member ? 'post ' : 'put ') + url;
      if (!cached.has(key)) cached.set(key, readSchema(api, entry, editor, url, signal));
      return { ...source, schema: await cached.get(key) };
    }));
    for (const item of batch) {
      if (item.status === 'fulfilled') results.push(item.value);
      else unavailable = true;
    }
  }
  return { results, unavailable };
}

export function SettingsSearch({ api, entry, owner, site, scope, sections, parts, t, label, select, children }) {
  const [query, setQuery] = useState('');
  const [started, setStarted] = useState(false);
  const heading = useId();
  const menu = pages(sections, parts, t);
  const sources = schemasFor(menu);
  const signature = JSON.stringify(sources.map(({ editor }) => [editor.key, editor.href ?? editor.resource?.url]));
  const index = useRead(signal => started
    ? readSchemas(api, entry, owner, site, scope, sources, menu, label, t, signal)
    : undefined, [started, api, entry, owner?.url, site?.url, scope, signature]);
  const hasInterface = scope !== 'site' && api.links(owner, 'rpt:interface').length > 0;
  const hasSharedDevices = api.links(site, 'rpt:devices').length > 0;
  const fields = useMemo(() => (index.data?.results ?? []).flatMap(({ editor, schema, owner, trail: parents, target }) =>
    schema ? schemaSettings(schema, editor.member ?? relationName(editor.key), label,
      settingPathFilter(editor, { hasInterface: owner ? api.links(owner, 'rpt:interface').length > 0 : hasInterface,
        hasSharedDevices })).map(hit => ({
      ...hit, trail: trail(parents, hit.trail), target,
    })) : []), [index.data, api, label, hasInterface, hasSharedDevices]);
  const matches = searchSettings([...pageMatches(menu), ...fields], query);
  const loading = started && !index.data && !index.error;
  const clear = () => setQuery('');
  const search = <label className="port-settings-search">
    <span><ControlIcon name="search" />{t('config-search-settings')}</span>
    <input type="search" value={query} onChange={event => {
      const next = event.currentTarget.value;
      setQuery(next);
      if (next.trim()) setStarted(true);
    }} />
  </label>;
  const results = query.trim() ? <section className="port-settings-results" aria-labelledby={heading}
    aria-busy={loading || undefined}>
    <h2 id={heading}>{t('config-settings-search-results')}</h2>
    <Feedback error={index.error} t={t} />
    {index.data?.unavailable && <p role="alert">{t('config-settings-search-partial')}</p>}
    {matches.length > 0 ? <ul>
      {matches.map(result => <li key={JSON.stringify([result.target, result.title, result.trail])}>
        <button type="button" onClick={() => { clear(); select(result.target); }}>
          <strong>{result.title}</strong>
          <span className="port-settings-result-path">{result.trail.join(' › ')}</span>
        </button>
      </li>)}
    </ul> : <p>{t(loading ? 'config-loading' : 'config-settings-search-empty')}</p>}
  </section> : null;
  return children({ search, results, clear });
}
