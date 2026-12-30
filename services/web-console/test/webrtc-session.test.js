import assert from "node:assert/strict"
import test from "node:test"
import { RadioSession } from "../src/webrtc/session.js"
import { createHalClient } from "../src/hal/client.js"

class Channel extends EventTarget {
  readyState = "connecting"
  bufferedAmount = 0
  sent = []
  send(body) { this.sent.push(JSON.parse(body)) }
  receive(body) { this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(body) })) }
  close() { this.readyState = "closing" }
  finishClosing() {
    this.readyState = "closed"
    this.dispatchEvent(new Event("close"))
  }
}

class Peer extends EventTarget {
  iceConnectionState = "new"
  iceGatheringState = "new"
  channels = {}
  receivedCandidates = []
  direction = null
  restartIce() { this.restarted = true }
  getConfiguration() { return this.configuration }
  setConfiguration(configuration) { this.configuration = configuration }
  addTransceiver(_kind, { direction }) {
    this.direction = direction
    return { mid: "0", sender: { replaceTrack: track => this.replaceTrack(track) } }
  }
  async replaceTrack(track) { this.sending = track }
  createDataChannel(name, options) {
    return this.channels[name] = Object.assign(new Channel(), { options })
  }
  async createOffer() { return { type: "offer", sdp: "a=ice-ufrag:" + (this.restarted ? "two" : "one") + "\r\n" } }
  async setLocalDescription(offer) {
    const usernameFragment = this.restarted ? "two" : "one"
    this.localDescription = offer
    this.dispatchEvent(Object.assign(new Event("icecandidate"), {
      candidate: { candidate: "candidate:" + usernameFragment, usernameFragment },
    }))
    this.iceGatheringState = "complete"
    this.dispatchEvent(Object.assign(new Event("icecandidate"), { candidate: null }))
  }
  async setRemoteDescription(answer) {
    this.remoteDescription = answer
    for (const channel of Object.values(this.channels)) channel.readyState = "open"
    this.iceConnectionState = "connected"
    this.dispatchEvent(new Event("iceconnectionstatechange"))
  }
  async addIceCandidate(candidate) { this.receivedCandidates.push(candidate) }
  close() { this.closed = true }
}

class CaptureContext extends EventTarget {
  state = "running"
  currentTime = 0
  ramps = []
  values = []
  output = { enabled: false, stop() { this.ended = true } }

  createMediaStreamSource() {
    return { connect: node => node, disconnect() {} }
  }
  createGain() {
    return { connect: node => node, disconnect() {}, gain: {
      cancelScheduledValues() {},
      setValueAtTime: (value, time) => this.values.push({ value, time }),
      linearRampToValueAtTime: (gain, time) => this.ramps.push({ gain, time }),
    } }
  }
  createMediaStreamDestination() {
    return { stream: { getAudioTracks: () => [this.output] } }
  }
  async resume() { this.state = "running" }
  async close() { this.state = "closed" }
}

const pause = ms => new Promise(resolve => setTimeout(resolve, ms))
async function until(action) {
  let remaining = 200
  while (!action() && remaining-- > 0) await pause(5)
  assert.ok(action(), "browser fixture did not reach expected state")
}

function fixture(getIceServers) {
  const writes = []
  const peer = new Peer()
  const audioContexts = []
  let generation = "1", gets = 0, microphones = 0, hold
  const member = "/session/"
  const candidates = "/candidates/"
  const row = answer => ({ url: member, body: {
    session_id: "fixture-id", port_id: "port", ice_generation: generation, phase: "pending", answer,
    _links: { self: { href: member }, "rpt:close": { href: member + "?ice_generation=" + generation },
      "rpt:webrtc-candidates": { href: candidates } },
  } })
  const candidateRow = () => ({ body: {
    ice_generation: generation,
    candidates: [{ sequence: 0, candidate: "candidate:remote" }, { sequence: 1, candidate: null }],
  } })
  const track = Object.assign(new EventTarget(), { readyState: "live", stop() { this.readyState = "ended" } })
  const page = Object.assign(new EventTarget(), { hidden: false })
  const api = {
    links: (response, rel) => [response?.body?._links?.[rel]?.href].filter(Boolean),
    requestSchema: async () => ({ properties: { direction: { enum: ["receive_only", "transceive"] } } }),
    get: async target => target === candidates ? candidateRow() : row(++gets > 1 ? "remote-sdp" : undefined),
    async write(_entry, target, method, { body }) {
      writes.push({ target, method, body })
      if (method === "DELETE") return {}
      if (target === candidates) return candidateRow()
      if (body.action === "restart") { generation = "2"; return row("remote-restart") }
      if (hold) await hold
      return row()
    },
  }
  const owner = new RadioSession({
    api, entry: {}, scope: "port", sessionsHref: "/sessions/", getIceServers,
    browser: {
      page, window: new EventTarget(), createPeer: (configuration) => Object.assign(peer, { configuration }),
      createAudioContext() {
        const context = new CaptureContext()
        audioContexts.push(context)
        return context
      },
      mediaDevices: { getUserMedia: async () => { microphones++; return { getTracks: () => [track], getAudioTracks: () => [track] } } },
    },
  })
  return { owner, writes, peer, track, page, audioContexts, microphones: () => microphones, hold: pending => { hold = pending } }
}

test("initial radio setup settles on a deadline or disconnect before a peer exists", async (t) => {
  for (const stage of ["discovery", "credentials"]) {
    for (const cancel of [false, true]) {
      await t.test(stage + (cancel ? " disconnect" : " timeout"), async (t) => {
        const timeout = new AbortController()
        t.mock.method(AbortSignal, "timeout", () => timeout.signal)
        const delayed = Promise.withResolvers()
        const entered = Promise.withResolvers()
        let credentials = 0
        const { owner, peer, microphones, writes } = fixture(() => {
          credentials++
          entered.resolve()
          return delayed.promise
        })
        let shared
        if (stage === "discovery") {
          owner.api = createHalClient({ origin: "https://console.test", fetcher: () => {
            entered.resolve()
            return delayed.promise
          } })
          owner.entry = { body: { _links: { describedby: { href: "/openapi" } } } }
          shared = owner.api.methods(owner.entry, "/sessions/")
        }
        let settled = false
        const connection = owner.connect("transceive").then(() => { settled = true })
        try {
          await entered.promise
          if (cancel) owner.close()
          else timeout.abort(new DOMException("Setup timed out", "TimeoutError"))
          await new Promise(setImmediate)
          assert.equal(owner.view().phase, cancel ? "idle" : "unavailable")
          assert.equal(settled, true, "the radio must settle independently of the stalled dependency")
        } finally {
          owner.close()
          delayed.resolve(stage === "discovery" ? Response.json({ paths: { "/sessions/": { post: {
            requestBody: { content: { "application/json": { schema: { properties: {
              direction: { enum: ["transceive"] },
            } } } } },
          } } } }) : [])
          await connection
        }
        if (shared) assert.deepEqual(await shared, new Set(["POST"]))
        assert.equal(credentials, stage === "credentials" ? 1 : 0)
        assert.equal(peer.direction, null)
        assert.equal(microphones(), 0)
        assert.deepEqual(writes, [])
      })
    }
  }
})

test("receive-only handles a pending owner response and ordered trickle ICE without a microphone", async () => {
  const { owner, writes, peer, microphones } = fixture()
  try {
    await owner.connect("receive_only")
    await until(() => peer.remoteDescription?.sdp === "remote-sdp")
    assert.equal(peer.direction, "recvonly")
    assert.equal(peer.channels.control.options.protocol, "rptadv.webrtc.v1")
    assert.equal(peer.channels.timing.options.ordered, false)
    peer.channels.control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => peer.receivedCandidates.length === 2)
    assert.equal(owner.view().phase, "connected")
    assert.equal(microphones(), 0)
    assert.deepEqual(writes.filter(write => write.target === "/candidates/").map(write => write.body), [
      { ice_generation: "1", sequence: 0, candidate: "candidate:one" },
      { ice_generation: "1", sequence: 1, candidate: null },
    ])
  } finally {
    owner.close()
  }
  assert.equal(writes.at(-1).target, "/session/?ice_generation=1")
})

function receiverMeter(owner, anchor, end, now) {
  const correlation = { anchor, binding: anchor.binding, direction: "egress", track: "audio", quality: "valid" }
  const graph = { chain_id: "link:webrtc:binding:egress", graph_generation: "1",
    sample_rate_hz: 48000, media_correlation: correlation }
  const first = String(end - 4800)
  return owner.timeline.meter({
    chain_id: graph.chain_id, graph_generation: "1", stage_id: "opus_encoder_input", quality: "valid",
    audio_position: { rate_hz: 48000, source_generation: "1", end_sample: String(end) },
    media_correlation: { ...correlation, window: { first_sample: first, end_sample: String(end),
      first_rtp_timestamp: first, end_rtp_timestamp: String(end) } },
  }, graph, now)
}

test("an authorized playout anchor survives Ready arriving before the local timing channel opens", async (t) => {
  const credentials = Promise.withResolvers()
  const { owner, peer, microphones } = fixture()
  t.after(() => { owner.close(); credentials.resolve([]); peer.channels.control?.finishClosing() })
  t.mock.method(peer, "setRemoteDescription", async answer => {
    peer.remoteDescription = answer
    peer.channels.control.readyState = "open"
    peer.iceConnectionState = "connected"
    peer.dispatchEvent(new Event("iceconnectionstatechange"))
  })
  let now = 100
  t.mock.method(performance, "now", () => now)
  await owner.connect("transceive")
  await until(() => peer.remoteDescription)
  const { control, timing } = peer.channels
  const anchor = { binding: "binding", ssrc: 17, epoch: "1", source_generation: "1",
    source_sample: "48000", rtp_timestamp: "48000" }
  let source = { source: 17, timestamp: now, rtpTimestamp: 51840 }
  peer.dispatchEvent(Object.assign(new Event("track"), {
    track: { kind: "audio" }, streams: [{}], receiver: { getSynchronizationSources: () => [source] },
  }))
  const meter = () => receiverMeter(owner, anchor, 52800, now)
  const sendAnchor = reference => control.receive({ type: "anchor", reference })

  control.receive({ type: "ready", binding: "binding", ice_generation: "0" })
  sendAnchor(anchor)
  assert.equal(meter().quality, "unaligned")
  control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  sendAnchor({ ...anchor, binding: "another-session", epoch: "9" })
  sendAnchor(anchor)
  assert.equal(owner.view().phase, "connecting")
  assert.equal(owner.startTalk(), false)
  assert.equal(microphones(), 0)
  assert.deepEqual(control.sent, [])

  timing.readyState = "open"
  timing.dispatchEvent(new Event("open"))
  await until(() => owner.view().canTalk)
  assert.equal(meter().quality, "pending")
  now = 120
  source = { ...source, timestamp: now, rtpTimestamp: 52800 }
  assert.equal(meter().quality, "aligned")

  // Old control traffic can arrive while the next generation is fetching its ICE servers.
  owner.getIceServers = () => credentials.promise
  const restart = owner.restart()
  sendAnchor(anchor)
  assert.equal(meter().quality, "unaligned")
  credentials.resolve([])
  await restart
})

test("changing audio devices during listening requires fresh receiver observations for meter alignment", async (t) => {
  const { owner, peer, microphones } = fixture()
  const devices = Object.assign(new EventTarget(), owner.browser.mediaDevices)
  owner.browser.mediaDevices = devices
  let now = 100
  t.mock.method(performance, "now", () => now)
  t.after(() => owner.close())
  await owner.connect("receive_only")
  await until(() => peer.remoteDescription)
  const control = peer.channels.control
  control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  const anchor = { binding: "binding", ssrc: 17, epoch: "1", source_generation: "1",
    source_sample: "48000", rtp_timestamp: "48000" }
  let source = { source: 17, timestamp: now, rtpTimestamp: 51840 }
  peer.dispatchEvent(Object.assign(new Event("track"), {
    track: { kind: "audio" }, streams: [{}], receiver: { getSynchronizationSources: () => [source] },
  }))
  control.receive({ type: "anchor", reference: anchor })
  const meter = end => receiverMeter(owner, anchor, end, now)

  assert.equal(meter(52800).quality, "pending")
  now = 120
  source = { ...source, timestamp: now, rtpTimestamp: 52800 }
  assert.equal(meter(52800).quality, "aligned")
  now = 125
  devices.dispatchEvent(new Event("devicechange"))
  // The receiver still reports its last packet from before the device change.
  assert.deepEqual(meter(53760), { quality: "pending" })
  now = 140
  source = { ...source, timestamp: now, rtpTimestamp: 53760 }
  assert.deepEqual(meter(53760), { quality: "stale" })
  assert.deepEqual(meter(54720), { quality: "pending" })
  now = 160
  source = { ...source, timestamp: now, rtpTimestamp: 54720 }
  const restored = meter(54720)
  assert.equal(restored.quality, "aligned")
  assert.equal(restored.delivery, now)
  assert.equal(owner.view().phase, "connected")
  assert.equal(microphones(), 0)
})

test("a receive-only HAL schema prevents a transmit offer and microphone access", async () => {
  const { owner, peer, writes, microphones } = fixture(() => assert.fail("ICE is unnecessary for unsupported transmit"))
  owner.api.requestSchema = async () => ({ properties: { direction: { enum: ["receive_only"] } } })
  try {
    await owner.connect("transceive")
    assert.equal(owner.view().phase, "unavailable")
    assert.equal(owner.view().canTalk, false)
    assert.equal(peer.direction, null)
    assert.deepEqual(writes, [])
    assert.equal(microphones(), 0)
  } finally {
    owner.close()
  }
})

test("denied transmit admission closes the peer before asking for a microphone", async () => {
  const { owner, peer, microphones } = fixture()
  owner.api.write = async () => { throw Object.assign(new Error("transmit denied"), { status: 403 }) }
  owner.onUnauthorized = () => assert.fail("the console account is still authorized")
  try {
    await owner.connect("transceive")
    assert.equal(owner.view().phase, "denied")
    assert.equal(owner.view().canTalk, false)
    assert.equal(microphones(), 0)
    assert.equal(peer.closed, true)
  } finally {
    owner.close()
  }
})

test("invalid admission cannot apply an answer or use an unverified close link", async (t) => {
  const invalidFields = {
    session_id: undefined, port_id: "other-port", ice_generation: "2", phase: "expired",
  }
  const requiredLinks = ["self", "rpt:webrtc-candidates", "rpt:close"]
  for (const [name, change] of [
    ...Object.entries(invalidFields).map(([field, value]) => [field, body => { body[field] = value }]),
    ...requiredLinks.map(rel => [rel, body => { delete body._links[rel] }]),
  ]) {
    await t.test(name, async () => {
      const { owner, peer, writes, microphones } = fixture()
      const write = owner.api.write
      owner.api.write = async (...args) => {
        const result = await write(...args)
        if (args[1] === "/sessions/" && args[2] === "POST") {
          result.body.answer = "unverified-answer"
          change(result.body)
        }
        return result
      }
      try {
        await owner.connect("transceive")
        assert.equal(owner.view().phase, "unavailable")
        assert.equal(peer.remoteDescription, undefined)
        assert.equal(peer.closed, true)
        assert.equal(microphones(), 0)
        assert.deepEqual(writes.map(({ method }) => method), ["POST"])
      } finally {
        owner.close()
      }
    })
  }
})

test("an invalid restart retires only the previously verified owner", async (t) => {
  for (const [name, change] of [
    ["different session ID", body => { body.session_id = "other-session" }],
    ["different member link", body => { body._links.self.href = "/other-session/" }],
  ]) {
    await t.test(name, async () => {
      const { owner, peer, writes } = fixture()
      const write = owner.api.write
      owner.api.write = async (...args) => {
        const result = await write(...args)
        if (args[3].body?.action === "restart") {
          result.body._links["rpt:close"].href = "/other-session/?ice_generation=2"
          change(result.body)
        }
        return result
      }
      try {
        await owner.connect("receive_only")
        await until(() => peer.remoteDescription)
        const verifiedAnswer = peer.remoteDescription
        await owner.restart()
        assert.equal(owner.view().phase, "unavailable")
        assert.equal(peer.remoteDescription, verifiedAnswer)
        assert.equal(peer.closed, true)
        assert.deepEqual(writes.filter(({ method }) => method === "DELETE").map(({ target }) => target),
          ["/session/?ice_generation=1"])
      } finally {
        owner.close()
      }
    })
  }
})

test("an admitted session without Ready expires and retires its precise close link", async (t) => {
  let now = 0
  t.mock.method(performance, "now", () => now)
  const { owner, peer, writes, microphones } = fixture()
  try {
    await owner.connect("transceive")
    await until(() => peer.receivedCandidates.length === 2)
    assert.equal(owner.view().phase, "connecting")
    assert.equal(owner.view().canTalk, false)
    now = 20_000
    await until(() => owner.view().closed)
    assert.equal(owner.view().phase, "unavailable")
    assert.equal(microphones(), 0)
    assert.equal(writes.at(-1).method, "DELETE")
    assert.equal(writes.at(-1).target, "/session/?ice_generation=1")
  } finally {
    owner.close()
    peer.channels.control?.finishClosing()
  }
})

test("closing an in-flight offer retires the late admitted session", async () => {
  const { owner, hold, writes, peer, microphones } = fixture()
  let release
  hold(new Promise(resolve => { release = resolve }))
  const connect = owner.connect("transceive")
  await until(() => writes.length === 1)
  owner.close()
  release()
  await connect
  assert.equal(peer.closed, true)
  assert.equal(microphones(), 0)
  assert.equal(writes.at(-1).target, "/session/?ice_generation=1")
})

test("abandoned local offers do not request a controller session", async (t) => {
  for (const step of ["createOffer", "setLocalDescription"]) {
    await t.test(step, async (t) => {
      const { owner, peer, writes } = fixture()
      t.after(() => owner.close())
      const entered = Promise.withResolvers()
      const waiting = Promise.withResolvers()
      t.mock.method(peer, step, () => {
        entered.resolve()
        return waiting.promise
      })
      const connect = owner.connect("receive_only")
      await entered.promise
      owner.close()
      waiting.resolve({ type: "offer", sdp: "a=ice-ufrag:one\r\n" })
      await connect
      assert.equal(owner.view().closed, true)
      assert.deepEqual(writes, [])
    })
  }
})

test("disconnect while applying the remote answer cannot open the microphone or resume negotiation", async (t) => {
  const { owner, peer, writes, microphones } = fixture()
  const entered = Promise.withResolvers()
  const finish = Promise.withResolvers()
  t.mock.method(peer, "setRemoteDescription", () => {
    entered.resolve()
    return finish.promise
  })
  t.after(() => { owner.close(); finish.resolve() })
  await owner.connect("transceive")
  await entered.promise
  owner.close()
  finish.resolve()
  await new Promise(setImmediate)
  assert.equal(owner.view().closed, true)
  assert.equal(owner.view().canTalk, false)
  assert.equal(peer.closed, true)
  assert.equal(microphones(), 0)
  assert.deepEqual(writes.map(({ target, method }) => ({ target, method })), [
    { target: "/sessions/", method: "POST" },
    { target: "/session/?ice_generation=1", method: "DELETE" },
  ])
})

test("ICE restart ignores candidates from the previous description and a duplicate restart request", async (t) => {
  const { owner, peer, writes } = fixture()
  const entered = Promise.withResolvers()
  const finish = Promise.withResolvers()
  const offer = { type: "offer", sdp: "a=ice-ufrag:two\r\n" }
  t.after(() => { owner.close(); finish.resolve(offer); peer.channels.control?.finishClosing() })
  await owner.connect("receive_only")
  await until(() => peer.remoteDescription)
  peer.channels.control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  t.mock.method(peer, "createOffer", () => { entered.resolve(); return finish.promise })
  const restarting = owner.restart()
  await entered.promise
  await owner.restart()
  peer.dispatchEvent(Object.assign(new Event("icecandidate"), {
    candidate: { candidate: "candidate:outdated", usernameFragment: "one" },
  }))
  finish.resolve(offer)
  await restarting
  await until(() => writes.some(({ body }) => body?.candidate === "candidate:two"))
  assert.equal(writes.filter(({ body }) => body?.action === "restart").length, 1)
  assert.equal(writes.some(({ body }) => body?.candidate === "candidate:outdated"), false)
})

test("only audio tracks and bounded text control messages can activate the session", async (t) => {
  const { owner, peer } = fixture()
  t.after(() => owner.close())
  await owner.connect("receive_only")
  await until(() => peer.remoteDescription)
  const control = peer.channels.control
  const ready = { type: "ready", binding: "binding", ice_generation: "1" }
  control.dispatchEvent(new MessageEvent("message", { data: new Uint8Array([1]) }))
  control.receive({ ...ready, binding: "x".repeat(100_000) })
  assert.equal(owner.view().phase, "connecting")
  peer.dispatchEvent(Object.assign(new Event("track"), { track: { kind: "video" }, streams: [{ id: "video" }] }))
  assert.equal(owner.view().stream, undefined)
  control.receive(ready)
  assert.equal(owner.view().phase, "connected")
})

test("page hiding releases an active microphone and ICE restart requires a fresh Ready and action", async () => {
  const { owner, writes, peer, page, track, microphones, audioContexts } = fixture()
  try {
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    assert.equal(microphones(), 0)
    const control = peer.channels.control
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => owner.view().canTalk)
    assert.equal(microphones(), 1)
    owner.startTalk()
    control.receive({ type: "talk_granted", grant: "1", epoch: "1" })
    assert.equal(peer.sending, audioContexts.at(-1).output)
    page.hidden = true
    page.dispatchEvent(new Event("visibilitychange"))
    assert.equal(track.enabled, false)
    assert.deepEqual(control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
    page.hidden = false
    page.dispatchEvent(new Event("visibilitychange"))
    assert.equal(owner.view().canTalk, true)
    assert.equal(owner.view().talk, "idle")
    assert.equal(track.enabled, false)
    assert.equal(peer.sending, null)
    await owner.restart()
    assert.equal(writes.find(write => write.body?.action === "restart").body.ice_generation, "1")
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    assert.equal(owner.view().canTalk, false)
    control.receive({ type: "ready", binding: "binding", ice_generation: "2" })
    assert.equal(owner.view().canTalk, true)
    assert.equal(control.sent.filter(x => x.type === "request_observed_talk").length, 1)
  } finally {
    owner.close()
  }
})

test("a muted microphone cannot start another request; channel loss closes the owner", async () => {
  const { owner, peer, track } = fixture()
  try {
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    const control = peer.channels.control
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => owner.view().canTalk)
    track.muted = true
    track.dispatchEvent(new Event("mute"))
    assert.equal(owner.view().canTalk, false)
    owner.startTalk()
    assert.equal(control.sent.length, 0)
    control.dispatchEvent(new Event("close"))
    assert.equal(owner.view().closed, true)
    assert.equal(owner.view().phase, "lost")
  } finally {
    owner.close()
  }
})


test("an initially muted microphone requires a new talk action after unmute", async () => {
  const { owner, peer, track } = fixture()
  track.muted = true
  try {
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    const { control } = peer.channels
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => owner.view().microphone === "muted")
    assert.equal(owner.view().canTalk, false)
    owner.startTalk()
    assert.equal(control.sent.length, 0)

    track.muted = false
    track.dispatchEvent(new Event("unmute"))
    assert.equal(owner.view().microphone, "ready")
    assert.equal(owner.view().canTalk, true)
    assert.equal(control.sent.length, 0)
    assert.equal(track.enabled, false)
    owner.startTalk()
    assert.deepEqual(control.sent, [{ type: "request_observed_talk", ice_generation: "1" }])
  } finally {
    owner.close()
    peer.channels.control?.finishClosing()
  }
})

test("a failed control send leaves the talk request idle and retryable", async (t) => {
  const { owner, peer, track } = fixture()
  try {
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    const { control, timing } = peer.channels
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => owner.view().canTalk)

    const failed = t.mock.method(control, "send", () => {
      throw new DOMException("Fixture send failed", "OperationError")
    })
    owner.startTalk()
    assert.equal(failed.mock.callCount(), 1)
    assert.equal(owner.view().talk, "idle")
    assert.equal(owner.view().canTalk, true)
    assert.equal(track.enabled, false)
    assert.equal(peer.sending, undefined)
    assert.equal(timing.sent.length, 0)

    failed.mock.restore()
    owner.startTalk()
    assert.equal(owner.view().talk, "requested")
    assert.deepEqual(control.sent, [{ type: "request_observed_talk", ice_generation: "1" }])
  } finally {
    owner.close()
    peer.channels.control?.finishClosing()
  }
})

const captureOptions = { autoGainControl: false, echoCancellation: true, noiseSuppression: false, voiceIsolation: false }

test("Push to Talk resumes capture after autoplay denied it without sending before a grant", async (t) => {
  const { owner, peer, track, audioContexts } = fixture()
  t.after(() => owner.close())
  const createContext = owner.browser.createAudioContext
  let resumes = 0
  owner.browser.createAudioContext = () => {
    const context = createContext()
    context.state = "suspended"
    const resume = context.resume.bind(context)
    context.resume = async () => {
      if (++resumes === 1) throw new DOMException("Playback requires a gesture", "NotAllowedError")
      await resume()
    }
    return context
  }

  await owner.connect("transceive")
  await until(() => peer.remoteDescription)
  const { control } = peer.channels
  control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  await until(() => owner.view().canTalk)
  const context = audioContexts[0]
  assert.equal(context.state, "suspended")
  assert.equal(resumes, 1)
  assert.equal(track.enabled, false)

  assert.equal(owner.startTalk(), true)
  assert.equal(context.state, "running")
  assert.equal(resumes, 2)
  assert.equal(track.enabled, false)
  assert.equal(peer.sending, undefined)
  control.receive({ type: "talk_granted", grant: "1", epoch: "1" })
  assert.equal(peer.sending, context.output)
  assert.equal(track.enabled, true)
  assert.deepEqual(context.ramps, [])
})

test("microphone capture requests a duplex audio session and restores playback after disconnect", async (t) => {
  const { owner, peer, track } = fixture()
  t.after(() => { owner.close(); peer.channels.control?.finishClosing() })
  let type = "playback"
  const changes = []
  const audioSession = {
    get type() { return type },
    set type(value) { type = value; changes.push([value, track.readyState]) },
  }
  owner.browser.window.navigator = { audioSession }
  const media = owner.browser.mediaDevices
  const capture = media.getUserMedia
  const capturedTypes = []
  const acquire = t.mock.method(media, "getUserMedia", options => {
    capturedTypes.push(audioSession.type)
    return capture(options)
  })

  await owner.connect("transceive")
  await until(() => peer.remoteDescription)
  assert.deepEqual(changes, [])
  peer.channels.control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  await until(() => owner.view().canTalk)
  assert.deepEqual(capturedTypes, ["play-and-record"])
  assert.deepEqual(acquire.mock.calls[0].arguments, [{ audio: captureOptions }])
  await owner.openMicrophone()
  assert.deepEqual(changes, [["play-and-record", "live"]])
  assert.equal(peer.sending, undefined)

  owner.close()
  assert.deepEqual(changes, [["play-and-record", "live"], ["playback", "ended"]])
})

test("a browser may refuse the audio-session preference without denying capture", async (t) => {
  for (const refusal of ["exception", "unchanged route"]) await t.test(refusal, async (t) => {
    const { owner, peer } = fixture()
    t.after(() => { owner.close(); peer.channels.control?.finishClosing() })
    const choices = []
    owner.browser.window.navigator = { audioSession: {
      get type() { return "auto" },
      set type(value) {
        choices.push(value)
        if (refusal === "exception") throw new DOMException("Fixture preference denied", "NotAllowedError")
      },
    } }

    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    peer.channels.control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => owner.view().canTalk)
    owner.close()
    assert.deepEqual(choices, ["play-and-record"])
  })
})

test("disconnect preserves a newer audio-session choice made outside the radio", async (t) => {
  const { owner, peer } = fixture()
  t.after(() => owner.close())
  const audioSession = { type: "playback" }
  owner.browser.window.navigator = { audioSession }
  await owner.connect("transceive")
  await until(() => peer.remoteDescription)
  peer.channels.control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  await until(() => owner.view().canTalk)
  assert.equal(audioSession.type, "play-and-record")
  audioSession.type = "ambient"
  owner.close()
  assert.equal(audioSession.type, "ambient")
})

test("selecting a microphone before connecting waits for transceive admission", async (t) => {
  const { owner, peer } = fixture()
  t.after(() => owner.close())
  const acquire = t.mock.method(owner.browser.mediaDevices, "getUserMedia")
  await owner.selectMicrophone("usb")
  await owner.connect("transceive")
  await until(() => peer.remoteDescription)
  assert.equal(acquire.mock.callCount(), 0)
  peer.channels.control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  await until(() => owner.view().canTalk)
  assert.deepEqual(acquire.mock.calls[0].arguments, [{ audio: { ...captureOptions, deviceId: { exact: "usb" } } }])
})

test("changing an active microphone releases talk and retires the old track before capture", async (t) => {
  const { owner, peer, track, audioContexts } = fixture()
  t.after(() => owner.close())
  await owner.connect("transceive")
  await until(() => peer.remoteDescription)
  const { control, timing } = peer.channels
  control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  await until(() => owner.view().canTalk)
  owner.startTalk()
  control.receive({ type: "talk_granted", grant: "1", epoch: "1" })
  assert.equal(peer.sending, audioContexts.at(-1).output)

  const replacement = Object.assign(new EventTarget(), { readyState: "live", stop() { this.readyState = "ended" } })
  const acquire = t.mock.method(owner.browser.mediaDevices, "getUserMedia", async () => {
    assert.deepEqual(control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
    assert.equal(track.enabled, false)
    assert.equal(track.readyState, "ended")
    assert.equal(peer.sending, null)
    assert.equal(audioContexts[0].state, "closed")
    assert.equal(audioContexts[0].output.ended, true)
    return { getAudioTracks: () => [replacement], getTracks: () => [replacement] }
  })
  await owner.selectMicrophone("headset")
  assert.deepEqual(acquire.mock.calls[0].arguments, [{ audio: { ...captureOptions, deviceId: { exact: "headset" } } }])
  track.dispatchEvent(new Event("ended"))
  track.dispatchEvent(new Event("mute"))
  assert.equal(owner.view().canTalk, true)
  assert.equal(owner.view().talk, "idle")
  assert.equal(replacement.enabled, false)
  assert.deepEqual(timing.sent, [])
  assert.equal(control.sent.length, 2)

  await owner.selectMicrophone("headset")
  assert.equal(acquire.mock.callCount(), 1)
  assert.equal(replacement.readyState, "live")
  owner.close()
  await owner.selectMicrophone("previous")
  assert.equal(acquire.mock.callCount(), 1)
  assert.equal(owner.view().microphoneDeviceId, "headset")
})

test("a superseded microphone acquisition cannot replace or deny the current device", async (t) => {
  for (const denied of [false, true]) await t.test(denied ? "late denial" : "late capture", async (t) => {
    const { owner, peer, track } = fixture()
    t.after(() => owner.close())
    const first = Promise.withResolvers()
    const media = owner.browser.mediaDevices
    const current = media.getUserMedia
    const audioSession = { type: "auto" }
    owner.browser.window.navigator = { audioSession }
    media.getUserMedia = () => first.promise
    await owner.selectMicrophone("previous")
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    peer.channels.control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    assert.equal(owner.view().microphone, "requesting")
    const acquire = t.mock.method(media, "getUserMedia", current)
    await owner.selectMicrophone("")
    assert.deepEqual(acquire.mock.calls[0].arguments, [{ audio: captureOptions }])
    assert.equal(owner.view().canTalk, true)
    const stale = { stopped: false, readyState: "live", stop() { this.stopped = true } }
    if (denied) first.reject(new DOMException("denied", "NotAllowedError"))
    else first.resolve({ getAudioTracks: () => [stale], getTracks: () => [stale] })
    await new Promise(setImmediate)
    assert.equal(stale.stopped, !denied)
    assert.equal(owner.view().canTalk, true)
    assert.equal(audioSession.type, "play-and-record")
    assert.equal(track.enabled, false)
    assert.deepEqual(peer.channels.control.sent, [])
  })
})

test("microphone permission can be retried without starting a talk request", async () => {
  const { owner, peer, track } = fixture()
  const audioSession = { type: "auto" }
  owner.browser.window.navigator = { audioSession }
  const getUserMedia = owner.browser.mediaDevices.getUserMedia
  owner.browser.mediaDevices.getUserMedia = async () => {
    throw new DOMException("Fixture permission denial", "NotAllowedError")
  }
  try {
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    const { control, timing } = peer.channels
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => owner.view().microphone === "denied")
    assert.equal(audioSession.type, "auto")
    assert.equal(owner.view().phase, "connected")
    assert.equal(owner.view().canTalk, false)
    owner.startTalk()
    assert.deepEqual(control.sent, [])

    owner.browser.mediaDevices.getUserMedia = getUserMedia
    await owner.openMicrophone()
    assert.equal(owner.view().microphone, "ready")
    assert.equal(audioSession.type, "play-and-record")
    assert.equal(owner.view().canTalk, true)
    assert.equal(track.enabled, false)
    assert.deepEqual(control.sent, [])
    assert.deepEqual(timing.sent, [])
  } finally {
    owner.close()
  }
})

test("a microphone that ends during acquisition can be retried on the same transceive session", async (t) => {
  const { owner, peer, track } = fixture()
  t.after(() => { owner.close(); peer.channels.control?.finishClosing() })
  const permission = Promise.withResolvers()
  const media = owner.browser.mediaDevices
  const capture = media.getUserMedia
  const acquire = t.mock.method(media, "getUserMedia", () => permission.promise)
  await owner.connect("transceive")
  await until(() => peer.remoteDescription)
  const { control, timing } = peer.channels
  control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  assert.equal(owner.view().microphone, "requesting")

  const interrupted = Object.assign(new EventTarget(), { readyState: "live", stop() { this.readyState = "ended" } })
  permission.resolve({ getAudioTracks: () => [interrupted], getTracks: () => [interrupted] })
  // The device disconnects before the resumed acquisition can attach track listeners.
  interrupted.readyState = "ended"
  interrupted.dispatchEvent(new Event("ended"))
  await new Promise(setImmediate)
  assert.equal(owner.view().phase, "connected")
  assert.equal(owner.view().microphone, "unavailable")
  assert.equal(owner.view().canTalk, false)
  owner.startTalk()
  assert.deepEqual(control.sent, [])

  acquire.mock.mockImplementation(capture)
  await owner.openMicrophone()
  assert.deepEqual(acquire.mock.calls.map(call => call.arguments), [
    [{ audio: captureOptions }],
    [{ audio: captureOptions }],
  ])
  assert.equal(owner.view().microphone, "ready")
  assert.equal(owner.view().canTalk, true)
  assert.equal(track.enabled, false)
  assert.equal(peer.sending, undefined)
  assert.deepEqual(control.sent, [])
  assert.deepEqual(timing.sent, [])
  owner.startTalk()
  assert.deepEqual(control.sent, [{ type: "request_observed_talk", ice_generation: "1" }])
})

test("an unavailable browser microphone leaves the connected audio session intact", async () => {
  const { owner, peer } = fixture()
  owner.browser.mediaDevices = undefined
  try {
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    const { control, timing } = peer.channels
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    assert.equal(owner.view().phase, "connected")
    assert.equal(owner.view().microphone, "unavailable")
    assert.equal(owner.view().canTalk, false)
    owner.startTalk()
    assert.deepEqual(control.sent, [])
    assert.deepEqual(timing.sent, [])
  } finally {
    owner.close()
    peer.channels.control?.finishClosing()
  }
})

test("a rejected transmit audio graph closes capture while leaving listening connected", async (t) => {
  for (const step of ["connect", "events"]) {
    await t.test(step, async (t) => {
      const { owner, peer, track } = fixture()
      t.after(() => owner.close())
      const capture = new CaptureContext()
      const refuse = () => { throw new DOMException("Audio graph unavailable", "NotSupportedError") }
      if (step === "connect") capture.createMediaStreamSource = () => ({ connect: refuse })
      else capture.addEventListener = refuse
      owner.browser.createAudioContext = () => capture
      const audioSession = { type: "playback" }
      owner.browser.window.navigator = { audioSession }
      await owner.connect("transceive")
      await until(() => peer.remoteDescription)
      peer.channels.control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
      await until(() => owner.view().microphone === "unavailable")
      assert.equal(owner.view().phase, "connected")
      assert.equal(capture.state, "closed")
      assert.equal(capture.output.ended, true)
      assert.equal(track.readyState, "ended")
      assert.equal(audioSession.type, "playback")
      assert.equal(owner.startTalk(), false)
      assert.equal(peer.sending, undefined)
    })
  }
})

test("a permission result arriving after page teardown cannot restore microphone state", async (t) => {
  for (const allowed of [true, false]) {
    await t.test(allowed ? "late approval stops its microphone track" : "late denial leaves microphone retired", async () => {
      const { owner, peer, track, writes } = fixture()
      const { promise, resolve, reject } = Promise.withResolvers()
      const audioSession = { type: "ambient" }
      owner.browser.window.navigator = { audioSession }
      owner.browser.mediaDevices.getUserMedia = () => promise
      try {
        await owner.connect("transceive")
        await until(() => peer.remoteDescription)
        const { control, timing } = peer.channels
        control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
        assert.equal(owner.view().microphone, "requesting")
        assert.equal(audioSession.type, "play-and-record")

        owner.browser.window.dispatchEvent(new Event("pagehide"))
        assert.equal(owner.view().closed, true)
        assert.equal(audioSession.type, "ambient")
        assert.equal(writes.at(-1).method, "DELETE")
        if (allowed) resolve({ getTracks: () => [track], getAudioTracks: () => [track] })
        else reject(new DOMException("Fixture permission denial", "NotAllowedError"))
        await new Promise(setImmediate)
        assert.equal(owner.view().microphone, "idle")
        assert.equal(audioSession.type, "ambient")
        assert.equal(owner.view().canTalk, false)
        assert.deepEqual(control.sent, [])
        assert.deepEqual(timing.sent, [])
        if (allowed) assert.equal(track.readyState, "ended")
      } finally {
        owner.close()
      }
    })
  }
})

test("an ICE restart fetches fresh browser credentials before making an offer", async () => {
  let fetches = 0
  const getIceServers = async ({ signal }) => {
    assert.equal(signal.aborted, false)
    fetches += 1
    return [{ urls: "turns:fixture.example:443", username: "browser", credential: String(fetches) }]
  }
  const { owner, writes, peer } = fixture(getIceServers)
  try {
    await owner.connect("receive_only")
    await until(() => peer.remoteDescription)
    assert.equal(peer.configuration.iceServers[0].credential, "1")
    await owner.restart()
    assert.equal(fetches, 2)
    assert.equal(peer.configuration.iceServers[0].credential, "2")
    assert.equal(writes.find(write => write.body?.action === "restart").body.ice_generation, "1")
  } finally {
    owner.close()
  }
})

test("closing after ICE discovery completes still prevents opening a peer", async () => {
  const discovery = Promise.withResolvers()
  const started = Promise.withResolvers()
  const { owner, peer, writes } = fixture(() => {
    started.resolve()
    return discovery.promise
  })
  const connection = owner.connect("receive_only")
  try {
    await started.promise
    // Let discovery settle before closing, while connect is still resuming.
    const closing = discovery.promise.then(() => {}).then(() => owner.close())
    discovery.resolve([])
    await Promise.all([connection, closing])
    assert.equal(owner.view().closed, true)
    assert.equal(peer.localDescription, undefined)
    assert.deepEqual(writes, [])
  } finally {
    discovery.resolve([])
    owner.close()
  }
})

test("disconnect while fetching ICE credentials fences the late result", async (t) => {
  for (const restarting of [false, true]) {
    await t.test(restarting ? "restart" : "first connection", async () => {
      const credentials = Promise.withResolvers()
      let fetches = 0
      let pendingSignal
      const { owner, peer, writes, microphones } = fixture(({ signal }) => {
        if (++fetches === 1 && restarting) return []
        pendingSignal = signal
        return credentials.promise
      })
      let pending
      try {
        if (restarting) {
          await owner.connect("receive_only")
          await until(() => peer.remoteDescription)
        }
        const previousConfiguration = peer.configuration
        pending = restarting ? owner.restart() : owner.connect("transceive")
        await until(() => pendingSignal)
        owner.close()
        assert.equal(pendingSignal.aborted, true)
        credentials.resolve([{ urls: "turns:fixture.example:443", username: "fixture", credential: "late" }])
        await pending

        assert.equal(owner.view().closed, true)
        assert.equal(peer.configuration, previousConfiguration)
        assert.equal(peer.restarted, undefined)
        assert.equal(microphones(), 0)
        assert.equal(writes.filter(({ target }) => target === "/sessions/").length, restarting ? 1 : 0)
        assert.deepEqual(writes.filter(({ method }) => method === "PUT"), [])
        assert.deepEqual(writes.filter(({ method }) => method === "DELETE").map(({ target }) => target),
          restarting ? ["/session/?ice_generation=1"] : [])
      } finally {
        owner.close()
        credentials.resolve([])
        await pending
      }
    })
  }
})

test("listening renews authorization once per interval on the same ICE generation", async (t) => {
  let now = 0
  t.mock.method(performance, "now", () => now)
  t.mock.timers.enable({ apis: ["setInterval"] })
  const { owner, peer, writes, microphones, hold } = fixture()
  const firstRenewal = Promise.withResolvers()
  const poll = async at => {
    now = at
    t.mock.timers.tick(150)
    await new Promise(setImmediate)
  }
  const renewals = () => writes.filter(({ body }) => body?.action === "renew")
  try {
    await owner.connect("receive_only")
    await poll(150)
    peer.channels.control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    assert.equal(owner.view().phase, "connected")
    hold(firstRenewal.promise)
    await poll(30_000)
    assert.equal(renewals().length, 1)
    await poll(30_150)
    await poll(30_300)
    assert.equal(renewals().length, 1)
    firstRenewal.resolve()
    await new Promise(setImmediate)
    await poll(60_299)
    assert.equal(renewals().length, 1)
    await poll(60_300)
    assert.deepEqual(renewals().map(({ target, method, body }) => [target, method, body.ice_generation]),
      [["/session/", "PUT", "1"], ["/session/", "PUT", "1"]])
    assert.equal(owner.view().phase, "connected")
    assert.equal(microphones(), 0)
  } finally {
    firstRenewal.resolve()
    owner.close()
  }
})

test("a late authorization renewal cannot restore an older ICE close link", async (t) => {
  let now = 0
  t.mock.method(performance, "now", () => now)
  const { owner, peer, writes } = fixture()
  const renewed = Promise.withResolvers()
  let renewSignal
  const write = owner.api.write
  owner.api.write = async (...args) => {
    const result = await write(...args)
    if (args[3].body?.action === "renew") {
      renewSignal = args[3].signal
      await renewed.promise
    }
    return result
  }
  try {
    await owner.connect("receive_only")
    await until(() => peer.remoteDescription)
    const { control } = peer.channels
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    assert.equal(owner.view().phase, "connected")

    now = 30_000
    await until(() => renewSignal)
    await owner.restart()
    assert.equal(renewSignal.aborted, true)
    control.receive({ type: "ready", binding: "next-binding", ice_generation: "2" })
    assert.equal(owner.view().phase, "connected")

    renewed.resolve()
    await new Promise(setImmediate)
    assert.equal(owner.view().phase, "connected")
    owner.close()
    assert.deepEqual(writes.filter(({ method }) => method === "DELETE").map(({ target }) => target),
      ["/session/?ice_generation=2"])
  } finally {
    owner.close()
    renewed.resolve()
  }
})

test("aborting old candidates cannot close a session that is fetching restart credentials", async (t) => {
  t.mock.timers.enable({ apis: ["setInterval"] })
  const credentials = Promise.withResolvers()
  let oldCandidateSignal
  let fetches = 0
  const { owner, peer, writes } = fixture(async () => ++fetches === 1 ? [] : credentials.promise)
  const write = owner.api.write
  owner.api.write = async (entry, target, method, options) => {
    if (target === "/candidates/" && options.body.ice_generation === "1") {
      oldCandidateSignal = options.signal
      return new Promise((_, reject) => {
        oldCandidateSignal.addEventListener("abort", () => reject(oldCandidateSignal.reason), { once: true })
      })
    }
    return write(entry, target, method, options)
  }
  let restart
  try {
    await owner.connect("receive_only")
    await new Promise(setImmediate)
    t.mock.timers.tick(150)
    await until(() => oldCandidateSignal)
    restart = owner.restart()
    assert.equal(oldCandidateSignal.aborted, true)
    const pendingWrites = writes.length
    t.mock.timers.tick(300)
    await new Promise(setImmediate)
    assert.equal(owner.view().phase, "restarting")
    assert.equal(owner.view().closed, false)
    assert.equal(writes.length, pendingWrites)
    assert.equal(writes.some(({ method }) => method === "DELETE"), false)

    credentials.resolve([])
    await restart
    const control = peer.channels.control
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    assert.equal(owner.view().phase, "restarting")
    control.receive({ type: "ready", binding: "binding", ice_generation: "2" })
    assert.equal(owner.view().phase, "connected")
    assert.deepEqual(writes.find(({ body }) => body?.action === "restart").body.ice_generation, "1")
  } finally {
    credentials.resolve([])
    await restart
    owner.close()
  }
  assert.equal(writes.at(-1).target, "/session/?ice_generation=2")
})

test("a late remote candidate read cannot add ICE candidates after restart", async () => {
  const { owner, peer } = fixture()
  const delayed = Promise.withResolvers()
  let previousRead
  peer.setLocalDescription = async offer => { peer.localDescription = offer }
  const get = owner.api.get
  owner.api.get = (target, options) => {
    if (target === "/candidates/" && !previousRead) {
      previousRead = options.signal
      return delayed.promise
    }
    return get(target, options)
  }
  try {
    await owner.connect("receive_only")
    await until(() => previousRead)
    assert.deepEqual(peer.receivedCandidates, [])

    await owner.restart()
    assert.equal(previousRead.aborted, true)
    await until(() => peer.receivedCandidates.length === 2)

    delayed.resolve({ body: { ice_generation: "1", candidates: [{ sequence: 0, candidate: "candidate:retired" }] } })
    await new Promise(setImmediate)
    assert.deepEqual(peer.receivedCandidates, [{ candidate: "candidate:remote", sdpMid: "0" }, null])
  } finally {
    delayed.resolve({ body: {} })
    owner.close()
  }
})

test("a rejected RTP sender retires the grant and mutes without sending a lease", async () => {
  const { owner, peer, track } = fixture()
  peer.replaceTrack = async nextTrack => {
    if (nextTrack) throw new DOMException("Sender rejected track", "InvalidModificationError")
    peer.sending = nextTrack
  }
  try {
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    const { control, timing } = peer.channels
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => owner.view().canTalk)
    owner.startTalk()
    control.receive({ type: "talk_granted", grant: "1", epoch: "1" })
    await until(() => owner.view().talk === "expired")
    assert.equal(track.enabled, false)
    assert.equal(peer.sending, null)
    assert.deepEqual(timing.sent, [])
    assert.deepEqual(control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
  } finally {
    owner.close()
    peer.channels.control?.finishClosing()
  }
})

test("a rejected sender from a stopped transmission cannot cancel the next grant", async () => {
  const { owner, peer, track, audioContexts } = fixture()
  const pendingSender = Promise.withResolvers()
  let first = true
  peer.replaceTrack = async nextTrack => {
    if (nextTrack && first) {
      first = false
      return pendingSender.promise
    }
    peer.sending = nextTrack
  }
  try {
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    const { control, timing } = peer.channels
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => owner.view().canTalk)

    owner.startTalk()
    control.receive({ type: "talk_granted", grant: "1", epoch: "1" })
    assert.equal(owner.view().talk, "granted")
    owner.stopTalk()
    assert.equal(track.enabled, false)

    owner.startTalk()
    control.receive({ type: "talk_granted", grant: "2", epoch: "2" })
    assert.equal(owner.view().talk, "granted")
    pendingSender.reject(new DOMException("Previous sender rejected track", "InvalidModificationError"))
    await pause(0)
    assert.equal(owner.view().talk, "granted")
    assert.equal(track.enabled, true)
    assert.equal(peer.sending, audioContexts.at(-1).output)
    assert.deepEqual(timing.sent, [])
    assert.deepEqual(control.sent.filter(({ type }) => type === "release_talk"), [
      { type: "release_talk", grant: "1", epoch: "1" },
    ])
  } finally {
    pendingSender.resolve()
    owner.close()
    peer.channels.control?.finishClosing()
  }
})

async function leaseTalk({ owner, peer }, beforeRequest) {
  await owner.connect("transceive")
  await until(() => peer.remoteDescription)
  const { control, timing } = peer.channels
  control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
  await until(() => owner.view().canTalk)
  beforeRequest?.()
  owner.startTalk()
  control.receive({ type: "talk_granted", grant: "1", epoch: "1" })
  control.receive({ type: "observed_rtp", received_at_ns: "1000", reference: {
    binding: "binding", source_generation: "1", epoch: "1", ssrc: 1,
    source_sample: "48000", rtp_timestamp: "48000",
  } })
  assert.equal(owner.view().talk, "leased")
  return { control, timing }
}

test("a failed timing send expires the lease and releases the grant", async (t) => {
  let now = 0
  t.mock.method(performance, "now", () => now)
  const state = fixture()
  const { owner, peer, track } = state
  try {
    const { control, timing } = await leaseTalk(state)
    assert.equal(track.enabled, true)
    assert.equal(timing.sent.length, 1)
    const failed = t.mock.method(timing, "send", () => {
      throw new DOMException("Fixture send failed", "OperationError")
    })
    now = 25
    await until(() => owner.view().talk === "expired")
    assert.equal(failed.mock.callCount(), 1)
    assert.equal(track.enabled, false)
    assert.equal(peer.sending, null)
    assert.deepEqual(control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })

    failed.mock.restore()
    now = 50
    await pause(35)
    assert.equal(timing.sent.length, 1)
    assert.equal(track.enabled, false)
  } finally {
    owner.close()
    peer.channels.control?.finishClosing()
  }
})

test("normal release fades for one frame and rapid re-press cancels the queued unkey", async (t) => {
  const state = fixture()
  const { owner, peer, track, audioContexts } = state
  t.after(() => { owner.close(); peer.channels.control?.finishClosing() })
  const { control } = await leaseTalk(state)
  assert.notEqual(peer.sending, track, "sender must use the gain-controlled track")
  const [context] = audioContexts
  const releases = () => control.sent.filter(({ type }) => type === "release_talk")
  assert.equal(peer.sending, context.output)
  assert.deepEqual(context.ramps, [{ gain: 1, time: 0.02 }])
  t.mock.timers.enable({ apis: ["setTimeout"] })

  context.currentTime = 0.020
  owner.stopTalk()
  assert.equal(track.enabled, true)
  assert.equal(context.output.enabled, true)
  assert.deepEqual(context.ramps.at(-1), { gain: 0, time: 0.04 })
  owner.stopTalk()
  assert.equal(context.ramps.length, 2, "repeated release cannot extend the 20 ms fade")
  assert.deepEqual(releases(), [])
  t.mock.timers.tick(5)
  context.currentTime = 0.025
  assert.equal(owner.startTalk(), true)
  assert.ok(Math.abs(context.values.at(-1).value - 0.75) < 0.001)
  t.mock.timers.tick(20)
  assert.deepEqual(releases(), [])
  assert.equal(track.enabled, true)

  context.currentTime = 0.05
  owner.stopTalk()
  t.mock.timers.tick(19)
  assert.equal(context.output.enabled, true)
  assert.deepEqual(releases(), [])
  t.mock.timers.tick(1)
  assert.equal(track.enabled, false)
  assert.equal(context.output.enabled, false)
  assert.deepEqual(releases(), [{ type: "release_talk", grant: "1", epoch: "1" }])
})

test("window blur during the PTT release fade immediately stops outgoing audio", async (t) => {
  const state = fixture()
  const { owner, track, peer } = state
  t.after(() => owner.close())
  const { control } = await leaseTalk(state)
  owner.stopTalk()
  assert.equal(track.enabled, true)
  owner.browser.window.dispatchEvent(new Event("blur"))
  assert.equal(track.enabled, false)
  assert.equal(peer.sending, null)
  assert.deepEqual(control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
})

test("a visibility change stops transmitting when its observer closes the session", async (t) => {
  const state = fixture()
  const { owner, page, peer, track } = state
  t.after(() => owner.close())
  const { control } = await leaseTalk(state)
  const reports = []
  let reportsAtClose
  owner.onChange = view => {
    reports.push(view)
    if (view.talk === "idle" && !view.closed) {
      owner.close()
      reportsAtClose = reports.length
    }
  }

  page.hidden = true
  page.dispatchEvent(new Event("visibilitychange"))
  assert.ok(reportsAtClose)
  assert.equal(reports.length, reportsAtClose)
  assert.equal(reports.at(-1).closed, true)
  assert.equal(track.enabled, false)
  assert.equal(peer.sending, null)
  assert.deepEqual(control.sent.filter(message => message.type === "release_talk"),
    [{ type: "release_talk", grant: "1", epoch: "1" }])
})

test("suspending active media stops leases and releases PTT whenever the control channel remains open", async (t) => {
  const transitions = [
    ["microphone ended", ({ track }) => {
      track.readyState = "ended"
      track.dispatchEvent(new Event("ended"))
    }, true],
    ["the browser interrupts the transmit audio context", ({ audioContexts }) => {
      const context = audioContexts.at(-1)
      context.state = "interrupted"
      context.dispatchEvent(new Event("statechange"))
    }, true],
    ["ICE checking again", ({ peer }) => {
      peer.iceConnectionState = "checking"
      peer.dispatchEvent(new Event("iceconnectionstatechange"))
    }, true],
    ["ICE disconnected", ({ peer }) => {
      peer.iceConnectionState = "disconnected"
      peer.dispatchEvent(new Event("iceconnectionstatechange"))
    }, true],
    ["peer transport failed while ICE is still connected", ({ peer }) => {
      peer.connectionState = "failed"
      peer.dispatchEvent(new Event("connectionstatechange"))
    }, true],
    ["timing channel reports an error before close", ({ peer }) => {
      peer.channels.timing.dispatchEvent(new Event("error"))
    }, true],
    ["timing channel starts closing", ({ peer }) => {
      peer.channels.timing.readyState = "closing"
      peer.channels.timing.dispatchEvent(new Event("closing"))
    }, true],
    ["control channel starts closing", ({ peer }) => {
      peer.channels.control.readyState = "closing"
      peer.channels.control.dispatchEvent(new Event("closing"))
    }, false],
    ["timing channel closed", ({ peer }) => {
      peer.channels.timing.readyState = "closed"
      peer.channels.timing.dispatchEvent(new Event("close"))
    }, true],
    ["control channel closed", ({ peer }) => {
      peer.channels.control.readyState = "closed"
      peer.channels.control.dispatchEvent(new Event("close"))
    }, false],
  ]
  for (const [name, suspend, release] of transitions) {
    await t.test(name, async () => {
      const state = fixture()
      const { owner, peer, track } = state
      try {
        const { control, timing } = await leaseTalk(state)
        assert.equal(track.enabled, true)
        suspend(state)
        const lastLease = timing.sent.length
        assert.equal(track.enabled, false)
        assert.equal(peer.sending, null)
        assert.equal(owner.view().talk, "idle")
        assert.equal(control.sent.some(message => message.type === "release_talk"), release)
        peer.iceConnectionState = "connected"
        peer.dispatchEvent(new Event("iceconnectionstatechange"))
        await pause(35)
        assert.equal(timing.sent.length, lastLease)
        assert.equal(track.enabled, false)
      } finally {
        owner.close()
      }
    })
  }
})

test("terminal ICE loss releases a lease and retires its session", async (t) => {
  for (const failure of ["closed", "failed"]) {
    await t.test(failure === "closed" ? "ICE closed" : "ICE failed without restart support", async () => {
      const state = fixture()
      const { owner, peer, track, writes } = state
      try {
        const { control, timing } = await leaseTalk(state)
        const lastLease = timing.sent.length
        if (failure === "failed") peer.restartIce = undefined
        peer.iceConnectionState = failure
        peer.dispatchEvent(new Event("iceconnectionstatechange"))
        assert.equal(owner.view().phase, "lost")
        assert.equal(owner.view().closed, true)
        assert.equal(owner.view().canRestart, false)
        assert.equal(writes.some(({ method }) => method === "PUT"), false)
        assert.equal(track.enabled, false)
        assert.equal(track.readyState, "ended")
        assert.equal(peer.sending, null)
        assert.deepEqual(control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
        assert.deepEqual(writes.filter(({ method }) => method === "DELETE").map(({ target }) => target),
          ["/session/?ice_generation=1"])
        control.finishClosing()
        assert.equal(peer.closed, true)
        await pause(35)
        assert.equal(timing.sent.length, lastLease)
      } finally {
        owner.close()
        peer.channels.control?.finishClosing()
      }
    })
  }
})

test("a late grant releases if the microphone ended before its event", async () => {
  const { owner, peer, track } = fixture()
  try {
    await owner.connect("transceive")
    await until(() => peer.remoteDescription)
    const { control, timing } = peer.channels
    control.receive({ type: "ready", binding: "binding", ice_generation: "1" })
    await until(() => owner.view().canTalk)
    owner.startTalk()
    assert.equal(owner.view().talk, "requested")
    track.readyState = "ended"
    control.receive({ type: "talk_granted", grant: "1", epoch: "1" })
    assert.equal(owner.view().talk, "idle")
    assert.equal(track.enabled, false)
    assert.equal(peer.sending, undefined)
    assert.equal(timing.sent.length, 0)
    assert.deepEqual(control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
  } finally {
    owner.close()
    peer.channels.control?.finishClosing()
  }
})

test("closing an active owner mutes immediately and gives the ordered release time to drain", async (t) => {
  for (const drains of [true, false]) {
    await t.test(drains ? "control closes normally" : "control close stalls", async () => {
      const state = fixture()
      const { owner, peer, track, writes } = state
      try {
        const { control, timing } = await leaseTalk(state)
        owner.close()
        const lastLease = timing.sent.length
        assert.equal(owner.view().closed, true)
        assert.equal(track.enabled, false)
        assert.equal(track.readyState, "ended")
        assert.deepEqual(control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
        assert.equal(control.readyState, "closing")
        assert.notEqual(peer.closed, true)
        assert.equal(writes.at(-1).method, "DELETE")

        if (drains) control.finishClosing()
        await until(() => peer.closed)
        assert.equal(timing.sent.length, lastLease)
      } finally {
        owner.close()
      }
    })
  }
})

test("expired authorization during a lease mutes and releases before notifying the app", async (t) => {
  let now = 0
  t.mock.method(performance, "now", () => now)
  const state = fixture()
  const { owner, peer, track } = state
  let signedOut = 0
  owner.onUnauthorized = () => {
    signedOut++
    assert.equal(track.enabled, false)
    assert.deepEqual(peer.channels.control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
  }
  const write = owner.api.write
  owner.api.write = async (...args) => {
    if (args[3].body?.action === "renew") throw Object.assign(new Error("expired"), { status: 401 })
    return write(...args)
  }

  try {
    const { control, timing } = await leaseTalk(state, () => { now = 29_990 })
    now = 30_000
    await until(() => signedOut === 1)
    assert.equal(owner.view().phase, "unauthorized")
    const lastLease = timing.sent.length
    assert.equal(control.readyState, "closing")
    control.finishClosing()
    assert.equal(peer.closed, true)
    await pause(35)
    assert.equal(timing.sent.length, lastLease)
  } finally {
    owner.close()
  }
})


test("transport failure restarts the same session once and requires a fresh Ready to talk", async () => {
  const state = fixture()
  const { owner, peer, track, writes } = state
  const restarts = () => writes.filter(({ body }) => body?.action === "restart")
  try {
    const { control } = await leaseTalk(state)
    peer.connectionState = "failed"
    peer.dispatchEvent(new Event("connectionstatechange"))
    peer.dispatchEvent(new Event("iceconnectionstatechange"))
    assert.equal(track.enabled, false)
    assert.deepEqual(control.sent.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
    assert.equal(owner.view().phase, "restarting")
    await until(() => peer.remoteDescription?.sdp === "remote-restart")
    assert.deepEqual(restarts().map(({ method, target, body }) => [method, target, body.ice_generation]),
      [["PUT", "/session/", "1"]])
    peer.connectionState = "connected"
    peer.dispatchEvent(new Event("connectionstatechange"))
    control.receive({ type: "ready", ice_generation: "1", binding: "retired" })
    assert.equal(owner.startTalk(), false)
    control.receive({ type: "ready", ice_generation: "2", binding: "fresh" })
    assert.equal(owner.view().canTalk, true)
    assert.equal(track.enabled, false)
    assert.equal(restarts().length, 1)
  } finally {
    owner.close()
    peer.channels.control?.finishClosing()
  }
})

test("a brief ICE disconnect recovers naturally, persistent loss restarts once then expires", async (t) => {
  let now = 0
  t.mock.method(performance, "now", () => now)
  t.mock.timers.enable({ apis: ["setInterval"] })
  const { owner, peer, writes } = fixture()
  const poll = async at => {
    now = at
    t.mock.timers.tick(150)
    await new Promise(setImmediate)
  }
  const ice = state => {
    peer.iceConnectionState = state
    peer.dispatchEvent(new Event("iceconnectionstatechange"))
  }
  const restarts = () => writes.filter(({ body }) => body?.action === "restart")
  try {
    await owner.connect("receive_only")
    await poll(150)
    peer.channels.control.receive({ type: "ready", ice_generation: "1", binding: "initial" })
    ice("disconnected")
    await poll(800)
    assert.equal(restarts().length, 0)
    ice("connected")
    await poll(8_000)
    assert.equal(owner.view().phase, "connected")
    assert.equal(restarts().length, 0)

    ice("disconnected")
    await poll(10_000)
    ice("disconnected")
    await poll(13_000)
    assert.equal(restarts().length, 1)
    assert.equal(owner.view().phase, "restarting")
    ice("failed")
    await poll(34_000)
    assert.equal(owner.view().closed, true)
    assert.equal(restarts().length, 1)
    assert.deepEqual(writes.filter(({ method }) => method === "DELETE").map(({ target }) => target),
      ["/session/?ice_generation=2"])
  } finally {
    owner.close()
  }
})

test("ICE that reconnects before the initial Ready keeps its original generation", async (t) => {
  let now = 0
  t.mock.method(performance, "now", () => now)
  t.mock.timers.enable({ apis: ["setInterval"] })
  const { owner, peer, writes } = fixture()
  try {
    await owner.connect("receive_only")
    t.mock.timers.tick(150)
    await new Promise(setImmediate)
    for (const state of ["disconnected", "connected"]) {
      peer.iceConnectionState = state
      peer.dispatchEvent(new Event("iceconnectionstatechange"))
    }
    now = 6_000
    t.mock.timers.tick(150)
    await new Promise(setImmediate)
    assert.equal(writes.some(({ body }) => body?.action === "restart"), false)
    peer.channels.control.receive({ type: "ready", ice_generation: "1", binding: "initial" })
    assert.equal(owner.view().phase, "connected")
  } finally {
    owner.close()
  }
})
