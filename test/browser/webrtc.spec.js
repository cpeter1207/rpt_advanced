import { expect, test } from "./runner.js"
import { installFixture, port } from "./fixture.js"

const collection = "/api/v1/webrtc/ports/" + port + "/sessions/"
const member = collection + "fixture-boot/fixture-session/"
const candidates = member + "candidates/"
const status = "/api/v1/status/ports/" + port + "/"
const root = "/api/v1/"
const openapi = root + "openapi.json"
const requestBody = (schema = { type: "object" }) => ({ content: {
  "application/json": { schema },
} })

async function installRadio(page, { statusSnapshot, denyMicrophone = false } = {}) {
  await installFixture(page, { statusSnapshot, resources: {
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

  await page.addInitScript(({ denyMicrophone }) => {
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
    const requests = [], releases = [], leases = []
    const stream = () => {
      audio ??= new AudioContext()
      audio.resume().catch(() => {})
      const oscillator = audio.createOscillator()
      const gain = audio.createGain()
      const output = audio.createMediaStreamDestination()
      gain.gain.value = 0.04
      oscillator.connect(gain).connect(output)
      oscillator.start()
      return output.stream
    }
    Object.defineProperty(navigator.mediaDevices, "getUserMedia", {
      value: async () => {
        microphoneRequests++
        if (denyMicrophone && microphoneRequests === 1) {
          throw new DOMException("Fixture permission denial", "NotAllowedError")
        }
        const input = stream()
        microphone = input.getAudioTracks()[0]
        return input
      },
    })
    const play = HTMLMediaElement.prototype.play
    HTMLMediaElement.prototype.play = function () {
      if (!blocked) {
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
      async candidate(candidate) {
        await peer.addIceCandidate(candidate === null ? null : { candidate, sdpMid: peer.getTransceivers()[0].mid })
      },
      candidates: () => local.map((candidate, sequence) => ({ candidate, sequence })),
      answer: () => answer,
      close: () => peer?.close(),
      grants: () => {
        const id = String(++grant)
        control.send(JSON.stringify({ type: "talk_granted", grant: id, epoch: id }))
      },
      receiveObservation: () => consolePeer?.getReceivers()[0]?.getSynchronizationSources()[0],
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
      state: () => ({ offeredDirection, microphoneRequests, microphoneEnabled: microphone?.enabled, requests, releases, leases }),
    }
  }, { denyMicrophone })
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

test("radio uses timed PTT without a status socket where browser WebRTC is available", async ({ page }) => {
  const sockets = []
  page.on("websocket", socket => {
    if (new URL(socket.url()).pathname.includes("/status/")) sockets.push(socket.url())
  })
  await installRadio(page)
  await page.goto("/?view=radio&port=" + port)

  const button = name => page.getByRole("button", { name, exact: true })
  if (!(await page.evaluate(() => typeof RTCPeerConnection === "function"))) {
    await expect(page.getByText("WebRTC audio is unavailable in this browser.")).toBeVisible()
    await expect(button("Listen")).toHaveCount(0)
    test.info().annotations.push({ type: "capability", description: "Browser does not expose RTCPeerConnection" })
    return
  }
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  await button("Listen").click()
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await expect(button("Play audio")).toBeVisible()
  await button("Play audio").click()
  await expect(button("Pause audio")).toBeVisible()
  expect(await radioState()).toMatchObject({ microphoneRequests: 0, offeredDirection: "receive_only" })
  const closed = page.waitForResponse(response => response.request().method() === "DELETE" && response.url().includes(member))
  await button("Disconnect").click()
  await closed

  await button("Connect to transmit").click()
  const start = button("Start transmitting")
  await expect(start).toBeEnabled()
  expect(await radioState()).toMatchObject({ microphoneRequests: 1, offeredDirection: "transceive" })

  await start.dispatchEvent("pointerdown")
  expect((await radioState()).requests).toHaveLength(0)
  await start.focus()
  await page.keyboard.press("Enter")
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await button("Stop transmitting").click()
  await page.evaluate(() => window.radioFixture.grants())
  await expect.poll(async () => (await radioState()).releases.length).toBe(1)
  expect((await radioState()).leases).toHaveLength(0)

  await start.click()
  await expect.poll(async () => (await radioState()).requests.length).toBe(2)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  expect((await radioState()).leases).toHaveLength(0)
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)
  expect((await radioState()).leases[0]).toMatchObject({ grant: "2", epoch: "2", sequence: expect.stringMatching(/^\d+$/) })

  await button("Stop transmitting").press("Enter")
  await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1", "2"])
  await expect(start).toBeEnabled()
  expect((await radioState()).microphoneEnabled).toBe(false)
  // Packets already on the unordered channel can arrive for its 100 ms lifetime.
  await page.waitForTimeout(100)
  const total = (await radioState()).leases.length
  await page.waitForTimeout(100)
  expect((await radioState()).leases).toHaveLength(total)
  await button("Disconnect").click()
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
  expect(sockets).toEqual([])
})

test("a lost status stream leaves active WebRTC audio and talk leases intact", async ({ page }) => {
  const streamHref = "/api/v1/status/stream/"
  const streams = []
  let snapshot
  let streaming = true
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    streams.push(socket)
    socket.send(JSON.stringify({ boot_id: snapshot.boot_id, type: "snapshot", seq: "1", data: snapshot }))
  })
  await installRadio(page, { statusSnapshot: (_selection, cut) => {
    snapshot = { ...cut, _links: streaming ? { "rpt:status-stream": { href: streamHref } } : {} }
    return snapshot
  } })
  await page.goto("/?view=radio&port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await expect.poll(() => streams.length).toBe(1)

  const button = name => page.getByRole("button", { name, exact: true })
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  await button("Connect to transmit").click()
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await button("Play audio").click()
  await expect(button("Pause audio")).toBeVisible()
  await button("Start transmitting").click()
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)

  streaming = false
  await streams[0].close({ code: 1011 })
  await expect(page.getByRole("alert")).toContainText("Status feed interrupted")
  const leasesAfterLoss = (await radioState()).leases.length
  const receivedAfterLoss = await page.evaluate(() => window.radioFixture.receiveObservation().rtpTimestamp)
  // Renew beyond the previous packets' 100 ms lifetime with no live status feed.
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(leasesAfterLoss + 4)
  await page.waitForFunction(previous => {
    const timestamp = window.radioFixture.receiveObservation()?.rtpTimestamp
    return Number.isInteger(timestamp) && timestamp !== previous
  }, receivedAfterLoss)
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await expect(button("Pause audio")).toBeVisible()
  expect(await radioState()).toMatchObject({ microphoneRequests: 1, microphoneEnabled: true, releases: [] })
  expect(streams).toHaveLength(1)

  await button("Stop transmitting").press("Enter")
  await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1"])
  expect((await radioState()).microphoneEnabled).toBe(false)
  await button("Disconnect").click()
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
})

test("browser ICE restart retires PTT and requires a fresh Ready before another request", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?view=radio&port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")

  const button = name => page.getByRole("button", { name, exact: true })
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  const initial = page.waitForRequest(request => new URL(request.url()).pathname === collection && request.method() === "POST")
  await button("Connect to transmit").click()
  const initialOffer = (await initial).postDataJSON().offer
  await expect(button("Start transmitting")).toBeEnabled()
  await button("Start transmitting").click()
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)

  const restarted = page.waitForResponse(response => new URL(response.url()).pathname === member &&
    response.request().method() === "PUT" && response.request().postDataJSON().action === "restart")
  await button("Restart ICE").click()
  const response = await restarted
  const restartedOffer = response.request().postDataJSON()
  expect(restartedOffer).toMatchObject({ action: "restart", ice_generation: "1" })
  const fragment = sdp => sdp.match(/^a=ice-ufrag:([^\r\n]+)/m)?.[1]
  expect(fragment(initialOffer)).toBeTruthy()
  expect(fragment(restartedOffer.offer)).toBeTruthy()
  expect(fragment(restartedOffer.offer)).not.toBe(fragment(initialOffer))
  expect((await response.json()).ice_generation).toBe("2")
  await expect(button("Start transmitting")).toBeDisabled()
  await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1"])
  expect((await radioState()).microphoneEnabled).toBe(false)

  await page.evaluate(() => window.radioFixture.ready())
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await expect(button("Start transmitting")).toBeEnabled()
  expect(await radioState()).toMatchObject({ microphoneRequests: 1, microphoneEnabled: false, requests: [{ ice_generation: "1" }] })
  await button("Start transmitting").press("Space")
  await expect.poll(async () => (await radioState()).requests.map(({ ice_generation }) => ice_generation)).toEqual(["1", "2"])
  const closed = page.waitForResponse(response => response.request().method() === "DELETE" &&
    new URL(response.url()).pathname === member && new URL(response.url()).searchParams.get("ice_generation") === "2")
  await button("Disconnect").click()
  await closed
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
})

test("keyboard PTT waits for key release and ignores an abandoned activation", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?view=radio&port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  const talk = page.getByRole("button", { name: /^(Start|Stop) transmitting$/ })
  await page.getByRole("button", { name: "Connect to transmit", exact: true }).press("Space")
  await expect(talk).toBeEnabled()

  await talk.focus()
  await page.keyboard.down("Enter")
  await page.keyboard.down("Enter")
  await expect(talk).toHaveAccessibleName("Start transmitting")
  expect((await radioState()).requests).toHaveLength(0)
  await page.getByRole("button", { name: "Disconnect", exact: true }).focus()
  await page.keyboard.up("Enter")
  expect((await radioState()).requests).toHaveLength(0)

  await talk.focus()
  await page.keyboard.down("Enter")
  await expect(talk).toHaveAccessibleName("Start transmitting")
  await page.keyboard.up("Enter")
  await expect(talk).toHaveAccessibleName("Stop transmitting")
  await expect(talk).toBeFocused()
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)

  await page.keyboard.down("Enter")
  await page.keyboard.down("Enter")
  await expect(talk).toHaveAccessibleName("Stop transmitting")
  expect((await radioState()).microphoneEnabled).toBe(true)
  await page.keyboard.up("Enter")
  await expect(talk).toHaveAccessibleName("Start transmitting")
  await expect(talk).toBeFocused()
  await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1"])
  expect((await radioState()).microphoneEnabled).toBe(false)
  expect((await radioState()).requests).toHaveLength(1)
})

test("microphone permission denial leaves audio playable and allows a keyboard retry", async ({ page }) => {
  await installRadio(page, { denyMicrophone: true })
  await page.goto("/?view=radio&port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const button = name => page.getByRole("button", { name, exact: true })
  const radioState = () => page.evaluate(() => window.radioFixture.state())

  await button("Connect to transmit").press("Enter")
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await expect(page.getByText("Permission denied", { exact: true })).toBeVisible()
  await expect(button("Start transmitting")).toBeDisabled()
  expect(await radioState()).toMatchObject({ microphoneRequests: 1, requests: [], leases: [] })

  await expect(page.getByText("Select Play audio to begin playback.")).toBeVisible()
  await button("Play audio").press("Enter")
  await expect(button("Pause audio")).toBeVisible()
  await expect(page.getByText("Select Play audio to begin playback.")).toHaveCount(0)

  const connection = page.getByRole("region", { name: "Radio connection", exact: true })
  const retry = button("Enable microphone")
  await retry.focus()
  await expect(retry).toBeFocused()
  await page.keyboard.press("Enter")
  await expect(button("Start transmitting")).toBeEnabled()
  await expect(retry).toHaveCount(0)
  await expect(button("Pause audio")).toBeVisible()
  expect(await radioState()).toMatchObject({
    microphoneRequests: 2, microphoneEnabled: false, requests: [], leases: [],
  })
  await expect.poll(() => connection.evaluate(region => region.contains(region.ownerDocument.activeElement)),
    { message: "Keep keyboard focus in the Radio connection after microphone retry" }).toBe(true)
  const microphoneStatus = page.getByRole("region", { name: "Radio connection" })
    .getByRole("status").filter({ hasText: /^Ready$/ })
  await expect(microphoneStatus).toBeFocused()
  await page.keyboard.press("Tab")
  await expect(button("Start transmitting")).toBeFocused()
  expect((await radioState()).requests).toHaveLength(0)
  await button("Pause audio").press("Enter")
  await expect(button("Play audio")).toBeVisible()
  await button("Disconnect").press("Enter")
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
})

test("signing out releases the active talk lease when HAL cleanup cannot complete", async ({ page }) => {
  await installRadio(page)
  await page.route("**/oauth2/**", route => route.fulfill({ status: 204 }))
  await page.goto("/?view=radio&port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const button = name => page.getByRole("button", { name, exact: true })
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  await button("Connect to transmit").click()
  const start = button("Start transmitting")
  await expect(start).toBeEnabled()
  await start.press("Enter")
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)
  expect((await radioState()).microphoneEnabled).toBe(true)

  await page.route(url => url.pathname === member && url.searchParams.has("ice_generation"), route => route.abort())
  const signOut = page.waitForRequest(request => new URL(request.url()).pathname === "/oauth2/sign_out")
  await page.getByRole("link", { name: "Sign out", exact: true }).press("Enter")
  await signOut
  await expect.poll(async () => (await radioState()).releases).toEqual([
    { type: "release_talk", grant: "1", epoch: "1" },
  ])
  expect((await radioState()).microphoneEnabled).toBe(false)
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeVisible()
  await expect(button("Stop transmitting")).toHaveCount(0)
})

test.describe("radio touch", () => {
  test.use({ hasTouch: true })

  test("a tap requests talk and abandoning the port releases it when HAL cleanup is unreachable", async ({ page }) => {
    await installRadio(page)
    await page.goto("/?view=radio&port=" + port)
    test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")),
      "Browser does not expose RTCPeerConnection")
    const radioState = () => page.evaluate(() => window.radioFixture.state())

    await page.getByRole("button", { name: "Connect to transmit", exact: true }).tap()
    const start = page.getByRole("button", { name: "Start transmitting", exact: true })
    await expect(start).toBeEnabled()
    await start.dispatchEvent("pointerdown", { pointerType: "touch", isPrimary: true })
    expect((await radioState()).requests).toHaveLength(0)
    await start.tap()
    await expect.poll(async () => (await radioState()).requests.length).toBe(1)

    await page.evaluate(() => window.radioFixture.grants())
    await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
    await page.evaluate(() => window.radioFixture.observe())
    await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)

    const closeLink = url => url.pathname === member && url.searchParams.has("ice_generation")
    await page.route(closeLink, route => route.abort())
    const closeAttempt = page.waitForRequest(request => request.method() === "DELETE" && closeLink(new URL(request.url())))
    await page.getByRole("combobox", { name: "Site or port" }).selectOption("site")
    await closeAttempt
    await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1"])
    expect((await radioState()).microphoneEnabled).toBe(false)
    await expect(page.getByRole("button", { name: "Stop transmitting", exact: true })).toHaveCount(0)
  })
})

test("a matching codec meter aligns with the real receiving audio track", async ({ page }) => {
  const streamHref = "/api/v1/status/stream/"
  let stream
  await page.routeWebSocket("**" + streamHref + "**", socket => { stream = socket })
  await installRadio(page, { statusSnapshot: (_selection, snapshot) => ({
    ...snapshot, _links: { "rpt:status-stream": { href: streamHref } },
  }) })
  await page.goto("/?view=radio&port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await page.getByRole("button", { name: "Listen", exact: true }).click()
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await page.getByRole("button", { name: "Play audio", exact: true }).click()
  await expect.poll(() => Boolean(stream)).toBe(true)
  const observation = await page.waitForFunction(() => {
    return Number.isInteger(window.radioFixture.receiveObservation()?.rtpTimestamp)
  }, undefined, { timeout: 2000 }).then(() => true, () => false)
  test.skip(!observation, "Browser does not report a track RTP timestamp")

  const anchor = await page.evaluate(() => window.radioFixture.sendAnchor())
  const correlation = { anchor, binding: anchor.binding, direction: "egress", track: "audio", quality: "valid" }
  const chain = "link:webrtc:fixture-binding:egress"
  const stage = "opus_encoder_input"
  const generation = "1"
  const graph = {
    chain_id: chain, graph_generation: generation, sample_rate_hz: 48000, media_correlation: correlation,
    stages: [{ id: stage, state: "active", signals: ["mono"] }],
  }
  const topics = new URL(stream.url()).searchParams.get("topics").split(",")
  stream.send(JSON.stringify({
    boot_id: "test-boot", type: "snapshot", seq: "1", data: {
      snapshot_id: "receiver-meter", boot_id: "test-boot", state_cursor: "1", monotonic_ms: "1000",
      observed_at: null, page_index: 0, complete: true, active_revision: "test-1",
      selection: { site: false, ports: [port], topics },
      status: { ports: { [port]: {
        identity: { id: port, key: "two-meters" }, graphs: { [chain]: graph },
      } } },
    },
  }))

  await expect(page.getByRole("option", { name: /Opus encoder input/ })).toHaveCount(1)
  const meter = page.getByRole("meter")
  const aligned = page.getByText("Aligned at browser track delivery.")
  let sequence = 1
  let measured = 1000
  // Supply successive windows as a controller would. Startup or a missed
  // delivery observation may make one window stale while the stream stays live.
  await expect(async () => {
    const current = await page.evaluate(() => window.radioFixture.receiveObservation().rtpTimestamp)
    const elapsed = BigInt((current - Number(anchor.rtp_timestamp)) >>> 0)
    const end = String(BigInt(anchor.rtp_timestamp) + elapsed + 5760n)
    measured += 100
    stream.send(JSON.stringify({
      boot_id: "test-boot", type: "meters", seq: String(++sequence), data: [{
        port_id: port, chain_id: chain, stage_id: stage, signal: "mono", graph_generation: generation,
        measurement_epoch: "1", monotonic_ms: String(measured), freshness_ms: 500, observed_at: null,
        quality: "valid", signal_state: "present", peak_dbfs: -17, peak_hold_dbfs: -17, rms_dbfs: -20, lufs: -22,
        audio_position: { rate_hz: 48000, source_generation: "1", end_sample: end },
        media_correlation: { ...correlation, window: {
          first_sample: anchor.source_sample, end_sample: end,
          first_rtp_timestamp: anchor.rtp_timestamp, end_rtp_timestamp: end,
        } },
      }],
    }))
    await expect(aligned).toBeVisible({ timeout: 350 })
    await expect(meter).toHaveAttribute("value", "-17")
  }).toPass({ intervals: [50], timeout: 4000 })
  stream.send(JSON.stringify({
    boot_id: "test-boot", type: "event", seq: String(++sequence), state_cursor: "2",
    monotonic_ms: String(measured), scope: { port_id: port },
    subject: { type: "graph", id: chain, generation }, operation: "remove", data: {},
  }))
  await expect(meter).toHaveCount(0)
  await page.getByRole("button", { name: "Disconnect", exact: true }).click()
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
})
