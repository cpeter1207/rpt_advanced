import { useState } from 'react';

const mhz = hz => (hz / 1_000_000).toFixed(4);
const inBand = (rx, tx) => [[134_000_000, 174_000_000], [400_000_000, 480_000_000]].some(([lower, upper]) =>
  rx >= lower && rx <= upper && tx >= lower && tx <= upper);
const tones = [67, 71.9, 74.4, 77, 79.7, 82.5, 85.4, 88.5, 91.5, 94.8, 97.4, 100, 103.5, 107.2, 110.9, 114.8, 118.8,
  123, 127.3, 131.8, 136.5, 141.3, 146.2, 151.4, 156.7, 162.2, 167.9, 173.8, 179.9, 186.2, 192.8, 203.5, 210.7, 218.1,
  225.7, 233.6, 241.8, 250.3];

export function isSa818(interfaceDetails) {
  return interfaceDetails?.selected_preset === 'shari' ||
    /^(?:SHARI(?: PiHat| PiXX)?|ClearNode|SA818[SVU]?|DRA818[UV]?)$/i.test(interfaceDetails?.usb_identity?.product?.trim() ?? '');
}

function Tone({ label, value, change, t }) {
  const dcs = !/^\d{4}$/.test(value);
  return <div>
    <label>{label}{' '}<select value={dcs ? 'dcs' : value} onChange={event => change(event.target.value === 'dcs' ? '023N' : event.target.value)}>
      <option value="0000">{t('config-rig-none')}</option>
      {tones.map((frequency, index) => <option value={String(index + 1).padStart(4, '0')} key={frequency}>
        {t('config-radio-setup-sa818-tone-hz', { frequency: frequency.toFixed(1) })}
      </option>)}
      <option value="dcs">{t('config-radio-setup-dcs')}</option>
    </select></label>
    {dcs && <label>{t('config-radio-setup-sa818-dcs-code')}{' '}<input value={value} maxLength={4} pattern="[0-7]{3}[NI]"
      onChange={event => change(event.target.value.toUpperCase())} /></label>}
  </div>;
}

export function Sa818Setup({ active, detected, devices, reading, readback, readbackStatus, uncertain, busy, simplex,
  select, read, program, useExisting, t }) {
  const [selected, setSelected] = useState('');
  const [edits, setEdits] = useState({});
  const device = reading?.device ?? (devices.length === 1 ? devices[0] : selected);
  const verified = Boolean(device && readbackStatus === 'verified' && readback?.device === device);
  const incompatible = simplex && (reading ? reading.offset_hz !== 0 : verified && readback.offset_hz !== 0);
  const accepted = Boolean(reading) && !incompatible && !uncertain;
  const defaults = reading ?? (verified ? readback : undefined);
  const { frequency, offset: enteredOffset, bandwidth, squelch, rxTone, txTone } = {
    frequency: defaults ? mhz(defaults.rx_hz) : '',
    offset: defaults ? mhz(defaults.offset_hz) : '0',
    bandwidth: defaults?.bandwidth ?? 'wide',
    squelch: defaults?.squelch ?? 4,
    rxTone: defaults?.rx_tone ?? '0000',
    txTone: defaults?.tx_tone ?? '0000',
    ...(!accepted && edits),
  };
  const offset = simplex ? '0.0000' : enteredOffset;
  const edit = (key, value) => setEdits(current => ({ ...current, [key]: value }));
  const rx = Math.round(Number(frequency) * 1_000_000);
  const delta = Math.round(Number(offset) * 1_000_000);
  const tx = rx + delta;
  const valid = /^\d{3}(?:\.\d{1,4})?$/.test(frequency) && /^[-+]?(?:\d+\.?\d{0,4}|\.\d{1,4})$/.test(offset) && inBand(rx, tx);
  const validTone = value => /^(?:\d{4}|[0-7]{3}[NI])$/.test(value);
  const fullGroup = { device, rx_hz: rx, offset_hz: delta, bandwidth, squelch, rx_tone: rxTone, tx_tone: txTone };

  return <fieldset>
    <legend>{t('config-radio-setup-sa818-frequencies')}</legend>
    {!detected && <label><input type="checkbox" checked={active} disabled={busy || Boolean(reading) || uncertain}
      onChange={event => select(event.target.checked)} />{t('config-radio-setup-sa818-use-radio')}</label>}
    {active && <>
      <fieldset disabled={busy || accepted}>
        <legend>{t('config-radio-setup-sa818-channel')}</legend>
        {devices.length > 0 && <label>{t('config-radio-setup-sa818-serial')}{' '}<select value={device} disabled={Boolean(reading)}
          onChange={event => setSelected(event.target.value)}>
          <option value="">{t('config-choose')}</option>
          {devices.map(path => <option key={path} value={path}>{path}</option>)}
        </select></label>}
        {devices.length > 0 && readbackStatus != null && <button type="button" disabled={!devices.includes(device)}
          onClick={() => read(device)}>{t('config-radio-setup-sa818-read')}</button>}{' '}
        <button type="button" disabled={!verified || !devices.includes(device) || uncertain || simplex && readback.offset_hz !== 0}
          onClick={() => useExisting(device)}>{t('config-radio-setup-sa818-existing')}</button>
        {verified && !reading && <p role="status">{t('config-radio-setup-sa818-read-verified', {
          receive: mhz(readback.rx_hz), transmit: mhz(readback.rx_hz + readback.offset_hz),
        })}</p>}
        {readbackStatus === 'unavailable' && !reading && <p role="status">{t('config-radio-setup-sa818-read-unavailable')}</p>}
        <label>{t('config-radio-setup-sa818-rx')}{' '}<input type="text" inputMode="decimal" value={frequency}
          onChange={event => edit('frequency', event.target.value)} /></label>
        <label>{t('config-radio-setup-sa818-offset')}{' '}<input type="text" inputMode="decimal" value={offset}
          readOnly={simplex} onChange={event => edit('offset', event.target.value)} /></label>
        <p>{valid ? t('config-radio-setup-sa818-tx', { frequency: mhz(tx) }) : t('config-radio-setup-sa818-band-help')}</p>
        {devices.length > 0 && <>
          <p>{t('config-radio-setup-sa818-group-help')}</p>
          <details>
            <summary>{t('config-radio-setup-sa818-group-settings')}</summary>
            <p>{t('config-radio-setup-sa818-software-tone')}</p>
            <label>{t('config-radio-setup-sa818-bandwidth')}{' '}<select value={bandwidth} onChange={event => edit('bandwidth', event.target.value)}>
              <option value="wide">{t('config-radio-setup-sa818-wide')}</option>
              <option value="narrow">{t('config-radio-setup-sa818-narrow')}</option>
            </select></label>
            <label>{t('config-radio-setup-sa818-squelch')}{' '}<select value={squelch} onChange={event => edit('squelch', Number(event.target.value))}>
              {Array.from({ length: 9 }, (_, level) => <option key={level} value={level}>{level}</option>)}
            </select></label>
            <Tone label={t('config-radio-setup-receive-tone')} value={rxTone} change={value => edit('rxTone', value)} t={t} />
            <Tone label={t('config-radio-setup-transmit-tone')} value={txTone} change={value => edit('txTone', value)} t={t} />
          </details>
          <button type="button" disabled={!valid || !devices.includes(device) || !validTone(rxTone) || !validTone(txTone)}
            onClick={() => program(fullGroup)}>{t('config-radio-setup-sa818-program')}</button>{' '}
        </>}
      </fieldset>
      {incompatible && <p role="status">{t('config-radio-setup-sa818-simplex-offset')}</p>}
      {uncertain && <p role="alert">{t('config-radio-setup-sa818-uncertain')}</p>}
      {accepted && <p role="status">{t(verified ? 'config-radio-setup-sa818-confirmed' : 'config-radio-setup-sa818-applied')}</p>}
    </>}
  </fieldset>;
}
