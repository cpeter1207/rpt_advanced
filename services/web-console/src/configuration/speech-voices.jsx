import { useEffect, useId, useRef, useState } from 'react';
import { SettingsModal } from './modal.jsx';
import { base64Bytes } from './file-encoding.js';

const providers = {
  sherpa: 'Sherpa', picotts: 'PicoTTS', 'espeak-ng': 'eSpeak NG',
  flite: 'Flite', rhvoice: 'RHVoice', dectalk: 'DECtalk',
};
const modelChunkBytes = 512 * 1024;

function useSpeechVoices(api, entry, target) {
  const [version, setVersion] = useState(0);
  const [result, setResult] = useState({});
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    api.get(target, { signal }).then(async collection => {
      const methods = await api.methods(entry, collection);
      signal.throwIfAborted();
      const data = (collection.body._embedded?.item ?? []).filter(item =>
        Object.hasOwn(providers, item.provider) && typeof item.model === 'string' &&
        typeof item.id === 'string' && typeof item.name === 'string');
      setResult({ data, collection, canUpload: methods.has('POST') && collection.body.upload_supported !== false });
    }).catch(() => { if (!signal.aborted) setResult({ error: true }); });
    return () => controller.abort();
  }, [api, entry, target, version]);
  return { ...result, refresh: () => setVersion(current => current + 1) };
}

function VoiceManager({ api, entry, catalog, close, t }) {
  const [model, setModel] = useState(null);
  const [config, setConfig] = useState(null);
  const [remove, setRemove] = useState(null);
  const [pending, setPending] = useState(null);
  const [error, setError] = useState(null);
  const [inputVersion, setInputVersion] = useState(0);
  const work = useRef(null);
  useEffect(() => () => work.current?.abort(), []);
  const run = async (activity, runTask) => {
    const controller = new AbortController();
    work.current = controller;
    setError(null);
    setPending(activity);
    try {
      await runTask(controller.signal);
    } catch (failure) {
      if (!controller.signal.aborted) {
        setError(failure.status === 409 && activity.operation === 'remove'
          ? 'config-speech-voice-in-use' : 'config-speech-voice-operation-failed');
      }
    } finally {
      if (!controller.signal.aborted) {
        setPending(null);
        catalog.refresh();
      }
    }
  };

  const upload = () => void run({ operation: 'upload', sent: 0, total: model.size }, async signal => {
    const modelConfig = JSON.parse(await config.text());
    const { collection } = catalog;
    let draft = await api.write(entry, collection, 'POST', { signal, body: {
      configuration: { name: model.name.slice(0, -5), bytes: model.size, model_config: modelConfig },
    } });
    const target = draft.location ?? api.links(draft, 'self')[0];
    if (!target) throw new Error('model_upload_missing');
    for (let offset = 0; offset < model.size; offset += modelChunkBytes) {
      signal.throwIfAborted();
      const chunk = new Uint8Array(await model.slice(offset, offset + modelChunkBytes).arrayBuffer());
      draft = await api.write(entry, target, 'PATCH', { signal, etag: draft.etag, body: [
        { op: 'test', path: '/offset', value: offset },
        { op: 'add', path: '/chunk', value: base64Bytes(chunk) },
      ] });
      setPending(current => ({ ...current, sent: offset + chunk.byteLength }));
    }
    if (draft.body?.ready !== true) throw new Error('model_upload_unfinished');
    setModel(null);
    setConfig(null);
    setInputVersion(version => version + 1);
  });

  const removeModel = voice => void run({ operation: 'remove' }, async signal => {
    const memberUrl = api.links({ body: voice, url: catalog.collection.url }, 'self')[0];
    if (!memberUrl) throw new Error('model_missing');
    const member = await api.get(memberUrl, { signal });
    await api.write(entry, member, 'DELETE', { etag: member.etag, signal });
    setRemove(null);
  });

  const managed = catalog.data?.filter(voice => voice.managed);
  const matches = model && config && config.name === model.name + '.json';
  return <SettingsModal title={t('config-speech-manage')} t={t} onClose={pending ? () => {} : close} showClose={false}>
    {catalog.canUpload && <fieldset key={inputVersion} disabled={Boolean(pending)}>
      <legend>{t('config-speech-upload-model')}</legend>
      <label>{t('config-speech-model-file')} <input type="file" accept=".onnx" onChange={event => {
        setModel(event.target.files[0] ?? null);
        setError(null);
      }} /></label>
      <label>{t('config-speech-model-config')} <input type="file" accept=".json" onChange={event => {
        setConfig(event.target.files[0] ?? null);
        setError(null);
      }} /></label>
      {model && config && !matches && <p>{t('config-speech-model-file-mismatch')}</p>}
      <button type="button" disabled={!matches || !model.size} onClick={upload}>{t('config-speech-upload')}</button>
    </fieldset>}
    {pending?.operation === 'upload' && <progress aria-label={t('config-speech-upload-progress')}
      value={pending.sent} max={pending.total} />}
    {error && <p role="alert">{t(error)}</p>}
    {managed?.length > 0 && <table>
      <caption>{t('config-speech-managed-models')}</caption>
      <thead><tr><th scope="col">{t('config-speech-model')}</th><th scope="col">{t('config-account-actions')}</th></tr></thead>
      <tbody>{managed.map(voice => <tr key={voice.id}>
        <th scope="row">{voice.ready ? voice.name : t('config-speech-model-draft', { name: voice.name })}</th>
        <td>{remove === voice.id
          ? <>
            <button type="button" disabled={Boolean(pending)} onClick={() => removeModel(voice)}>
              {t('config-speech-remove-model', { name: voice.name })}
            </button>{' '}
            <button type="button" disabled={Boolean(pending)} onClick={() => setRemove(null)}>{t('config-cancel')}</button>
          </>
          : <button type="button" disabled={Boolean(pending)} onClick={() => setRemove(voice.id)}>
            {t('config-collection-remove-name', { name: voice.name })}
          </button>}</td>
      </tr>)}</tbody>
    </table>}
    <button type="button" disabled={Boolean(pending)} onClick={close}>{t('config-close-dialog')}</button>
  </SettingsModal>;
}

export function SpeechVoiceSetting({ context, target, value, update, manage = false }) {
  const { api, entry, t, readOnly } = context;
  const catalog = useSpeechVoices(api, entry, target);
  const id = useId();
  const [managing, setManaging] = useState(false);
  const installed = (catalog.data ?? []).filter(voice => voice.ready);
  const current = installed.find(voice => voice.model === value);
  const provider = current?.provider ?? '';
  const choices = [...new Set(installed.map(voice => voice.provider))];
  return <div>
    <label htmlFor={id + '-provider'}>{t('config-speech-provider')}</label>{' '}
    <select id={id + '-provider'} value={provider} disabled={readOnly || !installed.length}
      onChange={event => {
        const selected = installed.find(voice => voice.provider === event.target.value);
        update(selected?.model, selected === undefined);
      }}>
      <option value="">{t(value && !current ? 'config-speech-voice-current' : 'config-speech-voice-default')}</option>
      {choices.map(key => <option key={key} value={key}>{providers[key]}</option>)}
    </select>
    {current && <div>
      <label htmlFor={id + '-model'}>{t(provider === 'sherpa' ? 'config-speech-model' : 'config-speech-voice')}</label>{' '}
      <select id={id + '-model'} value={current.id} disabled={readOnly}
        onChange={event => update(installed.find(voice => voice.id === event.target.value)?.model)}>
        {installed.filter(voice => voice.provider === provider).map(voice =>
          <option key={voice.id} value={voice.id}>{voice.name}</option>)}
      </select>
    </div>}
    {catalog.error && <p role="alert">{t('config-speech-voices-unavailable')}</p>}
    {manage && !readOnly && (catalog.canUpload || catalog.data?.some(voice => voice.managed)) &&
      <button type="button" aria-haspopup="dialog" onClick={() => setManaging(true)}>
      {t('config-speech-manage')}
    </button>}
    {managing && <VoiceManager {...{ api, entry, catalog, t }} close={() => setManaging(false)} />}
  </div>;
}
