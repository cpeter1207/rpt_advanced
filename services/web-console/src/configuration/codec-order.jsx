import { useId, useLayoutEffect, useRef, useState } from 'react';
import { schemaNode } from './authoring.js';

const customRate = 'custom-rate';
const maxRate = 48000;

export function CodecOrder({ schema, value, effective, update, context, optional = false }) {
  const { root, t, label, readOnly } = context;
  const id = useId();
  const [choice, setChoice] = useState('');
  const [rate, setRate] = useState('');
  const picker = useRef(null);
  const movedButton = useRef(null);
  const item = schemaNode(root, schema.items);
  const variants = (item.anyOf ?? [item]).map(node => schemaNode(root, node));
  const choices = variants.flatMap(node => node.enum ?? []);
  const custom = variants.some(node => node.type === 'string' && node.pattern?.startsWith('^slin@'));
  const codecs = value ?? effective ?? (optional ? undefined : schema.default) ?? [];
  const available = choices.filter(codec => !codecs.includes(codec));
  const rateHz = Number(rate);
  const validRate = Number.isInteger(rateHz) && rateHz >= 1 && rateHz <= maxRate;
  const linearCodec = rateHz === 8000 ? 'slin' : rateHz === 16000 ? 'slin16' : 'slin@' + rateHz;
  const selected = choice === customRate && validRate ? linearCodec : choice;
  const canAdd = Boolean(choice && (choice === customRate ? custom && validRate : available.includes(choice)) &&
    !codecs.includes(selected) && codecs.length < (schema.maxItems ?? Infinity));
  const codecName = codec => label({ key: 'codec', value: codec }) ?? codec;

  useLayoutEffect(() => {
    const button = movedButton.current;
    movedButton.current = null;
    if (button) (button.disabled ? button.parentElement.querySelector('[data-codec-move]:enabled') : button)?.focus();
  });

  function move(index, delta, button) {
    if (button.ownerDocument.activeElement === button) movedButton.current = button;
    const next = [...codecs];
    [next[index], next[index + delta]] = [next[index + delta], next[index]];
    update(next);
  }

  function add() {
    if (!canAdd) return;
    picker.current?.focus();
    update([...codecs, selected]);
    setChoice('');
    setRate('');
  }

  if (schema.type !== 'array' || (!choices.length && !custom)) return null;
  const fields = <>
    {optional && value === undefined && <p>{t('config-asl-codec-inherited')}</p>}
    <ol>
      {codecs.map((codec, index) => {
        const name = codecName(codec);
        return <li key={codec}>
          <span>{name}</span>
          {!readOnly && <div>
            <button type="button" data-codec-move disabled={index === 0}
              onClick={event => move(index, -1, event.currentTarget)}>{t('config-asl-codec-up', { name })}</button>{' '}
            <button type="button" data-codec-move disabled={index === codecs.length - 1}
              onClick={event => move(index, 1, event.currentTarget)}>{t('config-asl-codec-down', { name })}</button>{' '}
            <button type="button" disabled={codecs.length <= Math.max(1, schema.minItems ?? 1)} onClick={() => {
              picker.current?.focus();
              update(codecs.filter((_, item) => item !== index));
            }}>{t('config-asl-codec-remove', { name })}</button>
          </div>}
        </li>;
      })}
    </ol>
    {!readOnly && <div>
      <label htmlFor={id}>{t('config-asl-codec-choice')}</label>{' '}
      <select id={id} ref={picker} value={choice} onChange={event => setChoice(event.target.value)}>
        <option value="">{t('config-choose')}</option>
        {available.map(codec => <option key={codec} value={codec}>{codecName(codec)}</option>)}
        {custom && <option value={customRate}>{t('config-asl-codec-custom')}</option>}
      </select>{' '}
      {choice === customRate && <>
        <label htmlFor={id + '-rate'}>{t('config-asl-codec-rate')}</label>{' '}
        <input id={id + '-rate'} type="number" min={1} max={maxRate} value={rate} onChange={event => setRate(event.target.value)}
          onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); add(); } }} />{' '}
      </>}
      <button type="button" disabled={!canAdd} onClick={add}>{t('config-asl-codec-add')}</button>
      {optional && value !== undefined && <button type="button" onClick={() => {
        picker.current?.focus();
        update(undefined);
      }}>{t('config-asl-codec-inherit')}</button>}
    </div>}
  </>;
  return optional ? <details><summary>{t('config-asl-codecs')}</summary>{fields}</details> : fields;
}
