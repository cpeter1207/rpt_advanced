import { expect, test } from "./runner.js"
import { homeHeading, homeActionName, openHomePortActions, openNavigationPage } from "./fixture.js"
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
  await installRadio(page, { protocolAccounts: true })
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
  const audio = page.locator(".workspace-radio audio")
  const stream = await audio.evaluateHandle(element => element.srcObject)

  for (const [name, ...path] of [
    ["General Settings", "Station", "General Settings"],
    ["Home", "Home"], ["Accounts", "Links and Phone Patch", "Accounts"], ["Diagnostics", "Home"],
  ]) {
    await openNavigationPage(page, ...path)
    if (name === "Diagnostics") {
      await page.getByRole("button", { name: "Expand radio", exact: true }).press("Enter")
      await page.getByRole("button", { name: "Diagnostics", exact: true }).press("Enter")
    }
    const heading = name === "Home" ? homeHeading(page)
      : page.getByRole("heading", { name: name === "Accounts" ? /Accounts$/ : name, level: 1 })
    await expect(heading).toBeFocused()
    if (name === "Accounts") {
      await expect(radio).toHaveCount(0)
    } else {
      await expect(radio).toHaveCount(1)
      await expect(talk).toBeEnabled()
    }
    await expect(audio).toHaveJSProperty("paused", false)
    expect(await audio.evaluate((element, previous) => element.srcObject === previous, stream)).toBe(true)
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
  const card = page.getByRole("group", { name: "2 m repeater", exact: true })
  const homeButton = card.getByRole("button", { name: homeActionName("2 m repeater", "Connect to", "Disconnect from") })
  const footerDisconnect = radio.getByRole("button", { name: "Disconnect", exact: true })
  const connectedName = radio.getByText(/^Connected to /)
  await expect(footerDisconnect).toHaveCount(0)
  await expect(connectedName).toHaveText(/^Connected to \u2068?2 m repeater\u2069?$/)
  await expect(homeButton).toHaveAccessibleName(homeActionName("2 m repeater", "Disconnect from"))
  await expect(homeButton).toBeEnabled()
  await homeButton.press("Enter")
  await closed
  await expect(homeButton).toHaveAccessibleName(homeActionName("2 m repeater", "Connect to"))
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

  const home = homeHeading(page)
  const radio = page.getByRole("region", { name: "Radio connection", exact: true })
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const footerDisconnect = radio.getByRole("button", { name: "Disconnect", exact: true })
  const connectedName = radio.getByText(/^Connected to /)
  const compact = page.locator(".workspace-radio[data-minimized=true]")
  const primaryCard = await openHomePortActions(page)
  const actionName = homeActionName("2 m repeater", "Connect to", "Disconnect from")
  const inlineAction = primaryCard.getByRole("button", { name: actionName })
  const primary = primaryCard.getByRole("menuitem", { name: actionName }).or(inlineAction)
  async function expectSecondary(disabled) {
    const other = await openHomePortActions(page, "70 cm repeater")
    const connect = other.getByRole("menuitem", { name: homeActionName("70 cm repeater", "Connect to") })
    if (disabled) await expect(connect).toBeDisabled()
    else await expect(connect).toBeEnabled()
  }

  await expect(compact).toHaveCSS("position", "fixed")
  await expect(footerDisconnect).toHaveCount(0)
  await expect(connectedName).toHaveCount(0)
  await expect(talk).toBeVisible()
  await expect(talk).toBeDisabled()
  const box = await talk.boundingBox()
  expect(box.x).toBeGreaterThanOrEqual(160)
  expect(box.y + box.height).toBeGreaterThanOrEqual(675)
  expect(box.y + box.height).toBeLessThanOrEqual(700)
  await expect(primary).toHaveAccessibleName(homeActionName("2 m repeater", "Connect to"))

  try {
    await primary.focus()
    await page.keyboard.down("Enter")
    try {
      await firstRead.promise
      await expect(primary).toHaveAccessibleName(homeActionName("2 m repeater", "Disconnect from"))
      await page.keyboard.down("Enter")
      await expect(primary).toHaveAccessibleName(homeActionName("2 m repeater", "Disconnect from"))
    } finally {
      await page.keyboard.up("Enter")
    }
    await expect(home).toBeVisible()
    expect(new URL(page.url()).search).toBe("")
    await expect(primary).toHaveAccessibleName(homeActionName("2 m repeater", "Disconnect from"))
    await expect(primary).toBeEnabled()
    await expect(inlineAction).toBeFocused()
    await expectSecondary(true)
    await expect(footerDisconnect).toHaveCount(0)
    await expect(connectedName).toHaveCount(0)
    await expect(talk).toBeDisabled()
    expect(sessionRequests).toEqual([])

    await primary.press("Enter")
    await expect(primary).toHaveAccessibleName(homeActionName("2 m repeater", "Connect to"))
    await expect(primary).toBeFocused()
    await expectSecondary(false)
    await expect(footerDisconnect).toHaveCount(0)
    await expect(connectedName).toHaveCount(0)
    await expect(talk).toBeDisabled()
    await expect(compact).toBeVisible()

    await primary.press("Enter")
    await expect(talk).toBeEnabled()
    await expect(primary).toHaveAccessibleName(homeActionName("2 m repeater", "Disconnect from"))
    await expect(primary).toBeEnabled()
    await expectSecondary(true)
    await expect(connectedName).toHaveText(/^Connected to \u2068?2 m repeater\u2069?$/)
    await expect(radio.getByRole("button", { name: /^Connected to / })).toHaveCount(0)
    await expect(footerDisconnect).toHaveCount(0)
    await expect(home).toBeVisible()
    expect(new URL(page.url()).search).toBe("")
    releaseFirstRead.resolve()
    const connectedButton = await primary.evaluateHandle(button => button)
    await primary.press("Enter")
    await expect(primary).toHaveAccessibleName(homeActionName("2 m repeater", "Connect to"))
    await expect(primary).toBeEnabled()
    await expect(primary).toBeFocused()
    expect(await primary.evaluate((button, previous) => button === previous, connectedButton)).toBe(true)
    await connectedButton.dispose()
    await expectSecondary(false)
    await expect(footerDisconnect).toHaveCount(0)
    await expect(connectedName).toHaveCount(0)
    await expect(talk).toBeDisabled()
    await expect(compact).toBeVisible()
    expect(sessionRequests).toEqual(["POST", "DELETE"])
  } finally {
    releaseFirstRead.resolve()
  }
})

test("Home can connect the surviving radio after a live event removes its pending port", async ({ page }) => {
  const removed = "b71d2684-ca23-449a-a805-d2d6c79aedd5"
  const ports = "/api/v1/configuration/ports/"
  const descriptor = "/api/v1/status/ports/" + removed + "/"
  const streamPath = "/api/v1/status/home-radio-stream/"
  const started = Promise.withResolvers()
  const release = Promise.withResolvers()
  const answered = Promise.withResolvers()
  let members = [port, removed]
  let homeCut
  let statusSocket
  await installRadio(page, { statusSnapshot: (selection, cut) => {
    if (selection.ports.includes(removed)) {
      homeCut = cut
      cut._links["rpt:status-stream"] = { href: streamPath }
    }
    return cut
  } })
  await page.routeWebSocket("**" + streamPath + "**", socket => {
    statusSocket = socket
    socket.send(JSON.stringify({ boot_id: homeCut.boot_id, type: "snapshot", seq: "1", data: homeCut }))
  })
  await page.route("**" + ports, route => route.fulfill({ json: {
    configuration: { members }, _links: { item: members.map(id => ({ href: ports + id + "/" })) },
  } }))
  await page.route("**" + ports + removed + "/", route => route.fulfill({ json: {
    id: removed, configuration: { name: "70 cm repeater" }, _links: { "rpt:status": { href: descriptor } },
  } }))
  await page.route("**" + descriptor, async route => {
    started.resolve(route.request())
    await release.promise
    try {
      await route.fulfill({ json: { _links: {
        "rpt:webrtc-sessions": { href: "/api/v1/webrtc/ports/" + removed + "/sessions/" },
      } } })
    } finally {
      answered.resolve()
    }
  })
  const opened = []
  page.on("request", request => {
    const path = new URL(request.url()).pathname
    if (request.method() === "POST" && path.startsWith("/api/v1/webrtc/ports/") && path.endsWith("/sessions/")) opened.push(path)
  })
  try {
    await page.goto("/")
    test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
    const radio = page.getByRole("region", { name: "Radio connection", exact: true })
    const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
    const old = await openHomePortActions(page, "70 cm repeater")
    await old.getByRole("menuitem", { name: homeActionName("70 cm repeater", "Connect to") }).press("Enter")
    const pending = await started.promise
    await expect(old.getByRole("button", { name: homeActionName("70 cm repeater", "Disconnect from") })).toBeVisible()
    await expect(talk).toBeDisabled()
    await expect.poll(() => Boolean(statusSocket)).toBe(true)
    const aborted = page.waitForEvent("requestfailed", request => request === pending)
    members = [port]
    statusSocket.send(JSON.stringify({
      boot_id: homeCut.boot_id, type: "event", seq: "2", state_cursor: "2", monotonic_ms: "100",
      scope: { port_id: removed }, subject: { type: "port", id: removed },
      operation: "remove", kind: "port.removed", data: {},
    }))
    await aborted
    await expect(old).toHaveCount(0)
    const surviving = await openHomePortActions(page)
    await surviving.getByRole("menuitem", { name: homeActionName("2 m repeater", "Connect to") }).press("Enter")
    await expect(talk).toBeEnabled()

    release.resolve()
    await answered.promise
    await expect(old).toHaveCount(0)
    await expect(talk).toBeEnabled()
    await expect(radio.getByText(/^Connected to \u2068?2 m repeater\u2069?$/u)).toBeVisible()
    expect(opened).toEqual([collection])
    expect(await page.evaluate(() => window.radioFixture.state().microphoneRequests)).toBe(1)
    await expect(page).toHaveURL("/")
  } finally {
    release.resolve()
  }
})
