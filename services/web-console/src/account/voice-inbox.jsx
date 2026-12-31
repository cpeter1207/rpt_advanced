import { useEffect, useState } from 'react';
import { ActionMenu } from '../configuration/action-menu.jsx';
import { SettingsModal } from '../configuration/modal.jsx';
import { Feedback, useRead } from '../configuration/resource.jsx';
import { HalError } from '../hal/client.js';
import { VoiceRecordingDialog } from './voice-recording.jsx';

const timestamp = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });


function MessageTable({ items, title, open, t }) {
  if (!items.length) return null;
  return <table>
    <caption>{title}</caption>
    <thead><tr><th scope="col">{t('voice-received')}</th><th scope="col">{t('voice-state')}</th>
      <th scope="col">{t('access-actions')}</th></tr></thead>
    <tbody>{items.map(item => {
      const { target, audio } = item;
      const date = timestamp.format(item.received_at_ms);
      return <tr key={target}><th scope="row">{date}</th><td>{t(item.unread ? 'voice-unread' : 'voice-read')}</td>
        <td><ActionMenu t={t} title={t('voice-actions', { date })} items={[
          { key: 'play', label: t('voice-play'), disabled: !audio, activate: () => open({ key: 'play', target, audio }) },
          ...(!item.saved ? [{ key: 'save', label: t('voice-keep'), activate: () => open({ key: 'save', target }) }] : []),
          { key: 'remove', label: t('voice-remove'), activate: () => open({ key: 'remove', target }) },
        ]} /></td>
      </tr>;
    })}</tbody>
  </table>;
}

function MessagePlayer({ src, t, onEnded }) {
  const [failed, setFailed] = useState(false);
  return <>
    <audio controls autoPlay src={src} onEnded={onEnded} onPlaying={() => setFailed(false)}
      onError={event => {
        const error = event.currentTarget.error;
        if (error && error.code !== MediaError.MEDIA_ERR_ABORTED) setFailed(true);
      }} />
    {failed && <p role="alert">{t('voice-playback-unavailable')}</p>}
  </>;
}

async function createMailboxSession(api, entry, url, body) {
  const reply = await api.write(entry, url, 'POST', { body });
  const target = api.links(reply, 'self')[0];
  if (!target) throw new HalError('invalid_response');
  return target;
}

export function VoiceInbox({ api, entry, t, onInboxChanged }) {
  const [session, setSession] = useState();
  const [opening, setOpening] = useState(true);
  const [requiresPin, setRequiresPin] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [change, setChange] = useState(0);
  const [error, setError] = useState();
  const [busy, setBusy] = useState(false);
  const [action, setAction] = useState();
  const [sent, setSent] = useState(false);
  const url = api.links(entry, 'rpt:voice-messaging')[0];
  const result = useRead(signal => session ? api.get(session, { signal }) : Promise.resolve(null), [api, session, change]);
  const inbox = result.data;
  const deposits = api.links(inbox, 'rpt:voice-deposits')[0];
  const items = (inbox?.body?._embedded?.items ?? []).flatMap(item => {
    const entry = { body: item, url: inbox.url };
    const target = api.links(entry, 'self')[0];
    if (!target || !Number.isFinite(item.received_at_ms)) return [];
    return [{ ...item, target, audio: api.links(entry, 'rpt:voice-audio')[0] }];
  });
  const inboxMessages = items.filter(item => !item.saved);
  const savedMessages = items.filter(item => item.saved);

  useEffect(() => {
    if (!opening || !url) return undefined;
    const controller = new AbortController();
    const { signal } = controller;
    async function open() {
      const schema = await api.requestSchema(entry, url, 'POST', { signal });
      signal.throwIfAborted();
      if (schema?.required?.includes('pin')) {
        setRequiresPin(true);
        return;
      }
      setRequiresPin(false);
      // If the operator leaves during creation, allow the POST to return its session URL for cleanup.
      const target = await createMailboxSession(api, entry, url, {});
      if (signal.aborted) void api.write(entry, target, 'DELETE').catch(() => {});
      else setSession(target);
    }
    void open().catch(failure => { if (!signal.aborted) setError(failure); });
    return () => controller.abort();
  }, [api, entry, url, opening, attempt]);

  useEffect(() => {
    if (!session) return undefined;
    return () => { void api.write(entry, session, 'DELETE').catch(() => {}); };
  }, [api, entry, session]);

  async function unlock(event) {
    event.preventDefault();
    const form = event.currentTarget;
    const pin = new FormData(form).get('pin');
    form.reset();
    setBusy(true);
    setError(undefined);
    try {
      setSession(await createMailboxSession(api, entry, url, { pin }));
    } catch (failure) {
      setError(failure);
    } finally {
      setBusy(false);
    }
  }

  async function update(operation, target) {
    setError(undefined);
    try {
      const { etag } = await api.get(target);
      await api.write(entry, target, operation === 'remove' ? 'DELETE' : 'PATCH', {
        etag,
        body: operation === 'remove' ? undefined : [{
          op: 'replace', path: operation === 'save' ? '/saved' : '/unread', value: operation === 'save',
        }],
      });
      setChange(value => value + 1);
      onInboxChanged();
    } catch (failure) {
      setError(failure);
    }
  }

  if (!session && requiresPin) return <form onSubmit={unlock}>
    <label>{t('access-mailbox-pin')}<input name="pin" type="password" pattern="[0-9]+" inputMode="numeric" required /></label>
    <button type="submit" disabled={busy || !url}>{t('voice-open')}</button>
    <Feedback error={error} t={t} />
  </form>;
  if (!session) return <>
    <Feedback error={error} t={t} denied="voice-mailbox-access" />
    {!opening || error ? <button type="button" disabled={!url} onClick={() => {
      setError(undefined);
      setOpening(true);
      setAttempt(value => value + 1);
    }}>{t(error ? 'console-retry' : 'voice-open')}</button> : <p>{t('access-loading')}</p>}
  </>;

  const open = next => {
    if (next.key === 'save') void update('save', next.target);
    else setAction(next);
  };
  return <>
    <button type="button" onClick={() => {
      setAction(undefined);
      setSession(undefined);
      setOpening(false);
      setError(undefined);
      setSent(false);
    }}>{t('voice-sign-out')}</button>
    {deposits && <button type="button" onClick={() => { setSent(false); setAction({ key: 'deposit' }); }}>{t('voice-deposit')}</button>}
    <Feedback error={error ?? result.error} t={t} />
    {sent && <p role="status">{t('voice-sent')}</p>}
    {!inbox && !result.error && <p>{t('access-loading')}</p>}
    {inbox && items.length === 0 && <p>{t('voice-empty')}</p>}
    <MessageTable items={inboxMessages} title={t('voice-inbox')} open={open} t={t} />
    <MessageTable items={savedMessages} title={t('voice-saved')} open={open} t={t} />
    {action?.key === 'deposit' && <VoiceRecordingDialog t={t} title={t('voice-deposit')} submitLabel={t('voice-send')}
      submit={(fields, { pcm }) => api.write(entry, deposits, 'POST', { body: { number: fields.get('number'), pcm_s16le_8000: pcm } })}
      close={sent => {
      setAction(undefined);
      setSent(sent);
      if (sent) {
        setChange(value => value + 1);
        onInboxChanged();
      }
    }}><label>{t('voice-destination')}<input required name="number" pattern="[0-9]+" inputMode="numeric" /></label>
    </VoiceRecordingDialog>}
    {action?.key === 'play' && <SettingsModal title={t('voice-play')} t={t} onClose={() => setAction(undefined)} showClose={false}>
      <MessagePlayer key={action.target} src={action.audio} t={t} onEnded={() => update('read', action.target)} />
      <Feedback error={error} t={t} />
      <button type="button" onClick={() => {
        const rows = [...inboxMessages, ...savedMessages];
        const index = rows.findIndex(item => item.target === action.target);
        const next = rows.slice(index + 1).find(item => item.audio);
        setAction(next && { key: 'play', target: next.target, audio: next.audio });
      }}>{t('voice-skip')}</button>
      <button type="button" onClick={() => setAction(undefined)}>{t('config-close-dialog')}</button>
    </SettingsModal>}
    {action?.key === 'remove' && <SettingsModal title={t('voice-remove')} t={t} onClose={() => setAction(undefined)} showClose={false}>
      <p>{t('voice-remove-confirmation')}</p>
      <button type="button" onClick={() => { void update('remove', action.target); setAction(undefined); }}>{t('voice-remove')}</button>
      <button type="button" onClick={() => setAction(undefined)}>{t('access-cancel')}</button>
    </SettingsModal>}
  </>;
}
