import { CandidateRound } from "./candidates.js"
import { rawMicrophoneAudio } from "./devices.js"
import { PlayoutTimeline } from "./playout.js"
import { coordinate, Talk } from "./talk.js"
import { createTransmitAudio, transmitRampMs } from "./transmit-audio.js"

const PROTOCOL = "rptadv.webrtc.v1"
const HANDSHAKE_TIMEOUT = 20_000
const AUTH_RENEW_INTERVAL = 30_000
const DISCONNECTED_GRACE = 5_000
const CONTROL_CLOSE_TIMEOUT = 250
const duplexAudioSession = "play-and-record"
const controlLimit = 4096
const usableIce = new Set(["connected", "completed"])

/** A port owns one browser peer, its signaling generation and its talk grant. */
export class RadioSession {
  #lifetime = new AbortController()
  #round
  #peer
  #audio
  #control
  #timing
  #session
  #phase = "connecting"
  #direction
  #track
  #stream
  #receiver
  #mic
  #transmitAudio
  #microphoneId = ""
  #capture
  #audioSessionPreference
  #micState = "idle"
  #sending = false
  #microphoneChange = 0
  #now
  #timer
  #talkTimer
  #releaseTimer
  #updating = false
  #closed = false

  timeline = new PlayoutTimeline()

  constructor({ api, entry, scope, sessionsHref, getIceServers, onChange, onUnauthorized, browser = {
    page: globalThis.document, window: globalThis.window, mediaDevices: globalThis.navigator?.mediaDevices,
    createPeer: config => new RTCPeerConnection(config),
    createAudioContext: () => new AudioContext(),
  } }) {
    Object.assign(this, { api, entry, scope, sessionsHref, getIceServers, onChange, onUnauthorized, browser })
    this.#now = () => performance.now()
    this.talk = new Talk({
      now: this.#now,
      control: message => this.#send(this.#control, message, controlLimit),
      timing: message => this.#send(this.#timing, message, 512),
      microphone: enabled => this.#sendMic(enabled),
      change: () => {
        // The controller uses the first RTP packet to observe the clock. Keep it silent.
        if (this.talk.state === "leased") this.#transmitAudio.rampTo(1)
        this.#emit()
      },
    })
  }

  view() {
    return {
      phase: this.#phase, direction: this.#direction, microphone: this.#micState,
      microphoneDeviceId: this.#microphoneId,
      closed: this.#closed, talk: this.talk.state,
      canTalk: this.#usable() && this.#micReady() && (this.talk.canStart() || this.#releaseTimer !== undefined),
      canRestart: Boolean(this.#session && !this.#updating && !this.#closed && this.#peer?.restartIce &&
        this.#control.readyState !== "closed" && this.#timing.readyState !== "closed"),
      receiver: this.#receiver, stream: this.#stream,
    }
  }

  #emit() { this.onChange?.(this.view()) }

  #send(channel, message, limit) {
    const body = JSON.stringify(message)
    if (channel?.readyState !== "open" || channel.bufferedAmount + body.length > limit) return false
    try {
      channel.send(body)
      return true
    } catch {
      return false
    }
  }

  async #initialIceServers(direction) {
    const signal = AbortSignal.any([this.#lifetime.signal, AbortSignal.timeout(HANDSHAKE_TIMEOUT)])
    // Other views can share HAL discovery. Cancel this radio's wait independently.
    const aborted = new Promise((_, reject) => { signal.onabort = () => reject(signal.reason) })
    try {
      signal.throwIfAborted()
      const schema = await Promise.race([
        this.api.requestSchema(this.entry, this.sessionsHref, "POST", { signal }), aborted,
      ])
      if (!schema?.properties?.direction?.enum?.includes(direction)) throw new Error("direction-unavailable")
      return await Promise.race([this.getIceServers?.({ scope: this.scope, signal }), aborted])
    } finally {
      signal.onabort = null
    }
  }

  async connect(direction) {
    this.#direction = direction
    this.#emit()
    const { page, window, mediaDevices, createPeer } = this.browser
    const { signal } = this.#lifetime
    try {
      const iceServers = await this.#initialIceServers(direction)
      if (this.#closed) return
      this.#peer = createPeer({ iceServers })
      this.#audio = this.#peer.addTransceiver("audio", {
        direction: direction === "receive_only" ? "recvonly" : "sendrecv",
      })
      this.#control = this.#peer.createDataChannel("control", { protocol: PROTOCOL, ordered: true })
      this.#timing = this.#peer.createDataChannel("timing", { protocol: PROTOCOL, ordered: false, maxPacketLifeTime: 100 })
      this.#control.addEventListener("message", event => this.#message(event.data), { signal })
      for (const channel of [this.#control, this.#timing]) {
        channel.addEventListener("open", () => this.#sync(), { signal })
        channel.addEventListener("closing", () => this.close("lost"), { signal })
        channel.addEventListener("close", () => this.close("lost"), { signal })
        channel.addEventListener("error", () => this.close("lost"), { signal })
      }
      this.#peer.addEventListener("track", event => {
        if (event.track.kind !== "audio") return
        this.#receiver = event.receiver
        this.timeline.track(event.receiver)
        this.#stream = event.streams[0] ?? new MediaStream([event.track])
        this.#emit()
      }, { signal })
      this.#peer.addEventListener("icecandidate", event => {
        const round = this.#round
        if (!round?.candidates.matchesOffer(this.#peer.localDescription?.sdp)) return
        round.candidates.gather(event, this.#peer.iceGatheringState === "complete")
      }, { signal })
      for (const event of ["iceconnectionstatechange", "connectionstatechange"]) {
        this.#peer.addEventListener(event, () => this.#sync(), { signal })
      }
      page?.addEventListener("visibilitychange", () => {
        if (page.hidden) this.talk.stop()
        this.#sync()
      }, { signal })
      window?.addEventListener("pagehide", () => this.close(), { signal })
      window?.addEventListener("blur", () => {
        if (this.#releaseTimer !== undefined) this.talk.stop()
      }, { signal })
      mediaDevices?.addEventListener?.("devicechange", () => this.timeline.resetSamples(), { signal })
      this.#timer = setInterval(() => this.#step(), 150)
      this.#talkTimer = setInterval(() => {
        if (this.#phase === "connected") this.timeline.observe(this.#now())
        if (this.#usable()) this.talk.tick()
      }, 25)
      await this.#offer("1")
    } catch (error) {
      this.#fail(error)
    }
  }

  async restart() {
    if (!this.view().canRestart) return
    const previous = this.#round.generation
    this.#round.abort.abort()
    this.talk.retire()
    this.timeline.clear()
    this.#phase = "restarting"
    this.#updating = true
    this.#emit()
    try {
      if (this.getIceServers) {
        const signal = AbortSignal.any([this.#lifetime.signal, AbortSignal.timeout(12_000)])
        const iceServers = await this.getIceServers({ scope: this.scope, signal })
        if (this.#closed) return
        this.#peer.setConfiguration({ ...this.#peer.getConfiguration(), iceServers })
      }
      this.#peer.restartIce()
      await this.#offer(String(coordinate(previous) + 1n), previous)
    } catch (error) {
      this.#fail(error)
    } finally {
      this.#updating = false
      if (this.#closed) this.#releaseSession()
    }
  }

  async #offer(generation, previous) {
    const round = {
      generation, candidates: new CandidateRound(generation), abort: new AbortController(),
      deadline: this.#now() + HANDSHAKE_TIMEOUT, renew: this.#now() + AUTH_RENEW_INTERVAL,
    }
    this.#round = round
    this.#updating = true
    let accepted = false
    try {
      const offer = await this.#peer.createOffer()
      if (this.#closed) return
      round.candidates.localOffer(offer.sdp)
      await this.#peer.setLocalDescription(offer)
      if (this.#closed) return
      if (this.#peer.iceGatheringState === "complete") round.candidates.gather({ candidate: null }, true)

      // Allow a pending owner reply to supply the precise close link even when
      // the user abandons its local peer. Bound the wait and actual write.
      const signal = AbortSignal.timeout(12_000)
      const result = previous
        ? await this.api.write(this.entry, this.#session.member, "PUT", {
          signal, body: { action: "restart", ice_generation: previous, offer: offer.sdp },
        })
        : await this.api.write(this.entry, this.sessionsHref, "POST", {
          signal, body: { direction: this.#direction, offer: offer.sdp },
        })
      this.#adopt(result, round)
      if (!this.#closed) await this.#answer(result, round)
      accepted = true
    } finally {
      this.#updating = false
      if (this.#closed) this.#releaseSession()
      else if (accepted) {
        this.#emit()
        this.#step()
      }
    }
  }

  #adopt(result, round) {
    const { body } = result
    const id = body?.session_id
    if (!id || (this.#session && id !== this.#session.id) || body.port_id !== this.scope ||
        body.ice_generation !== round.generation || !["pending", "active"].includes(body.phase)) {
      throw new Error("invalid-session")
    }
    const [member] = this.api.links(result, "self")
    const [candidates] = this.api.links(result, "rpt:webrtc-candidates")
    const [close] = this.api.links(result, "rpt:close")
    if (!member || !candidates || !close || (this.#session && member !== this.#session.member)) {
      throw new Error("invalid-session")
    }
    this.#session = { id, member, candidates, close }
  }

  async #answer(result, round) {
    if (!round.answer && typeof result.body.answer === "string" && result.body.answer.length <= 65_536) {
      await this.#peer.setRemoteDescription({ type: "answer", sdp: result.body.answer })
      if (this.#closed || this.#round !== round) return
      round.answer = true
      this.#sync()
    }
  }

  async #step() {
    const round = this.#round
    const session = this.#session
    if (!round || !session || this.#closed || this.#updating) return
    if (this.#recoverIfDue(round) || round.busy) return
    if (!round.ready && this.#now() >= round.deadline) {
      this.close("unavailable")
      return
    }
    round.busy = true
    const signal = AbortSignal.any([round.abort.signal, AbortSignal.timeout(8_000)])
    // A restart retires this round before it fetches new relay credentials.
    const current = () => this.#round === round && !round.abort.signal.aborted
    try {
      if (!round.answer || this.#now() >= round.renew) {
        const renew = this.#now() >= round.renew
        const result = renew ? await this.api.write(this.entry, session.member, "PUT", {
          signal, body: { action: "renew", ice_generation: round.generation },
        }) : await this.api.get(session.member, { signal })
        if (!current()) return
        this.#adopt(result, round)
        await this.#answer(result, round)
        if (renew) round.renew = this.#now() + AUTH_RENEW_INTERVAL
      }
      if (!round.answer || !current()) return
      const addCandidate = candidate => {
        if (!current()) return
        return this.#peer.addIceCandidate(candidate === null ? null : { candidate, sdpMid: this.#audio.mid })
      }
      let response
      for (let submitted = 0; current() && submitted < 8; submitted++) {
        const candidate = round.candidates.nextLocal()
        if (!candidate) break
        response = await this.api.write(this.entry, session.candidates, "POST", { signal, body: candidate })
        if (!current()) return
        round.candidates.acceptLocal()
      }
      if (!round.candidates.remoteComplete && current()) {
        response ??= await this.api.get(session.candidates, { signal })
        if (current()) await round.candidates.remote(response.body, addCandidate)
      }
    } catch (error) {
      if (current()) this.#fail(error)
    } finally {
      round.busy = false
    }
  }

  #message(data) {
    if (typeof data !== "string" || data.length > controlLimit) return
    let message
    try { message = JSON.parse(data) } catch { return }
    const round = this.#round
    if (message?.type === "ready" && message.ice_generation === round?.generation && !round.binding &&
        typeof message.binding === "string" && message.binding) {
      round.binding = message.binding
      this.#sync()
    } else if (message?.type === "anchor" && round?.binding && !round.abort.signal.aborted &&
        message.reference?.binding === round.binding) {
      // Ordered control can deliver the first anchor before the local timing channel opens.
      this.timeline.bind(message.reference)
    } else if (message?.type === "talk_granted" || message?.type === "observed_rtp") {
      if ((!this.#usable() || !this.#micReady() || !this.#transmitAudio?.running) &&
          ["requested", "granted", "leased"].includes(this.talk.state)) {
        this.talk.stop()
      }
      this.talk.receive(message)
    }
  }

  #micReady() {
    return this.#micState === "ready" && this.#mic?.readyState === "live" && !this.#mic.muted
  }

  #usable() {
    return !this.#closed && this.#phase === "connected" && !this.browser.page?.hidden &&
      usableIce.has(this.#peer?.iceConnectionState) && this.#control?.readyState === "open" && this.#timing?.readyState === "open"
  }

  #recoverIfDue(round) {
    if (round.recoverAt === undefined || this.#now() < round.recoverAt ||
        round.abort.signal.aborted || !this.#session || this.#updating) return false
    if (this.view().canRestart) void this.restart()
    else this.close("lost")
    return true
  }

  #sync() {
    if (this.#closed) return
    const ice = this.#peer?.iceConnectionState
    const transport = this.#peer?.connectionState
    const round = this.#round
    if (ice === "closed" || transport === "closed") {
      this.close("lost")
      return
    }
    const ready = usableIce.has(ice)
    const failed = ice === "failed" || transport === "failed"
    if (failed || ice === "disconnected" || transport === "disconnected" || (round?.ready && !ready)) {
      // Allow one recovery per outage. A restarted generation must prove readiness
      // before it may restart again; its handshake deadline handles sustained failure.
      if (round && !round.abort.signal.aborted && (round.generation === "1" || round.ready)) {
        this.#phase = "lost"
        this.talk.stop()
        this.timeline.resetSamples()
        if (failed) round.recoverAt = this.#now()
        else round.recoverAt ??= this.#now() + DISCONNECTED_GRACE
        if (this.#recoverIfDue(round)) return
      }
    } else if (ready && round && !round.abort.signal.aborted) {
      round.recoverAt = undefined
      if (round.answer && round.binding && this.#control?.readyState === "open" && this.#timing?.readyState === "open") {
        this.#phase = "connected"
        round.ready = true
        if (this.#direction === "transceive") {
          this.talk.ready(round.generation, round.binding)
          if (this.#micState === "idle" && !this.browser.page?.hidden) this.openMicrophone()
        }
      } else if (this.#phase === "lost") this.#phase = "connecting"
    }
    this.#emit()
  }

  async selectMicrophone(deviceId) {
    if (this.#closed || deviceId === this.#microphoneId) return
    this.#microphoneId = deviceId
    this.#capture?.abort()
    this.#micState = "idle"
    this.talk.stop()
    this.#transmitAudio?.close()
    this.#transmitAudio = undefined
    this.#mic?.stop()
    this.#mic = undefined
    await this.openMicrophone()
  }

  #preferDuplexAudioSession() {
    if (this.#audioSessionPreference) return
    try {
      const session = this.browser.window?.navigator?.audioSession
      const previous = session?.type
      if (!previous || previous === duplexAudioSession) return
      session.type = duplexAudioSession
      if (session.type === duplexAudioSession) this.#audioSessionPreference = { session, previous }
    } catch {
      // Audio routing is a browser preference. Capture can succeed without it.
    }
  }

  #restoreAudioSession() {
    const preference = this.#audioSessionPreference
    if (!preference) return
    this.#audioSessionPreference = undefined
    try {
      if (preference.session.type === duplexAudioSession) preference.session.type = preference.previous
    } catch {
      // Releasing capture must finish even if the browser refuses the change.
    }
  }

  async openMicrophone() {
    if (!this.#usable() || this.#direction !== "transceive" || this.#micState === "requesting" || this.#mic) return
    const capture = this.#capture = new AbortController()
    const { signal } = capture
    this.#micState = "requesting"
    this.#emit()
    let stream, context
    try {
      const media = this.browser.mediaDevices
      if (!media?.getUserMedia) throw new Error("microphone-unavailable")
      const audio = { ...rawMicrophoneAudio, echoCancellation: true }
      this.#preferDuplexAudioSession()
      const deviceId = this.#microphoneId
      try {
        stream = await media.getUserMedia({ audio: deviceId ? { ...audio, deviceId: { exact: deviceId } } : audio })
      } catch (error) {
        if (signal.aborted || !deviceId || !["NotFoundError", "OverconstrainedError"].includes(error?.name)) throw error
        this.#microphoneId = ""
        stream = await media.getUserMedia({ audio })
      }
      const [track] = stream.getAudioTracks()
      if (signal.aborted || track?.readyState !== "live") {
        for (const candidate of stream.getTracks()) candidate.stop()
        if (!signal.aborted) this.#micState = "unavailable"
      } else {
        context = this.browser.createAudioContext()
        const transmitAudio = createTransmitAudio(context, stream, track)
        this.#transmitAudio = transmitAudio
        this.#mic = track
        context.addEventListener("statechange", () => {
          if (!transmitAudio.running && this.#sending) this.talk.stop()
        }, { signal })
        transmitAudio.resume()
        track.addEventListener("ended", () => {
          capture.abort()
          this.talk.stop()
          transmitAudio.close()
          this.#transmitAudio = undefined
          this.#mic = undefined
          this.#micState = "ended"
          if (this.#microphoneId) {
            void this.selectMicrophone("")
            return
          }
          this.#restoreAudioSession()
          this.#emit()
        }, { once: true, signal })
        track.addEventListener("mute", () => {
          this.#micState = "muted"
          this.talk.stop()
        }, { signal })
        track.addEventListener("unmute", () => {
          this.#micState = "ready"
          this.#emit()
        }, { signal })
        this.#micState = track.muted ? "muted" : "ready"
      }
    } catch (error) {
      for (const track of stream?.getTracks() ?? []) track.stop()
      if (context) {
        if (this.#transmitAudio) this.#transmitAudio.close()
        else void context.close().catch(() => {})
        this.#transmitAudio = this.#mic = undefined
      }
      if (!signal.aborted) this.#micState = error?.name === "NotAllowedError" ? "denied" : "unavailable"
    }
    if (!signal.aborted && !this.#mic) this.#restoreAudioSession()
    this.#emit()
  }

  #sendMic(enabled) {
    if (!enabled) {
      this.#cancelRelease()
      this.#transmitAudio?.cut()
    }
    if (!this.#transmitAudio) return
    if (enabled === this.#sending) return
    if (enabled) this.#transmitAudio.enable()
    this.#sending = enabled
    const operation = ++this.#microphoneChange
    this.#audio.sender.replaceTrack(enabled ? this.#transmitAudio.track : null).catch(() => {
      if (!this.#closed && enabled && operation === this.#microphoneChange) this.talk.stop("expired")
    })
  }

  startTalk() {
    if (!this.view().canTalk) return false
    this.#transmitAudio.resume()
    if (this.#releaseTimer === undefined) return this.talk.start()
    this.#cancelRelease()
    this.#transmitAudio.rampTo(1)
    this.#emit()
    return true
  }

  #cancelRelease() {
    clearTimeout(this.#releaseTimer)
    this.#releaseTimer = undefined
  }

  stopTalk({ immediate = false } = {}) {
    if (immediate || !this.#usable() || this.talk.state !== "leased" || !this.#transmitAudio?.running) {
      this.talk.stop()
      return
    }
    if (this.#releaseTimer !== undefined) return
    this.#transmitAudio.rampTo(0)
    this.#releaseTimer = setTimeout(() => this.talk.stop(), transmitRampMs)
    this.#emit()
  }

  #fail(error) {
    if (this.#closed) return
    if (error?.code === "unauthorized" || error?.status === 401) {
      this.close("unauthorized")
      this.onUnauthorized?.()
    } else {
      this.close(error?.status === 403 ? "denied" : "unavailable")
    }
  }

  #releaseSession() {
    const session = this.#session
    if (!session) return
    this.#session = undefined
    this.api.write(this.entry, session.close, "DELETE", { signal: AbortSignal.timeout(4_000) }).catch(() => {})
  }

  close(phase = "idle") {
    if (this.#closed) return
    this.#closed = true
    this.#round?.abort.abort()
    this.#round = undefined
    this.talk.retire()
    this.#lifetime.abort()
    this.#capture?.abort()
    clearInterval(this.#timer)
    clearInterval(this.#talkTimer)
    this.#transmitAudio?.close()
    this.#transmitAudio = undefined
    this.#mic?.stop()
    this.#restoreAudioSession()
    this.#mic = this.#receiver = this.#stream = undefined
    this.#micState = "idle"
    this.timeline.clear()
    this.timeline.track(undefined)
    const peer = this.#peer
    const control = this.#control
    if (this.#direction === "transceive" && control?.readyState === "open") {
      // Close the ordered channel gracefully so it can send a queued release.
      // Microphone, lease renewal, and owner cleanup do not wait for this drain.
      const closePeer = () => {
        clearTimeout(deadline)
        control.removeEventListener("close", closePeer)
        peer.close()
      }
      const deadline = setTimeout(closePeer, CONTROL_CLOSE_TIMEOUT)
      control.addEventListener("close", closePeer)
      control.close()
    } else peer?.close()
    this.#peer = this.#audio = this.#control = this.#timing = undefined
    if (!this.#updating) this.#releaseSession()
    this.#phase = phase
    this.#emit()
  }
}
