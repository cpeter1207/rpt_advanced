import { installFixture, port } from "./fixture.js"

export const collection = "/api/v1/webrtc/ports/" + port + "/sessions/"
export const member = collection + "fixture-boot/fixture-session/"
const candidates = member + "candidates/"
const status = "/api/v1/status/ports/" + port + "/"
const root = "/api/v1/"
const openapi = root + "openapi.json"
const requestBody = (schema = { type: "object" }) => ({ content: {
  "application/json": { schema },
} })

export async function installRadio(page, {
  statusSnapshot, denyMicrophone = false, protocolAccounts = false, steadyMicrophone = false,
  microphoneDevices,
} = {}) {
  const owner = root + "configuration/ports/" + port + "/";
  await installFixture(page, { statusSnapshot, resources: {
    ...(protocolAccounts && { [owner]: { id: port, configuration: { name: "2 m repeater" }, _links: {
      "rpt:status": { href: status }, "rpt:protocols": { href: owner + "protocols/" },
    } }, [owner + "protocols/"]: { _links: {} } }),
    [root]: { _links: Object.fromEntries(Object.entries({
      "rpt:site": root + "configuration/site/", "rpt:ports": root + "configuration/ports/",
      "rpt:status": root + "status/", describedby: openapi,
    }).map(([rel, href]) => [rel, { href }])) },
    [status]: { _links: {
      "rpt:status-snapshot": { href: root + "status/snapshot/?port=" + port },
      "rpt:webrtc-sessions": { href: collection },
    } },
    [openapi]: { paths: {
      [collection]: { post: { requestBody: requestBody({
        type: "object", properties: { direction: { enum: ["receive_only", "transceive"] } },
      }) } },
      [member]: { get: {}, put: { requestBody: requestBody() }, delete: {} },
      [candidates]: { get: {}, post: { requestBody: requestBody() } },
    } },
  } })

  await page.addInitScript(({ denyMicrophone, steadyMicrophone, microphoneDevices }) => {
    let peer, control, timing, answer, offeredDirection, audio, microphone, consolePeer
    const BrowserPeer = window.RTCPeerConnection
    if (BrowserPeer) {
      window.RTCPeerConnection = class extends BrowserPeer {
        constructor(...args) {
          super(...args)
          consolePeer ??= this
        }
      }
    }
    let local = [], generation = "1", grant = 0, microphoneRequests = 0
    let sentReady = false, blocked = false
    const requests = [], releases = [], leases = [], captureOptions = []
    if (microphoneDevices) Object.defineProperty(navigator.mediaDevices, "enumerateDevices", {
      value: async () => microphoneRequests ? microphoneDevices.map(deviceId => ({
        deviceId, label: deviceId, kind: "audioinput",
      })) : [],
    })
    const stream = (steady = false) => {
      audio ??= new AudioContext()
      audio.resume().catch(() => {})
      const oscillator = steady ? audio.createConstantSource() : audio.createOscillator()
      const gain = audio.createGain()
      const output = audio.createMediaStreamDestination()
      gain.gain.value = 0.04
      oscillator.connect(gain).connect(output)
      oscillator.start()
      return output.stream
    }
    Object.defineProperty(navigator.mediaDevices, "getUserMedia", {
      value: async options => {
        microphoneRequests++
        captureOptions.push(options)
        if (denyMicrophone && microphoneRequests === 1) {
          throw new DOMException("Fixture permission denial", "NotAllowedError")
        }
        const preferred = options.audio?.deviceId?.exact
        if (preferred && microphoneDevices && !microphoneDevices.includes(preferred)) {
          throw new DOMException("Fixture microphone unplugged", "NotFoundError")
        }
        const input = stream(steadyMicrophone)
        microphone = input.getAudioTracks()[0]
        return input
      },
    })
    const play = HTMLMediaElement.prototype.play
    HTMLMediaElement.prototype.play = function () {
      if (!this.muted && !blocked) {
        blocked = true
        return Promise.reject(new DOMException("Fixture autoplay policy", "NotAllowedError"))
      }
      return play.call(this)
    }
    function ready() {
      if (!sentReady && control?.readyState === "open" && timing?.readyState === "open") {
        control.send(JSON.stringify({ type: "ready", ice_generation: generation, binding: "fixture-binding" }))
        sentReady = true
      }
    }
    async function answerOffer(offer, direction) {
      local = []
      await peer.setRemoteDescription({ type: "offer", sdp: offer })
      if (direction) {
        const [transceiver] = peer.getTransceivers()
        transceiver.direction = direction === "receive_only" ? "sendonly" : "sendrecv"
        await transceiver.sender.replaceTrack(stream().getAudioTracks()[0])
      }
      const description = await peer.createAnswer()
      await peer.setLocalDescription(description)
      answer = description.sdp
    }
    window.radioFixture = {
      async accept({ offer, direction }) {
        peer = new RTCPeerConnection()
        offeredDirection = direction
        generation = "1"
        sentReady = false
        control = timing = null
        peer.addEventListener("icecandidate", ({ candidate }) => {
          if (candidate?.candidate) local.push(candidate.candidate)
          else if (!candidate) local.push(null)
        })
        peer.addEventListener("datachannel", ({ channel }) => {
          if (channel.label === "control") control = channel
          else timing = channel
          channel.addEventListener("open", ready)
          channel.addEventListener("message", ({ data }) => {
            const message = JSON.parse(data)
            if (channel === timing) leases.push(message)
            else if (message.type === "request_observed_talk") requests.push(message)
            else if (message.type === "release_talk") releases.push(message)
          })
          ready()
        })
        await answerOffer(offer, direction)
      },
      async restart({ offer, nextGeneration }) {
        generation = nextGeneration
        sentReady = false
        await answerOffer(offer)
        return answer
      },
      ready,
      setIceFailure(failed) {
        // Change the reported state while retaining the real peer for an ICE re-offer.
        if (failed) Object.defineProperty(consolePeer, "iceConnectionState", { configurable: true, value: "failed" })
        else delete consolePeer.iceConnectionState
        consolePeer.dispatchEvent(new Event("iceconnectionstatechange"))
      },
      async candidate(candidate) {
        await peer.addIceCandidate(candidate === null ? null : { candidate, sdpMid: peer.getTransceivers()[0].mid })
      },
      candidates: () => local.map((candidate, sequence) => ({ candidate, sequence })),
      answer: () => answer,
      close: () => peer?.close(),
      setMicrophoneDevices(devices, endTrack = false) {
        microphoneDevices = devices
        if (endTrack) {
          microphone.stop()
          microphone.dispatchEvent(new Event("ended"))
        }
        navigator.mediaDevices.dispatchEvent(new Event("devicechange"))
      },
      isMicrophoneStream: stream => stream.getAudioTracks().includes(microphone),
      isRemoteAudioStream: stream => stream.getAudioTracks().includes(consolePeer?.getReceivers()[0]?.track),
      grants: () => {
        const id = String(++grant)
        control.send(JSON.stringify({ type: "talk_granted", grant: id, epoch: id }))
      },
      receiveObservation: () => consolePeer?.getReceivers()[0]?.getSynchronizationSources()[0],
      async audioRtpPackets() {
        async function inboundPackets(connection) {
          let count = 0
          for (const report of (await connection.getStats()).values()) {
            if (report.type === "inbound-rtp" && report.kind === "audio") count += report.packetsReceived
          }
          return count
        }
        const [transmitted, received] = await Promise.all([inboundPackets(peer), inboundPackets(consolePeer)])
        return { transmitted, received }
      },
      sendAnchor() {
        const { source, rtpTimestamp } = this.receiveObservation()
        const reference = {
          binding: "fixture-binding", ssrc: source, epoch: "1", source_generation: "1",
          source_sample: String(rtpTimestamp), rtp_timestamp: String(rtpTimestamp),
        }
        control.send(JSON.stringify({ type: "anchor", reference }))
        return reference
      },
      observation: () => peer.getReceivers()[0]?.getSynchronizationSources()[0],
      observe() {
        const { source, rtpTimestamp } = this.observation()
        control.send(JSON.stringify({
          type: "observed_rtp", received_at_ns: "20000000", reference: {
            binding: "fixture-binding", ssrc: source, epoch: String(grant), source_generation: generation,
            rtp_timestamp: String(rtpTimestamp), source_sample: String(rtpTimestamp),
          },
        }))
      },
      state: () => {
        const output = consolePeer?.getSenders().find(sender => sender.track?.kind === "audio")?.track
        return { offeredDirection, microphoneRequests, captureOptions, microphoneEnabled: microphone?.enabled, requests, releases, leases,
          processedOutput: Boolean(output && output !== microphone), outputEnabled: Boolean(output?.enabled) }
      },
    }
  }, { denyMicrophone, steadyMicrophone, microphoneDevices })
  let generation = "1"
  const session = () => ({
    port_id: port, session_id: "fixture-session", ice_generation: generation, phase: "pending",
    _links: {
      self: { href: member }, "rpt:close": { href: member + "?ice_generation=" + generation },
      "rpt:webrtc-candidates": { href: candidates },
    },
  })
  await page.route("**" + collection + "**", async (route) => {
    const request = route.request()
    const url = new URL(request.url())
    if (url.pathname === collection && request.method() === "POST") {
      generation = "1"
      await page.evaluate(body => window.radioFixture.accept(body), request.postDataJSON())
      return route.fulfill({ status: 201, json: session() })
    }
    if (url.pathname === candidates) {
      if (request.method() === "POST") {
        await page.evaluate(candidate => window.radioFixture.candidate(candidate), request.postDataJSON().candidate)
      }
      const ordered = await page.evaluate(() => window.radioFixture.candidates())
      return route.fulfill({ json: { ice_generation: generation, candidates: ordered } })
    }
    if (url.pathname === member) {
      if (request.method() === "DELETE") {
        await page.evaluate(() => window.radioFixture.close())
        return route.fulfill({ json: { ...session(), phase: "closed" } })
      }
      if (request.method() === "PUT" && request.postDataJSON().action === "restart") {
        const { offer } = request.postDataJSON()
        generation = String(Number(generation) + 1)
        const answer = await page.evaluate(body => window.radioFixture.restart(body), { offer, nextGeneration: generation })
        return route.fulfill({ json: { ...session(), answer } })
      }
      const answer = await page.evaluate(() => window.radioFixture.answer())
      return route.fulfill({ json: { ...session(), answer } })
    }
    return route.fallback()
  })
}

export { port }
