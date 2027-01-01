import { expect, test } from "./runner.js"
import { homeActionName, openHomePortActions, openNavigationPage, port } from "./fixture.js"
import { collection, installRadio, member } from "./radio-fixture.js"

test.use({
  userAgent: "Mozilla/5.0 (iPhone; CPU iPhone OS 27_2_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Mobile/15E148 Safari/604.1",
})

const homePort = page => page.getByRole("group", { name: "2 m repeater", exact: true })
const connect = page => homePort(page).getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") })
const disconnect = page => homePort(page).getByRole("button", { name: homeActionName("2 m repeater", "Disconnect from") })
const radio = page => page.getByRole("region", { name: "Radio connection", exact: true })
const captures = page => page.evaluate(() => window.radioFixture.state().microphoneRequests)

async function installIOSPlayback(page, {
  failSource = false, failBridgeConnection = false, denyBridgePlayback = false, requireSpeakerGesture = false, feedTone = false,
  deferBridgePlayback = false, requireContextGesture = false, denyAttachedBridgePlayback = false, speakerDevicesVisible = false,
} = {}) {
  await installRadio(page)
  await page.addInitScript(({ failSource, failBridgeConnection, denyBridgePlayback, requireSpeakerGesture, feedTone,
    deferBridgePlayback, requireContextGesture, denyAttachedBridgePlayback, speakerDevicesVisible }) => {
    const receiver = { deviceId: "receiver", groupId: "earpiece", label: "Receiver", kind: "audiooutput" }
    const speaker = { deviceId: "speaker", groupId: "loudspeaker", label: "Speaker", kind: "audiooutput" }
    Object.defineProperty(navigator.mediaDevices, "enumerateDevices", {
      value: async () => speakerDevicesVisible || window.radioFixture?.state().microphoneRequests
        ? [{ ...receiver, deviceId: "default", label: "Default - Receiver" }, receiver, speaker] : [],
    })
    let inSpeakerGesture = false
    let denied = 0
    if (requireSpeakerGesture || requireContextGesture) {
      document.addEventListener("click", event => {
        const button = event.target.closest("button")
        inSpeakerGesture = event.isTrusted && /^(Use speaker|Play audio)$/.test(button?.textContent.trim())
      }, true)
      document.addEventListener("click", () => { inSpeakerGesture = false })
    }
    Object.defineProperty(HTMLMediaElement.prototype, "setSinkId", {
      value: async function (id) {
        if (requireSpeakerGesture && id === "speaker" && !inSpeakerGesture) {
          denied++
          throw new DOMException("A speaker gesture is required", "NotAllowedError")
        }
        Object.defineProperty(this, "sinkId", { configurable: true, value: id })
      },
    })

    const prototype = AudioContext.prototype
    const createSource = prototype.createMediaStreamSource
    const createDestination = prototype.createMediaStreamDestination
    const resume = prototype.resume
    const connect = AudioNode.prototype.connect
    const play = HTMLMediaElement.prototype.play
    const contexts = new WeakMap()
    const attempts = []
    let pendingBridge
    function record(context) {
      if (!contexts.has(context)) contexts.set(context, { context, connections: [] })
      return contexts.get(context)
    }

    prototype.createMediaStreamSource = function (stream) {
      if (window.radioFixture.isMicrophoneStream(stream)) return createSource.call(this, stream)
      const bridge = record(this)
      if (!bridge.input) attempts.push(bridge)
      bridge.input = stream
      if (failSource) throw new DOMException("Fixture speaker graph unavailable", "NotSupportedError")
      if (requireContextGesture) void this.suspend()
      let input = stream
      if (feedTone) {
        const generator = new AudioContext()
        const oscillator = generator.createOscillator()
        const gain = generator.createGain()
        const generated = createDestination.call(generator)
        gain.gain.value = 0.12
        oscillator.connect(gain).connect(generated)
        oscillator.start()
        void generator.resume().catch(() => {})
        input = generated.stream
        bridge.generator = generator
      }
      bridge.source = createSource.call(this, input)
      return bridge.source
    }
    prototype.resume = function () {
      if (requireContextGesture && contexts.get(this)?.source && !inSpeakerGesture) {
        return Promise.reject(new DOMException("A playback gesture is required", "NotAllowedError"))
      }
      return resume.call(this)
    }
    prototype.createMediaStreamDestination = function () {
      const destination = createDestination.call(this)
      const bridge = record(this)
      bridge.destination = destination
      bridge.output = destination.stream
      return destination
    }

    AudioNode.prototype.connect = function (...arguments_) {
      if (failBridgeConnection && contexts.get(this.context)?.source === this) {
        throw new DOMException("Fixture cannot connect speaker nodes", "InvalidStateError")
      }
      const result = connect.apply(this, arguments_)
      contexts.get(this.context)?.connections.push([this, arguments_[0]])
      return result
    }

    HTMLMediaElement.prototype.play = function () {
      if (denyAttachedBridgePlayback && this.isConnected && playingBridge(this)) {
        return Promise.reject(new DOMException("Fixture bridged output unavailable", "NotAllowedError"))
      }
      if (deferBridgePlayback && this.muted && !this.isConnected) {
        pendingBridge = Promise.withResolvers()
        return pendingBridge.promise
      }
      if (denyBridgePlayback && this.muted && !this.isConnected) {
        return Promise.reject(new DOMException("Fixture cannot start muted audio", "NotAllowedError"))
      }
      return play.call(this)
    }

    function playingBridge(element) {
      return attempts.find(bridge => bridge.output && bridge.output === element.srcObject)
    }

    window.iosPlayback = {
      attempts,
      denied: () => denied,
      finishBridgePlayback(accept) {
        if (accept) pendingBridge.resolve()
        else pendingBridge.reject(new DOMException("Playback permission was denied", "NotAllowedError"))
      },
      playingBridge,
      async stopTone() {
        const owned = attempts.flatMap(bridge => [bridge.generator, bridge.observer])
          .filter(context => context && context.state !== "closed")
        await Promise.all(owned.map(context => context.close()))
      },
      peak(element) {
        const bridge = playingBridge(element)
        if (!bridge) return 0
        if (!bridge.analyser) {
          const observer = new AudioContext()
          const monitor = createSource.call(observer, bridge.output)
          const quiet = observer.createGain()
          const analyser = observer.createAnalyser()
          quiet.gain.value = 0.0001
          monitor.connect(analyser).connect(quiet).connect(observer.destination)
          void observer.resume().catch(() => {})
          bridge.observer = observer
          bridge.analyser = analyser
        }
        const samples = new Float32Array(bridge.analyser.fftSize)
        bridge.analyser.getFloatTimeDomainData(samples)
        return Math.max(...samples.map(Math.abs))
      },
      graph(element) {
        const bridge = playingBridge(element)
        if (!bridge) return null
        const { context, input, output, connections, source, destination } = bridge
        const connected = connections.some(([from, to]) => from === source &&
          (to === destination || connections.some(([next, end]) => next === to && end === destination)))
        return {
          state: context.state,
          input: input.getAudioTracks()[0].readyState,
          output: output.getAudioTracks()[0].readyState,
          connected,
        }
      },
    }
  }, { failSource, failBridgeConnection, denyBridgePlayback, requireSpeakerGesture, feedTone,
    deferBridgePlayback, requireContextGesture, denyAttachedBridgePlayback, speakerDevicesVisible })
}

async function connectHome(page) {
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await openHomePortActions(page)
  await expect(connect(page)).toBeVisible()
  expect(await captures(page)).toBe(0)
  await connect(page).press("Enter")
  await expect(disconnect(page)).toBeVisible()
  const panel = radio(page)
  await expect(panel.getByRole("button", { name: "Push to Talk", exact: true })).toBeEnabled()
  await expect(page).toHaveURL("/")
  return page.locator(".workspace-radio audio")
}

async function allowPlayback(page, audio) {
  const play = radio(page).getByRole("button", { name: "Play audio", exact: true })
  await expect.poll(async () => await play.isVisible() || await audio.evaluate(element => !element.paused)).toBe(true)
  if (await play.isVisible()) await play.press("Enter")
  await expect(audio).toHaveJSProperty("paused", false)
}

async function expectRunningBridge(page, audio) {
  const resume = radio(page).getByRole("button", { name: "Use speaker", exact: true })
  const graph = () => audio.evaluate(element => window.iosPlayback.graph(element))
  await expect.poll(async () => await resume.isVisible() || Boolean(await graph())).toBe(true)
  if (await resume.isVisible()) await resume.press("Enter")
  await expect.poll(graph).toEqual({ state: "running", input: "live", output: "live", connected: true })
}

for (const allowed of [true, false]) {
  test(`disconnect retires an audio graph before late playback ${allowed ? "approval" : "denial"}`, async ({ page }) => {
    await installIOSPlayback(page, { deferBridgePlayback: true })
    const audio = await connectHome(page)
    const bridgeStatus = () => page.evaluate(() => window.iosPlayback.attempts.map(({ context, output }) =>
      [context.state, output.getAudioTracks()[0].readyState]))
    await expect.poll(async () => (await bridgeStatus()).length).toBe(1)
    const closed = page.waitForResponse(response => response.request().method() === "DELETE" &&
      new URL(response.url()).pathname === member)
    await disconnect(page).press("Enter")
    await closed
    await expect.poll(bridgeStatus).toEqual([["closed", "ended"]])
    await page.evaluate(async accept => {
      window.iosPlayback.finishBridgePlayback(accept)
      await new Promise(resolve => requestAnimationFrame(resolve))
    }, allowed)
    await expect(audio).toHaveJSProperty("srcObject", null)
    await expect(radio(page).getByRole("button", { name: "Push to Talk" })).toBeDisabled()
    expect(await bridgeStatus()).toEqual([["closed", "ended"]])
  })
}

for (const interrupted of ["resolve", "reject"]) {
  test(`a retired remote stream ignores a late ${interrupted === "resolve" ? "playback start" : "playback error"}`, async ({ page }) => {
    await installIOSPlayback(page, { failSource: true })
    await page.addInitScript(() => {
      const play = HTMLMediaElement.prototype.play
      HTMLMediaElement.prototype.play = function () {
        if (!this.matches(".workspace-radio audio")) return play.call(this)
        window.lateRadioPlay = Promise.withResolvers()
        return window.lateRadioPlay.promise
      }
    })
    const audio = await connectHome(page)
    await page.waitForFunction(() => Boolean(window.lateRadioPlay))
    await disconnect(page).press("Enter")
    await expect(audio).toHaveJSProperty("srcObject", null)
    await page.evaluate(async result => {
      window.lateRadioPlay[result](new DOMException("Playback interrupted", "AbortError"))
      await new Promise(resolve => requestAnimationFrame(resolve))
    }, interrupted)
    await expect(audio).toHaveJSProperty("srcObject", null)
    await expect(radio(page).getByText(/Audio playback could not start|Select Play audio/)).toHaveCount(0)
    await expect(radio(page).getByRole("button", { name: "Push to Talk" })).toBeDisabled()
  })
}

test("iOS changes speaker routes without replacing the active audio graph", async ({ page }) => {
  let sessionCreates = 0
  page.on("request", request => {
    if (request.method() === "POST" && new URL(request.url()).pathname === collection) sessionCreates++
  })
  // Supply known PCM because the headless microphone can yield silent RTP packets.
  await installIOSPlayback(page, { feedTone: true })
  const audio = await connectHome(page)
  await expect(audio).toHaveJSProperty("sinkId", "speaker")
  await allowPlayback(page, audio)
  await expectRunningBridge(page, audio)

  const element = await audio.evaluateHandle(element => element)
  const original = await audio.evaluateHandle(element => window.iosPlayback.playingBridge(element).input)
  const derived = await audio.evaluateHandle(element => element.srcObject.getAudioTracks()[0])
  try {
    expect(await derived.evaluate(track => track.readyState)).toBe("live")
    await openNavigationPage(page, "Controller Settings", "Application Settings")
    const output = page.getByRole("combobox", { name: "Speaker output", exact: true })
    await expect(output.locator("option:checked")).toHaveText("Automatic")
    for (const [label, sink] of [["Receiver", "receiver"], ["Speaker", "speaker"]]) {
      await output.selectOption({ label })
      await expect(audio).toHaveJSProperty("sinkId", sink)
      expect(await audio.evaluate((current, originalElement) => current === originalElement, element)).toBe(true)
      expect(await audio.evaluate((player, track) => player.srcObject.getAudioTracks()[0] === track, derived)).toBe(true)
      expect(await derived.evaluate(track => track.readyState)).toBe("live")
      expect(await original.evaluate(stream => stream.getAudioTracks()[0].readyState)).toBe("live")
      await expect.poll(() => audio.evaluate(player => window.iosPlayback.peak(player))).toBeGreaterThan(0.05)
    }

    await openNavigationPage(page, "Home")
    const stopped = page.waitForResponse(response =>
      response.request().method() === "DELETE" && new URL(response.url()).pathname === member)
    await disconnect(page).press("Enter")
    await stopped
    await expect.poll(() => derived.evaluate(track => track.readyState)).toBe("ended")
    expect(await page.evaluate(() => window.radioFixture.state().captureOptions)).toEqual([
      { audio: { autoGainControl: false, echoCancellation: true, noiseSuppression: false, voiceIsolation: false } },
    ])
    expect(await captures(page)).toBe(1)
    expect(sessionCreates).toBe(1)
  } finally {
    await page.evaluate(() => window.iosPlayback.stopTone())
    await Promise.all([element.dispose(), original.dispose(), derived.dispose()])
  }
})

test("iOS speaker graph failure keeps the original remote stream playable", async ({ page }) => {
  await installIOSPlayback(page, { failSource: true })
  const audio = await connectHome(page)
  await expect(audio).toHaveJSProperty("sinkId", "speaker")
  await expect.poll(() => audio.evaluate(element =>
    window.iosPlayback.attempts.some(({ input }) => input === element.srcObject)
      && element.srcObject.getAudioTracks()[0].readyState === "live",
  )).toBe(true)

  await allowPlayback(page, audio)
  expect(await captures(page)).toBe(1)
})

test("Audio element allocation failure still leaves native WebRTC playback available", async ({ page }) => {
  await installIOSPlayback(page)
  await page.addInitScript(() => {
    window.Audio = class {
      constructor() {
        throw new DOMException("Fixture hidden audio element unavailable", "NotSupportedError")
      }
    }
  })
  const audio = await connectHome(page)
  await allowPlayback(page, audio)
  await expect.poll(() => audio.evaluate(element => element.srcObject?.getAudioTracks()[0]?.readyState)).toBe("live")
  expect(await page.evaluate(() => window.iosPlayback.attempts.length)).toBe(0)
  expect(await captures(page)).toBe(1)
})

test("an explicit speaker gesture resumes a suspended receive graph", async ({ page }) => {
  await installIOSPlayback(page, { requireContextGesture: true })
  const audio = await connectHome(page)
  await expect.poll(() => page.evaluate(() => window.iosPlayback.attempts[0]?.context.state)).toBe("suspended")
  const activate = radio(page).getByRole("button", { name: /^(Use speaker|Play audio)$/ })
  await expect(activate).toBeVisible()
  await activate.press("Enter")
  await expect.poll(() => audio.evaluate(element => window.iosPlayback.graph(element)))
    .toEqual({ state: "running", input: "live", output: "live", connected: true })
  expect(await page.evaluate(() => window.iosPlayback.attempts.length)).toBe(1)
  await expect(activate).toHaveCount(0)
})

test("playback recovery preserves focus after the operator moves to another control", async ({ page }) => {
  await installIOSPlayback(page, { failSource: true })
  const audio = await connectHome(page)
  const play = radio(page).getByRole("button", { name: "Play audio", exact: true })
  const talk = radio(page).getByRole("button", { name: "Push to Talk", exact: true })
  await expect(play).toBeVisible()
  await audio.evaluate(player => {
    const originalPlay = player.play.bind(player)
    const permission = Promise.withResolvers()
    player.play = () => permission.promise.then(originalPlay)
    window.allowRadioPlayback = permission.resolve
  })
  await play.press("Enter")
  await talk.focus()
  await page.evaluate(() => window.allowRadioPlayback())
  await expect(audio).toHaveJSProperty("paused", false)
  await expect(play).toHaveCount(0)
  await expect(talk).toBeFocused()
})

test("a successful playback retry focuses Push to Talk in the compact pane", async ({ page }) => {
  await installIOSPlayback(page, { failSource: true })
  const audio = await connectHome(page)
  const panel = radio(page)
  const play = panel.getByRole("button", { name: "Play audio", exact: true })
  await expect(panel.getByRole("button", { name: "Expand radio", exact: true })).toBeVisible()
  await expect(play).toBeVisible()
  await play.press("Enter")
  await expect(audio).toHaveJSProperty("paused", false)
  await expect(play).toHaveCount(0)
  await expect(panel.getByRole("button", { name: "Push to Talk", exact: true })).toBeFocused()
})

test("a failed native playback retry focuses Expand radio in the compact pane", async ({ page }) => {
  await installIOSPlayback(page, { failSource: true })
  const audio = await connectHome(page)
  const panel = radio(page)
  const play = panel.getByRole("button", { name: "Play audio", exact: true })
  await expect(play).toBeVisible()
  await audio.evaluate(player => {
    player.play = () => Promise.reject(new DOMException("Fixture media output unavailable", "NotSupportedError"))
  })

  await play.press("Enter")
  await expect(panel.getByText("Audio playback could not start. Disconnect and reconnect to try again.", {
    exact: true,
  })).toBeVisible()
  await expect(play).toHaveCount(0)
  await expect(panel.getByRole("button", { name: "Expand radio", exact: true })).toBeFocused()
  expect(await captures(page)).toBe(1)
})

test("a denied playback retry retires only the bridged stream and resumes the original audio", async ({ page }) => {
  await installIOSPlayback(page, { denyAttachedBridgePlayback: true })
  const audio = await connectHome(page)
  const play = radio(page).getByRole("button", { name: "Play audio", exact: true })
  await expect.poll(() => audio.evaluate(element => Boolean(window.iosPlayback.playingBridge(element)))).toBe(true)
  await expect(play).toBeVisible()

  const original = await audio.evaluateHandle(element => window.iosPlayback.playingBridge(element).input)
  const oldTrack = await audio.evaluateHandle(element => element.srcObject.getAudioTracks()[0])
  try {
    await play.press("Enter")
    await expect.poll(() => audio.evaluate((element, input) => element.srcObject === input, original)).toBe(true)
    await expect.poll(() => oldTrack.evaluate(track => track.readyState)).toBe("ended")
    await expect(audio).toHaveJSProperty("sinkId", "speaker")
    await allowPlayback(page, audio)
    expect(await captures(page)).toBe(1)
  } finally {
    await Promise.all([original.dispose(), oldTrack.dispose()])
  }
})

for (const unavailable of ["failBridgeConnection", "denyBridgePlayback"]) {
  test(`speaker fallback retires its audio graph after ${unavailable}`, async ({ page }) => {
    await installIOSPlayback(page, { [unavailable]: true })
    const audio = await connectHome(page)
    await expect.poll(() => audio.evaluate(element => window.iosPlayback.attempts.map(bridge => ({
      state: bridge.context.state,
      retired: bridge.output?.getAudioTracks()[0].readyState,
      preserved: bridge.input === element.srcObject && bridge.input.getAudioTracks()[0].readyState,
    })))).toEqual([{ state: "closed", retired: "ended", preserved: "live" }])
    await allowPlayback(page, audio)
    await expect(audio).toHaveJSProperty("sinkId", "speaker")

    const stopped = page.waitForResponse(response =>
      response.request().method() === "DELETE" && new URL(response.url()).pathname === member)
    await disconnect(page).press("Enter")
    await stopped
    await expect(audio).toHaveJSProperty("srcObject", null)
  })
}


test("a trusted speaker gesture routes audio while browser playback approval is still pending", async ({ page }) => {
  await installIOSPlayback(page, { requireSpeakerGesture: true, deferBridgePlayback: true, speakerDevicesVisible: true })
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const panel = radio(page)
  await panel.getByRole("button", { name: "Connect", exact: true }).press("Enter")
  await expect(panel.getByRole("button", { name: "Push to Talk", exact: true })).toBeEnabled()
  const audio = panel.locator("audio")
  await expect.poll(() => page.evaluate(() => window.iosPlayback.denied())).toBeGreaterThan(0)
  await expect.poll(() => page.evaluate(() => window.iosPlayback.attempts.length)).toBe(1)
  await expect(audio).toHaveJSProperty("srcObject", null)
  await panel.getByRole("button", { name: "Use speaker", exact: true }).press("Enter")
  await expect(audio).toHaveJSProperty("sinkId", "speaker")
  await expect(audio).toHaveJSProperty("srcObject", null)

  await page.evaluate(() => window.iosPlayback.finishBridgePlayback(true))
  await expect.poll(() => audio.evaluate(element => window.iosPlayback.graph(element)))
    .toEqual({ state: "running", input: "live", output: "live", connected: true })
  await allowPlayback(page, audio)
  await expect(audio).toHaveJSProperty("sinkId", "speaker")
  await expect(panel.getByText(/Audio playback could not start|Select Play audio/)).toHaveCount(0)
  expect(await page.evaluate(() => window.iosPlayback.attempts.length)).toBe(1)
  expect(await captures(page)).toBe(1)
})

test("iOS retries a denied automatic Speaker route directly from a trusted playback gesture", async ({ page }) => {
  await installIOSPlayback(page, { requireSpeakerGesture: true })
  const audio = await connectHome(page)
  await expect.poll(() => page.evaluate(() => window.iosPlayback.denied())).toBeGreaterThan(0)
  await expect(audio).toHaveJSProperty("sinkId", "")
  await expect.poll(() => page.evaluate(() => window.iosPlayback.attempts.length)).toBe(1)

  const activate = radio(page).getByRole("button", { name: /^(Use speaker|Play audio)$/ })
  await activate.press("Enter")
  await expect(audio).toHaveJSProperty("sinkId", "speaker")
  await expectRunningBridge(page, audio)
  expect(await audio.evaluate(player => window.iosPlayback.playingBridge(player) === window.iosPlayback.attempts[0])).toBe(true)
  expect(await page.evaluate(() => window.iosPlayback.attempts.length)).toBe(1)

  await openNavigationPage(page, "Controller Settings", "Application Settings")
  const output = page.getByRole("combobox", { name: "Speaker output", exact: true })
  await expect(output.locator("option:checked")).toHaveText("Automatic")
  expect(await page.evaluate(() => localStorage.getItem("rpt-console-speaker"))).toBeNull()
  expect(await captures(page)).toBe(1)
})
