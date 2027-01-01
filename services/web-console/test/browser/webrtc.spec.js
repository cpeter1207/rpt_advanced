import AxeBuilder from "@axe-core/playwright"
import { expect, test } from "./runner.js"
import { homeHeading, homeActionName, openHomePortActions, openNavigationPage, openPortConfiguration } from "./fixture.js"
import { collection, installRadio, member, port } from "./radio-fixture.js"

const captureAudio = { autoGainControl: false, echoCancellation: true, noiseSuppression: false, voiceIsolation: false }
const radioButton = (page, name) => page.getByRole("region", { name: "Radio connection", exact: true })
  .getByRole("button", { name, exact: true })

async function openRadioPreferences(page) {
  await openNavigationPage(page, "Home")
  await radioButton(page, "Expand radio").press("Enter")
  await openNavigationPage(page, "Controller Settings", "Application Settings")
}

async function playWhenBlocked(page) {
  const play = page.getByRole("button", { name: "Play audio", exact: true })
  await expect(play).toBeVisible()
  await play.press("Enter")
  await expect(page.locator("audio")).toHaveJSProperty("paused", false)
  await expect(play).toHaveCount(0)
}

async function holdKey(page, talk, key = "Enter") {
  await expect(talk).toBeEnabled()
  await talk.focus()
  await page.keyboard.down(key)
}

test("rapid radio activations open and close only one WebRTC session", async ({ page }) => {
  const offers = []
  const closed = []
  page.on("request", request => {
    const { pathname } = new URL(request.url())
    if (request.method() === "POST" && pathname === collection) {
      offers.push(request.postDataJSON().direction)
    }
    if (request.method() === "DELETE" && pathname === member) closed.push(pathname)
  })
  await installRadio(page)
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const connect = radioButton(page, "Connect")
  await expect(connect).toBeEnabled()
  await connect.evaluate(button => {
    // Deliver both browser activations before React can render the connecting state.
    button.click()
    button.click()
  })
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await expect(radioButton(page, "Push to Talk")).toBeEnabled()
  expect(offers).toEqual(["transceive"])
  expect(await page.evaluate(() => window.radioFixture.state().microphoneRequests)).toBe(1)
  await radioButton(page, "Disconnect").evaluate(button => {
    button.click()
    button.click()
  })
  await expect(connect).toBeEnabled()
  await expect.poll(() => closed).toEqual([member])
})

test("Home Connect starts and stops WebRTC while the site route stays selected", async ({ page }) => {
  await installRadio(page)
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const homeUrl = page.url()
  const home = homeHeading(page)
  const card = page.getByRole("group", { name: "2 m repeater", exact: true })
  const disclosure = card.getByRole("button", { name: "2 m repeater", exact: true })
  const actionName = homeActionName("2 m repeater", "Connect to", "Disconnect from")
  const cardButton = card.getByRole("menuitem", { name: actionName }).or(card.getByRole("button", { name: actionName }))
  const footer = page.getByRole("region", { name: "Radio connection", exact: true })
  const footerDisconnect = radioButton(page, "Disconnect")
  const talk = radioButton(page, "Push to Talk")
  const connectedName = footer.getByText(/^Connected to /)

  await expect(card.getByRole("button", { name: homeActionName("2 m repeater", "Actions for") })).toHaveAccessibleName(homeActionName("2 m repeater", "Actions for"))
  await expect(cardButton).toHaveCount(0)
  await openHomePortActions(page)
  await expect(cardButton).toHaveAccessibleName(homeActionName("2 m repeater", "Connect to"))
  await expect(footerDisconnect).toHaveCount(0)
  await expect(connectedName).toHaveCount(0)
  const opened = page.waitForRequest(request =>
    request.method() === "POST" && new URL(request.url()).pathname === collection)
  await cardButton.press("Enter")
  expect((await opened).postDataJSON().direction).toBe("transceive")
  await expect(talk).toBeEnabled()
  await expect(disclosure).toHaveAttribute("aria-expanded", "true")
  await expect(disclosure).toBeDisabled()
  await expect(cardButton).toHaveAccessibleName(homeActionName("2 m repeater", "Disconnect from"))
  await expect(cardButton).toBeEnabled()
  await expect(cardButton).toBeFocused()
  await expect(footerDisconnect).toHaveCount(0)
  await expect(connectedName).toHaveText(/^Connected to \u2068?2 m repeater\u2069?$/)
  await expect(home).toBeVisible()
  await expect(page).toHaveURL(homeUrl)

  const closed = page.waitForResponse(response =>
    response.request().method() === "DELETE" && new URL(response.url()).pathname === member)
  await cardButton.press("Enter")
  await closed
  await expect(footerDisconnect).toHaveCount(0)
  await expect(connectedName).toHaveCount(0)
  await expect(talk).toBeDisabled()
  await expect(cardButton).toHaveAccessibleName(homeActionName("2 m repeater", "Connect to"))
  await expect(cardButton).toBeEnabled()
  await expect(cardButton).toBeFocused()
  await expect(page).toHaveURL(homeUrl)
})

for (const control of ["port card", "expanded radio pane"]) {
  test(`Home cancels a pending radio connection from the ${control}`, async ({ page }) => {
    await installRadio(page)
    const requested = Promise.withResolvers()
    const reply = Promise.withResolvers()
    const answered = Promise.withResolvers()
    let opened = 0
    page.on("request", request => {
      if (request.method() === "POST" && new URL(request.url()).pathname === collection) opened++
    })
    await page.route("**/api/v1/status/ports/" + port + "/", async route => {
      requested.resolve()
      await reply.promise
      try {
        await route.fallback()
      } finally {
        answered.resolve()
      }
    })
    try {
      await page.goto("/")
      test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
      const card = page.getByRole("group", { name: "2 m repeater", exact: true })
      await openHomePortActions(page)
      await card.getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") }).press("Enter")
      await requested.promise
      if (control === "expanded radio pane") await radioButton(page, "Expand radio").press("Enter")
      const disconnect = control === "port card"
        ? card.getByRole("button", { name: homeActionName("2 m repeater", "Disconnect from") })
        : radioButton(page, "Disconnect")
      await expect(disconnect).toBeEnabled()
      if (control === "expanded radio pane") {
        await disconnect.focus()
        await disconnect.evaluate(button => {
          // Two native activations can be queued against the pending button.
          button.click()
          button.click()
        })
      } else await disconnect.press("Enter")
      await expect(disconnect).toHaveCount(0)
      if (control === "expanded radio pane") await expect(homeHeading(page)).toBeFocused()
      reply.resolve()
      await answered.promise
      expect(opened).toBe(0)
      await expect(radioButton(page, "Push to Talk")).toBeDisabled()
    } finally {
      reply.resolve()
    }
  })
}

test("signing out on Home cancels a pending radio before signing back in", async ({ page }) => {
  await installRadio(page)
  const requested = Promise.withResolvers()
  const release = Promise.withResolvers()
  const answered = Promise.withResolvers()
  const status = "/api/v1/status/ports/" + port + "/"
  let offers = 0
  page.on("request", request => {
    if (request.method() === "POST" && new URL(request.url()).pathname === collection) offers++
  })
  await page.route("**" + status, async route => {
    requested.resolve()
    await release.promise
    try {
      await route.fallback()
    } finally {
      answered.resolve()
    }
  }, { times: 1 })
  await page.route(url => url.pathname === "/oauth2/sign_out", route => route.fulfill({ status: 204 }))
  await page.route(url => url.pathname === "/oauth2/start", route => {
    expect(new URL(route.request().url()).searchParams.get("rd")).toBe("/")
    return route.fulfill({ status: 302, headers: { Location: "/" } })
  })
  const connect = async () => {
    const card = await openHomePortActions(page)
    await card.getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") }).press("Enter")
  }
  try {
    await page.goto("/")
    test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
    await connect()
    await requested.promise
    const canceled = page.waitForEvent("requestfailed", request => new URL(request.url()).pathname === status)
    const station = page.getByRole("banner")
    await station.getByRole("button", { name: "Sign out", exact: true }).press("Enter")
    const signIn = station.getByRole("button", { name: "Sign in", exact: true })
    await expect(signIn).toBeVisible()
    await canceled
    release.resolve()
    await answered.promise
    await expect(page.getByRole("group", { name: "2 m repeater", exact: true })).toHaveCount(0)
    expect(offers).toBe(0)

    await signIn.press("Enter")
    await expect(homeHeading(page)).toHaveText("River County Radio")
    await expect(radioButton(page, "Push to Talk")).toBeDisabled()
    expect(offers).toBe(0)
    await connect()
    await expect(radioButton(page, "Push to Talk")).toBeEnabled()
    expect(offers).toBe(1)
  } finally {
    release.resolve()
  }
})

test("Home roster refresh preserves an active radio until its port is removed", async ({ page }) => {
  await installRadio(page)
  const other = "1c8c415a-5808-48a6-a725-9cfe6c69ac21"
  const ports = "/api/v1/configuration/ports/"
  let roster = [port]
  await page.route("**" + ports, route => route.fulfill({ json: {
    configuration: { members: roster }, _links: { item: roster.map(id => ({ href: ports + id + "/" })) },
  } }))
  await page.route("**" + ports + other + "/", route => route.fulfill({ json: {
    id: other, configuration: { name: "70 cm repeater" }, _links: {},
  } }))
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const active = await openHomePortActions(page)
  await active.getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") }).press("Enter")
  await expect(radioButton(page, "Push to Talk")).toBeEnabled()

  const released = []
  page.on("request", request => {
    if (request.method() === "DELETE" && new URL(request.url()).pathname === member) released.push(request)
  })
  const refresh = page.getByRole("main").getByRole("button", { name: "Refresh status", exact: true })
  roster = [port, other]
  await refresh.press("Enter")
  const secondary = await openHomePortActions(page, "70 cm repeater")
  const connectName = homeActionName("70 cm repeater", "Connect to")
  const connect = secondary.getByRole("menuitem", { name: connectName })
  await expect(connect).toBeDisabled()
  await connect.press("Enter")
  await page.keyboard.press("Escape")
  await secondary.getByRole("button", { name: "70 cm repeater", exact: true }).press("Enter")
  await expect(secondary.getByRole("button", { name: connectName })).toBeDisabled()
  await expect(radioButton(page, "Push to Talk")).toBeEnabled()
  expect(released).toHaveLength(0)

  roster = [other]
  await refresh.press("Enter")
  await expect(active).toHaveCount(0)
  await expect(radioButton(page, "Push to Talk")).toBeDisabled()
  await expect.poll(() => released.length).toBe(1)
  await expect(page).toHaveURL("/")
})

test("returning to another port's Diagnostics preserves the active radio diagnostics pane", async ({ page }) => {
  await installRadio(page)
  const other = "1c8c415a-5808-48a6-a725-9cfe6c69ac21"
  const ports = "/api/v1/configuration/ports/"
  const descriptor = "/api/v1/status/ports/" + other + "/"
  const roster = Promise.withResolvers()
  await page.route("**" + ports, async route => {
    await roster.promise
    return route.fulfill({ json: { _links: { item: [port, other].map(id => ({ href: ports + id + "/" })) } } })
  })
  await page.route("**" + ports + other + "/", route => route.fulfill({ json: {
    id: other, configuration: { name: "70 cm repeater" }, _links: { "rpt:status": { href: descriptor } },
  } }))
  await page.route("**" + descriptor, route => route.fulfill({ json: { _links: {
    "rpt:status-snapshot": { href: "/api/v1/status/snapshot/?port=" + other },
  } } }))
  const original = "/?view=diagnostics&port=" + other
  try {
    await page.goto(original)
    test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
    await expect(page.getByRole("heading", { name: "Diagnostics", level: 1, exact: true })).toBeVisible()
    await expect(page.getByRole("navigation", { name: "Menu", exact: true })).toHaveAttribute("aria-busy", "true")
  } finally {
    roster.resolve()
  }
  await openNavigationPage(page, "Home")
  await expect(homeHeading(page)).toBeVisible()
  const active = await openHomePortActions(page)
  await active.getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") }).press("Enter")
  await expect(radioButton(page, "Push to Talk")).toBeEnabled()
  await radioButton(page, "Expand radio").press("Enter")
  await page.getByRole("button", { name: "Show diagnostics pane", exact: true }).press("Enter")
  const radioDiagnostic = page.getByRole("region", { name: "Diagnostics", exact: true })
  await expect(radioDiagnostic).toBeVisible()

  await page.evaluate(() => history.back())
  await expect(page).toHaveURL(original)
  await expect(page.getByRole("heading", { name: "Diagnostics", level: 1, exact: true })).toBeVisible()
  await expect(radioDiagnostic).toBeVisible()
  await expect(radioButton(page, "Push to Talk")).toBeEnabled()
  expect(await page.evaluate(() => window.radioFixture.state().microphoneRequests)).toBe(1)
})

test("radio uses timed PTT without a status socket where browser WebRTC is available", async ({ page }) => {
  const sockets = []
  page.on("websocket", socket => {
    if (new URL(socket.url()).pathname.includes("/status/")) sockets.push(socket.url())
  })
  await installRadio(page)
  await page.goto("/?port=" + port)

  const button = name => radioButton(page, name)
  if (!(await page.evaluate(() => typeof RTCPeerConnection === "function"))) {
    await expect(page.getByText("WebRTC audio is unavailable in this browser.")).toBeVisible()
    await expect(button("Connect")).toHaveCount(0)
    test.info().annotations.push({ type: "capability", description: "Browser does not expose RTCPeerConnection" })
    return
  }
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  await expect(button("Listen")).toHaveCount(0)
  await expect(button("Play audio")).toHaveCount(0)
  await button("Connect").click()
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await playWhenBlocked(page)
  await expect(button("Pause audio")).toHaveCount(0)
  const talk = button("Push to Talk")
  await expect(talk).toBeEnabled()
  expect(await radioState()).toMatchObject({ microphoneRequests: 1, offeredDirection: "transceive" })

  await talk.dispatchEvent("click")
  expect((await radioState()).requests).toHaveLength(0)
  await holdKey(page, talk)
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.keyboard.up("Enter")
  await page.evaluate(() => window.radioFixture.grants())
  await expect.poll(async () => (await radioState()).releases.length).toBe(1)
  expect((await radioState()).leases).toHaveLength(0)

  await expect(talk).toBeEnabled()
  await talk.scrollIntoViewIfNeeded()
  const target = await talk.boundingBox()
  await page.mouse.move(target.x + target.width / 2, target.y + target.height / 2)
  await page.mouse.down()
  await expect.poll(async () => (await radioState()).requests.length).toBe(2)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  expect((await radioState()).leases).toHaveLength(0)
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)
  expect((await radioState()).leases[0]).toMatchObject({ grant: "2", epoch: "2", sequence: expect.stringMatching(/^\d+$/) })

  await page.mouse.move(0, 0)
  await page.mouse.up()
  await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1", "2"])
  await expect(talk).toBeEnabled()
  expect((await radioState()).requests).toHaveLength(2)
  expect((await radioState()).microphoneEnabled).toBe(false)
  // Packets already on the unordered channel can arrive for its 100 ms lifetime.
  await page.waitForTimeout(100)
  const total = (await radioState()).leases.length
  await page.waitForTimeout(100)
  expect((await radioState()).leases).toHaveLength(total)
  const closed = page.waitForResponse(response => response.request().method() === "DELETE" && response.url().includes(member))
  await button("Disconnect").click()
  await closed
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
  expect(sockets).toEqual([])
})

test("PTT ramps the outgoing audio over one frame and sends RTP only while keyed", async ({ page }) => {
  await installRadio(page, { steadyMicrophone: true })
  await page.addInitScript(() => {
    const Context = window.AudioContext
    window.pttEnvelope = []
    window.pttSamples = []
    window.AudioContext = class extends Context {
      createMediaStreamSource(stream) {
        const source = super.createMediaStreamSource(stream)
        if (window.radioFixture.isMicrophoneStream(stream)) this.microphoneSource = source
        return source
      }
      createGain() {
        const node = super.createGain()
        if (!this.microphoneSource) return node
        // Measure the transmit gain against a stable reference on the same
        // clock and confirm the actual microphone input separately.
        const referenceLevel = 0.25
        const reference = this.createConstantSource()
        reference.offset.value = referenceLevel
        reference.connect(node)
        reference.start()
        const set = node.gain.setValueAtTime.bind(node.gain)
        const ramp = node.gain.linearRampToValueAtTime.bind(node.gain)
        let start
        node.gain.setValueAtTime = (gain, time) => {
          start = time
          return set(gain, time)
        }
        node.gain.linearRampToValueAtTime = (gain, end) => {
          window.pttEnvelope.push({ gain, end, duration: end - start })
          return ramp(gain, end)
        }
        const worklet = URL.createObjectURL(new Blob([
          "class PttProbe extends AudioWorkletProcessor { process(inputs) { " +
          "const samples = inputs[0]?.[0]; const microphone = inputs[1]?.[0]; " +
          "const microphoneActive = microphone?.some(sample => Math.abs(sample) > 0.02) ?? false; " +
          `const levels = samples?.map((sample, i) => sample / (${referenceLevel} + (microphone?.[i] ?? 0))); ` +
          "if (levels) this.port.postMessage({ currentFrame, sampleRate, levels, microphoneActive }); " +
          "return true; } } registerProcessor('ptt-probe', PttProbe);",
        ], { type: "text/javascript" }))
        void this.audioWorklet.addModule(worklet).then(() => {
          const probe = new AudioWorkletNode(this, "ptt-probe", { numberOfInputs: 2, numberOfOutputs: 0 })
          probe.port.onmessage = event => window.pttSamples.push(event.data)
          node.connect(probe)
          this.microphoneSource.connect(probe, 0, 1)
          window.pttProbeReady = true
        }).finally(() => URL.revokeObjectURL(worklet))
        return node
      }
    }
  })
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await radioButton(page, "Connect").press("Enter")
  const talk = radioButton(page, "Push to Talk")
  const state = () => page.evaluate(() => window.radioFixture.state())
  await expect(talk).toBeEnabled()
  await page.waitForFunction(() => window.pttProbeReady)
  expect(await state()).toMatchObject({ microphoneEnabled: false, outputEnabled: false })
  await playWhenBlocked(page)
  await page.getByRole("region", { name: "Radio connection" }).locator("audio").evaluate(async element => {
    const context = new AudioContext()
    const stream = element.srcObject
    window.pttPlaybackBridged = !window.radioFixture.isRemoteAudioStream(stream)
    const source = context.createMediaStreamSource(stream)
    const probe = context.createAnalyser()
    source.connect(probe)
    await context.resume()
    const samples = new Float32Array(probe.fftSize)
    window.pttReceivePeak = () => {
      if (element.srcObject !== stream || element.paused || !stream.getAudioTracks()[0]?.enabled) return 0
      probe.getFloatTimeDomainData(samples)
      return Math.max(...samples.map(Math.abs))
    }
  })
  expect(await page.evaluate(() => window.pttPlaybackBridged)).toBe(true)
  const receivePeak = () => page.evaluate(() => window.pttReceivePeak())
  const packets = () => page.evaluate(() => window.radioFixture.audioRtpPackets())
  async function afterReceiveWindow(before) {
    // Incoming audio RTP supplies a live observation window without counting RTCP or ICE.
    await expect.poll(async () => (await packets()).received).toBeGreaterThanOrEqual(before.received + 10)
    return packets()
  }
  const beforeTalk = await packets()
  expect(beforeTalk.transmitted).toBe(0)
  expect((await afterReceiveWindow(beforeTalk)).transmitted).toBe(0)
  // Keep the actual ready sample from the 0.04-amplitude remote fixture.
  // A separate read during codec startup can use a partial frame as baseline.
  let receiveLevel
  await expect.poll(async () => {
    receiveLevel = await receivePeak()
    return receiveLevel
  }).toBeGreaterThan(0.025)

  await holdKey(page, talk)
  await expect.poll(async () => (await state()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  expect(await state()).toMatchObject({ processedOutput: true, outputEnabled: true, microphoneEnabled: true })
  // Chromium connects the synthetic stream to the capture graph asynchronously.
  await page.waitForFunction(() => window.pttSamples.at(-1)?.microphoneActive)
  expect(await page.evaluate(() => window.pttEnvelope)).toEqual([])
  expect(await page.evaluate(() => Math.max(...window.pttSamples.slice(-4)
    .flatMap(({ levels }) => Array.from(levels, Math.abs))))).toBe(0)
  expect((await state()).captureOptions).toEqual([{ audio: captureAudio }])

  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(() => page.evaluate(() => window.pttEnvelope.map(event => event.gain))).toEqual([1])
  const heldStart = await packets()
  const heldEnd = await afterReceiveWindow(heldStart)
  expect(heldEnd.transmitted).toBeGreaterThan(heldStart.transmitted)
  await expect.poll(async () => (await receivePeak()) / receiveLevel).toBeCloseTo(0.1, 1)
  // Release after the worklet has rendered the rise, not just after it was scheduled.
  const renderedLatestRamp = () => {
    const envelope = window.pttEnvelope.at(-1)
    const chunk = window.pttSamples.at(-1)
    return chunk && (chunk.currentFrame + chunk.levels.length) / chunk.sampleRate >= envelope.end
  }
  await page.waitForFunction(renderedLatestRamp)
  await page.keyboard.up("Enter")
  await expect.poll(() => page.evaluate(() => window.pttEnvelope.map(event => event.gain))).toEqual([1, 0])
  await page.waitForFunction(renderedLatestRamp)
  await expect.poll(async () => (await state()).releases.length).toBe(1)
  for (const { duration } of await page.evaluate(() => window.pttEnvelope)) {
    expect(duration).toBeCloseTo(0.020, 6)
  }
  expect(await state()).toMatchObject({ microphoneEnabled: false, outputEnabled: false })
  // Allow the release ramp and any already submitted packets to reach the peer.
  const drained = await afterReceiveWindow(await packets())
  expect(drained.transmitted).toBeGreaterThanOrEqual(heldEnd.transmitted)
  expect((await afterReceiveWindow(drained)).transmitted).toBe(drained.transmitted)
  await expect.poll(async () => (await receivePeak()) / receiveLevel).toBeCloseTo(1, 0)
  const transitions = await page.evaluate(() => window.pttEnvelope.map(({ gain, end, duration }) => {
    // The audio thread may receive automation after the start of its nominal
    // interval. Find distinct intermediate levels in the rendered window.
    const targets = gain === 1 ? [0.25, 0.5, 0.75] : [0.75, 0.5, 0.25]
    const times = []
    for (const { currentFrame, sampleRate, levels } of window.pttSamples) {
      const first = Math.max(0, Math.ceil((end - duration) * sampleRate) - currentFrame)
      const last = Math.min(levels.length, Math.floor(end * sampleRate) - currentFrame + 1)
      for (let index = first; index < last; index++) {
        if (Math.abs(levels[index] - targets[times.length]) < 0.03) {
          times.push((currentFrame + index) / sampleRate)
          if (times.length === targets.length) return times
        }
      }
    }
    return times
  }))
  for (const times of transitions) {
    expect(times).toHaveLength(3)
    expect(times[2] - times[0]).toBeGreaterThan(0.001)
  }
})

test("keyboard playback volume changes the receive waveform without native volume support", async ({ page }) => {
  await installRadio(page)
  await page.addInitScript(() => {
    Object.defineProperty(HTMLMediaElement.prototype, "volume", {
      configurable: true, get: () => 1, set() {},
    })
    if (localStorage.getItem("rpt-console-speaker-volume") === null) {
      localStorage.setItem("rpt-console-speaker-volume", "25")
    }
    const createGain = AudioContext.prototype.createGain
    window.speakerGainAtConnect = new Map()
    AudioContext.prototype.createGain = function () {
      const node = createGain.call(this)
      const connect = node.connect
      node.connect = (destination, ...args) => {
        if (destination instanceof MediaStreamAudioDestinationNode) {
          window.speakerGainAtConnect.set(destination.stream.id, node.gain.value)
        }
        return connect.call(node, destination, ...args)
      }
      return node
    }
  })
  const configurationWrites = []
  page.on("request", request => {
    if (new URL(request.url()).pathname.startsWith("/api/v1/configuration/") &&
        ["PATCH", "PUT", "POST", "DELETE"].includes(request.method())) configurationWrites.push(request.method())
  })
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const connection = page.getByRole("region", { name: "Radio connection" })
  await connection.getByRole("button", { name: "Connect", exact: true }).press("Enter")
  await openRadioPreferences(page)
  await playWhenBlocked(page)

  const volume = page.getByRole("slider", { name: "Receive speaker volume", exact: true })
  const transmitVolume = page.getByRole("slider", { name: "Transmit speaker volume", exact: true })
  await expect(volume).toBeFocused()
  await expect(volume).toHaveValue("25")
  await expect(transmitVolume).toHaveValue("10")
  const audio = connection.locator("audio")
  await audio.evaluate(async element => {
    const context = new AudioContext()
    const stream = element.srcObject
    const source = context.createMediaStreamSource(stream)
    const probe = context.createAnalyser()
    source.connect(probe)
    await context.resume()
    const samples = new Float32Array(probe.fftSize)
    window.speakerReadout = () => {
      probe.getFloatTimeDomainData(samples)
      return {
        peak: Math.max(...samples.map(Math.abs)), playing: element.srcObject === stream && !element.paused,
        initialGain: window.speakerGainAtConnect.get(stream.id),
      }
    }
  })
  const readout = () => page.evaluate(() => window.speakerReadout())
  await expect.poll(async () => (await readout()).peak).toBeGreaterThan(0.002)
  const initial = await readout()
  await volume.press("End")
  await expect.poll(async () => (await readout()).peak).toBeGreaterThan(initial.peak * 2)
  expect(initial.initialGain).toBe(0.25)
  expect(initial.playing).toBe(true)
  await volume.press("Home")
  await expect.poll(async () => (await readout()).peak).toBeLessThan(0.001)
  await volume.press("ArrowRight")
  await expect(volume).toBeFocused()
  await expect(volume).toHaveValue("1")
  await expect(volume).toHaveAttribute("aria-valuetext", /^\u2068?1\u2069?%$/)
  await expect(audio).toHaveJSProperty("volume", 1)
  expect((await readout()).playing).toBe(true)
  await expect(connection.getByRole("button", { name: "Pause audio", exact: true })).toHaveCount(0)
  expect(await page.evaluate(() => window.radioFixture.state())).toMatchObject({
    offeredDirection: "transceive", microphoneRequests: 1, microphoneEnabled: false, requests: [],
  })
  await transmitVolume.press("ArrowRight")
  await expect(transmitVolume).toHaveValue("11")
  await expect(volume).toHaveValue("1")
  await page.goto("/?view=preferences")
  await expect(transmitVolume).toHaveValue("11")
  await expect(volume).toHaveValue("1")
  expect(configurationWrites).toEqual([])
})

test("a failed playback retry moves focus to Disconnect", async ({ page }) => {
  await installRadio(page)
  await page.addInitScript(() => {
    localStorage.setItem("rpt-console-speaker-volume", "25")
    const createSource = AudioContext.prototype.createMediaStreamSource
    AudioContext.prototype.createMediaStreamSource = function (input) {
      if (window.radioFixture.isRemoteAudioStream(input)) {
        throw new DOMException("Fixture Web Audio unavailable for receive", "NotSupportedError")
      }
      return createSource.call(this, input)
    }
  })
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radio = page.getByRole("region", { name: "Radio connection", exact: true })
  const play = radio.getByRole("button", { name: "Play audio", exact: true })
  const disconnect = radio.getByRole("button", { name: "Disconnect", exact: true })

  await radio.getByRole("button", { name: "Connect", exact: true }).press("Enter")
  await expect(play).toBeVisible()
  await expect(radio.locator("audio")).toHaveJSProperty("volume", 0.25)
  await radio.locator("audio").evaluate(audio => {
    audio.play = () => Promise.reject(new DOMException("Fixture playback failure", "NotSupportedError"))
  })
  await play.press("Enter")

  const warning = radio.getByRole("status").filter({
    hasText: /^Audio playback could not start\. Disconnect and reconnect to try again\.$/,
  })
  await expect(warning).toHaveCount(1)
  await expect(warning).toBeVisible()
  await expect(play).toHaveCount(0)
  await expect(disconnect).toBeFocused()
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
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await expect.poll(() => streams.length).toBe(1)

  const button = name => radioButton(page, name)
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  await button("Connect").click()
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await playWhenBlocked(page)
  await holdKey(page, button("Push to Talk"))
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)

  streaming = false
  await streams[0].close({ code: 1011 })
  await expect(page.getByRole("alert").filter({ hasText: "Status feed interrupted" })).toBeVisible()
  const leasesAfterLoss = (await radioState()).leases.length
  const receivedAfterLoss = await page.evaluate(() => window.radioFixture.receiveObservation().rtpTimestamp)
  // Renew beyond the previous packets' 100 ms lifetime with no live status feed.
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(leasesAfterLoss + 4)
  await page.waitForFunction(previous => {
    const timestamp = window.radioFixture.receiveObservation()?.rtpTimestamp
    return Number.isInteger(timestamp) && timestamp !== previous
  }, receivedAfterLoss)
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await expect(page.locator("audio")).toHaveJSProperty("paused", false)
  expect(await radioState()).toMatchObject({ microphoneRequests: 1, microphoneEnabled: true, releases: [] })
  expect(streams).toHaveLength(1)

  await page.keyboard.up("Enter")
  await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1"])
  expect((await radioState()).microphoneEnabled).toBe(false)
  await button("Disconnect").click()
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
})

for (const mode of ["hold", "toggle"]) test(`ICE failure automatically retires PTT and requires fresh Ready in ${mode} mode`, async ({ page }) => {
  const toggle = mode === "toggle"
  await installRadio(page)
  await page.goto(toggle ? "/?view=preferences" : "/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")

  const button = name => radioButton(page, name)
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  if (toggle) {
    await page.getByRole("checkbox", { name: "Toggle Push to Talk", exact: true }).check()
    await openPortConfiguration(page)
  }
  const initial = page.waitForRequest(request => new URL(request.url()).pathname === collection && request.method() === "POST")
  await button("Connect").click()
  const initialOffer = (await initial).postDataJSON().offer
  const talk = button("Push to Talk")
  if (toggle) {
    await expect(talk).toBeEnabled()
    await talk.press("Enter")
  } else await holdKey(page, talk)
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)

  const restarted = page.waitForResponse(response => new URL(response.url()).pathname === member &&
    response.request().method() === "PUT" && response.request().postDataJSON().action === "restart", { timeout: 5000 })
  await page.evaluate(() => window.radioFixture.setIceFailure(true))
  const response = await restarted
  await expect(button("Restart ICE")).toHaveCount(0)
  const restartedOffer = response.request().postDataJSON()
  expect(restartedOffer).toMatchObject({ action: "restart", ice_generation: "1" })
  const fragment = sdp => sdp.match(/^a=ice-ufrag:([^\r\n]+)/m)?.[1]
  expect(fragment(initialOffer)).toBeTruthy()
  expect(fragment(restartedOffer.offer)).toBeTruthy()
  expect(fragment(restartedOffer.offer)).not.toBe(fragment(initialOffer))
  expect((await response.json()).ice_generation).toBe("2")
  await expect(talk).toBeDisabled()
  await expect(page.locator(".console-panel [aria-live=assertive]").filter({
    hasText: "Audio interrupted. Reconnecting.",
  })).toBeVisible()
  await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1"])
  expect((await radioState()).microphoneEnabled).toBe(false)

  await page.evaluate(() => window.radioFixture.setIceFailure(false))
  await expect(talk).toBeDisabled()
  await page.evaluate(() => window.radioFixture.ready())
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await expect(talk).toBeEnabled()
  expect(await radioState()).toMatchObject({ microphoneRequests: 1, microphoneEnabled: false, requests: [{ ice_generation: "1" }] })
  if (toggle) {
    await expect(talk).toHaveAttribute("aria-pressed", "false")
    await talk.press("Space")
  } else {
    await page.keyboard.up("Enter")
    await holdKey(page, talk, "Space")
  }
  await expect.poll(async () => (await radioState()).requests.map(({ ice_generation }) => ice_generation)).toEqual(["1", "2"])
  if (toggle) await talk.press("Space")
  else await page.keyboard.up("Space")
  const closed = page.waitForResponse(response => response.request().method() === "DELETE" &&
    new URL(response.url()).pathname === member && new URL(response.url()).searchParams.get("ice_generation") === "2")
  await button("Disconnect").click()
  await closed
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
})

test("keyboard Push to Talk starts once on keydown and releases on keyup or focus loss", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  const talk = page.getByRole("button", { name: "Push to Talk", exact: true })
  const disconnect = page.getByRole("button", { name: "Disconnect", exact: true })
  await radioButton(page, "Connect").press("Space")

  await holdKey(page, talk)
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)

  await page.keyboard.down("Enter")
  await page.keyboard.down("Space")
  await page.keyboard.up("Space")
  expect((await radioState()).requests).toHaveLength(1)
  expect((await radioState()).microphoneEnabled).toBe(true)
  await page.keyboard.up("Enter")
  await expect(talk).toBeFocused()
  await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1"])
  expect((await radioState()).microphoneEnabled).toBe(false)

  await holdKey(page, talk, "Space")
  await expect.poll(async () => (await radioState()).requests.length).toBe(2)
  await disconnect.focus()
  await page.keyboard.up("Space")
  await page.evaluate(() => window.radioFixture.grants())
  await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1", "2"])
  expect(await radioState()).toMatchObject({ microphoneEnabled: false, requests: [{ ice_generation: "1" }, { ice_generation: "1" }] })
})

test("failed pointer capture cancels talk before the mouse button is released", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radio = page.getByRole("region", { name: "Radio connection", exact: true })
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const state = () => page.evaluate(() => window.radioFixture.state())

  await radio.getByRole("button", { name: "Connect", exact: true }).press("Enter")
  await expect(talk).toBeEnabled()
  await talk.focus()
  await talk.evaluate(button => {
    const capture = button.setPointerCapture.bind(button)
    // Preserve the real pointerdown and let the browser reject an inactive pointer ID.
    button.setPointerCapture = () => capture(-1)
  })
  await talk.hover()
  await page.mouse.down()
  try {
    await expect(radio.getByText("Transmit canceled. Waiting for controller.", { exact: true })).toBeVisible()
    await expect.poll(async () => (await state()).requests.length).toBe(1)
    await page.evaluate(() => window.radioFixture.grants())
    await expect.poll(async () => (await state()).releases).toEqual([{ type: "release_talk", grant: "1", epoch: "1" }])
    expect(await state()).toMatchObject({ microphoneEnabled: false, leases: [] })
  } finally {
    await page.mouse.up()
  }
  await expect(talk).toBeEnabled()
})

test("an ungranted keyboard hold keeps its recovery warning and safely returns a late grant", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radio = page.getByRole("region", { name: "Radio connection" })
  const state = () => page.evaluate(() => window.radioFixture.state())
  await radio.getByRole("button", { name: "Connect", exact: true }).press("Enter")
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const warning = radio.getByRole("status").filter({ hasText: /expired/i })
  await holdKey(page, talk)
  await expect.poll(async () => (await state()).requests.length).toBe(1)
  await expect(warning).toBeVisible()
  await page.keyboard.up("Enter")
  await expect(talk).toBeFocused()
  await expect(talk).toBeDisabled()

  const spoken = await warning.evaluate(async element => {
    const { readStructure } = await import("/test/browser/reader.js")
    return readStructure(element)
  })
  expect(spoken.join(" ")).toMatch(/expired.*(?:reconnect|disconnect.*connect)/is)
  await page.keyboard.press("Enter")
  expect(await state()).toMatchObject({ microphoneEnabled: false, requests: [{ ice_generation: "1" }], leases: [], releases: [] })

  await page.evaluate(() => window.radioFixture.grants())
  await expect.poll(async () => (await state()).releases).toEqual([{ type: "release_talk", grant: "1", epoch: "1" }])
  await expect(talk).toBeEnabled()
  await expect(warning).toHaveCount(0)
  expect(await state()).toMatchObject({ microphoneEnabled: false, requests: [{ ice_generation: "1" }], leases: [] })
  const closed = page.waitForResponse(response =>
    new URL(response.url()).pathname === member && response.request().method() === "DELETE")
  await radio.getByRole("button", { name: "Disconnect", exact: true }).click()
  await closed
  await page.unrouteAll({ behavior: "wait" })
})

test("microphone permission denial leaves audio playable and allows a keyboard retry", async ({ page }) => {
  await installRadio(page, { denyMicrophone: true })
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const button = name => radioButton(page, name)
  const radioState = () => page.evaluate(() => window.radioFixture.state())

  await button("Connect").press("Enter")
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  const connection = page.getByRole("region", { name: "Radio connection", exact: true })
  const announcements = connection.getByRole("status")
  const warning = announcements.filter({ hasText: /^Permission denied$/ })
  await expect(warning).toHaveCount(1)
  await expect(warning).toBeVisible()
  await expect(announcements.filter({ hasText: /^(Audio connected|Idle)$/ })).toHaveCount(0)
  await expect(button("Push to Talk")).toBeDisabled()
  expect(await radioState()).toMatchObject({ microphoneRequests: 1, requests: [], leases: [] })

  const accessibility = await new AxeBuilder({ page })
    .options({ rules: { "color-contrast-enhanced": { enabled: true } } })
    .withRules(["aria-allowed-role", "definition-list", "color-contrast-enhanced"])
    .analyze()
  expect(accessibility.violations).toEqual([])
  expect(accessibility.passes.map(({ id }) => id)).toEqual(expect.arrayContaining([
    "aria-allowed-role", "definition-list", "color-contrast-enhanced",
  ]))

  const autoplay = announcements.filter({ hasText: "Select Play audio to begin playback." })
  await expect(autoplay).toBeVisible()
  await playWhenBlocked(page)
  await expect(autoplay).toHaveCount(0)
  await expect(warning).toHaveCount(1)

  const retry = button("Enable microphone")
  await retry.focus()
  await expect(retry).toBeFocused()
  await page.keyboard.press("Enter")
  await expect(button("Push to Talk")).toBeEnabled()
  await expect(retry).toHaveCount(0)
  await expect(page.locator("audio")).toHaveJSProperty("paused", false)
  expect(await radioState()).toMatchObject({
    microphoneRequests: 2, microphoneEnabled: false, requests: [], leases: [],
  })
  await expect(connection.getByText("Ready", { exact: true })).toBeVisible()
  await expect(announcements.filter({ hasText: /^Ready$/ })).toHaveCount(0)
  await expect(warning).toHaveCount(0)
  await expect(button("Push to Talk")).toBeFocused()
  await expect(page.getByRole("button", { name: "Show diagnostics pane", exact: true })).toBeVisible()
  await page.keyboard.press("Shift+Tab")
  await expect(button("Minimize radio")).toBeFocused()
  await page.keyboard.press("Shift+Tab")
  await expect(button("Disconnect")).toBeFocused()
  expect((await radioState()).requests).toHaveLength(0)
  await expect(button("Pause audio")).toHaveCount(0)
  await button("Disconnect").press("Enter")
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
})

test("toggle Push to Talk cannot request airtime without microphone permission", async ({ page }) => {
  await installRadio(page, { denyMicrophone: true })
  await page.addInitScript(() => localStorage.setItem("rpt-console-ptt-toggle", "true"))
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await radioButton(page, "Connect").press("Enter")
  await expect(radioButton(page, "Enable microphone")).toBeVisible()
  const talk = radioButton(page, "Push to Talk")
  await expect(talk).toHaveAttribute("aria-disabled", "true")
  await talk.focus()
  await expect(talk).toBeFocused()
  await page.keyboard.press("Space")
  await expect(talk).toHaveAttribute("aria-pressed", "false")
  expect(await page.evaluate(() => window.radioFixture.state())).toMatchObject({
    microphoneRequests: 1, requests: [], leases: [],
  })
  await radioButton(page, "Enable microphone").press("Enter")
  await expect(talk).toBeEnabled()
  await expect(talk).toBeFocused()
})

test("signing out releases the active talk lease when HAL cleanup cannot complete", async ({ page }) => {
  await installRadio(page)
  await page.route("**/oauth2/**", route => route.fulfill({ status: 204 }))
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const button = name => radioButton(page, name)
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  await button("Connect").click()
  await openNavigationPage(page, "Home")
  await holdKey(page, button("Push to Talk"))
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)
  expect((await radioState()).microphoneEnabled).toBe(true)

  await page.route(url => url.pathname === member && url.searchParams.has("ice_generation"), route => route.abort())
  const signOut = page.waitForRequest(request => new URL(request.url()).pathname === "/oauth2/sign_out")
  // Keep the real keyboard hold active until sign-out retires the session.
  await page.getByRole("button", { name: "Sign out", exact: true }).evaluate(button => button.click())
  await signOut
  await page.keyboard.up("Enter")
  await expect.poll(async () => (await radioState()).releases).toEqual([
    { type: "release_talk", grant: "1", epoch: "1" },
  ])
  expect((await radioState()).microphoneEnabled).toBe(false)
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible()
  await expect(button("Push to Talk")).toHaveCount(0)
})

test("status authorization expiry releases active WebRTC talk and focuses sign-in", async ({ page }) => {
  const streamHref = "/api/v1/status/stream/"
  let stream
  let snapshot
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    stream = socket
    stream.send(JSON.stringify({ boot_id: snapshot.boot_id, type: "snapshot", seq: "1", data: snapshot }))
  })
  await installRadio(page, { statusSnapshot: (_scope, cut) => {
    snapshot = { ...cut, _links: { "rpt:status-stream": { href: streamHref } } }
    return snapshot
  } })
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await expect.poll(() => Boolean(stream)).toBe(true)

  const button = name => radioButton(page, name)
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  await button("Connect").click()
  await holdKey(page, button("Push to Talk"))
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)
  expect((await radioState()).microphoneEnabled).toBe(true)
  await expect(button("Push to Talk")).toBeFocused()

  const closeMember = url => url.pathname === member && url.searchParams.has("ice_generation")
  await page.route(closeMember, route => route.fulfill({ status: 401, json: { code: "unauthorized" } }))
  const closed = page.waitForResponse(response => response.request().method() === "DELETE" &&
    closeMember(new URL(response.url())))
  await stream.close({ code: 1008, reason: "authorization_expired" })
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeFocused()
  await page.keyboard.up("Enter")
  expect((await closed).status()).toBe(401)
  await expect(page.getByRole("region", { name: "Radio connection", exact: true })).toHaveCount(0)
  await expect.poll(async () => (await radioState()).releases).toEqual([
    { type: "release_talk", grant: "1", epoch: "1" },
  ])
  expect((await radioState()).microphoneEnabled).toBe(false)
  // An unordered packet already in flight can arrive within its lifetime.
  await page.waitForTimeout(100)
  const leases = (await radioState()).leases.length
  await page.waitForTimeout(100)
  expect((await radioState()).leases).toHaveLength(leases)
})

test.describe("radio touch", () => {
  test.use({ hasTouch: true })

  test("native touch cancels held talk and a late grant cannot rekey it", async ({ page, browserName }) => {
    test.skip(browserName !== "chromium", "Native touch cancellation requires Chromium CDP")
    await page.setViewportSize({ width: 390, height: 844 })
    await installRadio(page)
    await page.goto("/?port=" + port)
    test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
    const radio = page.getByRole("region", { name: "Radio connection", exact: true })
    const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
    const radioState = () => page.evaluate(() => window.radioFixture.state())
    const requests = async () => (await radioState()).requests.length
    const releases = async () => (await radioState()).releases.map(row => row.grant)

    await radio.getByRole("button", { name: "Connect", exact: true }).tap()
    await expect(talk).toBeEnabled()
    await talk.scrollIntoViewIfNeeded()
    const target = await talk.boundingBox()
    const point = { x: target.x + target.width / 2, y: target.y + target.height / 2 }
    await talk.evaluate(button => {
      for (const type of ["pointerdown", "pointermove", "pointercancel", "pointerup"]) {
        button.addEventListener(type, event => {
          if (event.isTrusted && event.pointerType === "touch") button.dataset.touchEvent = event.type
        })
      }
    })
    const touch = await page.context().newCDPSession(page)
    let held = false
    const dispatch = async (type, touchPoints = []) => {
      await touch.send("Input.dispatchTouchEvent", { type, touchPoints })
      held = touchPoints.length > 0
    }
    try {
      await dispatch("touchStart", [point])
      await expect.poll(requests).toBe(1)
      await page.evaluate(() => window.radioFixture.grants())
      await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
      await page.evaluate(() => window.radioFixture.observe())
      await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)

      await dispatch("touchMove", [{ x: Math.max(0, target.x - 4), y: point.y }])
      await expect(talk).toHaveAttribute("data-touch-event", "pointermove")
      expect(await releases()).toEqual([])
      expect((await radioState()).microphoneEnabled).toBe(true)
      await dispatch("touchCancel")
      await expect(talk).toHaveAttribute("data-touch-event", "pointercancel")
      await expect.poll(releases).toEqual(["1"])
      await expect(talk).toBeEnabled()
      expect((await radioState()).microphoneEnabled).toBe(false)

      await dispatch("touchStart", [point])
      await expect.poll(requests).toBe(2)
      await dispatch("touchEnd")
      await expect(talk).toHaveAttribute("data-touch-event", "pointerup")
      await expect(radio.getByText("Transmit canceled. Waiting for controller.", { exact: true })).toBeVisible()
      await expect(talk).toBeDisabled()

      // Keep a fresh contact down while the canceled request awaits its late grant.
      await dispatch("touchStart", [point])
      await page.evaluate(() => window.radioFixture.grants())
      await expect.poll(releases).toEqual(["1", "2"])
      await expect(radio.getByText("Idle", { exact: true })).toBeVisible()
      expect(await requests()).toBe(2)
      await dispatch("touchEnd")
      const final = await radioState()
      expect(final.requests).toHaveLength(2)
      expect(final.leases.every(lease => lease.grant === "1")).toBe(true)
      expect(final.microphoneEnabled).toBe(false)

      await expect(talk).toBeEnabled()
      await talk.focus()
      const ready = await talk.boundingBox()
      await dispatch("touchStart", [{ x: ready.x + ready.width / 2, y: ready.y + ready.height / 2 }])
      await expect(talk).toHaveAttribute("data-touch-event", "pointerdown")
      await expect.poll(requests).toBe(3)
      await page.evaluate(() => window.radioFixture.grants())
      await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
      await page.evaluate(() => window.radioFixture.observe())
      const renewed = async () => (await radioState()).leases.filter(lease => lease.grant === "3").length
      await expect.poll(renewed).toBeGreaterThan(1)

      await dispatch("touchEnd")
      await expect(talk).toHaveAttribute("data-touch-event", "pointerup")
      await expect.poll(releases).toEqual(["1", "2", "3"])
      await expect(talk).toBeFocused()
      await expect(talk).toBeEnabled()
      expect(await requests()).toBe(3)
      expect((await radioState()).microphoneEnabled).toBe(false)
      // Allow an in-flight timing packet to arrive within its 100 ms lifetime.
      await page.waitForTimeout(100)
      const released = await renewed()
      await page.waitForTimeout(100)
      expect(await renewed()).toBe(released)
    } finally {
      if (held) await dispatch("touchCancel")
      await touch.detach()
    }
  })

  test("abandoning a held touch releases talk when HAL cleanup is unreachable", async ({ page, browserName }) => {
    test.skip(browserName !== "chromium", "Splitting native touch start and end requires Chromium CDP")
    await installRadio(page)
    await page.goto("/?port=" + port)
    test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")),
      "Browser does not expose RTCPeerConnection")
    const radioState = () => page.evaluate(() => window.radioFixture.state())

    await radioButton(page, "Connect").tap()
    const talk = page.getByRole("button", { name: "Push to Talk", exact: true })
    await expect(talk).toBeEnabled()
    await talk.scrollIntoViewIfNeeded()
    const target = await talk.boundingBox()
    const touch = await page.context().newCDPSession(page)
    try {
      await touch.send("Input.dispatchTouchEvent", {
        type: "touchStart",
        touchPoints: [{ x: target.x + target.width / 2, y: target.y + target.height / 2 }],
      })
      await expect.poll(async () => (await radioState()).requests.length).toBe(1)
      await page.evaluate(() => window.radioFixture.grants())
      await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
      await page.evaluate(() => window.radioFixture.observe())
      await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)

      const closeLink = url => url.pathname === member && url.searchParams.has("ice_generation")
      await page.route(closeLink, route => route.abort())
      const closeAttempt = page.waitForRequest(request => request.method() === "DELETE" && closeLink(new URL(request.url())))
      await page.getByRole("button", { name: "Disconnect", exact: true }).press("Enter")
      await closeAttempt
      await expect.poll(async () => (await radioState()).releases.map(({ grant }) => grant)).toEqual(["1"])
      expect((await radioState()).microphoneEnabled).toBe(false)
      await expect(talk).toBeDisabled()
    } finally {
      await touch.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] })
      await touch.detach()
    }
  })
})

test("a matching codec meter aligns with the real receiving audio track", async ({ page }) => {
  await verifyReceiverMeter(page, false)
})

test("Diagnostics aligns a matching codec meter after same-port navigation", async ({ page }) => {
  await verifyReceiverMeter(page, true)
})

test("Radio uses Automatic while a saved microphone is unplugged and restores it on return", async ({ page }) => {
  const preference = "rpt-console-microphone"
  const saved = "USB microphone"
  const builtIn = "Built-in microphone"
  await installRadio(page, { microphoneDevices: [builtIn] })
  await page.addInitScript(({ preference, saved }) => localStorage.setItem(preference, saved), { preference, saved })
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await radioButton(page, "Connect").click()
  const talk = radioButton(page, "Push to Talk")
  await expect(talk).toBeEnabled()
  const microphone = page.getByRole("combobox", { name: "Microphone input", exact: true })
  const requestedDevices = () => page.evaluate(() => window.radioFixture.state().captureOptions
    .map(({ audio }) => audio.deviceId?.exact ?? ""))
  await openNavigationPage(page, "Controller Settings", "Application Settings")
  await expect(microphone.locator("option:checked")).toHaveText("Automatic")
  expect(await requestedDevices()).toEqual([saved, ""])

  await page.evaluate(devices => window.radioFixture.setMicrophoneDevices(devices), [saved, builtIn])
  await expect.poll(requestedDevices).toEqual([saved, "", saved])
  await expect(microphone.locator("option:checked")).toHaveText(saved)

  await page.evaluate(() => window.radioFixture.setMicrophoneDevices([], true))
  await expect.poll(requestedDevices).toEqual([saved, "", saved, ""])
  await expect(microphone.locator("option:checked")).toHaveText("Automatic")
  expect(await page.evaluate(key => localStorage.getItem(key), preference)).toBe(saved)
  await page.evaluate(devices => window.radioFixture.setMicrophoneDevices(devices), [saved])
  await expect.poll(requestedDevices).toEqual([saved, "", saved, "", saved])
  await expect(microphone.locator("option:checked")).toHaveText(saved)
  await openNavigationPage(page, "Home")
  await expect(talk).toBeEnabled()
})

async function verifyReceiverMeter(page, navigate) {
  const streamHref = "/api/v1/status/stream/"
  const ownership = []
  page.on("request", request => {
    const path = new URL(request.url()).pathname
    if ((path === collection && request.method() === "POST") || (path === member && request.method() === "DELETE")) {
      ownership.push(request.method())
    }
  })
  let stream
  await page.routeWebSocket("**" + streamHref + "**", socket => { stream = socket })
  await installRadio(page, { statusSnapshot: (_selection, snapshot) => ({
    ...snapshot, _links: { "rpt:status-stream": { href: streamHref } },
  }) })
  await page.goto((navigate ? "/?port=" : "/?view=diagnostics&port=") + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await radioButton(page, "Connect").click()
  await expect(page.getByText("Audio connected", { exact: true })).toBeVisible()
  await playWhenBlocked(page)
  await expect.poll(() => Boolean(stream)).toBe(true)
  const observation = await page.waitForFunction(() => {
    return Number.isInteger(window.radioFixture.receiveObservation()?.rtpTimestamp)
  }, undefined, { timeout: 2000 }).then(() => true, () => false)
  test.skip(!observation, "Browser does not report a track RTP timestamp")

  const anchor = await page.evaluate(() => window.radioFixture.sendAnchor())
  if (navigate) {
    const radioStream = stream
    const audio = page.getByRole("region", { name: "Radio connection" }).locator("audio")
    const received = await audio.evaluateHandle(element => element.srcObject)
    await openNavigationPage(page, "Home")
    await page.getByRole("button", { name: "Expand radio", exact: true }).press("Enter")
    await page.getByRole("button", { name: "Diagnostics", exact: true }).press("Enter")
    await expect(page.getByRole("heading", { name: "Diagnostics", level: 1 })).toBeFocused()
    await expect.poll(() => stream !== radioStream).toBe(true)
    expect(await audio.evaluate((element, before) => element.srcObject === before, received)).toBe(true)
    await received.dispose()
  }
  const correlation = { anchor, binding: anchor.binding, direction: "egress", track: "audio", quality: "valid" }
  const chain = "link:webrtc:fixture-binding:egress"
  const stage = "opus_encoder_input"
  const generation = "1"
  const graph = {
    chain_id: chain, graph_generation: generation, sample_rate_hz: 48000, media_correlation: correlation,
    stages: [{ id: stage, state: "active", signals: ["mono"] }],
  }
  const selection = new URL(stream.url()).searchParams
  const topics = selection.get("topics").split(",")
  expect(selection.getAll("port")).toEqual([port])
  stream.send(JSON.stringify({
    boot_id: "test-boot", type: "snapshot", seq: "1", data: {
      snapshot_id: "receiver-meter", boot_id: "test-boot", state_cursor: "1", monotonic_ms: "1000",
      observed_at: null, page_index: 0, complete: true, active_revision: "test-1",
      selection: { site: selection.get("site") === "true", ports: [port], topics },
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
  // Keep multiple windows in flight. Browser sampling can miss an individual
  // packet, and retrying a single window at a fixed cadence can keep hitting
  // the same gap between 20 ms RTP packets and 25 ms receiver samples.
  await expect.poll(async () => {
    if (await aligned.isVisible()) return true
    const current = await page.evaluate(() => window.radioFixture.receiveObservation()?.rtpTimestamp)
    if (!Number.isInteger(current)) return false
    const elapsed = BigInt((current - Number(anchor.rtp_timestamp)) >>> 0)
    const ahead = 960n * BigInt(4 + sequence % 5)
    const end = String(BigInt(anchor.rtp_timestamp) + elapsed + ahead)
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
    return false
  }, { intervals: [55, 85, 70], timeout: 4000 }).toBe(true)
  await expect(meter).toHaveAttribute("value", "-17")
  expect(ownership).toEqual(["POST"])
  await page.getByRole("button", { name: "Disconnect", exact: true }).click()
  await expect(page.getByText("Disconnected", { exact: true })).toBeVisible()
  await expect(page.getByText("Playback alignment unavailable.", { exact: true })).toBeVisible()
  await expect.poll(() => ownership).toEqual(["POST", "DELETE"])
  stream.send(JSON.stringify({
    boot_id: "test-boot", type: "event", seq: String(++sequence), state_cursor: "2",
    monotonic_ms: String(measured), scope: { port_id: port },
    subject: { type: "graph", id: chain, generation }, operation: "remove", data: {},
  }))
  await expect(meter).toHaveCount(0)
}

test("Radio holds PTT on Ctrl+Space and releases when either key is lifted", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radio = page.getByRole("region", { name: "Radio connection" })
  const start = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  await radio.getByRole("button", { name: "Connect", exact: true }).click()
  await expect(start).toBeEnabled()

  await page.getByRole("button", { name: "Show diagnostics pane", exact: true }).press("Enter")
  await page.getByRole("slider", { name: "Diagnostics pane size", exact: true }).focus()
  await page.keyboard.press("Control+Space")
  expect((await radioState()).requests).toHaveLength(0)
  await page.getByRole("button", { name: "Hide diagnostics", exact: true }).press("Enter")

  await start.focus()
  await page.keyboard.down("Control")
  await page.keyboard.down("Space")
  await page.keyboard.down("Space")
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)
  await page.keyboard.up("Control")
  await expect(radio.getByText("Idle", { exact: true })).toBeVisible()
  await expect.poll(async () => (await radioState()).releases.map(row => row.grant)).toEqual(["1"])
  await page.keyboard.up("Space")
  await expect(start).toBeFocused()
  const stopped = await radioState()
  expect(stopped.microphoneEnabled).toBe(false)
  expect(stopped.requests).toHaveLength(1)

  // Release Space during admission. A late grant must be returned with no lease.
  await page.keyboard.down("Control")
  await page.keyboard.down("Space")
  await expect.poll(async () => (await radioState()).requests.length).toBe(2)
  await page.keyboard.up("Space")
  await expect(radio.getByText("Transmit canceled. Waiting for controller.", { exact: true })).toBeVisible()
  await page.evaluate(() => window.radioFixture.grants())
  await expect.poll(async () => (await radioState()).releases.map(row => row.grant)).toEqual(["1", "2"])
  await page.keyboard.up("Control")
  await expect(start).toBeEnabled()
  const state = await radioState()
  expect(state.requests).toHaveLength(2)
  expect(state.leases.every(lease => lease.grant === "1")).toBe(true)
  expect(state.microphoneEnabled).toBe(false)
})

test("Radio uses the recorded PTT shortcut and cancels a held request when the window loses focus", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?view=preferences")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radio = page.getByRole("region", { name: "Radio connection" })
  const change = page.getByRole("button", { name: "Change push-to-talk shortcut" })
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const state = () => page.evaluate(() => window.radioFixture.state())
  await expect(change).toHaveAccessibleDescription("")
  await change.press("Enter")
  await expect(change).toHaveAccessibleDescription(
    "Press a key or key combination to set the shortcut. Press Escape to cancel.",
  )
  await page.keyboard.press("Alt+K")
  await expect(change).toHaveAccessibleDescription("")
  await expect(page.getByText(/^Push-to-talk shortcut is \u2068?Alt\+K\u2069?\.$/u)).toBeVisible()
  await openPortConfiguration(page)
  await radio.getByRole("button", { name: "Connect", exact: true }).click()
  await expect(talk).toBeEnabled()
  await expect(talk).not.toHaveAttribute("aria-keyshortcuts", /./)
  await talk.focus()
  await page.keyboard.press("Control+Space")
  expect((await state()).requests).toHaveLength(0)

  await page.keyboard.down("Alt")
  await page.keyboard.down("k")
  await expect.poll(async () => (await state()).requests.length).toBe(1)
  await page.evaluate(() => window.dispatchEvent(new Event("blur")))
  await expect(radio.getByText("Transmit canceled. Waiting for controller.", { exact: true })).toBeVisible()
  await page.evaluate(() => window.radioFixture.grants())
  await expect.poll(async () => (await state()).releases.map(row => row.grant)).toEqual(["1"])
  await page.keyboard.up("k")
  await page.keyboard.up("Alt")
  expect((await state()).leases).toEqual([])
})

test("disabling a held shortcut releases talk and keeps the native button available", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radio = page.getByRole("region", { name: "Radio connection" })
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const disable = page.getByRole("button", { name: "Disable shortcut", exact: true })
  const change = page.getByRole("button", { name: "Change push-to-talk shortcut", exact: true })
  const state = () => page.evaluate(() => window.radioFixture.state())
  await radio.getByRole("button", { name: "Connect", exact: true }).click()
  await openRadioPreferences(page)
  await expect(talk).toBeEnabled()
  await expect(talk).not.toHaveAttribute("aria-keyshortcuts", /./)

  await talk.focus()
  await page.keyboard.down("Control")
  await page.keyboard.down("Space")
  try {
    await expect.poll(async () => (await state()).requests.length).toBe(1)
    await page.evaluate(() => window.radioFixture.grants())
    await expect.poll(async () => (await state()).microphoneEnabled).toBe(true)
    await disable.click()
    await expect(change).toBeFocused()
    await expect(change).toHaveAccessibleDescription("")
    await expect(page.getByText("Push-to-talk shortcut is disabled.", { exact: true })).toBeVisible()
    await expect(disable).toHaveCount(0)
    await expect(talk).not.toHaveAttribute("aria-keyshortcuts", /./)
    await expect.poll(async () => (await state()).releases.map(row => row.grant)).toEqual(["1"])
    expect((await state()).microphoneEnabled).toBe(false)
  } finally {
    await page.keyboard.up("Space")
    await page.keyboard.up("Control")
  }

  expect(await page.evaluate(() => localStorage.getItem("rpt-console-ptt-shortcut"))).toBe("")
  await talk.focus()
  await page.keyboard.press("Control+Space")
  expect((await state()).requests).toHaveLength(1)

  await holdKey(page, talk)
  await expect.poll(async () => (await state()).requests.length).toBe(2)
  await page.keyboard.up("Enter")
  await page.evaluate(() => window.radioFixture.grants())
  await expect.poll(async () => (await state()).releases.map(row => row.grant)).toEqual(["1", "2"])
  expect((await state()).leases).toEqual([])
  expect((await state()).microphoneEnabled).toBe(false)
})

test("Radio selects audio devices without opening a microphone until connected", async ({ page }) => {
  await installRadio(page)
  await page.addInitScript(() => {
    Object.defineProperty(navigator.mediaDevices, "enumerateDevices", {
      value: async () => [
        { kind: "audioinput", deviceId: "test-input", label: "USB microphone" },
        { kind: "audiooutput", deviceId: "test-output", label: "Desk speaker" },
        { kind: "audiooutput", deviceId: "failed-output", label: "Unavailable speaker" },
      ],
    })
    window.selectedSpeakers = []
    Object.defineProperty(HTMLMediaElement.prototype, "setSinkId", {
      value: async id => {
        if (id === "failed-output") throw new DOMException("Fixture route failure", "NotFoundError")
        window.selectedSpeakers.push(id)
      },
    })
  })
  await page.goto("/?view=preferences")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radio = page.getByRole("region", { name: "Radio connection" })
  const input = page.getByRole("combobox", { name: "Microphone input" })
  const output = page.getByRole("combobox", { name: "Speaker output" })
  const state = () => page.evaluate(() => window.radioFixture.state())
  await expect(input.getByRole("option", { name: "USB microphone" })).toHaveCount(1)
  await input.selectOption({ label: "USB microphone" })
  expect((await state()).microphoneRequests).toBe(0)
  await output.selectOption({ label: "Desk speaker" })
  await expect.poll(() => page.evaluate(() => window.selectedSpeakers)).toEqual(["test-output"])
  await output.selectOption({ label: "Unavailable speaker" })
  await expect(page.getByRole("alert").filter({ hasText: "The speaker could not be selected." }))
    .toContainText("Choose another speaker or use the system default.")
  await expect(output).toHaveValue("test-output")
  await expect(output).toHaveAccessibleDescription("")

  await openPortConfiguration(page)
  await radio.getByRole("button", { name: "Connect", exact: true }).click()
  await expect(radio.getByRole("button", { name: "Push to Talk", exact: true })).toBeEnabled()
  expect((await state()).captureOptions).toEqual([{ audio: { ...captureAudio, deviceId: { exact: "test-input" } } }])
  await openRadioPreferences(page)
  await input.selectOption({ label: "Automatic" })
  await expect.poll(async () => (await state()).captureOptions).toEqual([
    { audio: { ...captureAudio, deviceId: { exact: "test-input" } } }, { audio: captureAudio },
  ])
  expect((await state()).requests).toEqual([])
  const closed = page.waitForResponse(response =>
    new URL(response.url()).pathname === member && response.request().method() === "DELETE")
  await radio.getByRole("button", { name: "Disconnect", exact: true }).click()
  await closed
  await page.unrouteAll({ behavior: "wait" })
})

test("Radio applies an unlisted speaker from the operating system picker and retains it on cancellation", async ({ page }) => {
  await installRadio(page)
  await page.addInitScript(() => {
    const picker = { calls: 0, routes: [], cancel: null }
    window.speakerPicker = picker
    Object.defineProperty(navigator.mediaDevices, "enumerateDevices", { value: async () => [] })
    Object.defineProperty(navigator.mediaDevices, "selectAudioOutput", {
      value: async () => {
        if (++picker.calls === 1) {
          return { kind: "audiooutput", deviceId: "picked-output", label: "USB speaker" }
        }
        return new Promise((resolve, reject) => {
          picker.cancel = () => reject(new DOMException("Fixture picker canceled", "NotAllowedError"))
        })
      },
    })
    Object.defineProperty(HTMLMediaElement.prototype, "setSinkId", {
      value: async function (id) {
        picker.routes.push(id)
        Object.defineProperty(this, "sinkId", { value: id, configurable: true })
      },
    })
  })
  await page.goto("/?view=preferences")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const choose = page.getByRole("button", { name: "Choose a speaker", exact: true })
  const output = page.getByRole("combobox", { name: "Speaker output", exact: true })
  const audio = page.locator(".workspace-radio audio")
  await expect(output).toHaveCount(0)
  await choose.press("Enter")
  await expect(output).toHaveValue("picked-output")
  await expect(output.locator("option:checked")).toHaveText("USB speaker")
  await expect(choose).toBeFocused()
  await expect(audio).toHaveJSProperty("sinkId", "picked-output")

  await choose.press("Enter")
  await expect(choose).toBeDisabled()
  await expect(output).toBeDisabled()
  // aria-disabled does not suppress change events from native selects.
  await output.evaluate(control => {
    control.value = "automatic"
    control.dispatchEvent(new Event("change", { bubbles: true }))
  })
  expect(await page.evaluate(() => localStorage.getItem("rpt-console-speaker"))).toBe("picked-output")
  await page.evaluate(() => window.speakerPicker.cancel())
  await expect(page.getByRole("alert")).toHaveText(
    "The speaker could not be selected. Choose another speaker or use the system default.",
  )
  await expect(choose).toBeEnabled()
  await expect(choose).toBeFocused()
  await expect(choose).toHaveAccessibleDescription("")
  await expect(output).toHaveAccessibleDescription("")
  await expect(output).toHaveValue("picked-output")
  await expect(output.locator("option:checked")).toHaveText("USB speaker")
  await expect(audio).toHaveJSProperty("sinkId", "picked-output")
  expect(await page.evaluate(() => ({
    pickerCalls: window.speakerPicker.calls,
    routed: window.speakerPicker.routes,
    microphoneRequests: window.radioFixture.state().microphoneRequests,
  }))).toEqual({ pickerCalls: 2, routed: ["picked-output"], microphoneRequests: 0 })

  await openPortConfiguration(page)
  await radioButton(page, "Connect").click()
  await expect(radioButton(page, "Push to Talk")).toBeEnabled()
  await expect(audio).toHaveJSProperty("sinkId", "picked-output")
  await page.evaluate(() => navigator.mediaDevices.dispatchEvent(new Event("devicechange")))
  await expect(audio).toHaveJSProperty("sinkId", "")
  expect(await page.evaluate(() => localStorage.getItem("rpt-console-speaker"))).toBe("picked-output")
})

test("recorded Space does not replace the focused shortcut button's ordinary activation", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?view=preferences")
  const radio = page.getByRole("region", { name: "Radio connection" })
  const change = page.getByRole("button", { name: "Change push-to-talk shortcut" })
  await change.press("Enter")
  await page.keyboard.press("Space")
  await openPortConfiguration(page)
  await radio.getByRole("button", { name: "Connect", exact: true }).click()
  await openRadioPreferences(page)
  await expect(radio.getByRole("button", { name: "Push to Talk" })).toBeEnabled()
  await change.press("Space")
  await expect(change).toHaveAccessibleDescription(
    "Press a key or key combination to set the shortcut. Press Escape to cancel.",
  )
  expect(await page.evaluate(() => window.radioFixture.state().requests)).toEqual([])
  await page.keyboard.press("Escape")
  await expect(change).toBeFocused()
  await expect(change).toHaveAccessibleDescription("")
  await expect(page.getByText(/^Push-to-talk shortcut is \u2068?Space\u2069?\.$/u)).toBeVisible()
})

test("optional toggle permits click-only activation and releases when Push to Talk loses focus", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?port=" + port)
  const radio = page.getByRole("region", { name: "Radio connection" })
  const state = () => page.evaluate(() => window.radioFixture.state())
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  await expect(talk).toBeDisabled()
  await expect(talk).toHaveAccessibleDescription("")
  await radio.getByRole("button", { name: "Connect", exact: true }).click()
  await expect(talk).toBeEnabled()
  await expect(talk).toHaveAccessibleDescription("")
  await expect(radio.getByText(/^Hold to transmit\. Release to stop\./)).toBeVisible()
  await talk.evaluate(button => button.click())
  expect((await state()).requests).toEqual([])
  await openRadioPreferences(page)
  const toggle = page.getByRole("checkbox", { name: "Toggle Push to Talk" })
  await expect(toggle).not.toBeChecked({ timeout: 4000 })
  await toggle.check()
  await expect(talk).toHaveAccessibleDescription("")
  await expect(radio.getByText("Press to transmit. Press again to stop.", { exact: true })).toBeVisible()
  await talk.evaluate(button => button.click())
  await expect(talk).toBeFocused()
  await expect(talk).toHaveAttribute("aria-pressed", "true")
  await expect.poll(async () => (await state()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.getByRole("button", { name: "Change push-to-talk shortcut" }).focus()
  await expect.poll(async () => (await state()).releases.map(row => row.grant)).toEqual(["1"])
  await expect(talk).toHaveAttribute("aria-pressed", "false")
  expect((await state()).microphoneEnabled).toBe(false)
  await radio.getByRole("button", { name: "Minimize radio", exact: true }).press("Enter")
  await expect(radio).toHaveCount(0)
  await openNavigationPage(page, "Home")
  await expect(talk).toHaveAccessibleDescription("")
  await radio.getByRole("button", { name: "Expand radio", exact: true }).press("Enter")
  await radio.getByRole("button", { name: "Disconnect", exact: true }).press("Enter")
  await expect(talk).toBeDisabled()
  await expect(talk).toHaveAccessibleDescription("")
  await openNavigationPage(page, "Controller Settings", "Application Settings")
  await expect(toggle).toBeChecked()
})

test("Radio uses system audio when the browser cannot enumerate or route devices", async ({ page }) => {
  await installRadio(page)
  await page.addInitScript(() => {
    Object.defineProperty(navigator.mediaDevices, "enumerateDevices", { value: undefined })
    Object.defineProperty(HTMLMediaElement.prototype, "setSinkId", { value: undefined })
  })
  await page.goto("/?view=preferences")
  const radio = page.getByRole("region", { name: "Radio connection" })
  await expect(page.getByText("Choose your speaker in your system sound settings.")).toBeVisible()
  await expect(page.getByRole("combobox", { name: "Speaker output" })).toHaveCount(0)
  await expect(page.getByRole("button", { name: "Choose a speaker" })).toHaveCount(0)
  await expect(page.getByRole("combobox", { name: "Microphone input" })).toBeDisabled()
  await openPortConfiguration(page)
  await radio.getByRole("button", { name: "Connect", exact: true }).click()
  await expect(radio.getByRole("button", { name: "Push to Talk" })).toBeEnabled()
  expect(await page.evaluate(() => window.radioFixture.state().captureOptions)).toEqual([{ audio: captureAudio }])
  const closed = page.waitForResponse(response =>
    new URL(response.url()).pathname === member && response.request().method() === "DELETE")
  await radio.getByRole("button", { name: "Disconnect", exact: true }).click()
  await closed
  await page.unrouteAll({ behavior: "wait" })
})

test("microphone permission reveals selectable audio devices", async ({ page }) => {
  await installRadio(page)
  await page.addInitScript(() => {
    Object.defineProperty(navigator.mediaDevices, "enumerateDevices", {
      value: async () => window.radioFixture.state().microphoneRequests > 0 ? [
        { kind: "audioinput", deviceId: "test-input", label: "USB microphone" },
        { kind: "audiooutput", deviceId: "test-output", label: "Desk speaker" },
      ] : [{ kind: "audioinput", deviceId: "", label: "", groupId: "" }],
    })
    window.selectedSpeakers = []
    Object.defineProperty(HTMLMediaElement.prototype, "setSinkId", {
      value: async function (id) {
        window.selectedSpeakers.push(id)
        Object.defineProperty(this, "sinkId", { configurable: true, value: id })
      },
    })
  })
  await page.goto("/?view=preferences")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radio = page.getByRole("region", { name: "Radio connection", exact: true })
  const input = page.getByRole("combobox", { name: "Microphone input" })
  const output = page.getByRole("combobox", { name: "Speaker output" })
  const state = () => page.evaluate(() => window.radioFixture.state())
  await expect(input).toBeDisabled()
  await expect(input.locator("option:checked")).toHaveText("Automatic")
  await expect(output).toHaveCount(0)
  expect((await state()).microphoneRequests).toBe(0)

  await openPortConfiguration(page)
  await radio.getByRole("button", { name: "Connect", exact: true }).press("Enter")
  await openRadioPreferences(page)
  await expect(input.getByRole("option", { name: "USB microphone", exact: true })).toHaveCount(1)
  await expect(output.getByRole("option", { name: "Desk speaker", exact: true })).toHaveCount(1)
  expect((await state()).captureOptions).toEqual([{ audio: captureAudio }])

  await output.selectOption({ label: "Desk speaker" })
  await expect(output.locator("option:checked")).toHaveText("Desk speaker")
  await expect(radio.locator("audio")).toHaveJSProperty("sinkId", "test-output")
  expect(await page.evaluate(() => window.selectedSpeakers)).toEqual(["test-output"])
  expect((await state()).microphoneRequests).toBe(1)
  await input.selectOption({ label: "USB microphone" })
  await expect.poll(async () => (await state()).captureOptions).toEqual([
    { audio: captureAudio }, { audio: { ...captureAudio, deviceId: { exact: "test-input" } } },
  ])
  expect((await state()).requests).toEqual([])
})

test("Home reports unavailable WebRTC and the port still offers Diagnostics", async ({ page }) => {
  await installRadio(page)
  await page.addInitScript(() => {
    Object.defineProperty(window, "RTCPeerConnection", { value: undefined, configurable: true })
  })
  const sessionRequests = []
  page.on("request", request => {
    if (new URL(request.url()).pathname.startsWith(collection)) sessionRequests.push(request.method())
  })

  await page.goto("/")
  const card = await openHomePortActions(page)
  await card.getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") }).press("Enter")
  await expect(page.locator('[aria-live="assertive"]').filter({
    hasText: "WebRTC audio is unavailable in this browser.",
  })).toBeVisible()
  await expect(radioButton(page, "Push to Talk")).toBeDisabled()

  await page.goto("/?port=" + port)
  const radio = page.getByRole("region", { name: "Radio connection", exact: true })
  const unavailable = radio.getByText("WebRTC audio is unavailable in this browser.", { exact: true })
  await expect(unavailable).toBeVisible()
  await expect(radio.getByRole("button", { name: "Connect", exact: true })).toHaveCount(0)
  await expect(radio.getByRole("button", { name: "Push to Talk", exact: true })).toBeDisabled()
  await page.getByRole("button", { name: "Show diagnostics pane", exact: true }).press("Enter")
  await expect(page.getByRole("heading", { name: "Diagnostics", level: 2, exact: true })).toBeVisible()
  await expect(page).toHaveURL(new RegExp("[?&]port=" + port + "(?:&|$)"))
  await expect(unavailable).toBeVisible()
  expect(await page.evaluate(() => window.radioFixture.state().microphoneRequests)).toBe(0)
  expect(sessionRequests).toEqual([])
})

test("Home announces a denied port audio connection and leaves Push to Talk disabled", async ({ page }) => {
  await installRadio(page)
  await page.route("**/api/v1/status/ports/" + port + "/", route => route.fulfill({ status: 403, json: {} }))
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const card = await openHomePortActions(page)
  await card.getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") }).press("Enter")
  await expect(page.locator('[aria-live="assertive"]').filter({
    hasText: "The controller denied this audio connection.",
  })).toBeVisible()
  await expect(radioButton(page, "Push to Talk")).toBeDisabled()
  await expect(card.getByRole("button", { name: "2 m repeater", exact: true })).toHaveAttribute("aria-expanded", "false")
  expect(await page.evaluate(() => window.radioFixture.state().microphoneRequests)).toBe(0)
})

test("Home reports denied session creation before opening the microphone and allows retry", async ({ page }) => {
  await installRadio(page)
  let admitted = false
  await page.route("**" + collection, route => route.request().method() === "POST" && !admitted
    ? route.fulfill({ status: 403, json: {} }) : route.fallback())
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const connect = async () => {
    const card = await openHomePortActions(page)
    await card.getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") }).press("Enter")
  }
  await connect()
  const denial = page.locator('[aria-live="assertive"]').filter({ hasText: "The controller denied this audio connection." })
  await expect(denial).toBeVisible()
  await expect(radioButton(page, "Push to Talk")).toBeDisabled()
  expect(await page.evaluate(() => window.radioFixture.state().microphoneRequests)).toBe(0)

  admitted = true
  await connect()
  await expect(radioButton(page, "Push to Talk")).toBeEnabled()
  await expect(denial).toHaveCount(0)
})

for (const [status, message] of [
  [200, "WebRTC is unavailable for this port."],
  [404, "The audio connection could not be established or maintained."],
]) {
  test(`Home lets an operator retry audio after ${status === 200 ? "missing WebRTC capability" : "a missing status resource"}`, async ({ page }) => {
    await installRadio(page)
    let available = false
    await page.route("**/api/v1/status/ports/" + port + "/", route => available
      ? route.fallback() : route.fulfill({ status, json: { _links: {} } }))
    await page.goto("/")
    test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
    const connect = async () => {
      const card = await openHomePortActions(page)
      await card.getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") }).press("Enter")
    }
    await connect()
    const warning = page.locator('[aria-live="assertive"]').filter({ hasText: message })
    await expect(warning).toBeVisible()
    await expect(radioButton(page, "Push to Talk")).toBeDisabled()
    expect(await page.evaluate(() => window.radioFixture.state().microphoneRequests)).toBe(0)

    available = true
    await connect()
    await expect(radioButton(page, "Push to Talk")).toBeEnabled()
    await expect(warning).toHaveCount(0)
    expect(await page.evaluate(() => window.radioFixture.state().microphoneRequests)).toBe(1)
  })
}
