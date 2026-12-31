import { useCallback, useEffect, useRef, useState } from "react"
import { readPreference, writePreference } from "./shortcut.js"
import { handsetSpeaker, routeSpeaker, speakerphone, watchAudioDevices } from "./devices.js"

const speakerPreference = "rpt-console-speaker"
const automatic = "automatic"
const systemDefault = { deviceId: "", label: "" }

export function useRadioDevices(audio, microphoneState, onSpeakerChange) {
  const media = globalThis.navigator?.mediaDevices
  const [{ devices, defaultOutput }, setCatalog] = useState({ devices: [], defaultOutput: undefined })
  const [appliedSinkId, setAppliedSinkId] = useState("")
  const [retry, setRetry] = useState(null)
  const [speaker, setSpeaker] = useState(() => {
    const deviceId = readPreference(speakerPreference)
    return deviceId === null ? null : { deviceId, label: "" }
  })
  const choice = useRef(speaker)
  const [failed, setFailed] = useState(false)
  const [busy, setBusy] = useState(false)
  const switching = useRef(false)
  const refreshPending = useRef(false)
  const lastListed = useRef("")
  const watcher = useRef(null)

  const apply = useCallback(async (device, manual) => {
    const element = audio.current
    if (switching.current || !element?.setSinkId) return
    switching.current = true
    setBusy(true)
    if (manual) setFailed(false)
    try {
      const selected = await routeSpeaker(element, media, device)
      if (audio.current !== element) return
      setAppliedSinkId(selected.deviceId)
      setRetry(null)
      if (manual) {
        writePreference(speakerPreference, selected.deviceId)
        choice.current = selected
        setSpeaker(selected)
        refreshPending.current = true
      } else if (choice.current?.deviceId === selected.deviceId) {
        setSpeaker(choice.current)
      }
      onSpeakerChange()
    } catch (error) {
      if (audio.current === element) {
        if (device?.deviceId && error?.name === "NotAllowedError") {
          const explicit = manual || choice.current?.deviceId === device.deviceId
          setRetry({ deviceId: device.deviceId, manual, explicit })
        }
        if (manual) setFailed(true)
        else if (choice.current?.deviceId === device.deviceId) {
          // Let the operator select the preferred output again after a denied restore.
          setSpeaker({ deviceId: element.sinkId ?? "", label: "" })
        }
      }
    } finally {
      switching.current = false
      setBusy(false)
      if (refreshPending.current) {
        refreshPending.current = false
        watcher.current?.refresh()
      }
    }
  }, [audio, media, onSpeakerChange])

  useEffect(() => {
    const observation = watchAudioDevices(media, (visible, defaultOutput, prepare) => {
      setCatalog({ devices: visible, defaultOutput })
      const element = audio.current
      if (!element?.setSinkId || (!prepare && !element.srcObject)) return
      if (switching.current) {
        refreshPending.current = true
        return
      }
      const outputs = visible.filter(device => device.kind === "audiooutput")
      const preferred = choice.current?.deviceId
      let device = systemDefault
      if (preferred) {
        device = outputs.find(output => output.deviceId === preferred)
        if (device) lastListed.current = preferred
        else if (outputs.length && lastListed.current === preferred) device = systemDefault
      } else if (preferred === undefined) {
        // An empty catalog can mean permission is still pending. Keep the current route.
        if (!outputs.length) return
        device = speakerphone(outputs, defaultOutput) ?? systemDefault
      }
      if (device && (element.sinkId ?? "") !== device.deviceId) void apply(device, false)
    })
    watcher.current = observation
    return () => {
      observation.stop()
      watcher.current = null
    }
  }, [apply, audio, media])

  // Capture permission can reveal output IDs without emitting devicechange.
  const captured = microphoneState === "ready" || microphoneState === "muted"
  useEffect(() => { if (captured) watcher.current?.refresh() }, [captured])

  // Pass true directly from Connect or Play on browsers that require a media gesture.
  const refresh = useCallback((prepare = false) => watcher.current?.refresh(prepare), [])
  function changeSpeaker(device) {
    setRetry(null)
    if (device !== null) return apply(device, true)
    if (switching.current) return
    writePreference(speakerPreference, null)
    choice.current = null
    setSpeaker(null)
    setFailed(false)
    return refresh(true)
  }
  const outputs = devices.filter(device => device.kind === "audiooutput")
  const builtIn = handsetSpeaker(outputs)
  const retryTarget = retry && (retry.explicit ? builtIn : speakerphone(outputs, defaultOutput))
  const retryHandsetSpeaker = retry && retryTarget?.deviceId === retry.deviceId
    ? () => apply(retryTarget, retry.manual) : null
  return { devices, speaker, busy, failed, handsetSpeaker: builtIn?.deviceId === appliedSinkId,
    retryHandsetSpeaker, changeSpeaker, refresh }
}

function DeviceSelect({ name, devices, selected, unavailable, unnamed, onChange, disabled, busy, auto, t }) {
  return <label>{t(name)}{" "}
    <select value={selected} disabled={disabled} aria-disabled={busy || undefined} onChange={event => {
      const id = event.target.value
      onChange(auto && id === automatic ? null : devices.find(device => device.deviceId === id) ?? systemDefault)
    }}>
      {auto && <option value={automatic}>{t("radio-device-automatic")}</option>}
      <option value="">{t("radio-device-default")}</option>
      {selected && !(auto && selected === automatic) && !devices.some(device => device.deviceId === selected) &&
        <option value={selected}>{unavailable}</option>}
      {devices.map(({ deviceId, label }, index) => <option key={deviceId} value={deviceId}>
        {label || t(unnamed, { index: index + 1 })}
      </option>)}
    </select>
  </label>
}

export function RadioDevices({ routing, microphoneId, onMicrophoneChange, t }) {
  const { devices, speaker, busy, failed, changeSpeaker } = routing
  const inputs = devices.filter(device => device.kind === "audioinput")
  const outputs = devices.filter(device => device.kind === "audiooutput")
  const canRoute = typeof globalThis.HTMLMediaElement?.prototype.setSinkId === "function"
  const canPrompt = canRoute && typeof globalThis.navigator?.mediaDevices?.selectAudioOutput === "function"

  return <fieldset><legend>{t("radio-devices")}</legend>
    <p><DeviceSelect name="radio-device-input" devices={inputs} selected={microphoneId}
      unavailable={t("radio-device-current-input")} unnamed="radio-device-unnamed-input"
      disabled={!inputs.length && !microphoneId} onChange={device => onMicrophoneChange(device.deviceId)} t={t} /></p>
    {canRoute && (outputs.length > 0 || speaker?.deviceId) ? <p>
      <DeviceSelect name="radio-device-output" devices={outputs} selected={speaker?.deviceId ?? automatic}
        unavailable={speaker?.label || t("radio-device-current-output")} unnamed="radio-device-unnamed-output"
        auto busy={busy} onChange={changeSpeaker} t={t} />
    </p> : !canPrompt && <p>{t("radio-device-system-output")}</p>}
    {canPrompt && <button type="button" aria-disabled={busy} onClick={() => changeSpeaker()}>
      {t("radio-device-choose-output")}
    </button>}
    {failed && <p role="alert">{t("radio-device-output-failed")}</p>}
  </fieldset>
}
