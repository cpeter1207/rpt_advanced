import { useEffect, useId, useLayoutEffect, useRef, useState } from "react"
import { RadioSession } from "./session.js"

const idle = { phase: "idle", talk: "idle", microphone: "idle" }
const live = new Set(["connecting", "connected", "restarting", "lost"])

/** Interactive browser audio and PTT for the currently selected HAL port. */
export function RadioConnection({ api, entry, scope, sessionsHref, t, onMedia, onUnauthorized, getIceServers }) {
  const owner = useRef(null)
  const pressedEnter = useRef(null)
  const audio = useRef(null)
  const microphoneStatus = useRef(null)
  const title = useId()
  const [state, setState] = useState(idle)
  const [playing, setPlaying] = useState(false)
  const [blocked, setBlocked] = useState(false)
  const [volume, setVolume] = useState(100)

  useLayoutEffect(() => {
    setState(idle)
    return () => {
      const session = owner.current
      owner.current = null
      session?.close()
    }
  }, [api, entry, scope, sessionsHref])

  useEffect(() => {
    if (!state.receiver || !owner.current) return
    onMedia?.({ receiver: state.receiver, timeline: owner.current.timeline })
    return () => onMedia?.(null)
  }, [state.receiver, onMedia])

  async function play() {
    const element = audio.current
    const stream = element?.srcObject
    if (!stream) return
    try {
      await element.play()
      if (element.srcObject === stream) setBlocked(false)
    } catch {
      if (element.srcObject === stream) setBlocked(true)
    }
  }

  useEffect(() => {
    const element = audio.current
    setBlocked(false)
    setPlaying(false)
    element.srcObject = state.stream ?? null
    if (state.stream) play()
    return () => {
      element.pause()
      element.srcObject = null
    }
  }, [state.stream])

  useEffect(() => { audio.current.volume = volume / 100 }, [volume])

  function connect(direction) {
    const current = owner.current
    if (current && !current.view().closed && live.has(current.view().phase)) {
      if (direction === current.view().direction) current.close()
      return
    }
    const session = new RadioSession({
      api, entry, scope, sessionsHref, getIceServers, onUnauthorized,
      onChange: value => { if (owner.current === session) setState(value) },
    })
    owner.current = session
    session.connect(direction)
  }

  const browserRtc = typeof globalThis.RTCPeerConnection === "function"
  const available = Boolean(sessionsHref && browserRtc)
  const connected = !state.closed && live.has(state.phase)
  const transceive = connected && state.direction === "transceive"
  const stop = ["requested", "granted", "leased"].includes(state.talk)
  const canToggle = stop || state.canTalk
  const microphoneRetry = state.phase === "connected" && ["denied", "unavailable", "ended"].includes(state.microphone)

  return (
    <section aria-labelledby={title}>
      <h2 id={title}>{t("radio-connection")}</h2>
      {available ? <div>
        <button type="button" disabled={connected && state.direction !== "receive_only"}
          onClick={() => connect("receive_only")}>
          {t(connected && state.direction === "receive_only" ? "radio-disconnect" : "radio-listen")}
        </button>
        <button type="button" disabled={connected && state.direction !== "transceive"}
          onClick={() => connect("transceive")}>
          {t(transceive ? "radio-disconnect" : "radio-connect-transmit")}
        </button>
      </div> : <p>{t(browserRtc ? "radio-no-session" : "radio-no-browser-rtc")}</p>}
      <p role="status">{available ? t("radio-phase-" + state.phase) : ""}</p>

      <audio ref={audio} aria-hidden="true" onPlaying={() => { setPlaying(true); setBlocked(false) }}
        onPause={() => setPlaying(false)} />
      {state.stream && <>
        <button type="button" onClick={() => playing ? audio.current.pause() : play()}>
          {t(playing ? "radio-audio-pause" : "radio-audio-play")}
        </button>
        {blocked && <p role="status">{t("radio-autoplay-blocked")}</p>}
        <p><label>{t("radio-volume")}
          <input type="range" min="0" max="100" step="1" value={volume}
            aria-valuetext={t("radio-volume-value", { volume })}
            onChange={event => setVolume(Number(event.target.value))} />
        </label></p>
      </>}

      {transceive && <>
        <dl>
          <dt>{t("radio-microphone")}</dt>
          <dd><span ref={microphoneStatus} role="status" tabIndex={-1}>{t("radio-microphone-" + state.microphone)}</span></dd>
          <dt>{t("radio-talk")}</dt>
          <dd><span role="status">{t("radio-talk-" + state.talk)}</span></dd>
        </dl>
        {microphoneRetry && <p><button type="button" onClick={() => {
          microphoneStatus.current?.focus()
          owner.current?.openMicrophone()
        }}>
          {t("radio-enable-microphone")}
        </button></p>}
        <p><button type="button" aria-disabled={!canToggle}
          onKeyDown={event => {
            if (event.key !== "Enter") return
            event.preventDefault()
            if (!event.repeat && canToggle) pressedEnter.current = { session: owner.current, stop }
          }}
          onKeyUp={event => {
            if (event.key !== "Enter") return
            event.preventDefault()
            const pressed = pressedEnter.current
            pressedEnter.current = null
            if (canToggle && pressed?.session === owner.current && pressed.stop === stop) event.currentTarget.click()
          }}
          onBlur={() => { pressedEnter.current = null }}
          onClick={() => {
            pressedEnter.current = null
            if (stop) owner.current?.stopTalk()
            else if (state.canTalk) owner.current?.startTalk()
          }}>
          {t(stop ? "radio-stop-transmitting" : "radio-start-transmitting")}
        </button></p>
      </>}

      {connected && <button type="button" aria-disabled={!state.canRestart}
        onClick={() => owner.current?.restart()}>
        {t("controller-ui-option-action-restart")}
      </button>}
    </section>
  )
}
