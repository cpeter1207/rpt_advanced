import { useEffect, useId, useRef, useState } from 'react';
import { schemaNode } from './authoring.js';

const days = ['monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday', 'sunday'];
const rules = ['day', 'weekday', 'weekend', 'weekly', 'monthly', 'once', 'controller_start', 'custom'];
const timeZones = ['UTC', ...(Intl.supportedValuesOf?.('timeZone') ?? [])];
const padTime = value => value.length === 4 ? '0' + value : value;

export function readScheduleTime(value) {
  const initial = { rule: 'day', time: '', zone: '', date: '', days: [], interval: '1', monthDay: '1', expression: '' };
  if (!value) return initial;
  if (value === 'controller_start') return { ...initial, rule: value };
  const match = /^(.*?) at (\d{1,2}:\d{2})(?: in ([a-z0-9+_.\/-]+))?$/i.exec(value.trim());
  if (!match) return { ...initial, rule: 'custom', expression: value };
  const [, rawRule, time, zone = ''] = match;
  const prefix = rawRule.toLowerCase();
  const base = { ...initial, time: padTime(time), zone };
  const fixedRule = ['day', 'weekday', 'weekend'].find(rule => prefix === 'every ' + rule);
  if (fixedRule) return { ...base, rule: fixedRule };
  const date = /^on (\d{4}-\d\d-\d\d)$/.exec(prefix)?.[1];
  if (date) return { ...base, rule: 'once', date };
  const cadence = /^every (\d+) days?$/.exec(prefix);
  if (cadence) return { ...base, interval: cadence[1] };
  const monthly = /^every (?:(\d+) )?months? on the (\d+)(?:st|nd|rd|th)$/.exec(prefix);
  if (monthly) return { ...base, rule: 'monthly', interval: monthly[1] ?? '1', monthDay: monthly[2] };
  if (prefix.startsWith('every ')) {
    const weekly = /^every (?:(\d+) )?weeks? on (.+)$/.exec(prefix);
    const selected = (weekly?.[2] ?? prefix.slice(6)).split(',').map(token => token.trim());
    const selectedDays = selected.map(token => days.find(day => day === token || day.slice(0, 3) === token));
    if (selectedDays.every(Boolean)) return { ...base, rule: 'weekly', interval: weekly?.[1] ?? '1', days: selectedDays };
  }
  return { ...initial, rule: 'custom', expression: value };
}

function ordinal(day) {
  const ending = day >= 11 && day <= 13 ? 'th' : { 1: 'st', 2: 'nd', 3: 'rd' }[day % 10] ?? 'th';
  return day + ending;
}

export function writeScheduleTime({ rule, time, zone, date, days, interval, monthDay, expression }) {
  if (rule === 'controller_start') return rule;
  if (rule === 'custom') return expression || undefined;
  if (!time) return;
  const count = Number(interval);
  const zonedTime = ' at ' + time + (zone ? ' in ' + zone : '');
  if (rule === 'once') return date ? 'on ' + date + zonedTime : undefined;
  if (rule === 'weekday' || rule === 'weekend') return 'every ' + rule + zonedTime;
  if (!Number.isSafeInteger(count) || count < 1) return;
  if (rule === 'day') return 'every ' + (count === 1 ? 'day' : count + ' days') + zonedTime;
  if (rule === 'weekly') {
    if (!days.length) return;
    const repeat = count === 1 ? days.join(', ') : count + ' weeks on ' + days.join(', ');
    return 'every ' + repeat + zonedTime;
  }
  const day = Number(monthDay);
  if (Number.isInteger(day) && day >= 1 && day <= 31) {
    return 'every ' + (count === 1 ? 'month' : count + ' months') + ' on the ' + ordinal(day) + zonedTime;
  }
}

export function ScheduleBuilder({ name, path, value, update, context, required, schema }) {
  const { t, root, fieldMessages, clearFieldError } = context;
  const id = useId();
  const [model, setModel] = useState(() => readScheduleTime(value));
  const lastWritten = useRef(value);
  useEffect(() => {
    if (lastWritten.current === value) return;
    lastWritten.current = value;
    setModel(readScheduleTime(value));
  }, [value]);

  const fields = (schema.anyOf ?? [schema]).map(node => schemaNode(root, node));
  const expression = fields.find(node => node.type === 'string');
  const startup = fields.some(node => node.const === 'controller_start');
  const empty = required || value !== undefined ? '' : undefined;
  const selectedRule = model.rule;
  const useCalendar = selectedRule !== 'controller_start' && selectedRule !== 'custom';
  const useInterval = ['day', 'weekly', 'monthly'].includes(selectedRule);
  const issue = selectedRule === 'controller_start' && context.endRequired ? t('config-hron-startup-help')
    : selectedRule === 'weekly' && (model.time || required) && !model.days.length ? t('config-schedule-missing-days')
      : undefined;
  const changed = partial => {
    const next = { ...model, ...partial };
    setModel(next);
    clearFieldError?.(id);
    const encoded = writeScheduleTime(next) ?? empty;
    if (lastWritten.current !== encoded) {
      lastWritten.current = encoded;
      update(encoded);
    }
  };
  const options = timeZones.includes(model.zone) || !model.zone ? timeZones : [model.zone, ...timeZones];
  const calendarOnly = path[0] !== 'start' || path.length !== 2 || !startup;
  const timeId = id + '-time';
  const helpId = id + '-help';
  const messageProps = (fieldId, help) => {
    const error = fieldMessages?.has(fieldId);
    const description = [help, error && fieldId + '-error'].filter(Boolean).join(' ');
    return { 'aria-invalid': error || undefined, 'aria-describedby': description || undefined };
  };
  const fieldError = fieldId => fieldMessages?.has(fieldId) &&
    <p className="config-field-error" id={fieldId + '-error'}>{fieldMessages.get(fieldId)}</p>;
  return <fieldset>
    <legend>{name}</legend>
    <label>
      {t('config-schedule-frequency')}
      <select id={id} value={selectedRule} data-config-issue={issue} data-config-label={name}
        {...messageProps(id)}
        onChange={event => changed({ rule: event.target.value, expression: model.expression || value || '' })}>
        {rules.filter(rule => rule !== 'controller_start' || !calendarOnly).map(rule => <option key={rule} value={rule}
          disabled={rule === 'controller_start' && context.endRequired}>{t('config-schedule-frequency-' + rule.replaceAll('_', '-'))}</option>)}
      </select>
    </label>
    {fieldError(id)}
    {selectedRule === 'controller_start' && <p>{t('config-hron-startup-help')}</p>}
    {selectedRule === 'custom' && <div>
      <label>{name} <input id={timeId} type="text" value={model.expression} {...messageProps(timeId, helpId)}
        required={required} maxLength={expression?.maxLength} minLength={expression?.minLength}
        pattern={calendarOnly || context.endRequired ? '(?!controller_start$).+' : undefined}
        onChange={event => changed({ expression: event.target.value })} /></label>
      <p id={helpId}>{t('config-hron-help')}
        {calendarOnly && <> {t('config-hron-calendar-only-help')}</>}
      </p>
      {fieldError(timeId)}
    </div>}
    {useCalendar && <>
      {useInterval && <div><label>
        {t('config-schedule-interval-' + selectedRule)}
        <input id={id + '-interval'} type="number" min="1" step="1" {...messageProps(id + '-interval')} required={Boolean(model.time || required)}
          value={model.interval} onChange={event => changed({ interval: event.target.value })} />
      </label>{fieldError(id + '-interval')}</div>}
      {selectedRule === 'weekly' && <fieldset>
        <legend>{t('config-schedule-days')}</legend>
        {days.map(day => <label key={day}>
          <input type="checkbox" checked={model.days.includes(day)} onChange={event => {
            const selected = event.target.checked;
            changed({ days: days.filter(option => option === day ? selected : model.days.includes(option)) });
          }} />
          {t('config-schedule-' + day)}
        </label>)}
      </fieldset>}
      {selectedRule === 'monthly' && <div><label>
        {t('config-schedule-month-day')}
        <input id={id + '-day'} type="number" min="1" max="31" step="1" {...messageProps(id + '-day')} required={Boolean(model.time || required)}
          value={model.monthDay} onChange={event => changed({ monthDay: event.target.value })} />
      </label>{fieldError(id + '-day')}</div>}
      {selectedRule === 'once' && <div><label>
        {t('config-schedule-date')}
        <input id={id + '-date'} type="date" {...messageProps(id + '-date')} required={Boolean(model.time || required)}
          value={model.date} onChange={event => changed({ date: event.target.value })} />
      </label>{fieldError(id + '-date')}</div>}
      <div><label>{name} <input id={timeId} type="time" required={required} step="60" {...messageProps(timeId)}
        value={model.time} onChange={event => changed({ time: event.target.value })} /></label>{fieldError(timeId)}</div>
      <div><label>{t('config-schedule-zone')}
        <select value={model.zone} onChange={event => changed({ zone: event.target.value })}>
          <option value="">{t('config-schedule-local-zone')}</option>
          {options.map(zone => <option key={zone} value={zone}>{zone}</option>)}
        </select>
      </label></div>
    </>}
    {issue && <p>{issue}</p>}
  </fieldset>;
}
