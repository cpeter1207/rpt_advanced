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
  await radio.getByRole("button", { name: "Connect", exact: true }).click()
  await expect(radio.getByText("Audio connected", { exact: true })).toBeVisible()
  const play = radio.getByRole("button", { name: "Play audio" })
  await play.press("Enter")
  await expect(radio.locator("audio")).toHaveJSProperty("paused", false)
  await expect(talk).toBeEnabled()
  const stream = await radio.locator("audio").evaluateHandle(audio => audio.srcObject)

  for (const [name, ...path] of [
    ["General", "General"],
    ["Overview", "Overview"], ["Connections", "Links and Phone Patch", "Connections"], ["Diagnostics", "Overview"],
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
  await page.getByRole("button", { name: "Expand radio", exact: true }).press("Enter")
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
  const homeButton = page.getByRole("group", { name: "2 m repeater", exact: true })
    .getByRole("button", { name: /^(Connect|Disconnect)$/ })
  const footerDisconnect = radio.getByRole("button", { name: "Disconnect", exact: true })
  const connectedName = radio.getByText(/^Connected to /)
  await expect(footerDisconnect).toHaveCount(0)
  await expect(connectedName).toHaveText(/^Connected to \u2068?2 m repeater\u2069?$/)
  await expect(homeButton).toHaveAccessibleName("Disconnect")
  await expect(homeButton).toBeEnabled()
  await homeButton.press("Enter")
  await closed
  await expect(homeButton).toHaveAccessibleName("Connect")
  await expect(homeButton).toBeEnabled()
  await expect(homeButton).toBeFocused()
  await expect(talk).toBeVisible()
  await expect(talk).toBeDisabled()
  await expect(footerDisconnect).toHaveCount(0)
  await expect(connectedName).toHaveCount(0)
  await expect.poll(() => ownership).toEqual(["POST", "DELETE"])
  await stream.dispose()
  await page.unrouteAll({ behavior: "wait" })
})


test("mobile Home card cancels discovery and the footer identifies only the connected radio", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 700 })
  await installRadio(page)
  const ports = "/api/v1/configuration/ports/"
  const second = "b71d2684-ca23-449a-a805-d2d6c79aedd5"
  const portStatus = "/api/v1/status/ports/" + port + "/"
  await page.route("**" + ports, route => route.fulfill({ json: { _links: {
    item: [port, second].map(id => ({ href: ports + id + "/" })),
  } } }))
  await page.route("**" + ports + second + "/", route => route.fulfill({ json: {
    id: second, configuration: { name: "70 cm repeater" }, _links: {},
  } }))
  const firstRead = Promise.withResolvers()
  const releaseFirstRead = Promise.withResolvers()
  let descriptorReads = 0
  const sessionRequests = []
  page.on("request", request => {
    const pathname = new URL(request.url()).pathname
    if (pathname === collection && request.method() === "POST") sessionRequests.push("POST")
    if (pathname === member && request.method() === "DELETE") sessionRequests.push("DELETE")
  })
  await page.route("**" + portStatus, async route => {
    if (++descriptorReads === 1) {
      firstRead.resolve()
      await releaseFirstRead.promise
    }
    return route.fallback()
  })
  await page.goto("/")
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")

  const home = page.getByRole("heading", { name: "Home", exact: true, level: 1 })
  const radio = page.getByRole("region", { name: "Radio connection", exact: true })
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const footerDisconnect = radio.getByRole("button", { name: "Disconnect", exact: true })
  const connectedName = radio.getByText(/^Connected to /)
  const compact = page.locator(".workspace-radio[data-minimized=true]")
  const portAction = name => page.getByRole("group", { name, exact: true })
    .getByRole("button", { name: /^(Connect|Disconnect)$/ })
  const primary = portAction("2 m repeater")
  const secondary = portAction("70 cm repeater")

  await expect(compact).toHaveCSS("position", "fixed")
  await expect(footerDisconnect).toHaveCount(0)
  await expect(connectedName).toHaveCount(0)
  await expect(talk).toBeVisible()
  await expect(talk).toBeDisabled()
  const box = await talk.boundingBox()
  expect(box.x).toBeGreaterThanOrEqual(160)
  expect(box.y + box.height).toBeGreaterThanOrEqual(675)
  expect(box.y + box.height).toBeLessThanOrEqual(700)
  await expect(primary).toHaveAccessibleName("Connect")
  const originalButton = await primary.evaluateHandle(button => button)

  try {
    await primary.focus()
    await page.keyboard.down("Enter")
    try {
      await firstRead.promise
      await expect(primary).toHaveAccessibleName("Disconnect")
      await page.keyboard.down("Enter")
      await expect(primary).toHaveAccessibleName("Disconnect")
    } finally {
      await page.keyboard.up("Enter")
    }
    await expect(home).toBeVisible()
    expect(new URL(page.url()).search).toBe("")
    await expect(primary).toHaveAccessibleName("Disconnect")
    await expect(primary).toBeEnabled()
    await expect(primary).toBeFocused()
    expect(await primary.evaluate((button, previous) => button === previous, originalButton)).toBe(true)
    await expect(secondary).toHaveAccessibleName("Connect")
    await expect(secondary).toBeDisabled()
    await expect(footerDisconnect).toHaveCount(0)
    await expect(connectedName).toHaveCount(0)
    await expect(talk).toBeDisabled()
    expect(sessionRequests).toEqual([])

    await primary.press("Enter")
    await expect(primary).toHaveAccessibleName("Connect")
    await expect(primary).toBeFocused()
    await expect(secondary).toBeEnabled()
    await expect(footerDisconnect).toHaveCount(0)
    await expect(connectedName).toHaveCount(0)
    await expect(talk).toBeDisabled()
    await expect(compact).toBeVisible()

    await primary.press("Enter")
    await expect(talk).toBeEnabled()
    await expect(primary).toHaveAccessibleName("Disconnect")
    await expect(primary).toBeEnabled()
    await expect(secondary).toHaveAccessibleName("Connect")
    await expect(secondary).toBeDisabled()
    await expect(connectedName).toHaveText(/^Connected to \u2068?2 m repeater\u2069?$/)
    await expect(radio.getByRole("button", { name: /^Connected to / })).toHaveCount(0)
    await expect(footerDisconnect).toHaveCount(0)
    await expect(home).toBeVisible()
    expect(new URL(page.url()).search).toBe("")
    releaseFirstRead.resolve()
    await primary.press("Enter")
    await expect(primary).toHaveAccessibleName("Connect")
    await expect(primary).toBeEnabled()
    await expect(primary).toBeFocused()
    expect(await primary.evaluate((button, previous) => button === previous, originalButton)).toBe(true)
    await expect(secondary).toBeEnabled()
    await expect(footerDisconnect).toHaveCount(0)
    await expect(connectedName).toHaveCount(0)
    await expect(talk).toBeDisabled()
    await expect(compact).toBeVisible()
    expect(sessionRequests).toEqual(["POST", "DELETE"])
  } finally {
    releaseFirstRead.resolve()
    await originalButton.dispose()
  }
})
