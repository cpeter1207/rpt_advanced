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
  await expect(talk).toBeVisible()
  await expect(talk).toBeDisabled()
  await radio.getByRole("button", { name: "Connect to transmit", exact: true }).click()
  await expect(radio.getByText("Audio connected", { exact: true })).toBeVisible()
  const play = radio.getByRole("button", { name: "Play audio" })
  await play.press("Enter")
  await expect(radio.locator("audio")).toHaveJSProperty("paused", false)
  await expect(talk).toBeEnabled()
  const stream = await radio.locator("audio").evaluateHandle(audio => audio.srcObject)

  for (const [name, ...path] of [
    ["General", "General"],
    ["Overview", "Overview"], ["Connections", "Connections"], ["Diagnostics", "Overview"],
  ]) {
    await openNavigationPage(page, ...path)
    if (name === "Diagnostics") await page.getByRole("button", { name: "Diagnostics", exact: true }).press("Enter")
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

  await openNavigationPage(page, "Home")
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
  const closed = page.waitForResponse(response => new URL(response.url()).pathname === member
    && response.request().method() === "DELETE")
  const homeConnect = page.getByRole("group", { name: "2 m repeater", exact: true })
    .getByRole("button", { name: "Connect", exact: true })
  await expect(homeConnect).toBeDisabled()
  await radio.getByRole("button", { name: "Disconnect", exact: true }).click()
  await closed
  await expect(homeConnect).toBeEnabled()
  await expect(radio).toHaveCount(0)
  await expect.poll(() => ownership).toEqual(["POST", "DELETE"])
  await stream.dispose()
  await page.unrouteAll({ behavior: "wait" })
})


test("mobile compact radio places Disconnect left and PTT right while locking Home Connect", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 700 })
  await installRadio(page)
  const posted = Promise.withResolvers()
  const proceed = Promise.withResolvers()
  await page.route("**" + collection, async route => {
    if (route.request().method() === "POST") {
      posted.resolve()
      await proceed.promise
    }
    return route.fallback()
  })
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")

  const radio = page.getByRole("region", { name: "Radio connection" })
  const connect = radio.getByRole("button", { name: "Connect to transmit", exact: true })
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const disconnect = radio.getByRole("button", { name: "Disconnect", exact: true })
  const compact = page.locator(".workspace-radio[data-minimized=true]")
  await expect(talk).toBeDisabled()
  await page.getByRole("button", { name: "Minimize radio" }).press("Enter")
  await expect(compact).toHaveCSS("position", "fixed")
  await expect(disconnect).toBeVisible()
  await expect(talk).toBeVisible()
  await expect(disconnect).toBeDisabled()
  await expect(talk).toBeDisabled()
  const ends = await Promise.all([disconnect.boundingBox(), talk.boundingBox()])
  expect(ends[0].x + ends[0].width).toBeLessThanOrEqual(160)
  expect(ends[1].x).toBeGreaterThanOrEqual(160)
  for (const box of ends) {
    expect(box.y + box.height).toBeGreaterThanOrEqual(675)
    expect(box.y + box.height).toBeLessThanOrEqual(700)
  }
  await page.getByRole("button", { name: "Expand radio" }).press("Enter")

  try {
    await connect.press("Enter")
    await posted.promise
    await page.getByRole("button", { name: "Minimize radio" }).press("Enter")
    await openNavigationPage(page, "Home")
    const homeConnect = page.getByRole("group", { name: "2 m repeater", exact: true })
      .getByRole("button", { name: "Connect", exact: true })
    await expect(homeConnect).toBeDisabled()
    proceed.resolve()
    await expect(disconnect).toBeEnabled()
    await expect(talk).toBeEnabled()
    await expect(homeConnect).toBeDisabled()
    await disconnect.press("Enter")
    await expect(homeConnect).toBeEnabled()
    await expect(radio).toHaveCount(0)
  } finally {
    proceed.resolve()
  }
})
