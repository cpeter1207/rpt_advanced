import AxeBuilder from "@axe-core/playwright"
import { expect, test } from "./runner.js"
import { collection, installRadio, member, port } from "./radio-fixture.js"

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

test("keyboard playback volume changes the listening audio independently of controller gain", async ({ page }) => {
  await installRadio(page)
  const configurationWrites = []
  page.on("request", request => {
    if (new URL(request.url()).pathname.startsWith("/api/v1/configuration/") &&
        ["PATCH", "PUT", "POST", "DELETE"].includes(request.method())) configurationWrites.push(request.method())
  })
  await page.goto("/?view=radio&port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const connection = page.getByRole("region", { name: "Radio connection" })
  await connection.getByRole("button", { name: "Listen", exact: true }).press("Enter")
  await connection.getByText("Select Play audio to begin playback.").waitFor()
  await connection.getByRole("button", { name: "Play audio", exact: true }).press("Enter")
  const pause = connection.getByRole("button", { name: "Pause audio", exact: true })
  await expect(pause).toBeVisible()

  const volume = connection.getByRole("slider", { name: "Playback volume", exact: true })
  const audio = connection.locator("audio")
  await volume.press("Home")
  await expect(audio).toHaveJSProperty("volume", 0)
  await volume.press("ArrowRight")
  await expect(volume).toBeFocused()
  await expect(volume).toHaveValue("1")
  await expect(volume).toHaveAttribute("aria-valuetext", /^\u2068?1\u2069?%$/)
  await expect(audio).toHaveJSProperty("volume", 0.01)
  await expect(pause).toBeVisible()
  expect(await page.evaluate(() => window.radioFixture.state())).toMatchObject({
    offeredDirection: "receive_only", microphoneRequests: 0, requests: [],
  })
  expect(configurationWrites).toEqual([])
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

  const accessibility = await new AxeBuilder({ page })
    .options({ rules: { "color-contrast-enhanced": { enabled: true } } })
    .withRules(["aria-allowed-role", "definition-list", "color-contrast-enhanced"])
    .analyze()
  expect(accessibility.violations).toEqual([])
  expect(accessibility.passes.map(({ id }) => id)).toEqual(expect.arrayContaining([
    "aria-allowed-role", "definition-list", "color-contrast-enhanced",
  ]))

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
  await page.goto("/?view=radio&port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await expect.poll(() => Boolean(stream)).toBe(true)

  const button = name => page.getByRole("button", { name, exact: true })
  const radioState = () => page.evaluate(() => window.radioFixture.state())
  await button("Connect to transmit").click()
  await expect(button("Start transmitting")).toBeEnabled()
  await button("Start transmitting").press("Enter")
  await expect.poll(async () => (await radioState()).requests.length).toBe(1)
  await page.evaluate(() => window.radioFixture.grants())
  await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
  await page.evaluate(() => window.radioFixture.observe())
  await expect.poll(async () => (await radioState()).leases.length).toBeGreaterThan(0)
  expect((await radioState()).microphoneEnabled).toBe(true)
  await expect(button("Stop transmitting")).toBeFocused()

  const closeMember = url => url.pathname === member && url.searchParams.has("ice_generation")
  await page.route(closeMember, route => route.fulfill({ status: 401, json: { code: "unauthorized" } }))
  const closed = page.waitForResponse(response => response.request().method() === "DELETE" &&
    closeMember(new URL(response.url())))
  await stream.close({ code: 1008, reason: "authorization_expired" })
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeFocused()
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
