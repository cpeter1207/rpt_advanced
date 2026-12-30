import { ControlIcon } from "../icons.jsx";
import { useEffect, useRef, useState } from 'react';
import { SettingsModal } from '../configuration/modal.jsx';
import { Feedback } from '../configuration/resource.jsx';
import { HalError } from '../hal/client.js';
import { startVoiceCapture } from './voice-capture.js';

export function VoiceRecordingDialog({ title, submitLabel, submit, close, t, children, alternate, alternateBusy = false,
  prepareCapture }) {
  const [soundFile, setSoundFile] = useState(Boolean(alternate));
  const [capturing, setCapturing] = useState(false);
  const [clip, setClip] = useState();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState();
  const active = useRef(true);
  const recorder = useRef();
  const recordingForm = useRef(null);
  const hasAlternate = Boolean(alternate);
  useEffect(() => {
    if (hasAlternate && !soundFile) recordingForm.current?.focus();
  }, [hasAlternate, soundFile]);
  useEffect(() => {
    active.current = true;
    return () => { active.current = false; recorder.current?.(); };
  }, []);

  function finished(recording) {
    recorder.current = undefined;
    setCapturing(false);
    setClip(recording || undefined);
  }

  async function record() {
    setBusy(true);
    setError(undefined);
    setClip(undefined);
    try {
      const options = await prepareCapture?.();
      if (!active.current) return;
      const stop = await startVoiceCapture(finished, options);
      if (!active.current) { stop(); return; }
      recorder.current = stop;
      setCapturing(true);
    } catch {
      if (active.current) setError(new HalError('capture_unavailable'));
    } finally {
      if (active.current) setBusy(false);
    }
  }

  async function save(event) {
    event.preventDefault();
    if (!clip || busy) return;
    setBusy(true);
    setError(undefined);
    try {
      await submit(new FormData(event.currentTarget), clip);
      close(true);
    } catch (failure) {
      setError(failure);
      setBusy(false);
    }
  }

  return <SettingsModal title={title} onClose={() => { if (!busy && !alternateBusy) close(false); }} t={t} showClose={false}>
    {hasAlternate && <>
      <div role="group" aria-label={t('config-message-section-sound')}>
        <button type="button" disabled={busy || alternateBusy} aria-pressed={soundFile} onClick={() => {
          if (capturing) finished(recorder.current?.());
          setSoundFile(true);
        }}>{t('config-message-section-sound')}</button>
        {soundFile && <button type="button" disabled={alternateBusy} onClick={() => {
          setSoundFile(false);
          if (!clip) void record();
        }}><ControlIcon name="record" />{t('voice-record')}</button>}
      </div>
      <div hidden={!soundFile}>{alternate}</div>
    </>}
    <form ref={recordingForm} tabIndex={hasAlternate ? -1 : undefined} hidden={soundFile} onSubmit={save}>
      {children}
      {capturing ? <button type="button" onClick={() => finished(recorder.current?.())}><ControlIcon name="stop" />{t('voice-stop-recording')}</button>
        : <button type="button" disabled={busy} onClick={record}><ControlIcon name="record" />{t(clip ? 'voice-record-again' : 'voice-record')}</button>}
      {error?.code === 'capture_unavailable' ? <p role="alert">{t('voice-capture-failed')}</p> : <Feedback error={error} t={t} />}
      <button type="submit" disabled={!clip || capturing || busy}><ControlIcon name="send" />{submitLabel}</button>
      <button type="button" disabled={busy} onClick={() => close(false)}>{t('config-dialog-discard')}</button>
    </form>
  </SettingsModal>;
}
