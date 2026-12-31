import { Fragment, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ctcssTonePresets } from '../generated/mapping.js';
import { activeObjectSchema, objectProperties, actionVariants, fieldDefault, fieldsAt, isObject, pendingSettingDefault, pointer, scalarVariants, schemaNode } from './authoring.js';

import { DtmfCommands } from './dtmf-commands.jsx';
import { ScheduleBuilder } from './schedule-builder.jsx';
import { MessageLocale, messageProfiles, MessageSoundFile, MessageTemplateInput } from './message-parts.jsx';
import { SpeechVoiceSetting } from './speech-voices.jsx';
import { StaticNodes } from './static-nodes.jsx';
import { MemoryTable } from './memories.jsx';
import { rigModes } from '../rig-control/capabilities.js';
import { ScanLists } from './scan-lists.jsx';
import { AudioChain, processingStages } from './audio-chain.jsx';
import { CodecOrder } from './codec-order.jsx';
import { EquipmentSourceFields, PortAccessChoices } from './equipment.jsx';
import { publicSettingPreview, publicSettingText, rigModelLabel } from './presentation.js';
import { dcsCodePresets } from './tone-presets.js';
import { CourtesyToneControls } from './courtesy-tone-controls.jsx';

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

const cornerStepFloor = hertz => hertz > 0 && hertz < 1 ? hertz : 1;

function Numeric({ schema, keyName, value, update, name, presets, t, clearFieldError, firstScanRows, scanRow, omitBlank, syncValue, ...inputProps }) {
  const field = useRef(null);
  const uncommittedNumber = useRef(undefined);
  const { exclusiveMinimum, exclusiveMaximum } = schema;
  const step = schema.multipleOf ?? (schema.type === 'integer' ? 1 : 'any');
  const positiveCorner = keyName === 'corner_hz' && exclusiveMinimum === 0 && step === 'any';
  const minimum = positiveCorner ? cornerStepFloor(value)
    : exclusiveMinimum != null && step !== 'any'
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
    // Keep the spinner above zero while allowing manually entered sub-Hz values.
    if (positiveCorner && Number.isFinite(number) && number > 0) input.min = String(cornerStepFloor(number));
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
  useLayoutEffect(() => {
    if (syncValue && field.current.valueAsNumber !== value) field.current.value = value ?? '';
  }, [syncValue, value]);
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
  const isRigMode = profile === 'memories' && keyName === 'mode' || profile === 'limits' && path.at(-2) === 'modes';
  const portLanguage = pointer(path) === '/configuration/language';
  const installed = context.entry?.body?._embedded?.['rpt:message-locales']?.locales;
  const languageOptions = Array.isArray(installed)
    ? [...new Set(installed.filter(locale => typeof locale === 'string' && locale && (!schema.enum || schema.enum.includes(locale))))]
    : schema.enum ?? [];
  const choices = portLanguage ? languageOptions
    : isRigMode ? rigModes(context.rigModel, schema.enum) : schema.enum;
  const languageNames = portLanguage ? new Intl.DisplayNames(undefined, { type: 'language', languageDisplay: 'standard' }) : null;
  const languageName = tag => {
    try { return languageNames.of(tag); } catch { return tag; }
  };
  const ctcssSource = profile === 'rx-signaling' && pointer(path) === '/configuration/ctcss/source';
  const usbCtcss = ctcssSource && value === 'radio_interface_gpio';
  const optionText = value => ctcssSource && value === 'radio_interface_gpio' ? t('config-ctcss-usb-source')
    : portLanguage ? languageName(value) : label({ profile, pointer: pointer(path), key: keyName, value }) ?? valueText(value, t);
  const portId = context.portSetup && pointer(path) === '/key';
  const mailboxCallsign = profile === 'mailbox' && keyName === 'callsign' && schema.pattern === '^[A-Za-z0-9/-]{1,16}$';
  const settleGrace = keyName === 'settle_grace_ms';
  const message = context.fieldMessages?.get(id);
  const courtesyLevel = profile === 'courtesy' && pointer(path) === '/configuration/level_db';
  const omitBlank = !required && (courtesyLevel || context.creating || (profile === 'scan-lists' && keyName === 'priority')
    || (context.messageProfile && keyName === 'dtmf_id'));
  const editText = next => update(omitBlank && next === '' ? undefined : next);
  const pttPort = context.firstTextRows && profile === 'fan' && path.at(-2) === 'ptt_nodes';
  const firstRow = context.firstTextRows?.get(value);
  const duplicate = firstRow !== undefined && firstRow < path.at(-1);
  const common = { id, required: !pttPort && (required || (!omitBlank && value !== undefined && schema.minLength > 0)),
    'data-config-label': context.firstTextRows ? name : undefined,
    'data-config-issue': duplicate ? t(pttPort ? 'config-duplicate-ptt-port' : 'config-duplicate-row') : undefined,
    ...fieldErrorAttributes(id, message, mailboxCallsign || portId || usbCtcss || settleGrace ? id + '-help' : undefined) };
  let input;
  if (choices) {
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
        ? t('config-unavailable-pin-choice', { value: optionText(value) })
        : t(portLanguage && omitBlank ? 'config-port-language-inherit' : 'config-choose')}</option>}
      {choices.map((choice, index) => <option key={index} value={index}>{optionText(choice)}</option>)}
    </select>;
  } else if (type === 'string' && schema.pattern === '^[0-7]{3}[NI]$') {
    const code = value?.slice(0, -1) ?? '';
    const unentered = value === undefined && !required;
    const polarity = value?.at(-1) === 'I' ? 'I' : 'N';
    input = <>
      <input {...common} type="text" inputMode="numeric" pattern="[0-7]{3}" value={code}
        required={!unentered} onChange={event => update(event.target.value + polarity)} />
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
      <select aria-label={t('config-dcs-polarity')} value={polarity} disabled={unentered}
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
      syncValue={courtesyLevel || context.setupAccount && profile === 'phone-patch' && parent === 'provider' && keyName === 'port'}
      clearFieldError={context.clearFieldError} />;
  } else if (type === 'string' || (type === undefined && typeof value === 'string')) {
    const props = { ...common, value: value ?? '', minLength: schema.minLength, maxLength: schema.maxLength,
      lang: context.messageLocale, onChange: event => editText(event.target.value) };
    input = context.messageProfile && multiline
      ? <MessageTemplateInput input={props} update={editText} t={t} allowDeadline={profile === 'message'}
          customVariables={context.customVariables} />
      : multiline || ['message', 'template'].includes(keyName) ? <textarea {...props} />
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
      {mailboxCallsign && <p id={id + '-help'}>{t('config-mailbox-callsign-help')}</p>}
      {portId && <p id={id + '-help'}>{t('config-port-id-help')}</p>}
      {usbCtcss && <p id={id + '-help'}>{t('config-ctcss-usb-help')}</p>}
      {settleGrace && <p id={id + '-help'}>{t('config-settle-grace-help')}</p>}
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
  const item = schema.items;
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
  const addLabel = context.automation && path.at(-1) === 'actions' ? 'config-macro-add-action'
    : context.automation && path.at(-1) === 'warnings' ? 'config-event-add-warning' : 'config-row-add';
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
      }}>{t(addLabel, { name })}</button>}
    <FieldError id={id} message={message} />
  </fieldset>;
}

const automationMapLabels = {
  locales: ['config-locale-label', 'config-locale-add'],
};

function DynamicRow({ schema, entries, context, update, path, keyInput }) {
  const id = useId();
  const [key, setKey] = useState('');
  const { t, root } = context;
  const customVariable = context.messageProfile && path.at(-1) === 'bindings';
  const [keyLabel, addLabel] = customVariable ? ['config-variable-label', 'config-variable-add']
    : (context.automation && automationMapLabels[path.at(-1)]) || ['config-map-key', 'config-map-add'];
  const keySchema = schemaNode(root, schema.propertyNames);
  const descriptor = Object.entries(schema.patternProperties ?? {}).find(([pattern]) => new RegExp(pattern).test(key))?.[1]
    ?? schema.additionalProperties;
  const reserved = keySchema.not?.enum?.includes(key);
  const message = reserved ? t('config-map-key-reserved') : undefined;
  const valid = key.length && !reserved && !entries.includes(key) && isObject(descriptor) &&
    (!keySchema.pattern || new RegExp(keySchema.pattern).test(key)) &&
    key.length >= (keySchema.minLength ?? 0) && key.length <= (keySchema.maxLength ?? Infinity);
  return <div>
    <label htmlFor={id}>{t(keyLabel)}</label>{' '}
    <input ref={keyInput} id={id} value={key} {...fieldErrorAttributes(id, message)}
      onChange={event => setKey(event.target.value)} />
    <FieldError id={id} message={message} />
    <button type="button" disabled={!valid} onClick={event => {
      const button = event.currentTarget;
      if (button.ownerDocument.activeElement === button) keyInput.current?.focus();
      update([...path, key], fieldDefault(root, descriptor));
      setKey('');
    }}>{t(addLabel)}</button>
  </div>;
}

const equipmentBindingName = '[^\\s\\[\\]:]{1,63}';
const equipmentBindingSource = new RegExp('^(?:sensor|input):' + equipmentBindingName + '$', 'u');

function MessageBindingSource({ schema, context, path, value, update }) {
  const id = useId();
  const { root, t, fieldMessages, clearFieldError } = context;
  const branches = (schema.oneOf ?? [schema]).map(branch => schemaNode(root, branch));
  const approved = branches.flatMap(branch => branch.enum ?? []);
  const equipment = branches.some(branch => branch.pattern);
  const raw = typeof value === 'string' ? value : '';
  const exact = equipment && /^(sensor|input):/.test(raw);
  const separator = raw.indexOf(':');
  const kind = exact ? raw.slice(0, separator) : undefined;
  const equipmentName = exact ? raw.slice(separator + 1) : '';
  const source = exact ? kind + ':' : approved.includes(raw) ? raw : '';
  const name = t('config-message-variable-source', { name: path.at(-1) });
  const message = fieldMessages?.get(id);
  const nameId = id + '-name';
  const exactName = t(kind === 'sensor' ? 'config-message-variable-sensor-name' : 'config-message-variable-input-name');
  const nameError = fieldMessages?.get(nameId);
  const optionLabel = value => {
    const suffix = value.replace(/^event\.peer\./, 'peer.').replace(/[._]/g, '-');
    const key = 'config-message-var-' + suffix;
    const label = t(key);
    return label === key ? value : label;
  };
  return <div>
    <label htmlFor={id}>{name}</label>{' '}
    <select id={id} required value={source} data-config-label={name} {...fieldErrorAttributes(id, message)}
      onChange={event => {
        update(event.target.value);
        clearFieldError?.(id);
        clearFieldError?.(nameId);
      }}>
      <option value="" disabled>{t('config-choose')}</option>
      {approved.map(value => <option key={value} value={value}>{optionLabel(value)}</option>)}
      {equipment && <>
        <option value="sensor:">{t('config-message-variable-sensor')}</option>
        <option value="input:">{t('config-message-variable-input')}</option>
      </>}
    </select>
    <FieldError id={id} message={message} />
    {exact && <div>
      <label htmlFor={nameId}>{exactName}</label>{' '}
      <input id={nameId} required pattern={equipmentBindingName} value={equipmentName}
        data-config-label={exactName} {...fieldErrorAttributes(nameId, nameError)}
        onChange={event => {
          update(source + event.target.value);
          clearFieldError?.(nameId, event.target);
        }} />
      <FieldError id={nameId} message={nameError} />
    </div>}
  </div>;
}

const interfaceAudioGroups = [
  ['inputs', ['input_device_channels', 'input_gain_db']],
  ['outputs', ['output_device_channels', 'output_a_gain_db', 'output_b_gain_db']],
];

function ObjectFields({ schema, value, effective, context, path, update, skipAction }) {
  const { root, label, profile, t } = context;
  const active = activeObjectSchema(root, schema, value, effective);
  const keyInput = useRef(null);
  if (profile === 'scan-lists' && path.length === 1 && path[0] === 'configuration') {
    return <ScanLists schema={active} {...{ value, effective, path, context }}
      renderFields={(schema, path, value, effective, editor) => <ObjectFields
        {...{ schema, path, value, effective }} context={{ ...context, ...editor }} update={editor.update} />} />;
  }
  const commandSettings = profile === 'command' && path.length === 1 && path[0] === 'configuration';
  const entries = [...new Set([...Object.keys(value ?? {}), ...Object.keys(effective ?? {})])];
  const fields = [...objectProperties(active, entries)];
  const chain = processingStages(active, context, path, value);
  const isInterface = profile === 'interface' && path[0] === 'configuration';
  const interfaceAudio = isInterface && path.length === 2 && path[1] === 'audio';
  if (isInterface && path.length === 1) {
    const audio = fields.findIndex(([key]) => key === 'audio');
    if (audio >= 0) fields.push(fields.splice(audio, 1)[0]);
  }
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
      || (typeof group === 'string' || Array.isArray(group)) && group.length > 0;
    fieldContext = { ...context, endRequired };
    hideEnd = !endRequired && eventValue(['start', 'at']) === 'controller_start';
  }
  const chainRows = chain && <AudioChain layout={chain} path={path} value={value} effective={effective}
    context={context} renderSettings={(stage, name, edit, inlineProperties) => {
      const descriptor = schemaNode(root, stage.node);
      const tokens = [...path, ...stage.tokens];
      const resolved = fieldsAt(effective, stage.tokens);
      const current = fieldsAt(value, stage.tokens) ?? resolved;
      const editing = { ...context, update: edit };
      if (descriptor.type === 'object' || descriptor.properties) {
        const schema = { ...descriptor, properties: inlineProperties ?? descriptor.properties };
        const defaults = Object.fromEntries([...objectProperties(schema, [])]
          .map(([key, node]) => [key, schemaNode(root, node).default]));
        return <ObjectFields schema={schema} path={tokens} value={{ ...defaults, ...resolved, ...current }}
          effective={resolved} context={editing} update={edit} />;
      }
      return <Field node={stage.node} name={name} path={tokens} value={current ?? descriptor.default}
        effective={resolved} context={editing} update={(next, remove) => edit(tokens, next, remove)} />;
    }} />;
  const render = ([key, node]) => {
      if (chain?.handled.has(key)) return null;
    if ((skipAction && key === 'action') || (hideEnd && key === 'end')) return null;
    const tokens = [...path, key];
    if (context.showSetting?.(tokens) === false) return null;
    const dynamic = !Object.hasOwn(active.properties ?? {}, key);
    let name = dynamic ? publicSettingText(key, t('config-controller-reference'))
      : label({ profile, pointer: pointer(tokens), key });
    const messageEnabled = context.messageProfile && path.length === 1 && path[0] === 'configuration' && key === 'enabled';
    if (messageEnabled) {
      name = t('config-message-enabled');
    } else if (context.messageProfile && path.length === 1 && path[0] === 'configuration' && key === 'bindings') {
      name = t('config-message-custom-variables');
    } else if (context.telemetryAction && key === 'kind') {
      name = t('config-telemetry-message-type');
    } else if (context.telemetryAction && key === 'name') {
      name = t('config-telemetry-message');
    } else if (key === 'enabled' && schemaNode(root, node).type === 'boolean' && name === label({ key })) {
      const subject = path.at(-1) === 'configuration' ? profile : path.at(-1);
      const title = label({ profile, pointer: pointer(path), key: subject });
      if (subject === 'agc') name = t('config-agc-enabled');
      else if (['metadata', 'port', 'ports'].includes(subject) && context.base?.includes('/ports/')) name = t('config-port-enabled');
      else if (title && title !== name) name = t('config-enabled-subject', { name: title });
    }
    if (['scan_fast_ms', 'scan_medium_ms', 'scan_slow_ms'].includes(key)) {
      name = t('config-scan-' + key.split('_')[1]);
    }
    if (profile === 'telemetry-settings' && path[1] === 'speech') {
      if (key === 'level_db') name = t('config-speech-level');
      if (key === 'speed') name = t('config-speech-speed');
    }
    if (!name || schemaNode(root, node).writeOnly) return null;
    const rxCtcss = profile === 'rx-signaling' && pointer(path) === '/configuration/ctcss';
    if (rxCtcss && key === 'pin' && value?.source === 'radio_interface_gpio') name = t('config-ctcss-pin-override');
    const inherited = fieldsAt(effective, [key]);
    const local = fieldsAt(value, [key]);
    const current = messageEnabled ? local ?? inherited ?? schemaNode(root, node).default : local;
    const required = (requireCalibrationPoint && (key === 'low' || key === 'high')) ||
      (requireEndBoundary && (key === 'at' || key === 'macro')) ||
      (!context.unenteredCreateGroup && ((schema.required ?? []).includes(key)
        || (inherited === undefined && active.required?.includes(key))));
    return <Field key={key} node={node} path={tokens} name={name} value={current}
      effective={inherited} context={fieldContext} required={required}
      update={(next, remove) => {
        if (rxCtcss && key === 'source' && next === 'radio_interface_gpio' &&
            value?.source !== next && value?.pin !== undefined) {
          // A pin for a different source is not a USB GPIO assignment.
          update([...path, 'pin'], undefined, true);
        }
        update(tokens, next, remove);
      }} />;
  };
  if (profile === 'telemetry-settings' && path.length === 1 && path[0] === 'configuration') {
    const timing = schemaNode(root, active.properties?.timing);
    const { courtesy_delay_ms: courtesyDelay, ...otherTiming } = timing.properties ?? {};
    const activity = fields.find(([key]) => key === 'activity_indicator');
    const courtesy = ['courtesy_level_db', 'courtesy_tone'];
    const levelDb = value?.courtesy_level_db ?? effective?.courtesy_level_db;
    fieldContext = { ...context, courtesyLevelDb: Number.isInteger(levelDb) ? levelDb : undefined };
    const otherFields = fields.filter(([key]) => !courtesy.includes(key) && key !== 'activity_indicator' && (!courtesyDelay || key !== 'timing'));
    if (courtesyDelay && Object.keys(otherTiming).length > 0) {
      otherFields.push(['timing', { ...timing, properties: otherTiming }]);
    }
    return <>
      {courtesyDelay && <ObjectFields schema={{ ...timing, properties: { courtesy_delay_ms: courtesyDelay } }}
        path={[...path, 'timing']} value={value?.timing} effective={effective?.timing} context={context} update={update} />}
      {courtesy.flatMap(key => fields.filter(([field]) => field === key)).map(render)}
      <h2>{t('config-general-telemetry')}</h2>
      {activity && render(activity)}
      {otherFields.map(render)}
    </>;
  }
  if (profile === 'control' && path.length === 1 && path[0] === 'configuration') {
    const optionsAllowed = Boolean(schemaNode(root, active.properties?.hamlib).properties?.options);
    const advanced = fields.filter(([key]) => !['enabled', 'access', 'backend', 'hamlib', 'parallel'].includes(key));
    return <>
      <details open>
        <summary>{t('config-rig-basic-options')}</summary>
        {fields.filter(([key]) => key === 'enabled').map(render)}
        {context.showSetting?.([...path, 'backend']) !== false &&
          <RigControlSettings {...{ context, path, value, update, optionsAllowed }} />}
        {fields.filter(([key]) => key === 'access').map(render)}
      </details>
      {advanced.length > 0 && <details>
        <summary>{t('config-rig-advanced-options')}</summary>
        {advanced.map(render)}
      </details>}
    </>;
  }
  if (context.messageProfile && path.length === 1 && path[0] === 'configuration') {
    const hasUpload = fieldsAt(value, ['file_contents']) !== undefined;
    const localesSchema = schemaNode(root, active.properties?.locales);
    const forms = schemaNode(root, localesSchema.additionalProperties).properties;
    const locales = forms ? Object.keys(value?.locales ?? {}) : [];
    const customVariables = Object.entries({ ...effective?.bindings, ...value?.bindings })
      .filter(([, source]) => typeof source === 'string' && source
        && (!source.includes(':') || equipmentBindingSource.test(source)))
      .map(([name]) => name);
    fieldContext = { ...context, customVariables };
    if (profile === 'courtesy') fieldContext.courtesyLevelDb = Number.isInteger(value?.level_db) ? value.level_db : context.defaultCourtesyLevel;
    if (locales.length) fieldContext = { ...fieldContext, showSetting: tokens =>
      !(tokens.length === 3 && ['speech', 'morse'].includes(tokens[1]) && tokens[2] === 'text')
      && context.showSetting?.(tokens) !== false };
    const messageFields = locales.length ? fields.filter(([key]) => !['content', 'locales'].includes(key)) : fields;
    const editors = (locale, chooseLocale) => {
      const localizedControl = (key, label) => {
        if (!locale || !forms[key]) return null;
        const tokens = [...path, 'locales', locale, key];
        return <Field key={locale + ':' + key} path={tokens} name={t('config-message-' + label)} node={forms[key]}
          value={fieldsAt(value, ['locales', locale, key])} context={{ ...fieldContext, messageLocale: locale }}
          update={next => {
            chooseLocale(locale);
            update(tokens, next || undefined, !next);
          }} />;
      };
      const sections = [
        ['sound', ['file', 'file_contents']], ['speech', ['speech']], ['morse', ['morse']],
        ...(profile === 'courtesy' ? [] : [['tone', ['tone']]]),
        ['advanced', ['dtmf_id', 'playback', 'polite', 'bindings', 'locales']],
      ];
      const grouped = new Set(sections.flatMap(([, keys]) => keys));
      return <div className="config-account-sections">
        {localizedControl('text', 'text')}
        {messageFields.filter(([key]) => !grouped.has(key)).map(render)}
        {sections.map(([section, keys]) => {
          const controls = messageFields.filter(([key]) => keys.includes(key) && !(key === 'file' && hasUpload)).map(render).filter(Boolean);
          const text = section === 'speech' ? localizedControl('tts', 'speech-text')
            : section === 'morse' ? localizedControl('morse', 'morse-text') : null;
          return (controls.length > 0 || text) && <details key={section}>
            <summary>{t('config-message-section-' + section)}</summary>
            <div>
              {['speech', 'morse'].includes(section) && <p>{t('config-message-general-defaults')}</p>}
              {section === 'sound' && ['message', 'identifier'].includes(profile) && <p>{t('config-message-sound-morse')}</p>}
              {section === 'sound' && (value?.content || value?.locales) && <p>{t('config-message-sound-replaces-text')}</p>}
              {text}
              {controls}
            </div>
          </details>;
        })}
        {locale && !context.readOnly && <details>
          <summary>{t('config-message-translations')}</summary>
          <DynamicRow schema={localesSchema} entries={locales} context={context} path={[...path, 'locales']}
            keyInput={keyInput} update={(tokens, next) => { update(tokens, next); chooseLocale(tokens.at(-1)); }} />
        </details>}
      </div>;
    };
    return locales.length > 0
      ? <MessageLocale locales={locales} language={context.messageLanguage} t={t}>{editors}</MessageLocale>
      : editors();
  }
  if (commandSettings) {
    const groups = [
      ['general', fields.filter(([key]) => !['mappings', 'admin', 'regeneration', 'macro_limits', 'macros'].includes(key))],
      ...[['administration', 'admin'], ['regeneration', 'regeneration'], ['macro-limits', 'macro_limits']]
        .map(([name, field]) => [name, fields.filter(([key]) => key === field)]),
    ];
    const mappings = schemaNode(root, schema.properties?.mappings);
    const mappingPath = [...path, 'mappings'];
    return <div className="config-account-sections">
      {schema.properties?.mappings && context.showSetting?.(mappingPath) !== false && <details open>
        <summary>{t('config-dtmf-commands')}</summary>
        <div><DtmfCommands schema={mappings} value={value?.mappings} path={mappingPath} context={context}
          renderFields={(node, path, draft, update) => <Field {...{ node, path, update: next => update(path, next) }}
            name={t('config-dtmf-command-fields')} value={draft} required context={{
              ...context, direct: false, authored: undefined, automation: true, update,
              showSetting: tokens => tokens.length !== path.length + 1 || tokens.at(-1) !== 'binding_name',
            }} />} /></div>
      </details>}
      {groups.map(([name, fields]) => {
        const settings = fields.map(render).filter(Boolean);
        return settings.length > 0 && <details key={name}>
          <summary>{t('config-dtmf-section-' + name)}</summary>
          <div>{settings}</div>
        </details>;
      })}
    </div>;
  }
  return <>
    {chain ? <>
      {fields.filter(([key]) => key === 'enabled').map(render)}
      {chainRows}
      {fields.filter(([key]) => key !== 'enabled').map(render)}
    </> : interfaceAudio ? <>
      {fields.filter(([key]) => !interfaceAudioGroups.some(([, keys]) => keys.includes(key))).map(render)}
      {interfaceAudioGroups.map(([name, keys]) => {
        const controls = fields.filter(([key, node]) => keys.includes(key) && !schemaNode(root, node).readOnly)
          .map(render).filter(Boolean);
        return controls.length > 0 && <fieldset key={name}>
          <legend>{t('config-group-' + name)}</legend>
          {controls}
        </fieldset>;
      })}
    </> : fields.map(render)}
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
  const telemetryAction = action === 'set_telemetry_enabled' ? value : undefined;
  const omitBlank = context.creating && !required;
  const variants = options.get(action) ?? [];
  const exact = variant => Object.entries(variant.properties).every(([key, v]) => {
    const node = schemaNode(root, v);
    if (node === false) return value?.[key] === undefined;
    if (profile === 'command' && key === 'operation' && node.const !== undefined && value?.[key] === undefined) return false;
    return value?.[key] === undefined || (node.const === undefined || value[key] === node.const)
      && (!node.enum || node.enum.includes(value[key]));
  });
  const [variantIndex, setVariantIndex] = useState(null);
  const selected = variantIndex ?? Math.max(0, variants.findIndex(exact));
  const variant = variants[selected];
  const bindingEnabled = variant?.properties.binding_enabled;
  const fieldValues = bindingEnabled && value?.binding_enabled === undefined
    ? { ...value, binding_enabled: schemaNode(root, bindingEnabled).default ?? true } : value;
  const actionName = value => label({ profile, pointer: pointer([...path, 'action']), key: 'action', value }) ?? value;
  const create = descriptor => {
    const body = { ...fieldDefault(root, descriptor), action: descriptor.properties.action.const };
    for (const [key, node] of Object.entries(descriptor.properties)) {
      const constraint = schemaNode(root, node);
      if (constraint.const !== undefined) body[key] = constraint.const;
      else if (descriptor['x-action-schema'] && ['command', 'protected', 'binding_enabled', 'binding_name'].includes(key) && value?.[key] !== undefined) {
        body[key] = value[key];
      }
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
          return <option key={index} value={index}>{row.title || variant || t('config-row', { index: index + 1 })}</option>;
        })}
      </select>
    </div>}
    {variant && <ObjectFields schema={variant} value={fieldValues} context={{ ...context, editableAll: true, telemetryAction }}
      path={path} skipAction update={(tokens, next) => {
        if (telemetryAction && tokens.at(-1) === 'kind') {
          update({ ...value, kind: next, name: '' });
        } else context.update(tokens, next);
      }} />}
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

function TelemetryReference({ name, value, update, context, required }) {
  const id = useId();
  const { t, telemetryAction, eventReferences } = context;
  const { kind } = telemetryAction;
  const { loadTelemetryOptions } = eventReferences;
  const [result, setResult] = useState(null);
  useEffect(() => {
    if (!kind) return;
    const controller = new AbortController();
    const { signal } = controller;
    loadTelemetryOptions(kind, signal).then(items => {
      if (!signal.aborted) setResult({ kind, items });
    }).catch(() => {
      if (!signal.aborted) setResult({ kind, error: true });
    });
    return () => controller.abort();
  }, [kind, loadTelemetryOptions]);
  const current = result?.kind === kind ? result : undefined;
  const choices = current?.items ?? [];
  const message = context.fieldMessages?.get(id);
  return <div>
    <label htmlFor={id}>{name}</label>{' '}
    <select id={id} value={value ?? ''} required={required}
      {...fieldErrorAttributes(id, message)} onChange={event => {
        update(event.target.value);
        context.clearFieldError?.(id);
      }}>
      <option value="">{t(current ? 'config-choose' : 'config-loading')}</option>
      {value && !choices.some(item => item.key === value) && <option value={value}>
        {publicSettingText(value, t('config-controller-reference'))}
      </option>}
      {choices.map(item => <option key={item.key} value={item.key}>{item.title}</option>)}
    </select>
    <FieldError id={id} message={message} />
    {current?.error && <p role="alert">{t('config-telemetry-messages-unavailable')}</p>}
  </div>;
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
          update(key || undefined, !key);
          context.clearFieldError?.(id);
        }
      }}>
      <option value="">{t('config-choose')}</option>
      {value && !selected && <option value="current">{t('config-existing-macro', { name: publicSettingText(value, t('config-controller-reference')) })}</option>}
      {choices.map(item => <option key={item.key} value={'item:' + item.key}>{item.title}</option>)}
    </select>
    <FieldError id={id} message={context.fieldMessages?.get(id)} />
    {failure && <p role="alert">{t('config-event-reference-failed')}</p>}

    {context.profile === 'event' && eventReferences.canCreate(kind) && <button type="button" disabled={busy} onClick={() => setCreating(true)}>
      {t(warning ? 'config-task-add-message' : 'config-task-add-macro')}
    </button>}
    {creating && eventReferences.create(kind, () => setCreating(false), item => {
      if (warning) void chooseMessage(item);
      else update(item.key);
    }, () => setFailure(true))}
  </div>;
}

function PermanentGroupSelection({ name, value, update, context }) {
  const { t } = context;
  const selected = Array.isArray(value) ? value : typeof value === 'string' && value ? [value] : [];
  const choices = new Map((context.eventReferences?.groups ?? []).map(({ key, title }) => [key, title]));
  for (const key of selected) {
    if (!choices.has(key)) choices.set(key, publicSettingText(key, t('config-controller-reference')));
  }
  return <fieldset>
    <legend>{name}</legend>
    {choices.size ? [...choices].map(([key, title]) => <div key={key}><label>
      <input type="checkbox" checked={selected.includes(key)} onChange={event => {
        const checked = event.target.checked;
        const next = checked ? [...selected, key] : selected.filter(current => current !== key);
        update(next);
      }} />
      {title}
    </label></div>) : <p>{t('config-event-no-permanent-groups')}</p>}
  </fieldset>;
}

function EventEnd({ name, children, remove, t }) {
  const [version, setVersion] = useState(0);
  return <fieldset tabIndex={-1} aria-label={name}>
    <Fragment key={version}>{children}</Fragment>
    {remove && <button type="button" onClick={event => {
      event.currentTarget.parentElement.focus();
      // Rebuild the inputs so an unfinished numeric edit cannot survive removing its boundary.
      setVersion(current => current + 1);
      remove();
    }}>{t('config-event-remove-end')}</button>}
  </fieldset>;
}

const parallelPath = /^\/dev\/parport[0-9]+$/;
const hamlibModel = /^RIG_MODEL_[A-Za-z0-9_]+$/;

const framingOptions = [
  { key: 'data_bits', label: 'config-rig-data-bits', choices: ['7', '8'] },
  { key: 'serial_parity', label: 'config-rig-parity', choices: ['None', 'Odd', 'Even', 'Mark', 'Space'],
    labels: { None: 'config-rig-none', Odd: 'config-rig-odd', Even: 'config-rig-even',
      Mark: 'config-rig-mark', Space: 'config-rig-space' } },
  { key: 'stop_bits', label: 'config-rig-stop-bits', choices: ['1', '2'] },
  { key: 'serial_handshake', label: 'config-rig-flow-control', choices: ['None', 'XONXOFF', 'Hardware'],
    labels: { None: 'config-rig-none', XONXOFF: 'config-rig-flow-software', Hardware: 'config-rig-flow-hardware' } },
];

const xcatOptions = [
  { key: 'xcat_band', label: 'config-rig-radio-band', choices: ['10m', '6m', '2m', '70cm'], required: true,
    labels: { '10m': 'config-rig-band-10m', '6m': 'config-rig-band-6m',
      '2m': 'config-rig-band-2m', '70cm': 'config-rig-band-70cm' } },
  { key: 'civaddr', label: 'config-rig-civ-address' },
];

const sa818Switch = { choices: ['on', 'off'], labels: { on: 'config-on', off: 'config-off' } };
const sa818Options = [
  { ...sa818Switch, key: 'sa818_filters', label: 'config-rig-sa818-filters',
    parts: ['config-rig-sa818-emphasis', 'config-rig-sa818-high-pass', 'config-rig-sa818-low-pass'] },
  { ...sa818Switch, key: 'sa818_tail_tone', label: 'config-rig-sa818-tail-tone', empty: 'config-rig-use-radio-setting' },
];

function rigConnectionFields(settings) {
  const rates = Array.isArray(settings?.baud_rates)
    ? settings.baud_rates.filter(rate => Number.isSafeInteger(rate) && rate > 0).map(String) : [];
  return [
    ...(settings?.xcat === true ? xcatOptions : []),
    ...(settings?.sa818 === true ? sa818Options : []),
    ...(rates.length ? [{ key: 'serial_speed', label: 'config-rig-baud-rate', choices: rates }] : []),
    ...(settings?.framing === true ? framingOptions : []),
  ];
}

function validCivAddress(value) {
  const address = Number(value);
  return /^(?:0x[0-9a-fA-F]+|[0-9]+)$/.test(value) && address >= 1 && address <= 249 && address !== 224;
}

function validRigConnectionOption(field, value) {
  if (!field) return false;
  if (field.parts) {
    const parts = value.split(',');
    return parts.length === field.parts.length && parts.every(part => field.choices.includes(part));
  }
  return field.choices ? field.choices.includes(value) : validCivAddress(value);
}

function RigConnectionOption({ field, context, value, defaultValue, required, update }) {
  const id = useId();
  const { t, readOnly, fieldMessages, clearFieldError } = context;
  const name = t(field.label);
  const display = choice => field.labels?.[choice] ? t(field.labels[choice]) : choice;
  const message = fieldMessages?.get(id);
  const attrs = { id, ...fieldErrorAttributes(id, message), disabled: readOnly };
  const onChange = event => {
    const next = event.target.value;
    // Selecting a known model default explicitly replaces any inherited option.
    update(field.choices && !next && defaultValue ? defaultValue : next);
    clearFieldError?.(id, event.currentTarget);
  };
  if (field.parts) {
    const current = value?.split(',') ?? [];
    const selected = field.parts.map((_, index) => field.choices.includes(current[index]) ? current[index] : '');
    const partId = index => id + '-' + index;
    return <fieldset disabled={readOnly}>
      <legend>{name}</legend>
      <label>
        <input type="checkbox" checked={Boolean(value)} onChange={event => {
          update(event.currentTarget.checked ? selected.join(',') : '');
          field.parts.forEach((_, index) => clearFieldError?.(partId(index)));
        }} />
        {t('config-rig-sa818-override-filters')}
      </label>
      {value && field.parts.map((label, index) => {
        const selectId = partId(index);
        const issue = fieldMessages?.get(selectId);
        return <div key={label}>
          <label htmlFor={selectId}>{t(label)}</label>{' '}
          <select id={selectId} {...fieldErrorAttributes(selectId, issue)} value={selected[index]} required
            onChange={event => {
              selected[index] = event.currentTarget.value;
              update(selected.join(','));
              clearFieldError?.(selectId, event.currentTarget);
            }}>
            <option value="" disabled>{t('config-choose')}</option>
            {field.choices.map(choice => <option key={choice} value={choice}>{display(choice)}</option>)}
          </select>
          <FieldError id={selectId} message={issue} />
        </div>;
      })}
    </fieldset>;
  }
  if (field.choices) {
    return <div>
      <label htmlFor={id}>{name}</label>{' '}
      <select {...attrs} value={value === defaultValue ? '' : value ?? ''} required={required} onChange={onChange}>
        <option value="">{field.required ? t('config-choose') : defaultValue
          ? t('config-rig-model-default-value', { value: display(defaultValue) })
          : t(field.empty ?? 'config-rig-model-default')}</option>
        {value && !field.choices.includes(value) && <option value={value}>
          {t('config-rig-current-choice', { name: display(value) })}
        </option>}
        {field.choices.map(choice => <option key={choice} value={choice}>{display(choice)}</option>)}
      </select>
      <FieldError id={id} message={message} />
    </div>;
  }
  const invalid = value && !validCivAddress(value);
  return <div>
    <label htmlFor={id}>{name}</label>{' '}
    <input {...attrs} type="text" value={value ?? ''} onChange={onChange}
      placeholder={t('config-rig-model-default-value', { value: '0x20' })}
      data-config-label={name} data-config-issue={invalid ? t('config-rig-civ-invalid') : undefined} />
    <FieldError id={id} message={message} />
  </div>;
}

function RigControlSettings({ context, path, value, update, optionsAllowed }) {
  const { t, label, rigControlOptions } = context;
  const setting = path => fieldsAt(value, path);
  const backend = setting(['backend']);
  const parallel = backend === 'parallel';
  const family = parallel ? 'parallel' : 'hamlib';
  const current = key => setting([family, key]);
  const device = current('device');
  const model = current('model');
  const enabled = setting(['enabled']) === true;
  const hamlib = rigControlOptions?.backends?.hamlib ?? rigControlOptions;
  const serialSettings = hamlib?.serial_settings ?? {};
  const modelSettings = serialSettings[model];
  const localDevice = !device || typeof device === 'string' && device.startsWith('/');
  const localOnly = modelSettings?.framing === false;
  const optionFields = optionsAllowed && !parallel && localDevice ? rigConnectionFields(modelSettings) : [];
  const parallelOptions = rigControlOptions?.backends?.parallel;
  const serialDevices = Array.isArray(hamlib?.devices) ? hamlib.devices.filter(path => /^\/dev\//.test(path)) : [];
  const parallelDevices = Array.isArray(parallelOptions?.devices)
    ? parallelOptions.devices.filter(path => parallelPath.test(path)) : [];
  const devices = [...new Set([...serialDevices, ...parallelDevices])];
  const serial = !parallel && typeof device === 'string' && device.startsWith('/dev/');
  const offered = parallel ? parallelOptions?.models : serial ? hamlib?.serial_models : hamlib?.models;
  const models = Array.isArray(offered) ? [...new Set(offered.filter(value =>
    typeof value === 'string' && (parallel ? ['rbi-1', 'rtx', '16-channel'].includes(value)
      : hamlibModel.test(value) && (localDevice || serialSettings[value]?.framing !== false))))] : [];
  const modelName = model => rigModelLabel(model, hamlib?.model_labels, t);
  const modelLabels = new Map(models.map(model => [model, modelName(model)]));
  const byName = new Intl.Collator(document.documentElement.lang, {
    numeric: true, sensitivity: 'base',
  });
  models.sort((left, right) => byName.compare(modelLabels.get(left), modelLabels.get(right)));
  const select = (target, key, next) => {
    if (backend !== target) update([...path, 'backend'], target);
    update([...path, target, key], next || undefined, !next);
  };
  const selectDevice = next => {
    const target = parallelPath.test(next) ? 'parallel' : 'hamlib';
    const savedModel = setting(['hamlib', 'model']);
    // A different physical serial device cannot inherit a known nonserial model.
    if (target === 'hamlib' && next.startsWith('/dev/') && next !== setting(['hamlib', 'device']) &&
        hamlib?.serial_models?.length && hamlib.models?.includes(savedModel) &&
        !hamlib.serial_models.includes(savedModel)) {
      update([...path, 'hamlib', 'model'], undefined, true);
    }
    select(target, 'device', next);
  };
  const savedOptions = setting(['hamlib', 'options']);
  const editOption = (key, next) => update([...path, 'hamlib', 'options', key], next || undefined, !next);
  const selectModel = next => {
    const nextSettings = serialSettings[next];
    const knownNonserial = Object.keys(serialSettings).length > 0 && hamlib?.models?.includes(next)
      && !hamlib.serial_models?.includes(next);
    if (!parallel && optionsAllowed && next && next !== model && isObject(savedOptions) &&
        (nextSettings || knownNonserial)) {
      const supported = rigConnectionFields(nextSettings);
      for (const [key, saved] of Object.entries(savedOptions)) {
        const field = supported.find(candidate => candidate.key === key);
        if (typeof saved === 'string' && !validRigConnectionOption(field, saved)) {
          editOption(key, '');
        }
      }
    }
    select(family, 'model', next);
  };
  return <fieldset>
    <legend>{t(parallel ? 'config-rig-parallel' : 'config-rig-connection')}</legend>
    <RigControlChoice name={label({ key: 'device' })} options={devices} value={device} context={context}
      empty="config-rig-default-device" missing="config-rig-devices-unavailable" customDevice
      required={enabled && (parallel || localOnly)}
      display={value => publicSettingText(value, t('config-controller-reference'))}
      update={selectDevice} />
    <RigControlChoice name={label({ key: 'model' })} options={models} value={model} context={context}
      empty="config-choose" missing="config-rig-models-unavailable" required={enabled}
      issue={enabled && !localDevice && localOnly ? t('config-rig-local-device-required') : undefined}
      display={model => modelLabels.get(model) ?? modelName(model)}
      update={selectModel} />
    {optionFields.map(field => {
      const saved = savedOptions?.[field.key];
      return <RigConnectionOption key={field.key} field={field} context={context}
        value={typeof saved === 'string' ? saved : undefined}
        defaultValue={field.empty ? undefined : modelSettings.defaults?.[field.key]}
        required={field.required && enabled}
        update={next => editOption(field.key, next)} />;
    })}
  </fieldset>;
}

function RigControlChoice({ name, options, value, context, display, update, empty, missing, customDevice, required, issue }) {
  const id = useId();
  const inputId = id + '-custom';
  const [custom, setCustom] = useState(null);
  const { t, fieldMessages, clearFieldError, readOnly } = context;
  const index = options.indexOf(value);
  const hasCurrent = typeof value === 'string' && value !== '' && index === -1;
  const message = fieldMessages?.get(id);
  const inputError = fieldMessages?.get(inputId);
  return <div>
    <label htmlFor={id}>{name}</label>{' '}
    <select id={id} {...fieldErrorAttributes(id, message)} required={required}
      data-config-label={name} data-config-issue={issue}
      disabled={readOnly || (!customDevice && !options.length && !hasCurrent && !required)}
      value={custom !== null ? 'custom' : hasCurrent ? 'current' : index === -1 ? '' : index}
      onChange={event => {
        const option = event.target.value;
        if (option === 'custom') {
          setCustom(hasCurrent ? value : '');
          return;
        }
        setCustom(null);
        if (option !== 'current') update(option === '' ? '' : options[Number(option)]);
        clearFieldError?.(id);
        clearFieldError?.(inputId);
      }}>
      <option value="">{t(empty)}</option>
      {hasCurrent && <option value="current">{t('config-rig-current-choice', { name: display(value) })}</option>}
      {options.map((choice, index) => <option key={choice} value={index}>{display(choice)}</option>)}
      {customDevice && <option value="custom">{t('config-rig-custom-device')}</option>}
    </select>
    <FieldError id={id} message={message} />
    {options.length === 0 && <p>{t(missing)}</p>}
    {custom !== null && <div>
      <label htmlFor={inputId}>{t('config-rig-device-address')}</label>{' '}
      <input id={inputId} type="text" required value={custom} {...fieldErrorAttributes(inputId, inputError)}
        onChange={event => {
          const text = event.target.value;
          setCustom(text);
          update(text);
          clearFieldError?.(inputId, event.target);
        }} />
      <FieldError id={inputId} message={inputError} />
    </div>}
  </div>;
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
  if (context.equipment && path.length === 2 && path[0] === 'configuration') {
    const { devices, ports } = context.equipment;
    if (['allow_ports', 'deny_ports'].includes(path[1])) {
      return <PortAccessChoices {...{ name, ports, t, update }} allow={path[1] === 'allow_ports'}
        value={value ?? effective} readOnly={context.readOnly} />;
    }
    if (path[1] === 'source' && devices && (value ?? effective)?.type !== 'hwmon') {
      return <EquipmentSourceFields {...{ name, devices, t, update }} source={value ?? effective}
        direction={context.profile} readOnly={context.readOnly} />;
    }
  }
  const commandOptions = actionVariants(root, node);
  if (context.profile === 'allstarlink' && path.length === 2 && path[1] === 'static_nodes') {
    const staticNode = schemaNode(root, schema.additionalProperties);
    return <StaticNodes name={name} value={value ?? effective} update={update} context={context}
      codecSchema={schemaNode(root, staticNode.properties?.codecs)} />;
  }
  if (path.length === 3 && path[1] === 'iax' && path[2] === 'codecs' &&
      ['allstarlink', 'allstarlink-codecs'].includes(context.profile)) {
    return context.profile === 'allstarlink-codecs' ? <CodecOrder {...{ schema, value, effective, update, context }} /> : null;
  }
  const children = schema.type === 'object' || schema.properties;
  if (children && !commandOptions.size) {
    const childContext = context.creating && !required && value === undefined
      ? { ...context, unenteredCreateGroup: true } : context;
    const fields = <ObjectFields schema={schema} value={value} effective={effective} context={childContext}
      path={path} update={context.update} />;
    if (context.profile === 'event' && path.length === 1 && ['start', 'end'].includes(path[0])) {
      const start = path[0] === 'start';
      const remove = !context.readOnly && !required && isObject(authored) ? () => update(undefined, true) : undefined;
      return <details className="config-event-boundary" open={start}>
        <summary>{name}</summary>
        {context.direct && !start ? <EventEnd name={name} remove={remove} t={t}>{fields}</EventEnd>
          : <fieldset aria-label={name}>{fields}</fieldset>}
      </details>;
    }
    // The editor already names this group. The JSON configuration envelope
    // does not add information, unlike the domain groups below it.
    if (path.length === 1 && path[0] === 'configuration' ||
        context.profile === 'allstarlink-codecs' && path.length === 2 && path[1] === 'iax') return fields;
    if (context.profile === 'telemetry-settings' && path.length === 3 && path[2] === 'timing' &&
        ['speech', 'activity_indicator'].includes(path[1]) ||
        context.messageProfile && path.length === 2 &&
        (['speech', 'morse'].includes(path[1]) || path[1] === 'tone' && context.profile !== 'courtesy')) {
      return fields;
    }
    return <fieldset>
      <legend>{name}</legend>
      {context.profile === 'telemetry-settings' && pointer(path) === '/configuration/courtesy_tone' &&
        <p>{t('config-default-courtesy-help')}</p>}
      {context.messageProfile && path.length === 2 && path[1] === 'bindings' &&
        <p>{t('config-message-variables-help', { example: '{ $temperature }' })}</p>}
      {fields}
      {removeControl}
    </fieldset>;
  }
  if (context.messageProfile && path.length === 2 && path[1] === 'file_contents') {
    return <MessageSoundFile schema={schema} encoded={value} t={t} readOnly={context.readOnly}
      canRemove={authored !== undefined}
      update={next => {
        if (next !== undefined) {
          for (const key of ['file', 'content', 'locales']) {
            const replaced = ['configuration', key];
            if (fieldsAt(context.authored, replaced) !== undefined) context.update(replaced, undefined, true);
          }
        }
        update(next, next === undefined);
      }} />;
  }
  if (context.profile === 'memories' && path.length === 2 && path[0] === 'configuration' && path[1] === 'entries') {
    return <MemoryTable value={Array.isArray(value) ? value : []} {...{ schema, path, required, context }}
      renderFields={(rowPath, draft, editing) => <ObjectFields schema={schemaNode(root, schema.items)}
        value={draft} path={rowPath} context={{ ...context, ...editing, direct: false, sources: undefined }}
        update={editing.update} />} />;
  }
  const scanMembers = scanMemberList(context, path.at(-1), schema);
  const origin = !context.messageProfile && effective !== undefined && fieldOrigin(context, path);
  const provenance = origin && <p>{origin}</p>;
  if (context.readOnly) {
    const shown = effective === undefined ? value : effective;
    const reading = shown === null && path.at(-1) === 'clip_led_pin'
      ? t('config-wire-disabled') : valueText(shown, t) ?? t('config-not-set');
    return <div><strong>{name}</strong><p>{reading}</p>{provenance}</div>;
  }
  if (context.messageProfile && path.length === 3 && path[0] === 'configuration' && path[1] === 'bindings') {
    return <MessageBindingSource {...{ schema, context, path, value: value ?? effective, update }} />;
  }
  const pinDomains = path.at(-1) === 'pin' ? (schema.oneOf ?? []).map(branch => schemaNode(root, branch)) : [];
  let editor;
  const speechVoice = path[1] === 'speech' && path.length === 3 &&
    (context.profile === 'telemetry-settings' && path[2] === 'voice' ||
     context.messageProfile && path[2] === 'model');
  const voiceCatalog = speechVoice && context.entry && context.api.links(context.entry, 'rpt:speech-voices')[0];
  if (voiceCatalog) {
    editor = <SpeechVoiceSetting context={context} target={voiceCatalog} value={value} update={update}
      manage={context.profile === 'telemetry-settings'} />;
  } else if (context.telemetryAction && path.at(-1) === 'name' && context.eventReferences?.loadTelemetryOptions) {
    editor = <TelemetryReference {...{ name, value, update, context, required }} />;
  } else if (context.profile === 'event' && path.at(-1) === 'at') {
    editor = <ScheduleBuilder {...{ name, path, value, update, context, schema }}
      required={required || path.length === 2 && path[0] === 'start'} />;
  } else if (context.profile === 'event' && path.length === 1 && path[0] === 'replace_permanent') {
    editor = <PermanentGroupSelection {...{ name, value, update, context }} />;
  } else if (['event', 'command'].includes(context.profile) && path.at(-1) === 'macro' && context.eventReferences?.macros) {
    editor = <EventReference value={value} update={update} name={name} warning={path.includes('warnings')}
      context={context} required={required || context.profile === 'command'} />;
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
  if (context.profile === 'courtesy' && pointer(path) === '/configuration/tone/sequence' ||
      context.profile === 'telemetry-settings' && pointer(path) === '/configuration/courtesy_tone/sequence') {
    editor = <CourtesyToneControls sequence={value} levelDb={context.courtesyLevelDb} update={update} t={t}>
      {editor}
    </CourtesyToneControls>;
  }
  return <div>
    {editor}{provenance}{removeControl}
    {context.messageProfile && authored !== undefined && path.length > 2 &&
      ['speech', 'morse'].includes(path[1]) && ['level_db', 'model', 'speed', 'speed_wpm', 'frequency_hz'].includes(path.at(-1))
      && <button type="button" onClick={() => update(undefined, true)}>{t('config-message-use-general', { name })}</button>}
  </div>;
}

/** Render known fields through their advertised schema and Fluent vocabulary. */
export function ProfileFields({ schema, draft, effective, sources, profile, t, label, api, entry, base, update, readOnly, editableAll, fieldMessages, clearFieldError, direct, authored, showSetting, creating, eventReferences, automation, collectionCommit, configurationFields, configurationParent = [], messageLanguage, rigControlOptions, equipment, rigModel, portSetup, setupAccount, defaultCourtesyLevel }) {
  const context = { root: schema, update, t, label, profile, messageProfile: messageProfiles.has(profile), sources, api, entry, base, readOnly, editableAll, fieldMessages, clearFieldError, direct, authored, showSetting, creating, eventReferences, automation, collectionCommit, messageLanguage, rigControlOptions, equipment, rigModel, portSetup, setupAccount, defaultCourtesyLevel };
  if (!schema) return null;
  if (configurationFields) {
    const path = ['configuration', ...configurationParent];
    const configuration = path.reduce((node, key) => schemaNode(schema, node.properties?.[key]), schemaNode(schema, schema));
    const properties = Object.fromEntries(configurationFields.filter(key => configuration.properties?.[key])
      .map(key => [key, configuration.properties[key]]));
    return <ObjectFields schema={{ ...configuration, properties }} value={fieldsAt(draft, path)}
      effective={fieldsAt(effective, path)} context={context} path={path} update={update} />;
  }
  return <ObjectFields schema={schemaNode(schema, schema)} value={draft} effective={effective}
    context={context} path={[]} update={update} />;
}
