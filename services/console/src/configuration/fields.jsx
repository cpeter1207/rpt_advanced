import { Fragment, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ctcssTonePresets } from '../generated/mapping.js';
import { activeObjectSchema, objectProperties, actionVariants, fieldDefault, fieldsAt, isObject, pendingSettingDefault, pointer, scalarVariants, schemaNode } from './authoring.js';

import { AudioChain, processingStages } from './audio-chain.jsx';
import { publicSettingPreview, publicSettingText } from './presentation.js';

// Standard DCS presets. The active provider validates any exact code entered.
// https://www.kenwood.com/usa/Support/pdf/TM-V71%20English%20O-M.pdf
const dcsCodePresets = [
  '023', '025', '026', '031', '032', '036', '043', '047',
  '051', '053', '054', '065', '071', '072', '073', '074',
  '114', '115', '116', '122', '125', '131', '132', '134',
  '143', '145', '152', '155', '156', '162', '165', '172',
  '174', '205', '212', '223', '225', '226', '243', '244',
  '245', '246', '251', '252', '255', '261', '263', '265',
  '266', '271', '274', '306', '311', '315', '325', '331',
  '332', '343', '346', '351', '356', '364', '365', '371',
  '411', '412', '413', '423', '431', '432', '445', '446',
  '452', '454', '455', '462', '464', '465', '466', '503',
  '506', '516', '523', '526', '532', '546', '565', '606',
  '612', '624', '627', '631', '632', '654', '662', '664',
  '703', '712', '723', '731', '732', '734', '743', '754',
];

const inputPattern = (schema) => {
  if (!schema.pattern) return undefined;
  try {
    new RegExp(schema.pattern, 'v');
    return schema.pattern;
  } catch {
    return undefined;
  }
};

function textPattern(schema, t) {
  const pattern = inputPattern(schema);
  if (pattern || !schema.pattern) return { pattern };
  // JSON Schema uses a Unicode regex. A valid character class may be invalid
  // in the Unicode-sets grammar used by the HTML pattern attribute.
  let expression;
  try {
    expression = new RegExp(schema.pattern, 'u');
  } catch {
    return {};
  }
  const validate = input => input.setCustomValidity(
    input.value && !expression.test(input.value) ? t('config-invalid-format') : '');
  return {
    onInput: event => validate(event.currentTarget),
    ref: input => {
      if (!input) return;
      validate(input);
      return () => input.setCustomValidity('');
    },
  };
}

function valueText(value, t) {
  if (typeof value === 'boolean') return t(value ? 'config-on' : 'config-off');
  if (typeof value === 'number') return new Intl.NumberFormat(undefined, { maximumFractionDigits: 12 }).format(value);
  const reference = t('config-controller-reference');
  return typeof value === 'string' ? publicSettingText(value, reference) : publicSettingPreview(value, reference);
}

export function fieldErrorAttributes(id, message, help) {
  const description = [help, message && id + '-error'].filter(Boolean).join(' ');
  return { 'aria-invalid': message ? true : undefined, 'aria-describedby': description || undefined };
}

export function FieldError({ id, message }) {
  return message ? <p id={id + '-error'} className="config-field-error">{message}</p> : null;
}

function Numeric({ schema, keyName, value, update, name, presets, t, clearFieldError, firstScanRows, scanRow, omitBlank, ...inputProps }) {
  const field = useRef(null);
  const uncommittedNumber = useRef(undefined);
  const { exclusiveMinimum, exclusiveMaximum } = schema;
  const step = schema.multipleOf ?? (schema.type === 'integer' ? 1 : 'any');
  const minimum = exclusiveMinimum != null && step !== 'any'
    ? Math.max(schema.minimum ?? -Infinity, exclusiveMinimum + step) : schema.minimum;
  const maximum = exclusiveMaximum != null && step !== 'any'
    ? Math.min(schema.maximum ?? Infinity, exclusiveMaximum - step) : schema.maximum;
  const level = Number.isFinite(minimum) && Number.isFinite(maximum) && /(?:gain|level|threshold|ceiling|db)/.test(keyName);
  const choices = presets?.filter(tone => {
    if (tone < (minimum ?? -Infinity) || tone > (maximum ?? Infinity) ||
        tone <= (exclusiveMinimum ?? -Infinity) || tone >= (exclusiveMaximum ?? Infinity)) return false;
    if (step === 'any') return true;
    const units = tone / step;
    return Math.abs(units - Math.round(units)) <= Number.EPSILON * Math.abs(units);
  }) ?? [];
  const validate = input => {
    const number = input.valueAsNumber;
    const invalid = Number.isFinite(number) && ((exclusiveMinimum != null && number <= exclusiveMinimum) ||
      (exclusiveMaximum != null && number >= exclusiveMaximum));
    input.setCustomValidity(invalid ? t('config-invalid-number') : '');
    const validNumber = input.validity.valid && Number.isFinite(number);
    const firstRow = firstScanRows?.get(number);
    if (validNumber && firstRow !== undefined && firstRow < scanRow) {
      input.setCustomValidity(t('config-duplicate-scan-memory'));
    }
    // Keep the number in the draft so correcting another row can resolve the conflict.
    return validNumber;
  };
  const edit = input => {
    const number = input.valueAsNumber;
    const valid = validate(input);
    if (omitBlank && input.value === '' && input.validity.valid) {
      uncommittedNumber.current = undefined;
      update(undefined, true);
      return;
    }
    uncommittedNumber.current = valid ? undefined : number;
    if (valid) update(number);
  };
  const choose = next => {
    const input = field.current;
    input.value = next;
    edit(input);
    if (input.validity.valid) clearFieldError?.(input.id);
  };
  useLayoutEffect(() => {
    const input = field.current;
    const number = input.valueAsNumber;
    if (validate(input) && uncommittedNumber.current === number) {
      uncommittedNumber.current = undefined;
      update(number);
    }
    if (input.validity.valid) clearFieldError?.(input.id);
  }, [minimum, maximum, exclusiveMinimum, exclusiveMaximum, step, firstScanRows, scanRow]);
  return <>
    {level && <input className="audio-level-control" type="range" aria-label={t('config-level-slider', { name })}
      min={minimum} max={maximum} step={step} value={value ?? minimum}
      onChange={event => choose(event.target.value)} />}
    <input {...inputProps} ref={field} type="number" min={minimum} max={maximum} step={step} defaultValue={value ?? ''}
      inputMode={schema.type === 'integer' ? 'numeric' : 'decimal'}
      onChange={event => edit(event.currentTarget)}
      onBlur={event => {
        const input = event.currentTarget;
        if (omitBlank && input.value === '' && input.validity.valid && value !== undefined) input.value = value;
      }} />
    {choices.length > 0 && <div>
      <label htmlFor={inputProps.id + '-presets'}>{t('config-tone-presets', { name })}</label>{' '}
      <select id={inputProps.id + '-presets'} value={choices.includes(value) ? value : ''}
        onChange={event => choose(event.target.value)}>
        <option value="" disabled>{t('config-choose')}</option>
        {choices.map(tone => <option key={tone} value={tone}>{valueText(tone, t)}</option>)}
      </select>
    </div>}
  </>;
}

const wireLabels = {
  string: 'config-wire-text', integer: 'config-wire-integer', number: 'config-wire-number',
  boolean: 'config-wire-boolean', null: 'config-wire-null',
};

function Scalar({ schema: declared, keyName, name, path, value, update, context, required, multiline }) {
  const id = useId();
  const { label, profile, root, t } = context;
  const variants = scalarVariants(root, declared);
  const currentType = value === null ? 'null'
    : typeof value === 'number' && variants.has('integer') ? 'integer' : typeof value;
  const type = variants.has(currentType) ? currentType : variants.keys().next().value;
  const schema = variants.get(type) ?? declared;
  const choices = schema.enum;
  const optionText = value => label({ profile, pointer: pointer(path), key: keyName, value })
    ?? valueText(value, t) ?? t('config-not-set');
  const triggers = keyName === 'at' && profile === 'event'
    ? (declared.anyOf ?? [declared]).map(node => schemaNode(root, node)) : [];
  const recurrence = triggers.find(node => node.type === 'string');
  const mailboxCallsign = profile === 'mailbox' && keyName === 'callsign' && schema.pattern === '^[A-Za-z0-9/-]{1,16}$';
  const startup = triggers.some(node => node.const === 'controller_start');
  const startupAllowed = startup && !context.endRequired;
  const calendarOnly = !startupAllowed && recurrence?.not?.const === 'controller_start';
  const occurrenceRequired = path.length !== 2 || path[0] !== 'end' || context.endRequired;
  const message = context.fieldMessages?.get(id);
  const omitBlank = !required && (context.creating || (profile === 'scan-lists' && keyName === 'priority'));
  const editText = next => update(omitBlank && next === '' ? undefined : next);
  const pttPort = context.firstTextRows && profile === 'fan' && path.at(-2) === 'ptt_nodes';
  const firstRow = context.firstTextRows?.get(value);
  const duplicate = firstRow !== undefined && firstRow < path.at(-1);
  const common = { id, required: !pttPort && (required || (!omitBlank && value !== undefined && schema.minLength > 0)),
    'data-config-label': context.firstTextRows ? name : undefined,
    'data-config-issue': duplicate ? t(pttPort ? 'config-duplicate-ptt-port' : 'config-duplicate-row') : undefined,
    ...fieldErrorAttributes(id, message, recurrence || mailboxCallsign ? id + '-help' : undefined) };
  let input;
  if (recurrence) {
    const expression = inputPattern(recurrence);
    const pattern = calendarOnly ? '(?!controller_start$)(?:' + (expression ?? '.*') + ')'
      : startupAllowed && expression ? '(?:controller_start|' + expression + ')' : expression;
    input = <input {...common} type="text" value={value ?? ''}
      required={occurrenceRequired && (required || (!context.unenteredCreateGroup && recurrence.minLength > 0))}
      minLength={recurrence.minLength} maxLength={recurrence.maxLength} pattern={pattern}
      onChange={event => editText(event.target.value)} />;
  } else if (choices) {
    const selected = choices.findIndex(choice => Object.is(choice, value));
    const unavailable = selected < 0 && value !== undefined && context.pinChoice;
    const placeholder = value === undefined || unavailable;
    input = <select {...common} required={common.required || unavailable}
      value={selected < 0 ? (placeholder ? '' : 'current') : selected}
      onChange={event => {
        const next = event.target.value;
        if (next === '' && omitBlank) update(undefined);
        else if (next !== 'current' && next !== '') update(choices[Number(next)]);
      }}>
      {selected === -1 && !placeholder && <option value="current">{optionText(value)}</option>}
      {(placeholder || omitBlank) && <option value="" disabled={!omitBlank}>{unavailable
        ? t('config-unavailable-pin-choice', { value: optionText(value) }) : t('config-choose')}</option>}
      {choices.map((choice, index) => <option key={index} value={index}>{optionText(choice)}</option>)}
    </select>;
  } else if (type === 'string' && schema.pattern === '^[0-7]{3}[NI]$') {
    const code = value?.slice(0, -1) ?? '';
    const unentered = value === undefined && !required;
    const polarity = value?.at(-1) === 'I' ? 'I' : 'N';
    input = <>
      <input {...common} type="text" inputMode="numeric" pattern="[0-7]{3}" value={code}
        required={!unentered && (!omitBlank || code !== '')}
        onChange={event => editText(event.target.value === '' && omitBlank ? '' : event.target.value + polarity)} />
      <div>
        <label htmlFor={id + '-presets'}>{t('config-tone-presets', { name })}</label>{' '}
        <select id={id + '-presets'} value={dcsCodePresets.includes(code) ? code : ''}
          onChange={event => {
            update(event.target.value + polarity);
            context.clearFieldError?.(id);
          }}>
          <option value="" disabled>{t('config-choose')}</option>
          {dcsCodePresets.map(preset => <option key={preset} value={preset}>{preset}</option>)}
        </select>
      </div>
      <select aria-label={t('config-dcs-polarity')} value={polarity} disabled={(omitBlank || unentered) && !code}
        onChange={event => update(code + event.target.value)}>
        <option value="N">{t('config-normal-polarity')}</option>
        <option value="I">{t('config-inverted-polarity')}</option>
      </select>
    </>;
  } else if (type === 'boolean') {
    input = <input className="hardware-switch" id={id} type="checkbox" checked={Boolean(value)} onChange={event => update(event.target.checked)} />;
  } else if (type === 'number' || type === 'integer') {
    const parent = path.at(-2);
    const tone = (parent === 'ctcss' && keyName === 'frequency_hz') ||
      (profile === 'memories' && keyName === 'frequency' && ['rx_ctcss', 'tx_ctcss'].includes(parent));
    const presets = tone ? root.$defs?.ctcssTone?.enum ?? ctcssTonePresets : undefined;
    input = <Numeric key={type} {...common} schema={schema} keyName={keyName} value={value} update={update} name={name} t={t}
      firstScanRows={context.firstScanRows} scanRow={path.at(-1)}
      presets={presets} omitBlank={omitBlank} required={required || (!omitBlank && value !== undefined)}
      clearFieldError={context.clearFieldError} />;
  } else if (type === 'string' || (type === undefined && typeof value === 'string')) {
    const props = { ...common, value: value ?? '', minLength: schema.minLength, maxLength: schema.maxLength,
      onChange: event => editText(event.target.value) };
    input = multiline || ['message', 'template'].includes(keyName) ? <textarea {...props} />
      : <input type="text" {...props} {...textPattern(schema, t)}
        inputMode={keyName === 'node_number' || schema.pattern?.startsWith('^[0-9]') ? 'numeric' : undefined} />;
  }
  if (!input && variants.size < 2) return null;
  return <div>
    {variants.size > 1 && <>
      <label htmlFor={id + '-type'}>{t('config-wire-type', { name })}</label>{' '}
      <select id={id + '-type'} value={type} onChange={event => {
        context.clearFieldError?.(id);
        update(fieldDefault(root, variants.get(event.target.value)));
      }}>
        {[...variants.keys()].map(choice => <option key={choice} value={choice}>
          {t(choice === 'null' && keyName === 'clip_led_pin' ? 'config-wire-disabled' : wireLabels[choice])}
        </option>)}
      </select>{' '}
    </>}
    {input && <>
      <label htmlFor={id}>{name}</label>{' '}{input}
      {recurrence && <p id={id + '-help'}>{t('config-hron-help')}
        {startup && <> {t('config-hron-startup-help')}</>}
        {calendarOnly && <> {t('config-hron-calendar-only-help')}</>}
      </p>}
      {mailboxCallsign && <p id={id + '-help'}>{t('config-mailbox-callsign-help')}</p>}
      {startup && <button type="button" disabled={!startupAllowed} onClick={() => update('controller_start')}>
        {optionText('controller_start')}
      </button>}
      <FieldError id={id} message={message} />
    </>}
  </div>;
}

function FrequencyRange({ schema, value, update, context, path, name }) {
  const [lower, upper] = schema.prefixItems;
  const [low, high] = Array.isArray(value) ? value : [];
  const bounds = [lower, { ...upper, minimum: Math.max(upper.minimum ?? 0, low ?? 0) }];
  const labels = ['config-frequency-lower', 'config-frequency-upper'];
  return <fieldset>
    <legend>{name}</legend>
    {bounds.map((bound, index) => <Scalar key={index} schema={bound} name={context.t(labels[index])}
      path={[...path, index]} value={index === 0 ? low : high} context={context} required
      update={next => update(index === 0 ? [next, high ?? null] : [low ?? null, next])} />)}
  </fieldset>;
}

function scanMemberList(context, key, schema) {
  return context.profile === 'scan-lists' && key === 'members' && schema.type === 'array' &&
    schema.minItems === 1 && schemaNode(context.root, schema.items).type === 'integer';
}

function ArrayRows({ schema, value, present, required, update, context, path, name, scanMembers }) {
  const id = useId();
  const next = useRef(value.length);
  const addControl = useRef(null);
  const focusAfterChange = useRef(null);
  const [identities, setIdentities] = useState(() => value.map((_, index) => index));
  useLayoutEffect(() => {
    const button = focusAfterChange.current;
    focusAfterChange.current = null;
    if (!button) return;
    const target = button.disabled ? button.parentElement?.querySelector('[data-row-move]:enabled') : button;
    target?.focus();
  }, [identities]);
  const { t, root } = context;
  const item = schema.items ?? {};
  const textRows = schemaNode(root, item).type === 'string';
  const firstRows = useMemo(() => {
    if (schema.uniqueItems !== true || (!scanMembers && !textRows)) return undefined;
    const rows = new Map();
    value.forEach((entry, index) => {
      if ((textRows ? typeof entry === 'string' : Number.isInteger(entry)) && !rows.has(entry)) rows.set(entry, index);
    });
    return rows;
  }, [scanMembers, textRows, schema.uniqueItems, value]);
  const rowContext = path.at(-1) === 'pin' ? { ...context, pinChoice: true }
    : firstRows ? { ...context, [textRows ? 'firstTextRows' : 'firstScanRows']: firstRows } : context;
  const editable = !context.readOnly;
  const minimum = schema.minItems ?? 0;
  const minimumError = (required || present) && value.length < minimum
    ? t('config-invalid-minimum-rows', { count: minimum }) : undefined;
  const message = context.fieldMessages?.get(id);
  const move = (from, to, button) => {
    if (button.ownerDocument.activeElement === button) focusAfterChange.current = button;
    const reordered = [...value];
    const keys = [...identities];
    [reordered[from], reordered[to]] = [reordered[to], reordered[from]];
    [keys[from], keys[to]] = [keys[to], keys[from]];
    setIdentities(keys);
    update(reordered);
  };
  return <fieldset>
    <legend>{name}</legend>
    <ol>
      {value.map((entry, index) => <li key={identities[index] ?? index}>
        <Field node={item} path={[...path, index]} name={t(scanMembers ? 'config-scan-memory-row' : 'config-row', { index: index + 1 })}
          value={entry} context={rowContext} required update={next => {
            const rows = [...value];
            rows[index] = next;
            update(rows);
          }} />
        {editable && <div>
          <button type="button" data-row-move disabled={index === 0} onClick={event => move(index, index - 1, event.currentTarget)}>
            {t('config-row-up', { index: index + 1 })}
          </button>{' '}
          <button type="button" data-row-move disabled={index + 1 === value.length} onClick={event => move(index, index + 1, event.currentTarget)}>
            {t('config-row-down', { index: index + 1 })}
          </button>{' '}
          <button type="button" disabled={required && value.length <= minimum} onClick={event => {
            const button = event.currentTarget;
            if (button.ownerDocument.activeElement === button) focusAfterChange.current = addControl.current;
            setIdentities(identities.filter((_, n) => n !== index));
            const rows = value.filter((_, n) => n !== index);
            update(!required && minimum > 0 && rows.length === 0 ? undefined : rows);
          }}>{t('config-row-remove', { index: index + 1 })}</button>
        </div>}
      </li>)}
    </ol>
    {editable && <button ref={addControl} id={id} type="button" disabled={value.length >= (schema.maxItems ?? Infinity)}
      {...fieldErrorAttributes(id, message)} data-config-label={name} data-config-issue={minimumError}
      onClick={() => {
        setIdentities([...identities, next.current++]);
        update([...value, scanMembers ? null : fieldDefault(root, item)]);
      }}>{t('config-row-add', { name })}</button>}
    <FieldError id={id} message={message} />
  </fieldset>;
}

function DynamicRow({ schema, entries, context, update, path, keyInput }) {
  const id = useId();
  const [key, setKey] = useState('');
  const { t, root } = context;
  const keySchema = schemaNode(root, schema.propertyNames);
  const descriptor = Object.entries(schema.patternProperties ?? {}).find(([pattern]) => new RegExp(pattern).test(key))?.[1]
    ?? schema.additionalProperties;
  const reserved = keySchema.not?.enum?.includes(key);
  const message = reserved ? t('config-map-key-reserved') : undefined;
  const valid = key.length && !reserved && !entries.includes(key) && isObject(descriptor) &&
    (!keySchema.pattern || new RegExp(keySchema.pattern).test(key)) &&
    key.length >= (keySchema.minLength ?? 0) && key.length <= (keySchema.maxLength ?? Infinity);
  return <div>
    <label htmlFor={id}>{t('config-map-key')}</label>{' '}
    <input ref={keyInput} id={id} value={key} {...fieldErrorAttributes(id, message)}
      onChange={event => setKey(event.target.value)} />
    <FieldError id={id} message={message} />
    <button type="button" disabled={!valid} onClick={event => {
      const button = event.currentTarget;
      if (button.ownerDocument.activeElement === button) keyInput.current?.focus();
      const defaults = fieldDefault(root, descriptor);
      const members = schemaNode(root, schemaNode(root, descriptor).properties?.members);
      update([...path, key], scanMemberList(context, 'members', members) ? { ...defaults, members: [null] } : defaults);
      setKey('');
    }}>{t('config-map-add')}</button>
  </div>;
}

function ObjectFields({ schema, value, effective, context, path, update, skipAction }) {
  const { root, label, profile, t } = context;
  const active = activeObjectSchema(root, schema, value, effective);
  const keyInput = useRef(null);
  const [memberVersions, setMemberVersions] = useState(null);
  const scanListMap = profile === 'scan-lists' && path.length === 1 && path[0] === 'configuration';
  const commandMap = profile === 'command' && path.length === 2 && path[0] === 'configuration' && path[1] === 'mappings';
  const removableMap = scanListMap || commandMap;
  const draftKeys = Object.keys(value ?? {});
  const entries = context.direct && removableMap
    ? draftKeys : [...new Set([...draftKeys, ...Object.keys(effective ?? {})])];
  const fields = [...objectProperties(active, entries)];
  const chain = processingStages(active, context, path);
  if (profile === 'event' && path.length === 0) {
    const start = fields.findIndex(([key]) => key === 'start');
    const end = fields.findIndex(([key]) => key === 'end');
    if (end >= 0 && start > end) fields.splice(end, 0, fields.splice(start, 1)[0]);
  }
  const canEditNamed = !context.readOnly && (isObject(schema.additionalProperties) || schema.patternProperties);
  const requireEndBoundary = profile === 'event' && path.length === 1 && path[0] === 'end' && context.endRequired;
  const requireCalibrationPoint = context.requireCalibrationPoints && path.at(-2) === 'calibration';
  let fieldContext = context;
  let hideEnd = false;
  if (profile === 'sensor' && path.at(-1) === 'calibration') {
    const mode = fieldsAt(value, ['mode']) ?? fieldsAt(effective, ['mode']);
    fieldContext = { ...context, requireCalibrationPoints: mode === 'two_point' };
  }
  if (profile === 'event' && path.length === 0) {
    // Direct edits already project the inherited or absent end after a local removal.
    const eventValue = path => fieldsAt(value, path) ?? (context.direct ? undefined : fieldsAt(effective, path));
    const group = eventValue(['replace_permanent']);
    const endRequired = eventValue(['end']) !== undefined || eventValue(['restart_recovery']) === true
      || (typeof group === 'string' && group.length > 0);
    fieldContext = { ...context, endRequired };
    hideEnd = eventValue(['start', 'at']) === 'controller_start';
  }
  return <>
    {fields.map(([key, node]) => {
      if (chain) {
        if (key === 'stage_order') return <AudioChain key={key} layout={chain} schema={active} path={path}
          value={value} effective={effective} context={context} renderSettings={(stage, edit) =>
            <ObjectFields schema={schemaNode(root, active.properties[stage])} path={[...path, stage]}
              value={value?.[stage]} effective={effective?.[stage]} context={{ ...context, update: edit }} update={edit} />} />;
        if (chain.movable.includes(key) || chain.before.includes(key) || chain.after.includes(key)) return null;
      }
      if ((skipAction && key === 'action') || (hideEnd && key === 'end')) return null;
      const tokens = [...path, key];
      if (context.showSetting?.(tokens) === false) return null;
      const dynamic = !Object.hasOwn(active.properties ?? {}, key);
      let name = dynamic ? publicSettingText(key, t('config-controller-reference'))
        : label({ profile, pointer: pointer(tokens), key });
      if (key === 'enabled' && schemaNode(root, node).type === 'boolean') {
        const subject = path.at(-1) === 'configuration' ? profile : path.at(-1);
        const title = label({ profile, pointer: pointer(path), key: subject });
        if (subject === 'agc') name = t('config-agc-enabled');
        else if (['metadata', 'port', 'ports'].includes(subject) && context.base?.includes('/ports/')) name = t('config-port-enabled');
        else if (title && title !== name) name = t('config-enabled-subject', { name: title });
      }
      if (['scan_fast_ms', 'scan_medium_ms', 'scan_slow_ms'].includes(key)) {
        name = t('config-scan-' + key.split('_')[1]);
      }
      if (!name || schemaNode(root, node).writeOnly) return null;
      const inherited = fieldsAt(effective, [key]);
      const current = fieldsAt(value, [key]);
      const required = (requireCalibrationPoint && (key === 'low' || key === 'high')) ||
        (requireEndBoundary && (key === 'at' || key === 'macro')) ||
        (!context.unenteredCreateGroup && ((schema.required ?? []).includes(key)
          || (inherited === undefined && active.required?.includes(key))));
      const local = context.direct ? fieldsAt(context.authored, tokens) : current;
      const removeControl = removableMap && canEditNamed && dynamic && !required && local !== undefined
        ? <button type="button" onClick={event => {
          if (event.currentTarget.ownerDocument.activeElement === event.currentTarget) keyInput.current?.focus();
          setMemberVersions(versions => new Map(versions).set(key, (versions?.get(key) ?? 0) + 1));
          update(tokens, undefined, commandMap ? 'controller-default' : true);
        }}>{t(commandMap ? 'config-map-remove-definition' : 'config-map-remove', { name })}</button> : null;
      const fieldKey = removableMap ? JSON.stringify([key, memberVersions?.get(key)]) : key;
      return <Field key={fieldKey} node={node} path={tokens} name={name} value={current}
        effective={inherited} context={fieldContext} required={required} removeControl={removeControl}
        update={(next, remove) => update(tokens, next, remove)} />;
    })}
    {canEditNamed &&
      <DynamicRow schema={schema} entries={entries} context={context} update={update} path={path} keyInput={keyInput} />}
    {!fields.length && context.readOnly && <p>{t('config-no-fields')}</p>}
  </>;
}

function CommandChoice({ options, value, update, path, name, context, required }) {
  const id = useId();
  const { t, label, profile, root } = context;
  const message = context.fieldMessages?.get(id);
  const action = value?.action;
  const omitBlank = context.creating && !required;
  const variants = options.get(action) ?? [];
  const exact = variant => Object.entries(variant.properties).every(([key, v]) => {
    const node = schemaNode(root, v);
    return value?.[key] === undefined || (node.const === undefined || value[key] === node.const)
      && (!node.enum || node.enum.includes(value[key]));
  });
  const [variantIndex, setVariantIndex] = useState(null);
  const selected = variantIndex ?? Math.max(0, variants.findIndex(exact));
  const variant = variants[selected];
  const actionName = value => label({ profile, pointer: pointer([...path, 'action']), key: 'action', value }) ?? value;
  const create = descriptor => {
    const body = { ...fieldDefault(root, descriptor), action: descriptor.properties.action.const };
    for (const [key, node] of Object.entries(descriptor.properties)) {
      const constraint = schemaNode(root, node);
      if (constraint.const !== undefined) body[key] = constraint.const;
      else if (descriptor['x-action-schema'] && (key === 'command' || key === 'protected') && value?.[key] !== undefined) {
        body[key] = value[key];
      } else if (profile === 'operation' && constraint.default !== undefined) body[key] = structuredClone(constraint.default);
    }
    return body;
  };
  return <fieldset>
    <legend>{name}</legend>
    <label htmlFor={id}>{t('config-action')}</label>{' '}
    <select id={id} {...fieldErrorAttributes(id, message)} required={!omitBlank} value={options.has(action) ? action : ''} onChange={event => {
      setVariantIndex(null);
      const next = event.target.value;
      update(next ? create(options.get(next)[0]) : undefined);
    }}>
      <option value="" disabled={!omitBlank}>{t('config-choose')}</option>
      {[...options.keys()].map(option => <option key={option} value={option}>{actionName(option)}</option>)}
    </select>
    <FieldError id={id} message={message} />
    {variants.length > 1 && <div>
      <label htmlFor={id + '-variant'}>{t('config-action-variant')}</label>{' '}
      <select id={id + '-variant'} value={selected} onChange={event => {
        const index = Number(event.target.value);
        setVariantIndex(index);
        update(create(variants[index]));
      }}>
        {variants.map((row, index) => {
          const variant = Object.entries(row.properties).flatMap(([key, descriptor]) => {
            if (key === 'action') return [];
            const node = schemaNode(root, descriptor);
            const token = node.const ?? (node.enum?.length === 1 ? node.enum[0] : undefined);
            return token === undefined ? [] : [label({ profile, pointer: pointer([...path, key]), key, value: token }) ?? token];
          }).join(' / ');
          return <option key={index} value={index}>{variant || t('config-row', { index: index + 1 })}</option>;
        })}
      </select>
    </div>}
    {variant && <ObjectFields schema={variant} value={value} context={{ ...context, editableAll: true }}
      path={path} skipAction update={(tokens, next) => context.update(tokens, next)} />}
  </fieldset>;
}

function fieldOrigin({ sources, api, base, t }, path) {
  const exact = pointer(path);
  const config = path[0] === 'configuration' ? pointer(path.slice(1)) : exact;
  const source = fieldsAt(sources, [exact]) ?? fieldsAt(sources, [config]);
  if (source?.kind === 'derived') return t('config-derived');
  if (source?.kind === 'resource') {
    try {
      return api.resolve(source.href, { base }) === base ? undefined : t('config-inherited-resource');
    } catch {
      return undefined;
    }
  }
}

function InactiveField({ name, context, update }) {
  const id = useId();
  const { t } = context;
  const message = context.fieldMessages?.get(id);
  return <div>
    <label htmlFor={id}>{name}</label>{' '}
    <select id={id} required value="" {...fieldErrorAttributes(id, message)} onChange={() => update(undefined)}>
      <option value="" disabled>{t(context.editableAll ? 'config-action-field-inactive' : 'config-field-inactive', { name })}</option>
      <option value="remove">{t('config-remove')}</option>
    </select>
    <FieldError id={id} message={message} />
  </div>;
}

function PinAddress({ variants, name, path, value, update, context, required }) {
  const id = useId();
  const { label, profile, t } = context;
  const address = isObject(value) ? value : {};
  const omitBlank = context.creating && !required;
  const selected = variants.find(branch => branch.properties.domain.const === address.domain);
  const message = context.fieldMessages?.get(id);
  const domainLabel = value => label({ profile, pointer: pointer([...path, 'domain']), key: 'domain', value });
  return <fieldset>
    <legend>{name}</legend>
    <label htmlFor={id}>{domainLabel() ?? name}</label>{' '}
    <select id={id} required={!omitBlank} value={selected ? address.domain : ''} {...fieldErrorAttributes(id, message)}
      onChange={event => {
        const domain = event.currentTarget.value;
        update(domain ? { ...address, domain } : undefined);
      }}>
      <option value="" disabled={!omitBlank}>{t('config-choose')}</option>
      {variants.map(({ properties }) => {
        const domain = properties.domain.const;
        return <option key={domain} value={domain}>{domainLabel(domain) ?? domain}</option>;
      })}
    </select>
    <FieldError id={id} message={message} />
    {selected && <Field key={address.domain} path={[...path, 'pin']} name={name} node={selected.properties.pin}
      value={address.pin} required={selected.required?.includes('pin')} context={context}
      update={pin => update({ ...address, pin })} />}
  </fieldset>;
}

function EventReference({ value, update, name, warning, context, required }) {
  const id = useId();
  const { t, eventReferences } = context;
  const [creating, setCreating] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState(false);
  const source = useRef(null);
  useEffect(() => () => source.current?.abort(), []);
  const kind = warning ? 'messages' : 'macros';
  const choices = warning ? eventReferences.messages : eventReferences.macros;
  const message = warning ? eventReferences.currentMessage(value) : undefined;
  const selected = message ?? (!warning && choices.some(row => row.key === value) ? value : '');
  const chooseMessage = async item => {
    const controller = new AbortController();
    source.current = controller;
    setBusy(true);
    setFailure(false);
    try {
      const key = await eventReferences.configureWarning(item, controller.signal);
      if (!controller.signal.aborted) update(key);
    } catch {
      if (!controller.signal.aborted) setFailure(true);
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  };
  return <div>
    <label htmlFor={id}>{warning ? t('config-warning-message') : name}</label>
    <select id={id} required={required} disabled={busy}
      value={selected ? 'item:' + selected : value ? 'current' : ''}
      {...fieldErrorAttributes(id, context.fieldMessages?.get(id))}
      onChange={event => {
        const selectedItem = event.target.value;
        if (selectedItem === 'current') return;
        const key = selectedItem.slice(5);
        if (warning) {
          const item = choices.find(row => row.key === key);
          if (item) void chooseMessage(item);
        } else {
          update(key || undefined);
          context.clearFieldError?.(id);
        }
      }}>
      <option value="">{t('config-choose')}</option>
      {value && !selected && <option value="current">{t('config-existing-macro', { name: value })}</option>}
      {choices.map(item => <option key={item.key} value={'item:' + item.key}>{item.title}</option>)}
    </select>
    <FieldError id={id} message={context.fieldMessages?.get(id)} />
    {failure && <p role="alert">{t('config-event-reference-failed')}</p>}
    {eventReferences.canCreate(kind) && <button type="button" disabled={busy} onClick={() => setCreating(true)}>
      {t(warning ? 'config-task-add-message' : 'config-task-add-macro')}
    </button>}
    {creating && eventReferences.create(kind, () => setCreating(false), item => {
      if (warning) void chooseMessage(item);
      else update(item.key);
    }, () => setFailure(true))}
  </div>;
}

function EventEnd({ name, children, remove, t }) {
  const [version, setVersion] = useState(0);
  return <fieldset tabIndex={-1}>
    <legend>{name}</legend>
    <Fragment key={version}>{children}</Fragment>
    {remove && <button type="button" onClick={event => {
      event.currentTarget.parentElement.focus();
      // Rebuild the inputs so an unfinished numeric edit cannot survive removing its boundary.
      setVersion(current => current + 1);
      remove();
    }}>{t('config-event-remove-end')}</button>}
  </fieldset>;
}

function Field({ node, path, name, value, effective, context, required, update, removeControl }) {
  const { t, root } = context;
  if (value === pendingSettingDefault) return <div><strong>{name}</strong><p>{t('config-default-pending')}</p></div>;
  const authored = context.direct ? fieldsAt(context.authored, path) : value;
  if (node === false) return authored === undefined || context.readOnly ? null
    : <InactiveField name={name} context={context} update={update} />;
  const schema = schemaNode(root, node);
  if (schema.readOnly || schema.writeOnly) return null;
  if (schema.const !== undefined) {
    return value !== undefined && <p>{name}{' · '}{valueText(value, t)}</p>;
  }
  const commandOptions = actionVariants(root, node);
  const children = schema.type === 'object' || schema.properties;
  if (children && !commandOptions.size) {
    const childContext = context.creating && !required && value === undefined
      ? { ...context, unenteredCreateGroup: true } : context;
    const fields = <ObjectFields schema={schema} value={value} effective={effective} context={childContext}
      path={path} update={context.update} />;
    if (context.direct && context.profile === 'event' && path.length === 1 && path[0] === 'end') {
      const remove = !context.readOnly && !required && isObject(authored) ? () => update(undefined, true) : undefined;
      return <EventEnd name={name} remove={remove} t={t}>{fields}</EventEnd>;
    }
    return <fieldset>
      <legend>{name}</legend>
      {fields}
      {removeControl}
    </fieldset>;
  }
  const scanMembers = scanMemberList(context, path.at(-1), schema);
  const origin = effective !== undefined && fieldOrigin(context, path);
  const provenance = origin && <p>{origin}</p>;
  if (context.readOnly) {
    const shown = effective === undefined ? value : effective;
    const reading = shown === null && path.at(-1) === 'clip_led_pin'
      ? t('config-wire-disabled') : valueText(shown, t) ?? t('config-not-set');
    return <div><strong>{name}</strong><p>{reading}</p>{provenance}</div>;
  }
  const pinDomains = path.at(-1) === 'pin' ? (schema.oneOf ?? []).map(branch => schemaNode(root, branch)) : [];
  let editor;
  if (context.profile === 'event' && path.at(-1) === 'macro' && context.eventReferences) {
    editor = <EventReference value={value} update={update} name={name} warning={path.includes('warnings')}
      context={context} required={required} />;
  } else if (context.profile === 'limits' && schema.items === false && schema.prefixItems?.length === 2) {
    editor = <FrequencyRange schema={schema} value={value} update={update} context={context} path={path} name={name} />;
  } else if (schema.type === 'array') editor = <ArrayRows schema={schema} value={Array.isArray(value) ? value : []}
    present={Array.isArray(value)} required={required} update={update} context={context}
    path={path} name={name} scanMembers={scanMembers} />;
  else if (commandOptions.size) editor = <CommandChoice options={commandOptions}
    value={value} update={update} path={path} name={name} context={context} required={required} />;
  else if (pinDomains.length && pinDomains.every(branch => branch.type === 'object' &&
      typeof branch.properties?.domain?.const === 'string' && branch.properties.pin)) {
    editor = <PinAddress variants={pinDomains} name={name} path={path} value={value}
      update={update} context={context} required={required} />;
  }
  else editor = <Scalar schema={schema} keyName={String(path.at(-1))} name={name} path={path}
    value={value} update={update} context={context} required={required}
    multiline={['#/$defs/messageTemplate', '#/$defs/fluentPattern'].includes(node?.$ref)} />;
  return <div>
    {editor}{provenance}{removeControl}
  </div>;
}

/** Render known fields through their advertised schema and Fluent vocabulary. */
export function ProfileFields({ schema, draft, effective, sources, profile, t, label, api, base, update, readOnly, editableAll, fieldMessages, clearFieldError, direct, authored, showSetting, creating, eventReferences }) {
  const context = { root: schema, update, t, label, profile, sources, api, base, readOnly, editableAll, fieldMessages, clearFieldError, direct, authored, showSetting, creating, eventReferences };
  if (!schema) return null;
  return <ObjectFields schema={schemaNode(schema, schema)} value={draft} effective={effective}
    context={context} path={[]} update={update} />;
}
