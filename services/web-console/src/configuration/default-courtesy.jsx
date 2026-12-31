import { useEffect, useRef, useState } from 'react';
import { ControlIcon } from '../icons.jsx';
import { strongValidator } from '../hal/client.js';
import { draftPatch, setField } from './authoring.js';
import { courtesyTonePresets } from './courtesy-tone-presets.js';
import { SettingsModal } from './modal.jsx';
import { Feedback } from './resource.jsx';

export async function readDefaultCourtesy(api, url, signal) {
  const settings = await api.get(url, { signal });
  const effective = await api.follow(settings, 'rpt:effective', { signal }).catch(() => signal.throwIfAborted());
  return {
    settings,
    sequence: effective?.body.effective?.courtesy_tone?.sequence ?? settings.body.configuration?.courtesy_tone?.sequence,
    level: effective?.body.effective?.courtesy_level_db ?? settings.body.configuration?.courtesy_level_db,
  };
}

export function DefaultCourtesyRow({ tone, api, entry, t, onSaved, returnFocusFallback }) {
  const [sequence, setSequence] = useState(tone.sequence);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);
  const action = useRef(null);
  useEffect(() => () => action.current?.abort(), []);

  if (!sequence) return null;
  const title = t('config-default-courtesy-name');
  const removeLabel = t('config-default-courtesy-remove');
  const preset = courtesyTonePresets.find(item => item.sequence === sequence);
  const dismiss = () => {
    if (action.current) return;
    setConfirming(false);
    setError(null);
  };
  const remove = async () => {
    if (action.current) return;
    const controller = new AbortController();
    action.current = controller;
    const { signal } = controller;
    setBusy(true);
    setError(null);
    try {
      const current = await readDefaultCourtesy(api, tone.settings.url, signal);
      signal.throwIfAborted();
      if (current.sequence !== sequence) {
        if (typeof current.sequence === 'string') setSequence(current.sequence);
        setError({ status: 412 });
        return;
      }

      const authored = { configuration: current.settings.body.configuration ?? {} };
      const silent = setField(authored, ['configuration', 'courtesy_tone', 'sequence'], '');
      const receipt = await api.write(entry, current.settings, 'PATCH', {
        etag: current.settings.etag, body: draftPatch(authored, silent), signal,
      });
      onSaved(receipt);
      const saved = await api.get(current.settings.url, { signal }).catch(() => undefined);
      signal.throwIfAborted();
      if (saved?.body.configuration?.courtesy_tone?.sequence !== '') {
        setError({ code: 'readback_failed' });
        return;
      }
      setSequence('');
    } catch (failure) {
      if (!signal.aborted) setError(failure);
    } finally {
      if (!signal.aborted) {
        action.current = null;
        setBusy(false);
      }
    }
  };

  return <>
    <tr>
      <th scope="row">{title}</th>
      <td>{t('config-default-courtesy-sources')}</td>
      <td>{preset && <>{t('config-courtesy-preset-' + preset.id)}{' · '}</>}{sequence}</td>
      <td>{tone.canRemove && strongValidator.test(tone.settings.etag ?? '') && <button type="button"
        aria-label={removeLabel} aria-haspopup="dialog" onClick={() => setConfirming(true)}>
        <ControlIcon name="remove" />{t('config-collection-remove')}
      </button>}</td>
    </tr>
    {confirming && <SettingsModal title={removeLabel} t={t} onClose={dismiss} returnFocusFallback={returnFocusFallback} showClose={false}>
      <p>{t('config-default-courtesy-remove-help')}</p>
      <Feedback error={error} t={t} />
      <button type="button" disabled={busy} onClick={() => void remove()}>
        <ControlIcon name="remove" />{t('config-collection-remove')}
      </button>{' '}
      <button type="button" disabled={busy} onClick={dismiss}>{t('config-cancel')}</button>
    </SettingsModal>}
  </>;
}
