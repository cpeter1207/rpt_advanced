/** Resource-local sparse authoring and schema inspection shared by the editors. */
export const isObject = value => value !== null && typeof value === 'object' && !Array.isArray(value);
export const pointer = path => path.map(key => `/${String(key).replaceAll('~', '~0').replaceAll('/', '~1')}`).join('');
export const fieldsAt = (value, path) => path.reduce((node, key) => node != null && Object.hasOwn(node, key)
  ? node[key] : undefined, value);

const put = (object, key, value) => Object.defineProperty(object, key, {
  value, configurable: true, enumerable: true, writable: true,
});

export function setField(body, path, value) {
  if (!path.length) return value;
  const updated = Array.isArray(body) ? [...body] : { ...body };
  const [key, ...rest] = path;
  const result = setField(fieldsAt(body, [key]), rest, value);
  if (result !== undefined) put(updated, key, result);
  else if (Array.isArray(updated)) updated.splice(Number(key), 1);
  else delete updated[key];
  return updated;
}

/** Produce one JSON Patch against the read resource's sparse authoring representation. */
export function draftPatch(previous, draft, path = []) {
  if (Object.is(previous, draft)) return [];
  const target = pointer(path);
  if (draft === undefined) return [{ op: 'remove', path: target }];
  if (previous === undefined) return [{ op: 'add', path: target, value: draft }];
  if (isObject(previous) && isObject(draft)) {
    return [...new Set([...Object.keys(previous), ...Object.keys(draft)])].sort().flatMap(key =>
      draftPatch(fieldsAt(previous, [key]), fieldsAt(draft, [key]), [...path, key]));
  }
  if (Array.isArray(previous) && Array.isArray(draft)) {
    const shared = Math.min(previous.length, draft.length);
    const changes = draft.slice(0, shared).flatMap((value, index) =>
      draftPatch(previous[index], value, [...path, index]));
    for (let i = previous.length - 1; i >= shared; --i) changes.push({ op: 'remove', path: pointer([...path, i]) });
    for (let i = shared; i < draft.length; ++i) changes.push({ op: 'add', path: pointer([...path, i]), value: draft[i] });
    if (changes.length <= 32) return changes;
  }
  return [{ op: 'replace', path: target, value: draft }];
}

/** Apply only the user's changes to a freshly read representation after review. */
export function rebaseDraft(previous, draft, current) {
  if (!draftPatch(previous, draft).length) return current;
  if (!isObject(draft) || !(isObject(previous) || isObject(current))) return draft;
  let next = isObject(current) ? current : {};
  for (const key of new Set([...Object.keys(previous ?? {}), ...Object.keys(draft)])) {
    const before = fieldsAt(previous, [key]);
    const intended = fieldsAt(draft, [key]);
    if (draftPatch(before, intended).length) {
      next = setField(next, [key], rebaseDraft(before, intended, fieldsAt(current, [key])));
    }
  }
  return next;
}

export function schemaNode(root, descriptor) {
  let node = descriptor;
  const refs = new Set();
  while (typeof node?.$ref === 'string' && node.$ref.startsWith('#/') && !refs.has(node.$ref)) {
    refs.add(node.$ref);
    const tokens = node.$ref.slice(2).split('/').map(part => part.replaceAll('~1', '/').replaceAll('~0', '~'));
    const { $ref, ...local } = node;
    node = { ...fieldsAt(root, tokens), ...local };
  }
  return node ?? {};
}

/** Project the advertised sibling const/enum constraints used by active profiles. */
export function activeObjectSchema(root, schema, local, effective) {
  const value = key => {
    const authored = fieldsAt(local, [key]);
    return authored === undefined ? fieldsAt(effective, [key]) : authored;
  };
  let active = schema;
  for (const { if: condition, then: consequent, else: alternative } of schema.allOf ?? []) {
    if (!isObject(condition?.properties) ||
        Object.keys(condition).some(key => !['properties', 'required'].includes(key))) continue;
    const tests = Object.entries(condition.properties);
    if (!tests.every(([, test]) => isObject(test) && Object.keys(test).length === 1 &&
        (Object.hasOwn(test, 'const') || Array.isArray(test.enum)))) continue;
    const matches = (condition.required ?? []).every(key => value(key) !== undefined) &&
      tests.every(([key, test]) => Object.hasOwn(test, 'const')
        ? Object.is(value(key), test.const) : test.enum.includes(value(key)));
    const rules = matches ? consequent : alternative;
    if (!isObject(rules)) continue;
    const properties = { ...active.properties };
    for (const [key, restriction] of Object.entries(rules.properties ?? {})) {
      properties[key] = properties[key] === false || restriction === false ? false
        : { ...schemaNode(root, properties[key]), ...schemaNode(root, restriction) };
    }
    const forbidden = rules.not?.required;
    if (Array.isArray(forbidden) && forbidden.length === 1 && Object.keys(rules.not).length === 1) {
      properties[forbidden[0]] = false;
    }
    active = { ...active, properties, required: [...new Set([...(active.required ?? []), ...(rules.required ?? [])])] };
  }
  return active;
}

const primitiveTypes = new Set(['string', 'integer', 'number', 'boolean', 'null']);

/** Offer distinct wire types only when every advertised branch is a scalar shape. */
export function scalarVariants(root, descriptor) {
  const schema = schemaNode(root, descriptor);
  const types = new Map();
  for (const branch of schema.anyOf ?? [schema]) {
    const shape = schemaNode(root, branch);
    for (const type of [shape.type].flat()) {
      if (!primitiveTypes.has(type) || types.has(type)) return new Map();
      types.set(type, { ...shape, type });
    }
  }
  // Integer and number share a JSON wire type and cannot identify a variant.
  return types.has('integer') && types.has('number') ? new Map() : types;
}

export function actionVariants(root, descriptor) {
  const actions = new Map();
  const banned = new Set();
  const choices = action => action.const !== undefined ? [action.const] : action.enum ?? [];
  function visit(node) {
    const schema = schemaNode(root, node);
    for (const excluded of schema.not?.anyOf ?? []) {
      if (Object.keys(excluded.properties ?? {}).length === 1 && (excluded.required ?? []).length <= 1) {
        for (const name of choices(schemaNode(root, excluded.properties.action))) banned.add(name);
      }
    }
    const action = schemaNode(root, schema.properties?.action);
    for (const name of choices(action)) {
      const alternatives = actions.get(name) ?? [];
      alternatives.push({ ...schema, properties: { ...schema.properties, action: { const: name } } });
      actions.set(name, alternatives);
    }
    for (const branch of [...schema.oneOf ?? [], ...schema.anyOf ?? [], ...schema.allOf ?? []]) visit(branch);
  }
  visit(descriptor);
  for (const name of banned) actions.delete(name);
  return actions;
}

export function fieldDefault(root, descriptor) {
  const schema = schemaNode(root, descriptor);
  const { type, properties, required, minimum, const: constant, default: initial } = schema;
  if (constant !== undefined || initial !== undefined) return structuredClone(constant !== undefined ? constant : initial);
  if (schema.enum) return schema.enum[0];
  if (type === 'boolean') return false;
  if (type === 'integer' || type === 'number') return minimum ?? 0;
  if (type === 'array') return [];
  if (type === 'object') return Object.fromEntries((required ?? []).map(key => [key, fieldDefault(root, properties[key])]));
  return type === 'null' ? null : '';
}

export function credentialFields(root, descriptor = root, tokens = []) {
  const schema = schemaNode(root, descriptor);
  if (schema.writeOnly && tokens.length) {
    const key = tokens.at(-1);
    if (!['password', 'pin_hash', 'unlock_hash', 'lock_hash'].includes(key)) return [];
    return [{ tokens, key, path: pointer(tokens), valueType: key === 'password' ? 'password' : 'hash' }];
  }
  return Object.entries(schema.properties ?? {}).flatMap(([key, node]) => credentialFields(root, node, [...tokens, key]));
}

/** Translate explicit edit intent without adding credentials to a public draft. */
export function credentialPatch(fields, read) {
  return fields.flatMap(field => {
    const { path, key } = field;
    const intent = read(`${path}:mode`);
    if (intent === 'clear' && key !== 'pin_hash') return [{ op: 'replace', path, value: '' }];
    if (intent !== 'replace') return [];
    const value = read(path);
    if (!validCredentialValue(field, value)) throw Object.assign(new Error('credential_invalid'), { code: 'credential_invalid' });
    return [{ op: 'replace', path, value }];
  });
}

export function validCredentialValue({ key, valueType }, value) {
  return typeof value === 'string' && value.length > 0 && (valueType !== 'hash' || validHash(value, key));
}

function validHash(value, key) {
  const match = /^\$argon2id\$(?:v=(\d+)\$)?(?:([a-z0-9-]+=[a-zA-Z0-9/+.-]+(?:,[a-z0-9-]+=[a-zA-Z0-9/+.-]+)*)\$)?([A-Za-z0-9+/]+)\$([A-Za-z0-9+/]+)$/.exec(value);
  if (key !== 'pin_hash') return Boolean(match);
  if (!match || value.length > 256) return false;
  const [, version, encoded, salt, hash] = match;
  if (version !== '19' || salt.length > 64 || !/^(?:[mtp]=[1-9]\d*,){2}[mtp]=[1-9]\d*$/.test(encoded)) return false;
  const { m: memory, t: time, p: lanes } = Object.fromEntries(encoded.split(',').map(item => item.split('=')));
  try {
    return Number(memory) >= 19456 && Number(memory) <= 65536 && Number(time) >= 2 && Number(time) <= 5
      && Number(lanes) >= 1 && Number(lanes) <= 4 && canonicalBase64Length(salt) >= 16 && canonicalBase64Length(hash) === 32;
  } catch {
    return false;
  }
}

function canonicalBase64Length(value) {
  const bytes = atob(value);
  return btoa(bytes).replace(/=+$/, '') === value ? bytes.length : 0;
}
