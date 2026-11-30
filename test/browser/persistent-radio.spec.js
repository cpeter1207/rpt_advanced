import { expect, test } from "./runner.js"
import { openNavigationPage } from "./fixture.js"
import { collection, installRadio, member, port } from "./radio-fixture.js"

test("the selected port keeps radio audio and timed PTT across console views", async ({ page }) => {
  const ownership = []
  page.on("request", request => {
    const { pathname } = new URL(request.url())
    const method = request.method()
    if ((pathname === collection && method === "POST") || (pathname === member && method === "DELETE")) {
      ownership.push(method)
    }
  })
  await installRadio(page)
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")

  const radio = page.getByRole("region", { name: "Radio connection" })
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const read = () => page.evaluate(() => window.radioFixture.state())
  await radio.getByRole("button", { name: "Connect to transmit", exact: true }).click()
  await expect(radio.getByText("Audio connected", { exact: true })).toBeVisible()
  const play = radio.getByRole("button", { name: "Play audio" })
  await play.press("Enter")
  await expect(radio.locator("audio")).toHaveJSProperty("paused", false)
  await expect(talk).toBeEnabled()
  const stream = await radio.locator("audio").evaluateHandle(audio => audio.srcObject)

  for (const [name, ...path] of [
    ["General · Port settings", "General", "Port settings"],
    ["Overview", "Overview"], ["Connections", "Connections"], ["Diagnostics", "Diagnostics"],
  ]) {
    await openNavigationPage(page, ...path)
    await expect(page.getByRole("heading", { name, level: 1 })).toBeFocused()
    await expect(radio).toHaveCount(1)
    await expect(radio.getByText("Audio connected", { exact: true })).toBeVisible()
    await expect(radio.locator("audio")).toHaveJSProperty("paused", false)
    expect(await radio.locator("audio").evaluate((audio, previous) => audio.srcObject === previous, stream)).toBe(true)
    await expect(talk).toBeEnabled()
  }
  expect(ownership).toEqual(["POST"])
  expect(await read()).toMatchObject({ microphoneRequests: 1, requests: [], leases: [] })

  await talk.focus()
  await page.keyboard.down("Enter")
  try {
    await expect.poll(async () => (await read()).requests.length).toBe(1)
    await page.evaluate(() => window.radioFixture.grants())
    await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
    await page.evaluate(() => window.radioFixture.observe())
    await expect.poll(async () => (await read()).leases.length).toBeGreaterThan(0)
  } finally {
    await page.keyboard.up("Enter")
  }
  await expect.poll(async () => (await read()).releases.map(row => row.grant)).toEqual(["1"])
  expect((await read()).microphoneEnabled).toBe(false)
  await expect(page.getByRole("heading", { name: "Diagnostics", level: 1 })).toBeVisible()

  await page.getByRole("combobox", { name: "Site or port", exact: true }).selectOption("site")
  await expect(radio).toHaveCount(1)
  await expect(talk).toBeEnabled()
  expect(await radio.locator("audio").evaluate((audio, previous) => audio.srcObject === previous, stream)).toBe(true)
  const size = page.getByRole("slider", { name: "Radio pane size" })
  await size.press("Home")
  await expect(size).toHaveValue("25")
  await page.getByRole("button", { name: "Show diagnostics pane" }).click()
  const diagnosticSize = page.getByRole("slider", { name: "Diagnostics pane size" })
  await diagnosticSize.press("End")
  await expect(diagnosticSize).toHaveValue("75")
  await page.getByRole("button", { name: "Hide diagnostics" }).click()
  await expect(diagnosticSize).toHaveCount(0)
  await page.getByRole("button", { name: "Minimize radio" }).click()
  await expect(talk).toBeVisible()
  await talk.focus()
  await page.keyboard.down("Space")
  try {
    await expect.poll(async () => (await read()).requests.length).toBe(2)
  } finally {
    await page.keyboard.up("Space")
  }
  await page.evaluate(() => window.radioFixture.grants())
  await expect.poll(async () => (await read()).releases.map(row => row.grant)).toEqual(["1", "2"])
  await expect(radio.getByRole("button", { name: "Disconnect" })).toBeHidden()
  await page.getByRole("button", { name: "Expand radio" }).click()
  const closed = page.waitForResponse(response => new URL(response.url()).pathname === member
    && response.request().method() === "DELETE")
  await radio.getByRole("button", { name: "Disconnect" }).click()
  await closed
  await expect.poll(() => ownership).toEqual(["POST", "DELETE"])
  await stream.dispose()
  await page.unrouteAll({ behavior: "wait" })
})
