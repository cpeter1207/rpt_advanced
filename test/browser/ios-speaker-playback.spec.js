import { expect, test } from "./runner.js"
import { openNavigationPage } from "./fixture.js"
import { collection, installRadio, member } from "./radio-fixture.js"

test.use({
  userAgent: "Mozilla/5.0 (iPhone; CPU iPhone OS 27_2_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Mobile/15E148 Safari/604.1",
})

const homeButton = page => page.getByRole("group", { name: "2 m repeater", exact: true })
  .getByRole("button", { name: /^(Connect|Disconnect)$/ })
const radio = page => page.getByRole("region", { name: "Radio connection", exact: true })
const captures = page => page.evaluate(() => window.radioFixture.state().microphoneRequests)

async function installIOSPlayback(page, { failSource = false, requireSpeakerGesture = false } = {}) {
  await installRadio(page)
  await page.addInitScript(({ failSource, requireSpeakerGesture }) => {
    const receiver = { deviceId: "receiver", groupId: "earpiece", label: "Receiver", kind: "audiooutput" }
    const speaker = { deviceId: "speaker", groupId: "loudspeaker", label: "Speaker", kind: "audiooutput" }
    Object.defineProperty(navigator.mediaDevices, "enumerateDevices", {
      value: async () => window.radioFixture?.state().microphoneRequests
        ? [{ ...receiver, deviceId: "default", label: "Default - Receiver" }, receiver, speaker] : [],
    })
    let inSpeakerGesture = false
    let denied = 0
    if (requireSpeakerGesture) {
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
    const connect = AudioNode.prototype.connect
    const contexts = new WeakMap()
    const attempts = []
    let feedTone = false
    function record(context) {
      if (!contexts.has(context)) contexts.set(context, { context, connections: [] })
      return contexts.get(context)
    }

    prototype.createMediaStreamSource = function (stream) {
      const bridge = record(this)
      if (!bridge.input) attempts.push(bridge)
      bridge.input = stream
      if (failSource) throw new DOMException("Fixture speaker graph unavailable", "NotSupportedError")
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
    prototype.createMediaStreamDestination = function () {
      const destination = createDestination.call(this)
      const bridge = record(this)
      bridge.destination = destination
      bridge.output = destination.stream
      return destination
    }

    AudioNode.prototype.connect = function (...arguments_) {
      const result = connect.apply(this, arguments_)
      contexts.get(this.context)?.connections.push([this, arguments_[0]])
      return result
    }

    function playingBridge(element) {
      return attempts.find(bridge => bridge.output && bridge.output === element.srcObject)
    }

    window.iosPlayback = {
      attempts,
      denied: () => denied,
      playingBridge,
      useTestTone: () => { feedTone = true },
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
  }, { failSource, requireSpeakerGesture })
}

async function connectHome(page) {
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await expect(homeButton(page)).toHaveAccessibleName("Connect")
  expect(await captures(page)).toBe(0)
  await homeButton(page).press("Enter")
  await expect(homeButton(page)).toHaveAccessibleName("Disconnect")
  const panel = radio(page)
  await expect(panel.getByRole("button", { name: "Push to Talk", exact: true })).toBeEnabled()
  await expect(page).toHaveURL("/")
  return panel.locator("audio")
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

test("iOS Speaker bridges the remote track and Receiver restores the original", async ({ page }) => {
  let sessionCreates = 0
  page.on("request", request => {
    if (request.method() === "POST" && new URL(request.url()).pathname === collection) sessionCreates++
  })
  await installIOSPlayback(page)
  const audio = await connectHome(page)
  await expect(audio).toHaveJSProperty("sinkId", "speaker")
  await allowPlayback(page, audio)
  await expectRunningBridge(page, audio)

  const element = await audio.evaluateHandle(element => element)
  const original = await audio.evaluateHandle(element => window.iosPlayback.playingBridge(element).input)
  const derived = await audio.evaluateHandle(element => element.srcObject.getAudioTracks()[0])
  try {
    expect(await derived.evaluate(track => track.readyState)).toBe("live")
    await openNavigationPage(page, "Settings", "Application Settings")
    const output = page.getByRole("combobox", { name: "Speaker output", exact: true })
    await expect(output.locator("option:checked")).toHaveText("Automatic")
    await output.selectOption({ label: "Receiver" })
    await expect(audio).toHaveJSProperty("sinkId", "receiver")
    await expect.poll(() => audio.evaluate((element, original) => element.srcObject === original, original)).toBe(true)
    expect(await audio.evaluate((current, originalElement) => current === originalElement, element)).toBe(true)
    expect(await original.evaluate(stream => stream.getAudioTracks()[0].readyState)).toBe("live")
    await expect.poll(() => derived.evaluate(track => track.readyState)).toBe("ended")

    // The headless loopback microphone can yield silent RTC packets. Feed known PCM at the native graph input.
    await page.evaluate(() => window.iosPlayback.useTestTone())
    await output.selectOption({ label: "Speaker" })
    await expect(audio).toHaveJSProperty("sinkId", "speaker")
    await expectRunningBridge(page, audio)
    await expect.poll(() => audio.evaluate(element => window.iosPlayback.peak(element))).toBeGreaterThan(0.05)
    const secondDerived = await audio.evaluateHandle(element => element.srcObject.getAudioTracks()[0])
    try {
      await openNavigationPage(page, "Home")
      const stopped = page.waitForResponse(response =>
        response.request().method() === "DELETE" && new URL(response.url()).pathname === member)
      await homeButton(page).press("Enter")
      await stopped
      await expect.poll(() => secondDerived.evaluate(track => track.readyState)).toBe("ended")
    } finally {
      await secondDerived.dispose()
    }
    expect(await page.evaluate(() => window.radioFixture.state().captureOptions)).toEqual([
      { audio: { autoGainControl: false, echoCancellation: false } },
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


test("iOS retries a denied automatic Speaker route directly from a trusted playback gesture", async ({ page }) => {
  await installIOSPlayback(page, { requireSpeakerGesture: true })
  const audio = await connectHome(page)
  await expect.poll(() => page.evaluate(() => window.iosPlayback.denied())).toBeGreaterThan(0)
  await expect(audio).toHaveJSProperty("sinkId", "")
  expect(await page.evaluate(() => window.iosPlayback.attempts.length)).toBe(0)

  const activate = radio(page).getByRole("button", { name: /^(Use speaker|Play audio)$/ })
  await activate.press("Enter")
  await expect(audio).toHaveJSProperty("sinkId", "speaker")
  await expectRunningBridge(page, audio)

  await openNavigationPage(page, "Settings", "Application Settings")
  const output = page.getByRole("combobox", { name: "Speaker output", exact: true })
  await expect(output.locator("option:checked")).toHaveText("Automatic")
  expect(await page.evaluate(() => localStorage.getItem("rpt-console-speaker"))).toBeNull()
  expect(await captures(page)).toBe(1)
})
