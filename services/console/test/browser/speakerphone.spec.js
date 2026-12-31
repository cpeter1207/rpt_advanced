import { expect, test } from "./runner.js"
import { openNavigationPage } from "./fixture.js"
import { installRadio, member } from "./radio-fixture.js"

const preference = "rpt-console-speaker"
const homeButton = page => page.getByRole("group", { name: "2 m repeater", exact: true })
  .getByRole("button", { name: /^(Connect|Disconnect)$/ })
const radio = page => page.getByRole("region", { name: "Radio connection", exact: true })
const sink = page => radio(page).locator("audio")
const output = page => page.getByRole("combobox", { name: "Speaker output", exact: true })
const routes = page => page.evaluate(() => window.speakerFixture.routes)
const captureCount = page => page.evaluate(() => window.radioFixture.state().microphoneRequests)
const savedChoice = page => page.evaluate(key => localStorage.getItem(key), preference)

async function installHandset(page, { saved = null, gated = false } = {}) {
  await installRadio(page)
  await page.addInitScript(({ preference, saved, gated }) => {
    if (saved !== null && !sessionStorage.getItem("speaker-fixture-seeded")) {
      localStorage.setItem(preference, saved)
      sessionStorage.setItem("speaker-fixture-seeded", "true")
    }
    const receiver = { deviceId: "receiver", groupId: "earpiece", label: "Receiver", kind: "audiooutput" }
    const speaker = { deviceId: "speaker", groupId: "loudspeaker", label: "Speaker", kind: "audiooutput" }
    const headset = { deviceId: "headset", groupId: "usb", label: "USB headset", kind: "audiooutput" }
    const fixture = { permitted: !gated, defaultOutput: "receiver", routes: [], enumerations: 0 }
    window.speakerFixture = fixture
    Object.defineProperty(navigator.mediaDevices, "enumerateDevices", {
      value: async () => {
        fixture.enumerations++
        if (!fixture.permitted || !window.radioFixture?.state().microphoneRequests) return []
        const current = fixture.defaultOutput === "speaker" ? speaker : receiver
        return [
          { ...current, deviceId: "default", label: "Default - " + current.label },
          receiver, speaker, ...(gated ? [headset] : []),
        ]
      },
    })
    Object.defineProperty(HTMLMediaElement.prototype, "setSinkId", {
      value: async function (id) {
        fixture.routes.push(id)
        Object.defineProperty(this, "sinkId", { configurable: true, value: id })
      },
    })
  }, { preference, saved, gated })
}

async function updateDevices(page, defaultOutput) {
  await page.evaluate(async (id) => {
    window.speakerFixture.defaultOutput = id
    window.speakerFixture.permitted = true
    navigator.mediaDevices.dispatchEvent(new Event("devicechange"))
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))
  }, defaultOutput)
}

async function connectHome(page) {
  await expect(homeButton(page)).toHaveAccessibleName("Connect")
  const homeUrl = page.url()
  expect(await captureCount(page)).toBe(0)
  expect(await routes(page)).toEqual([])
  await homeButton(page).press("Enter")
  await expect(radio(page).getByRole("button", { name: "Push to Talk", exact: true })).toBeEnabled()
  expect(await captureCount(page)).toBe(1)
  await expect(homeButton(page)).toHaveAccessibleName("Disconnect")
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

  await openNavigationPage(page, "Settings", "Application Settings")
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
      await openNavigationPage(page, "Settings", "Application Settings")
      await expect(output(page).locator("option:checked")).toHaveText(label)
      await expect(sink(page)).toHaveJSProperty("sinkId", saved)
      expect(await routes(page)).toEqual(saved ? [saved] : [])
      expect(await savedChoice(page)).toBe(saved)

      await openNavigationPage(page, "Home")
      const stopped = page.waitForResponse(response =>
        response.request().method() === "DELETE" && new URL(response.url()).pathname === member)
      await homeButton(page).press("Enter")
      await stopped
      await expect(homeButton(page)).toHaveAccessibleName("Connect")
      if (connection === 0) await page.reload()
    }
  })
}
