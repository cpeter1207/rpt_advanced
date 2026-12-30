import { ControlIcon } from "../icons.jsx";
import { useCallback, useEffect, useEffectEvent, useId, useImperativeHandle, useLayoutEffect, useRef, useState } from "react"
import { createPortal } from "react-dom"
import { RadioDevices, useRadioDevices } from "./radio-devices.jsx"
import { RadioSession } from "./session.js"
import { useSpeakerPlayback } from "./speaker-playback.js"
import { readPreference, writePreference, createTalkHold, loadShortcut, loadToggleTalk, shortcutFromKey, storeShortcut, storeToggleTalk, watchShortcut } from "./shortcut.js"

const idle = { phase: "idle", talk: "idle", microphone: "idle" }
const live = new Set(["connecting", "connected", "restarting", "lost"])
const phaseWarnings = new Set(["lost", "restarting", "unavailable", "denied", "unauthorized"])
const microphoneFailures = new Set(["denied", "unavailable", "ended"])
const receiveVolumePreference = "rpt-console-speaker-volume"
const transmitVolumePreference = "rpt-console-transmit-speaker-volume"

function loadVolume(preference, defaultLevel) {
  const saved = readPreference(preference)
  return /^(?:100|[1-9]?[0-9])$/.test(saved ?? "") ? Number(saved) : defaultLevel
}

/** Interactive browser audio and PTT for the currently selected HAL port. */
export function RadioConnection({ ref, api, entry, scope, portName, sessionsHref, t, onMedia, onUnauthorized, getIceServers, preferencesHost, minimized, onToggleMinimized,
  connectRequested, cancelConnectRequest, requestFailure, onOpen, onClose }) {
  const owner = useRef(null)
  const audio = useRef(null)
  const volumeControl = useRef(null)
  const connectionControl = useRef(null)
  const radioSizeControl = useRef(null)
  const talkControl = useRef(null)
  const shortcutControl = useRef(null)
  const title = useId()
  const shortcutHelp = useId()
  const [hold] = useState(() => createTalkHold(() => owner.current))
  const [shortcut, setShortcut] = useState(loadShortcut)
  const [recordingShortcut, setRecordingShortcut] = useState(false)
  const [toggleTalk, setToggleTalk] = useState(loadToggleTalk)
  const [state, setState] = useState(idle)
  const [playbackIssue, setPlaybackIssue] = useState(null)
  const [receiveVolume, setReceiveVolume] = useState(() => loadVolume(receiveVolumePreference, 100))
  const [transmitVolume, setTransmitVolume] = useState(() => loadVolume(transmitVolumePreference, 10))
  const [microphoneId, setMicrophoneId] = useState(() => readPreference("rpt-console-microphone") || "")

  const resetPlayout = useCallback(() => owner.current?.timeline.resetSamples(), [])
  const routing = useRadioDevices(audio, state.microphone, resetPlayout)
  const microphoneListed = routing.devices.some(device => device.kind === "audioinput" && device.deviceId === microphoneId)
  const microphoneRoute = routing.knowsMicrophones && !microphoneListed ? "" : microphoneId
  // The grant starts the media handshake. Keep the transmit level through the release fade.
  const transmitting = state.talk === "granted" || state.talk === "leased"
  const gain = (transmitting ? transmitVolume : receiveVolume) / 100
  const speakerPlayback = useSpeakerPlayback(state.stream, gain)
  const retryHandsetSpeaker = routing.retryHandsetSpeaker
  const bridged = speakerPlayback.bridge
  const playbackStream = bridged?.stream ?? (speakerPlayback.pending ? null : state.stream)
  const refreshSpeaker = routing.refresh
  const prepareSpeaker = () => refreshSpeaker(true)

  useEffect(() => { if (!preferencesHost) setRecordingShortcut(false) }, [preferencesHost])

  useEffect(() => watchShortcut(recordingShortcut ? "" : shortcut, hold), [hold, recordingShortcut, shortcut])
  useEffect(() => { void owner.current?.selectMicrophone(microphoneRoute) }, [microphoneRoute])

  useLayoutEffect(() => {
    setState(idle)
    return () => {
      hold.cancel()
      const session = owner.current
      owner.current = null
      session?.close()
    }
  }, [api, entry, hold, scope, sessionsHref])

  useEffect(() => {
    if (!state.receiver || !owner.current) return
    onMedia?.({ receiver: state.receiver, timeline: owner.current.timeline })
    return () => onMedia?.(null)
  }, [state.receiver, onMedia])

  async function play(button) {
    const element = audio.current
    const stream = element?.srcObject
    if (!stream) return
    try {
      await element.play()
      if (element.srcObject !== stream) return
      if (button && button.ownerDocument.activeElement === button) (volumeControl.current ?? talkControl.current)?.focus()
      setPlaybackIssue(null)
    } catch (error) {
      if (element.srcObject !== stream) return
      const blocked = error?.name === "NotAllowedError"
      if ((!blocked || button) && bridged?.stream === stream) {
        speakerPlayback.stop()
        return
      }
      if (!blocked && button && button.ownerDocument.activeElement === button) {
        (connectionControl.current ?? radioSizeControl.current)?.focus()
      }
      setPlaybackIssue(blocked ? "blocked" : "failed")
    }
  }

  useEffect(() => {
    audio.current.volume = bridged ? 1 : gain
  }, [bridged, gain])

  useEffect(() => {
    const element = audio.current
    setPlaybackIssue(null)
    element.srcObject = playbackStream ?? null
    if (playbackStream) {
      refreshSpeaker()
      resetPlayout()
      play()
    }
    return () => {
      element.pause()
      element.srcObject = null
    }
  }, [playbackStream, refreshSpeaker, resetPlayout])

  function disconnect() {
    hold.cancel()
    const session = owner.current
    if (session && !session.view().closed) session.close()
    else if (connectRequested) cancelConnectRequest?.()
  }

  useImperativeHandle(ref, () => ({ disconnect, prepareSpeaker }))

  function connect(event) {
    const current = owner.current
    const view = current?.view()
    if (view && !view.closed && live.has(view.phase)) return
    const session = new RadioSession({
      api, entry, scope, sessionsHref, getIceServers, onUnauthorized,
      onChange: value => {
        if (owner.current !== session) return
        if (value.closed || phaseWarnings.has(value.phase)) hold.forget("toggle")
        setState(value)
        if (value.closed) queueMicrotask(() => {
          // Retiring active talk can emit during close, before its final phase is set.
          if (owner.current !== session) return
          owner.current = null
          onClose?.(session.view().phase)
        })
      },
    })
    if (event) prepareSpeaker()
    onOpen?.()
    owner.current = session
    void session.selectMicrophone(microphoneRoute)
    session.connect("transceive")
  }

  function changeShortcut(value) {
    storeShortcut(value)
    setShortcut(value)
    setRecordingShortcut(false)
  }

  function recordShortcut(event) {
    if (!recordingShortcut) return
    if (event.key === "Escape") {
      event.preventDefault()
      setRecordingShortcut(false)
      return
    }
    const value = shortcutFromKey(event)
    if (!value || event.repeat) return
    event.preventDefault()
    changeShortcut(value)
  }

  const hasPort = Boolean(scope && scope !== "site")
  const compact = minimized
  const browserRtc = typeof globalThis.RTCPeerConnection === "function"
  const available = Boolean(sessionsHref && browserRtc)
  const startRequestedSession = useEffectEvent(connect)
  useEffect(() => {
    if (connectRequested && hasPort && available) startRequestedSession()
  }, [connectRequested, hasPort, available, scope, sessionsHref])

  const connected = !state.closed && live.has(state.phase)
  const canDisconnect = connected || connectRequested
  const phaseText = available ? t("radio-phase-" + state.phase) : ""
  const warningText = requestFailure ? t(requestFailure) : phaseWarnings.has(state.phase) ? phaseText : ""
  const microphoneFailed = microphoneFailures.has(state.microphone)
  const microphoneWarning = microphoneFailed || state.microphone === "muted"
  const microphoneText = t("radio-microphone-" + state.microphone)
  const talkWarning = state.talk === "expired"
  const talkText = t("radio-talk-" + state.talk)
  const stop = state.talk === "requested" || transmitting
  const talkConnected = !state.closed && state.phase === "connected"
  const talkEnabled = talkConnected && (stop || state.canTalk)
  const captureSupported = typeof globalThis.navigator?.mediaDevices?.getUserMedia === "function"
  const microphoneRetry = captureSupported && state.phase === "connected" && microphoneFailed

  return (
    <section aria-labelledby={title}>
      <h2 id={title} hidden={compact}>{t("radio-connection")}</h2>
      {!available && !compact && !connectRequested && !requestFailure && <p>{t(browserRtc ? "radio-no-session" : "radio-no-browser-rtc")}</p>}
      <p className={compact ? "radio-footer-phase" : undefined}>
        {!compact && !warningText && phaseText}<span aria-live="assertive">{warningText}</span>
      </p>
      <audio ref={audio} aria-hidden="true" />
      {preferencesHost && createPortal(<>
      <div>
        <p id={shortcutHelp}>{recordingShortcut ? t("radio-shortcut-record") : shortcut
          ? t("radio-shortcut-current", { shortcut: shortcut.replace(/^Control\+/u, "Ctrl+") })
          : t("radio-shortcut-disabled")}</p>
        <div className="radio-preference-shortcuts">
          <button ref={shortcutControl} type="button" aria-describedby={recordingShortcut ? shortcutHelp : undefined}
            onClick={() => setRecordingShortcut(true)} onKeyDown={recordShortcut}
            onBlur={() => setRecordingShortcut(false)}>
            {t("radio-change-shortcut")}
          </button>
          {shortcut && <button type="button" onClick={() => {
            changeShortcut("")
            shortcutControl.current?.focus()
          }}>
            {t("radio-disable-shortcut")}
          </button>}
        </div>
        <p><label><input className="hardware-switch" type="checkbox" checked={toggleTalk} onChange={event => {
          const enabled = event.target.checked
          hold.cancel()
          setToggleTalk(enabled)
          storeToggleTalk(enabled)
        }} /> {t("radio-toggle-ptt")}</label></p>
      </div>

      {browserRtc && <RadioDevices routing={routing} microphoneId={state.closed ? microphoneRoute : state.microphoneDeviceId ?? microphoneRoute} t={t}
        onMicrophoneChange={id => {
          setMicrophoneId(id)
          writePreference("rpt-console-microphone", id)
          void owner.current?.selectMicrophone(id)
        }} />}
        {[
          { label: "radio-volume", preference: receiveVolumePreference, volume: receiveVolume, setVolume: setReceiveVolume, ref: volumeControl },
          { label: "radio-transmit-volume", preference: transmitVolumePreference, volume: transmitVolume, setVolume: setTransmitVolume },
        ].map(({ label, preference, volume, setVolume, ref }) => (
          <p key={preference}><label>{t(label)}
            <input className="audio-level-control" ref={ref} type="range" min="0" max="100" step="1" value={volume}
              aria-valuetext={t("radio-volume-value", { volume })}
              onChange={event => {
                setVolume(Number(event.target.value))
                writePreference(preference, event.target.value)
              }} />
          </label></p>
        ))}
      </>, preferencesHost)}
      <div role="status">{state.stream && playbackIssue && <p>{t(playbackIssue === "blocked"
        ? "radio-autoplay-blocked" : "radio-playback-failed")}</p>}</div>
      {state.stream && (playbackIssue === "blocked" || speakerPlayback.waiting || retryHandsetSpeaker) && <button type="button" onClick={event => {
        retryHandsetSpeaker?.()
        speakerPlayback.resume()
        prepareSpeaker()
        void play(event.currentTarget)
      }}>
          {t(playbackIssue === "blocked" ? "radio-audio-play" : "radio-use-speaker")}
        </button>}

      {connected && <>
        <dl className={compact ? "radio-footer-readback" : undefined}>
          <dt hidden={compact && !microphoneWarning}>{t("radio-microphone")}</dt>
          <dd>{!compact && !microphoneWarning && microphoneText}<span role="status">{microphoneWarning && microphoneText}</span></dd>
          <dt hidden={compact && !talkWarning}>{t("radio-talk")}</dt>
          <dd>{!compact && !talkWarning && talkText}<span role="status">{talkWarning && talkText}</span></dd>
        </dl>
        {microphoneRetry && <p><button type="button" onClick={() => {
          talkControl.current?.focus()
          owner.current?.openMicrophone()
        }}>
          {t("radio-enable-microphone")}
        </button></p>}
      </>}
      <p hidden={compact || !connected}>{t(toggleTalk ? "radio-toggle-help" : "radio-hold-help")}</p>
      <div className={compact ? "radio-footer-controls" : undefined}>
        {compact && talkConnected && portName && <p className="radio-footer-status">{t("radio-footer-connected", { name: portName })}</p>}
        {!compact && (available || canDisconnect) && <button ref={connectionControl} type="button"
          onClick={canDisconnect ? disconnect : connect}>
          <ControlIcon name={canDisconnect ? "disconnect" : "connect"} />{t(canDisconnect ? "radio-disconnect" : "radio-connect")}
        </button>}
        {hasPort && <button ref={radioSizeControl} type="button" className={compact ? "radio-footer-expand" : undefined} onClick={onToggleMinimized}>
          <ControlIcon name={compact ? "up" : "down"} />{t(compact ? "console-expand-radio" : "console-minimize-radio")}
        </button>}
        <div role="application" className={compact ? "radio-footer-ptt" : undefined} aria-label={t("radio-ptt-keys")}><button ref={talkControl} type="button" className="radio-talk-control"
          disabled={!talkConnected} aria-disabled={!talkEnabled} data-engaged={stop || undefined}
          aria-pressed={toggleTalk ? stop && hold.owns("toggle") : undefined}
          onPointerDown={event => {
            if (toggleTalk || event.button !== 0 || !event.isPrimary ||
                !hold.start("pointer", event.pointerId)) return
            try {
              event.currentTarget.setPointerCapture(event.pointerId)
            } catch {
              hold.cancel("pointer", event.pointerId)
            }
          }}
          onPointerUp={event => hold.stop("pointer", event.pointerId)}
          onPointerCancel={event => hold.cancel("pointer", event.pointerId)}
          onLostPointerCapture={event => hold.cancel("pointer", event.pointerId)}
          onKeyDown={event => {
            if (toggleTalk || (event.key !== "Enter" && event.key !== " ") ||
                event.ctrlKey || event.altKey || event.metaKey) return
            event.preventDefault()
            if (!event.repeat) hold.start("button", event.key)
          }}
          onKeyUp={event => {
            if (toggleTalk || (event.key !== "Enter" && event.key !== " ")) return
            event.preventDefault()
            hold.stop("button", event.key)
          }}
          onBlur={() => hold.cancel()}
          onClick={event => {
            if (!toggleTalk) return
            if (hold.owns("toggle")) {
              hold.stop("toggle")
            } else if (state.canTalk) {
              event.currentTarget.focus()
              hold.start("toggle")
            }
          }}>
          <ControlIcon name="transmit" />{t("radio-push-to-talk")}
        </button></div>
      </div>
    </section>
  )
}
