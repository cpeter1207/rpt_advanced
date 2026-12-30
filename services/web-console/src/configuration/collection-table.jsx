import { publicName } from '../display-names.js';
import { ActionMenu } from './action-menu.jsx';

export const collectionColumns = {
  macros: ['steps'],
  mailboxes: ['callsign', 'first-name'],
  messages: ['content'],
  events: ['start', 'end'],
  announcements: ['content', 'interval'],
  identifiers: ['content', 'interval'],
  tails: ['content', 'delay', 'interval'],
  courtesies: ['source', 'tone'],
};

const names = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

const time = (value) => {
  if (!Number.isFinite(value)) return;
  const [unit, factor] = value && value % 60000 === 0 ? ['minute', 60000]
    : value && value % 1000 === 0 ? ['second', 1000] : ['millisecond', 1];
  return new Intl.NumberFormat(undefined, { style: 'unit', unit }).format(value / factor);
};

function content({ content, speech, morse, file, file_contents, tone, locales }, t) {
  const localized = Object.values(locales ?? {}).find(value => publicName(value?.text, value?.tts, value?.morse));
  const composition = typeof content === 'string' && !/^\{\s*media\s*\}$/.test(content.trim()) ? content : undefined;
  const filename = typeof file === 'string' ? file.split(/[\\/]/).at(-1) : undefined;
  const recording = /^announcement-[0-9a-f-]{36}\.opus$/i.test(filename ?? '');
  return publicName(composition, localized?.text, localized?.tts, localized?.morse,
    (file_contents || recording) && t('config-message-section-sound'), speech?.text, morse?.text,
    tone?.sequence, recording ? undefined : filename);
}

function summary(field, value, label, t) {
  switch (field) {
    case 'content': return content(value, t);
    case 'callsign': return publicName(value.callsign);
    case 'first-name': return publicName(value.first_name);
    case 'steps': return Array.isArray(value.actions) ? value.actions.length : undefined;
    case 'selector':
    case 'priority': return Number.isInteger(value[field]) ? value[field] : undefined;
    case 'members': return Array.isArray(value.members) ? value.members.join(', ') : undefined;
    case 'tone': return value.file_contents ? t('config-message-section-sound') : publicName(value.tone?.sequence) ?? content(value, t);
    case 'source': {
      const input = publicName(value.input);
      const source = input && (label({ key: 'input', value: input }) ?? input);
      const node = publicName(value.remote_node);
      return source && node ? source + ' · ' + node : source;
    }
    case 'start':
    case 'end': {
      const at = publicName(value[field]?.at);
      return at && (label({ key: 'at', value: at }) ?? at);
    }
    case 'delay': return time(value.timing?.delay_ms);
    case 'interval': return time(value.timing?.interval_ms);
  }
}

export function ConfigurationCollectionTable({ title, nameColumn, columns, rows, canCreate, canRemove, open, remove, t, label, leadingRow }) {
  const sortedRows = [...rows].sort((left, right) => names.compare(left.title, right.title));
  return <table className="status-table config-collection-table">
    <caption className="status-table-caption">{title}</caption>
    <thead><tr>
      <th scope="col" aria-sort={leadingRow ? "other" : "ascending"}>{nameColumn ?? t('config-collection-column-name')}</th>
      {columns.map(column => <th scope="col" key={column}>{t('config-collection-column-' + column)}</th>)}
      <th scope="col">{t('config-account-actions')}</th>
    </tr></thead>
    <tbody>{leadingRow}{sortedRows.map(row => {
      const editable = row.editable ?? (row.inherited ? canCreate : row.methods?.has('PATCH') || row.methods?.has('PUT'));
      return <tr key={row.key}>
        <th scope="row">{row.title}</th>
        {columns.map(column => <td key={column}>{summary(column, row.summary, label, t) ?? '—'}</td>)}
        <td><ActionMenu title={t('config-account-actions-for', { name: row.title })} t={t}
          items={[
            { key: 'edit', label: t(editable ? 'config-account-edit' : 'config-collection-view'),
              activate: () => open(row.key) },
            { key: 'remove', label: t('config-collection-remove'), disabled: !canRemove(row),
              activate: () => remove(row.key) },
          ]} /></td>
      </tr>;
    })}</tbody>
  </table>;
}
