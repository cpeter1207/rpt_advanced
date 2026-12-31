import { pointer, schemaNode } from './authoring.js';

const formatting = /[\p{Mark}]+/gu;
const separators = /[^\p{L}\p{N}]+/gu;
const envelopeKeys = new Set(['_links', '_embedded', 'meta', 'id', 'key', 'etag', 'profile']);

function normalized(value) {
  return value.normalize('NFKD').replace(formatting, '').toLowerCase().replace(separators, ' ').trim();
}

/** Match all query words against a localized title, its location, and public field aliases. */
export function searchSettings(entries, query) {
  const phrase = normalized(query);
  if (!phrase) return [];
  const words = phrase.split(' ');
  const matches = entries.flatMap(entry => {
    const title = normalized(entry.title);
    const index = normalized([entry.title, ...entry.trail, ...entry.aliases].join(' '));
    if (!words.every(word => index.includes(word))) return [];
    const relevance = title === phrase ? 3 : title.startsWith(phrase) ? 2 : title.includes(phrase) ? 1 : 0;
    return [{ entry, relevance }];
  }).sort((left, right) => right.relevance - left.relevance).map(({ entry }) => entry);
  const identities = new Set();
  return matches.filter(({ target, title, trail }) => {
    const key = JSON.stringify([target, title, trail]);
    if (identities.has(key)) return false;
    identities.add(key);
    return true;
  });
}

/** Index schema labels without reading field values, and avoid following recursive profile references. */
export function schemaSettings(schema, profile, label, visible = () => true) {
  const hits = new Map();

  function visit(declared, path, trail, references, named) {
    if (!declared || !visible(path) || references.includes(declared.$ref)) return;
    const node = schemaNode(schema, declared);
    if (node.readOnly) return;
    const nextReferences = declared.$ref ? [...references, declared.$ref] : references;
    const key = path.at(-1);
    const address = pointer(path);
    const title = named && label({ profile, pointer: address, key });
    if (title && !hits.has(address)) hits.set(address, { title, trail, aliases: [key] });
    const childTrail = title ? [...trail, title] : trail;
    for (const [name, descriptor] of Object.entries(node.properties ?? {})) {
      if (path.length === 0 && envelopeKeys.has(name)) continue;
      visit(descriptor, [...path, name], childTrail, nextReferences, true);
    }
    if (node.items) visit(node.items, [...path, '0'], childTrail, nextReferences, false);
    for (const alternative of [...(node.allOf ?? []), ...(node.anyOf ?? []), ...(node.oneOf ?? [])]) {
      visit(alternative, path, childTrail, nextReferences, false);
    }
  }

  const configuration = schemaNode(schema, schema).properties?.configuration;
  visit(configuration ?? schema, configuration ? ['configuration'] : [], [], [], false);
  return [...hits.values()];
}
