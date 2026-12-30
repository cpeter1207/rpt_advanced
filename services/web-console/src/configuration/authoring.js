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

/** Clearing the last End field keeps a new event start-only. */
export function setNewEventField(draft, path, value) {
  const clearsEnd = path[0] === 'end' && (value === '' || value === undefined);
  if (!clearsEnd) return setField(draft, path, value);
  const next = setField(draft, path, undefined);
  return Object.keys(next.end ?? {}).length ? next : setField(next, ['end'], undefined);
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

function sameSetting(left, right) {
  if (left === right) return true;
  if (Array.isArray(left) && Array.isArray(right)) {
    return left.length === right.length && left.every((value, index) => sameSetting(value, right[index]));
  }
  return isObject(left) && isObject(right) && Object.keys(left).length === Object.keys(right).length &&
    Object.keys(left).every(key => Object.hasOwn(right, key) && sameSetting(left[key], right[key]));
}

const includesPath = (parent, child) => parent.length <= child.length &&
  parent.every((key, index) => key === child[index]);

/** Match a scoped setting by JSON Pointer and optionally match its enclosing field. */
export function portOnlySetting(path, bindings, includeEnclosing = false) {
  const target = typeof path === 'string' ? path : pointer(path);
  return bindings.some(binding => target === binding || target.startsWith(binding + '/') ||
    (includeEnclosing && binding.startsWith(target + '/')));
}

/** Keep array replacements whole for inheritance, including edits within an object row. */
export function recordSettingEdit(edits, display, path, value, { remove, baseline } = {}) {
  const enclosing = edits.find(edit => edit.value !== undefined &&
    edit.path.length < path.length && includesPath(edit.path, path))?.path;
  const arrayIndex = path.findIndex((_, index) => Array.isArray(fieldsAt(display, path.slice(0, index))));
  const owner = enclosing ?? (arrayIndex >= 0 ? path.slice(0, arrayIndex) : path);
  const next = owner.length === path.length ? value : setField(fieldsAt(display, owner), path.slice(owner.length), value);
  const remaining = edits.filter(edit => !includesPath(owner, edit.path));
  // Cancel draft-only definitions without leaving a deletion for stale review to replay.
  if (remove && next === undefined && baseline !== undefined && fieldsAt(baseline, owner) === undefined) return remaining;
  return [...remaining, { path: owner, value: next, ...(remove && { remove }) }];
}

export const pendingSettingDefault = Symbol('pending controller default');

/** Keep the editable presentation independent of the sparse authored patch. */
export function applySettingEdits(baseline, effective, site, edits, canInherit = () => true) {
  let local = baseline;
  let display = effective ?? baseline;
  for (const { path, value, reset, remove } of edits) {
    const fallback = canInherit(path) ? fieldsAt(site, path) : undefined;
    const typed = value === 0 ? 0 : value;
    const desired = fallback !== undefined && sameSetting(typed, fallback) ? undefined : typed;
    if (!sameSetting(fieldsAt(local, path), desired)) local = setField(local, path, desired);
    const shown = value === undefined ? fallback : typed;
    if (shown !== undefined) display = setField(display, path, shown);
    else if (reset || (remove === 'controller-default' && fieldsAt(baseline, path) !== undefined)) {
      display = setField(display, path, pendingSettingDefault);
    } else if (remove === true) display = setField(display, path, undefined);
  }
  return { local, display };
}

export function settingsRevisionMatches(first, ...responses) {
  const revision = first?.body?.meta?.configuration_revision;
  return typeof revision === 'string' && revision.length > 0 &&
    responses.every(response => response?.body?.meta?.configuration_revision === revision);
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

export function objectProperties(schema, existing) {
  const known = schema.properties ?? {};
  const result = new Map(Object.entries(known));
  for (const key of existing) {
    if (result.has(key)) continue;
    const descriptor = Object.entries(schema.patternProperties ?? {}).find(([pattern]) => new RegExp(pattern).test(key))?.[1]
      ?? schema.additionalProperties;
    if (isObject(descriptor)) result.set(key, descriptor);
  }
  return result;
}

/** Find authored settings eligible for the current editor's reset. */
export function resetSettingPaths(root, baseline, profile, label, allow = () => true) {
  function visit(schema, value, path) {
    return [...objectProperties(schema, Object.keys(value))].flatMap(([key, descriptor]) => {
      const stored = fieldsAt(value, [key]);
      const node = schemaNode(root, descriptor);
      if (stored === undefined || node.readOnly || node.writeOnly || Object.hasOwn(node, 'const')) return [];
      const target = [...path, key];
      if (!allow(target)) return [];
      const known = Object.hasOwn(schema.properties ?? {}, key);
      if (key !== 'configuration' && known && !label({ profile, pointer: pointer(target), key })) return [];
      const preservesRole = key === 'enabled' &&
        (profile === 'peer-audio' || (['rx-audio', 'tx-audio'].includes(profile) && path.at(-1) === 'processing'));
      if (preservesRole) return [];
      if (isObject(stored) && (node.type === 'object' || node.properties)) return visit(node, stored, target);
      return (schema.required ?? []).includes(key) ? [] : [target];
    });
  }
  return visit(schemaNode(root, root), baseline, []);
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
    if (key === 'pin') {
      const { minLength, maxLength, pattern } = schema;
      return [{ tokens, key, path: pointer(tokens), valueType: 'pin', minLength, maxLength, pattern }];
    }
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
    if (intent === 'clear' && key !== 'pin_hash' && key !== 'pin') return [{ op: 'replace', path, value: '' }];
    if (intent !== 'replace') return [];
    const value = read(path);
    if (!validCredentialValue(field, value)) throw Object.assign(new Error('credential_invalid'), { code: 'credential_invalid' });
    return [{ op: 'replace', path, value }];
  });
}

export function fieldValidationMessage(input, t) {
  const { validity } = input;
  if (validity.valueMissing) return t('config-required-value');
  if (validity.customError) return input.validationMessage;
  if (validity.rangeUnderflow || validity.rangeOverflow || validity.badInput) {
    return t('config-invalid-number');
  }
  if (validity.stepMismatch) return t('config-invalid-step', { step: Number(input.step) || 1 });
  if (validity.tooShort) return t('config-invalid-short', { length: input.minLength });
  if (validity.tooLong) return t('config-invalid-long', { length: input.maxLength });
  return t('config-invalid-format');
}

/** Describe invalid settings without retaining their submitted values. */
export function invalidSettingFields(form, t) {
  const invalid = [];
  for (const input of form.elements) {
    const { configLabel, configIssue } = input.dataset;
    if (configIssue) {
      invalid.push({ id: input.id, name: configLabel, message: configIssue });
    } else if (input.willValidate && !input.validity.valid) {
      invalid.push({
        id: input.id,
        name: input.labels?.[0]?.textContent ?? t('config-invalid-field'),
        message: fieldValidationMessage(input, t),
      });
    }
  }
  return invalid;
}

/** Retire an obsolete field error without hiding a separate request failure. */
export function clearValidationError(error) {
  return error?.code === 'invalid_fields' ? null : error;
}

export function validCredentialValue({ key, valueType, minLength = 4, maxLength = 32, pattern }, value) {
  if (typeof value !== 'string' || !value.length) return false;
  if (valueType === 'hash') return validHash(value, key);
  if (valueType !== 'pin') return true;
  if (value.length < minLength || value.length > maxLength || !/^[0-9]+$/.test(value)) return false;
  try {
    return !pattern || new RegExp(pattern).test(value);
  } catch {
    return false;
  }
}

function validHash(value, key) {
  const match = /^\$argon2id\$(?:v=(\d+)\$)?(?:([a-z0-9-]+=[a-zA-Z0-9/+.-]+(?:,[a-z0-9-]+=[a-zA-Z0-9/+.-]+)*)\$)?([A-Za-z0-9+/]+)\$([A-Za-z0-9+/]+)$/.exec(value);
  if (!match) return false;
  const [, version, encoded, salt, hash] = match;
  try {
    if (key !== 'pin_hash') {
      // The controller's PHC parser permits 10 to 64 decoded output bytes.
      return hash.length >= 14 && hash.length <= 86 && canonicalBase64Length(hash) > 0;
    }
    if (value.length > 256 || version !== '19' || salt.length > 64 || !/^(?:[mtp]=[1-9]\d*,){2}[mtp]=[1-9]\d*$/.test(encoded)) return false;
    const { m: memory, t: time, p: lanes } = Object.fromEntries(encoded.split(',').map(item => item.split('=')));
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
