import { expect, test } from "./runner.js"
import { homeActionName, openHomePortActions, openNavigationPage } from "./fixture.js"
import { installRadio, member } from "./radio-fixture.js"

const preference = "rpt-console-speaker"
const homePort = page => page.getByRole("group", { name: "2 m repeater", exact: true })
const menuConnect = page => homePort(page).getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") })
const inlineRadio = (page, action) => homePort(page).getByRole("button", { name: homeActionName("2 m repeater", action) })
const radio = page => page.getByRole("region", { name: "Radio connection", exact: true })
const sink = page => page.locator(".workspace-radio audio")
const output = page => page.getByRole("combobox", { name: "Speaker output", exact: true })
const routes = page => page.evaluate(() => window.speakerFixture.routes)
const captureCount = page => page.evaluate(() => window.radioFixture.state().microphoneRequests)
const savedChoice = page => page.evaluate(key => localStorage.getItem(key), preference)

async function installHandset(page, { saved = null, gated = false, headsetAvailable = gated,
  headsetLabel = "USB headset", denied = null, statusSnapshot } = {}) {
  await installRadio(page, { statusSnapshot })
  await page.addInitScript(({ preference, saved, gated, headsetAvailable, headsetLabel, denied }) => {
    if (saved !== null && !sessionStorage.getItem("speaker-fixture-seeded")) {
      localStorage.setItem(preference, saved)
      sessionStorage.setItem("speaker-fixture-seeded", "true")
    }
    const receiver = { deviceId: "receiver", groupId: "earpiece", label: "Receiver", kind: "audiooutput" }
    const speaker = { deviceId: "speaker", groupId: "loudspeaker", label: "Speaker", kind: "audiooutput" }
    const headset = { deviceId: "headset", groupId: "usb", kind: "audiooutput" }
    const fixture = { permitted: !gated, defaultOutput: "receiver", routes: [], enumerations: 0, headsetAvailable, headsetLabel, denied }
    window.speakerFixture = fixture
    Object.defineProperty(navigator.mediaDevices, "enumerateDevices", {
      value: async () => {
        fixture.enumerations++
        if (!fixture.permitted || !window.radioFixture?.state().microphoneRequests) return []
        const current = fixture.defaultOutput === "speaker" ? speaker : receiver
        return [
          { ...current, deviceId: "default", label: "Default - " + current.label },
          receiver, speaker, ...(fixture.headsetAvailable ? [{ ...headset, label: fixture.headsetLabel }] : []),
        ]
      },
    })
    Object.defineProperty(HTMLMediaElement.prototype, "setSinkId", {
      value: async function (id) {
        fixture.routes.push(id)
        if (fixture.pendingRoute?.id === id) await fixture.pendingRoute.promise
        if (fixture.denied === id) throw new DOMException("Output permission denied", "NotAllowedError")
        Object.defineProperty(this, "sinkId", { configurable: true, value: id })
      },
    })
  }, { preference, saved, gated, headsetAvailable, headsetLabel, denied })
}

async function updateDevices(page, defaultOutput, changes = {}) {
  await page.evaluate(async ({ id, changes }) => {
    Object.assign(window.speakerFixture, changes, { defaultOutput: id, permitted: true })
    navigator.mediaDevices.dispatchEvent(new Event("devicechange"))
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))
  }, { id: defaultOutput, changes })
}

async function connectHome(page) {
  await openHomePortActions(page)
  await expect(menuConnect(page)).toBeVisible()
  const homeUrl = page.url()
  expect(await captureCount(page)).toBe(0)
  expect(await routes(page)).toEqual([])
  await menuConnect(page).press("Enter")
  await expect(radio(page).getByRole("button", { name: "Push to Talk", exact: true })).toBeEnabled()
  expect(await captureCount(page)).toBe(1)
  await expect(inlineRadio(page, "Disconnect from")).toBeVisible()
  await expect(page).toHaveURL(homeUrl)
}

test("Home automatically routes a permission-revealed handset to its speaker and lets the operator override it", async ({ page }) => {
  await installHandset(page)
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await connectHome(page)
  await expect(sink(page)).toHaveJSProperty("sinkId", "speaker")
  expect(await routes(page)).toEqual(["speaker"])
  expect(await savedChoice(page)).toBeNull()

  const enumerations = await page.evaluate(() => window.speakerFixture.enumerations)
  await updateDevices(page, "speaker")
  expect(await page.evaluate(() => window.speakerFixture.enumerations)).toBeGreaterThan(enumerations)
  await expect(sink(page)).toHaveJSProperty("sinkId", "speaker")
  expect(await routes(page)).toEqual(["speaker"])

  await openNavigationPage(page, "Controller Settings", "Application Settings")
  const selection = output(page)
  await expect(selection.locator("option:checked")).toHaveText("Automatic")
  await selection.selectOption({ label: "Receiver" })
  await expect(sink(page)).toHaveJSProperty("sinkId", "receiver")
  expect(await savedChoice(page)).toBe("receiver")
  await updateDevices(page, "receiver")
  await selection.selectOption({ label: "Automatic" })
  await expect(sink(page)).toHaveJSProperty("sinkId", "speaker")
  expect(await savedChoice(page)).toBeNull()
  expect(await routes(page)).toEqual(["speaker", "receiver", "speaker"])
  expect(await captureCount(page)).toBe(1)
})

test("an unnamed speaker remains selected when the browser reveals its name", async ({ page }) => {
  await installHandset(page, { headsetAvailable: true, headsetLabel: "" })
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await connectHome(page)
  await expect(sink(page)).toHaveJSProperty("sinkId", "speaker")
  await openNavigationPage(page, "Controller Settings", "Application Settings")
  const selection = output(page)
  const selected = selection.locator("option:checked")
  const unnamed = /^Speaker \u2068?3\u2069?$/u
  await expect(selection.getByRole("option", { name: unnamed })).toHaveCount(1)
  await selection.selectOption("headset")
  await expect(selected).toHaveText(unnamed)
  await expect(sink(page)).toHaveJSProperty("sinkId", "headset")
  expect(await savedChoice(page)).toBe("headset")

  await updateDevices(page, "receiver", { headsetLabel: "USB headset" })
  await expect(selected).toHaveText("USB headset")
  await expect(sink(page)).toHaveJSProperty("sinkId", "headset")
  expect(await routes(page)).toEqual(["speaker", "headset"])
  expect(await savedChoice(page)).toBe("headset")
  expect(await captureCount(page)).toBe(1)
})

for (const [label, saved] of [["USB headset", "headset"], ["System default", ""]]) {
  test("a saved " + label + " overrides automatic speaker routing after reconnect", async ({ page }) => {
    await installHandset(page, { saved, gated: true })
    await page.goto("/")
    test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")

    for (let connection = 0; connection < 2; connection++) {
      expect(await savedChoice(page)).toBe(saved)
      await connectHome(page)
      expect(await routes(page)).toEqual([])

      await updateDevices(page, "receiver")
      await openNavigationPage(page, "Controller Settings", "Application Settings")
      await expect(output(page).locator("option:checked")).toHaveText(label)
      await expect(sink(page)).toHaveJSProperty("sinkId", saved)
      expect(await routes(page)).toEqual(saved ? [saved] : [])
      expect(await savedChoice(page)).toBe(saved)

      await openNavigationPage(page, "Home")
      const stopped = page.waitForResponse(response =>
        response.request().method() === "DELETE" && new URL(response.url()).pathname === member)
      await inlineRadio(page, "Disconnect from").press("Enter")
      await stopped
      await expect(inlineRadio(page, "Connect to")).toBeEnabled()
      if (connection === 0) await page.reload()
    }
  })
}

for (const missingOnConnect of [true, false]) {
  test(missingOnConnect ? "a saved speaker missing at connect falls back to Automatic and is restored on replug"
    : "unplugging the active saved speaker falls back to Automatic and is restored on replug", async ({ page }) => {
    await installHandset(page, { saved: "headset", gated: true, headsetAvailable: !missingOnConnect })
    await page.goto("/")
    test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
    await connectHome(page)
    await updateDevices(page, "receiver")
    const initial = missingOnConnect ? "speaker" : "headset"
    await expect(sink(page)).toHaveJSProperty("sinkId", initial, { timeout: 2500 })
    await openNavigationPage(page, "Controller Settings", "Application Settings")
    const selected = output(page).locator("option:checked")
    await expect(selected).toHaveText(missingOnConnect ? "Automatic" : "USB headset")
    expect(await savedChoice(page)).toBe("headset")

    if (!missingOnConnect) await updateDevices(page, "receiver", { headsetAvailable: false })
    await expect(sink(page)).toHaveJSProperty("sinkId", "speaker", { timeout: 2500 })
    await expect(selected).toHaveText("Automatic")
    expect(await savedChoice(page)).toBe("headset")

    await updateDevices(page, "receiver", { headsetAvailable: true })
    await expect(sink(page)).toHaveJSProperty("sinkId", "headset", { timeout: 2500 })
    await expect(selected).toHaveText("USB headset")
    expect(await savedChoice(page)).toBe("headset")
    expect(await captureCount(page)).toBe(1)
    expect(await routes(page)).toEqual(missingOnConnect ? ["speaker", "headset"] : ["headset", "speaker", "headset"])
  })
}

for (const reportsCurrentSink of [true, false]) test(
  `a permission-denied saved speaker is restored with ${reportsCurrentSink ? "reported" : "unreported"} current output`, async ({ page }) => {
  await installHandset(page, { saved: "headset", gated: true, denied: "headset" })
  if (!reportsCurrentSink) await page.addInitScript(() => {
    Object.defineProperty(HTMLMediaElement.prototype, "sinkId", { configurable: true, value: undefined })
  })
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await connectHome(page)
  await updateDevices(page, "receiver")
  await expect.poll(() => routes(page)).toContain("headset")
  await expect.poll(() => sink(page).evaluate(element => element.sinkId ?? "unreported"))
    .toBe(reportsCurrentSink ? "" : "unreported")
  expect(await routes(page)).not.toContain("speaker")
  expect(await savedChoice(page)).toBe("headset")

  await updateDevices(page, "receiver", { denied: null })
  await expect(sink(page)).toHaveJSProperty("sinkId", "headset", { timeout: 2500 })
  expect(await savedChoice(page)).toBe("headset")
  expect(await captureCount(page)).toBe(1)
})

test("a saved speaker removed while its route is opening falls back and is restored on replug", async ({ page }) => {
  await installHandset(page, { saved: "headset", gated: true })
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await connectHome(page)
  await page.evaluate(() => {
    window.speakerFixture.pendingRoute = { id: "headset", ...Promise.withResolvers() }
  })
  await updateDevices(page, "receiver")
  await expect.poll(() => routes(page)).toEqual(["headset"])

  await updateDevices(page, "receiver", { headsetAvailable: false })
  await page.evaluate(() => {
    const { pendingRoute } = window.speakerFixture
    window.speakerFixture.pendingRoute = null
    pendingRoute.reject(new DOMException("Output disconnected", "NotFoundError"))
  })
  await expect(sink(page)).toHaveJSProperty("sinkId", "speaker")
  expect(await routes(page)).toEqual(["headset", "", "speaker"])
  expect(await savedChoice(page)).toBe("headset")
  await openNavigationPage(page, "Controller Settings", "Application Settings")
  const selected = output(page).locator("option:checked")
  await expect(selected).toHaveText("Automatic")

  await updateDevices(page, "receiver", { headsetAvailable: true })
  await expect(sink(page)).toHaveJSProperty("sinkId", "headset")
  await expect(selected).toHaveText("USB headset")
  expect(await captureCount(page)).toBe(1)
})

test("speaker output applies one route change at a time", async ({ page }) => {
  await installHandset(page, { gated: true })
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await connectHome(page)
  await updateDevices(page, "receiver")
  await expect(sink(page)).toHaveJSProperty("sinkId", "speaker")
  await openNavigationPage(page, "Controller Settings", "Application Settings")
  const selection = output(page)
  await page.evaluate(() => {
    window.speakerFixture.pendingRoute = { id: "headset", ...Promise.withResolvers() }
  })
  try {
    await selection.selectOption({ label: "USB headset" })
    await expect.poll(() => routes(page)).toEqual(["speaker", "headset"])
    await expect(selection).toHaveAttribute("aria-disabled", "true")
    // A browser can deliver a queued change on a select kept focusable during a route switch.
    await selection.evaluate(control => {
      control.value = "receiver"
      control.dispatchEvent(new Event("change", { bubbles: true }))
    })
    expect(await routes(page)).toEqual(["speaker", "headset"])
  } finally {
    await page.evaluate(() => {
      window.speakerFixture.pendingRoute.resolve()
      window.speakerFixture.pendingRoute = null
    })
  }
  await expect(selection.locator("option:checked")).toHaveText("USB headset")
  await expect(sink(page)).toHaveJSProperty("sinkId", "headset")
  await selection.selectOption({ label: "Receiver" })
  await expect(sink(page)).toHaveJSProperty("sinkId", "receiver")
  expect(await routes(page)).toEqual(["speaker", "headset", "receiver"])
  expect(await savedChoice(page)).toBe("receiver")
  expect(await captureCount(page)).toBe(1)
})

for (const rejected of [false, true]) test(`expired sessions ignore late speaker route ${rejected ? "denial" : "success"}`, async ({ page }) => {
  const streamHref = "/api/v1/status/stream/"
  let stream
  let snapshot
  await page.routeWebSocket("**" + streamHref + "**", socket => {
    stream = socket
    socket.send(JSON.stringify({ boot_id: snapshot.boot_id, type: "snapshot", seq: "1", data: snapshot }))
  })
  await installHandset(page, { gated: true, statusSnapshot: (_selection, cut) => {
    snapshot = { ...cut, _links: { "rpt:status-stream": { href: streamHref } } }
    return snapshot
  } })
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await connectHome(page)
  await updateDevices(page, "receiver")
  await expect(sink(page)).toHaveJSProperty("sinkId", "speaker")
  await openNavigationPage(page, "Controller Settings", "Application Settings")
  await page.evaluate(() => {
    window.speakerFixture.pendingRoute = { id: "headset", ...Promise.withResolvers() }
  })
  try {
    await output(page).selectOption({ label: "USB headset" })
    await expect.poll(() => routes(page)).toEqual(["speaker", "headset"])
    await expect.poll(() => Boolean(stream)).toBe(true)
    await stream.close({ code: 1008, reason: "authorization_expired" })
    await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible()
    await expect(sink(page)).toHaveCount(0)
  } finally {
    await page.evaluate(async rejected => {
      const route = window.speakerFixture.pendingRoute
      window.speakerFixture.pendingRoute = null
      if (rejected) route.reject(new DOMException("Fixture output permission expired", "NotAllowedError"))
      else route.resolve()
      await new Promise(resolve => requestAnimationFrame(resolve))
    }, rejected)
  }
  expect(await savedChoice(page)).toBeNull()
  expect(await routes(page)).toEqual(["speaker", "headset"])
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible()
})
