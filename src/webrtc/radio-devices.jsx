import { useEffect, useId, useRef, useState } from "react"
import { readPreference, writePreference } from "./shortcut.js"
import { routeSpeaker, watchAudioDevices } from "./devices.js"

const systemDefault = { deviceId: "", label: "" }

function DeviceSelect({ name, devices, selected, unavailable, unnamed, onChange, disabled, busy, describedBy, t }) {
  return <label>{t(name)}{" "}
    <select value={selected} disabled={disabled} aria-disabled={busy || undefined} aria-describedby={describedBy}
      onChange={event => onChange(devices.find(device => device.deviceId === event.target.value) ?? systemDefault)}>
      <option value="">{t("radio-device-default")}</option>
      {selected && !devices.some(device => device.deviceId === selected) &&
        <option value={selected}>{unavailable}</option>}
      {devices.map(({ deviceId, label }, index) => <option key={deviceId} value={deviceId}>
        {label || t(unnamed, { index: index + 1 })}
      </option>)}
    </select>
  </label>
}

export function RadioDevices({ audio, microphoneId, microphoneState, onMicrophoneChange, onSpeakerChange, t }) {
  const media = globalThis.navigator?.mediaDevices
  const [devices, setDevices] = useState([])
  const [speaker, setSpeaker] = useState(() => ({ deviceId: audio.current?.sinkId ?? readPreference("rpt-console-speaker") ?? "", label: "" }))
  const [failed, setFailed] = useState(false)
  const [busy, setBusy] = useState(false)
  const switching = useRef(false)
  const issueId = useId()
  const issue = failed ? issueId : undefined
  // Capture permission can reveal device labels without emitting devicechange.
  const captured = microphoneState === "ready" || microphoneState === "muted"
  useEffect(() => watchAudioDevices(media, setDevices), [media, captured, speaker])

  const inputs = devices.filter(device => device.kind === "audioinput")
  const outputs = devices.filter(device => device.kind === "audiooutput")
  const canRoute = typeof globalThis.HTMLMediaElement?.prototype.setSinkId === "function"
  const canPrompt = canRoute && typeof media?.selectAudioOutput === "function"
  async function changeSpeaker(device) {
    if (switching.current) return
    switching.current = true
    setBusy(true)
    setFailed(false)
    const element = audio.current
    try {
      const selected = await routeSpeaker(element, media, device)
      if (audio.current === element) {
        writePreference("rpt-console-speaker", selected.deviceId)
        setSpeaker(selected)
        onSpeakerChange()
      }
    } catch {
      if (audio.current === element) setFailed(true)
    } finally {
      switching.current = false
      setBusy(false)
    }
  }

  return <fieldset><legend>{t("radio-devices")}</legend>
    <p><DeviceSelect name="radio-device-input" devices={inputs} selected={microphoneId}
      unavailable={t("radio-device-current-input")} unnamed="radio-device-unnamed-input"
      disabled={!inputs.length && !microphoneId} onChange={device => onMicrophoneChange(device.deviceId)} t={t} /></p>
    {canRoute && (outputs.length > 0 || speaker.deviceId) ? <p>
      <DeviceSelect name="radio-device-output" devices={outputs} selected={speaker.deviceId}
        unavailable={speaker.label || t("radio-device-current-output")} unnamed="radio-device-unnamed-output"
        busy={busy} describedBy={issue} onChange={changeSpeaker} t={t} />
    </p> : !canPrompt && <p>{t("radio-device-system-output")}</p>}
    {canPrompt && <button type="button" aria-disabled={busy} aria-describedby={issue} onClick={() => changeSpeaker()}>
      {t("radio-device-choose-output")}
    </button>}
    {failed && <p role="alert" id={issueId}>{t("radio-device-output-failed")}</p>}
  </fieldset>
}
