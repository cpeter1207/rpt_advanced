import { expect, test } from "./runner.js"
import { installRadio, member, port } from "./radio-fixture.js"

test("Radio Connect paints a high-contrast focus indicator with enlarged text", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 })
  await installRadio(page)
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await page.evaluate(() => { document.documentElement.style.fontSize = "200%" })

  const connect = page.getByRole("region", { name: "Radio connection" })
    .getByRole("button", { name: "Connect", exact: true })
  await expect(connect).toBeEnabled()
  await page.keyboard.press("Tab")
  await connect.evaluate(button => button.scrollIntoView({ block: "center" }))
  await expect(connect).not.toBeFocused()
  const box = await connect.boundingBox()
  expect(box.width).toBeGreaterThanOrEqual(44)
  expect(box.height).toBeGreaterThanOrEqual(44)
  const inset = 8
  const x = Math.floor(box.x) - inset
  const y = Math.floor(box.y) - inset
  const width = Math.ceil(box.x + box.width) + inset - x
  const height = Math.ceil(box.y + box.height) + inset - y
  expect(x).toBeGreaterThanOrEqual(0)
  expect(y).toBeGreaterThanOrEqual(0)
  expect(x + width).toBeLessThanOrEqual(320)
  expect(y + height).toBeLessThanOrEqual(640)
  const before = (await page.screenshot({ scale: "css" })).toString("base64")
  await connect.evaluate(button => button.focus({ preventScroll: true }))
  await expect(connect).toBeFocused()
  await expect(connect).toBeInViewport({ ratio: 1 })
  expect(await connect.boundingBox()).toEqual(box)
  const after = (await page.screenshot({ scale: "css" })).toString("base64")

  const contrastedArea = await page.evaluate(async ({ before, after, box, x, y, width, height }) => {
    const pixels = async data => {
      const image = new Image()
      image.src = "data:image/png;base64," + data
      await image.decode()
      const canvas = document.createElement("canvas")
      canvas.width = width
      canvas.height = height
      const context = canvas.getContext("2d")
      context.drawImage(image, -x, -y)
      return context.getImageData(0, 0, width, height).data
    }
    const [plain, focused] = await Promise.all([pixels(before), pixels(after)])
    const linear = byte => {
      const channel = byte / 255
      return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4
    }
    const luminance = (pixels, offset) => 0.2126 * linear(pixels[offset]) +
      0.7152 * linear(pixels[offset + 1]) + 0.0722 * linear(pixels[offset + 2])

    let area = 0
    for (let row = 0; row < height; row++) {
      for (let column = 0; column < width; column++) {
        const px = x + column + 0.5
        const py = y + row + 0.5
        if (px >= box.x && px < box.x + box.width && py >= box.y && py < box.y + box.height) continue
        const offset = (row * width + column) * 4
        const a = luminance(plain, offset)
        const b = luminance(focused, offset)
        if ((Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05) >= 3) area++
      }
    }
    return area
  }, { before, after, box, x, y, width, height })
  expect(contrastedArea).toBeGreaterThanOrEqual(2 * (2 * box.width + 2 * box.height))
})

test("keyboard reaches a fully visible Push to Talk with enlarged text and releases on Shift+Tab", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 })
  await installRadio(page)
  await page.clock.install()
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  await page.addStyleTag({ content: [
    "html { font-size: 200%; }",
    "* { line-height: 1.5 !important; letter-spacing: .12em !important; word-spacing: .16em !important; }",
    "p { margin-block-end: 2em !important; }",
  ].join("\n") })

  const radio = page.getByRole("region", { name: "Radio connection", exact: true })
  const button = name => radio.getByRole("button", { name, exact: true })
  const minimize = button("Minimize radio")
  const talk = button("Push to Talk")
  const state = () => page.evaluate(() => window.radioFixture.state())
  await button("Connect").press("Enter")
  await button("Play audio").press("Enter")
  await expect(talk).toBeFocused()
  await expect(talk).toBeEnabled()
  await expect(talk).not.toHaveAttribute("data-engaged", "true")

  await minimize.focus()
  await page.keyboard.press("Tab")
  await expect(talk).toBeFocused()
  await expect(talk).toBeInViewport({ ratio: 1 })
  const target = await talk.evaluate(element => {
    const { left, right, top, bottom, width, height } = element.getBoundingClientRect()
    const inset = 4
    const hits = [[left + inset, top + inset], [right - inset, top + inset],
      [left + inset, bottom - inset], [right - inset, bottom - inset],
      [left + width / 2, top + height / 2]]
    return { width, height, unobscured: hits.every(([x, y]) => element.contains(document.elementFromPoint(x, y))) }
  })
  expect(target.width).toBeGreaterThanOrEqual(44)
  expect(target.height).toBeGreaterThanOrEqual(44)
  expect(target.unobscured).toBe(true)
  expect((await state()).requests).toEqual([])

  // Keep the grant alive while the real browser's codec starts under test load.
  await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 1000)
  await page.keyboard.down("Space")
  try {
    await expect.poll(async () => (await state()).requests.length).toBe(1)
    await page.evaluate(() => window.radioFixture.grants())
    await expect.poll(() => page.evaluate(() =>
      Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))).toBe(true)
    await page.evaluate(() => window.radioFixture.observe())
    await expect.poll(async () => (await state()).leases.length).toBeGreaterThan(0)
    await expect(radio.getByText("Sending microphone audio", { exact: true })).toBeVisible()
    await expect(talk).toHaveAttribute("data-engaged", "true")
    await expect(talk).not.toHaveAttribute("aria-pressed", /.+/)
    await expect(talk).toBeInViewport({ ratio: 1 })

    await page.keyboard.press("Shift+Tab")
    await expect(minimize).toBeFocused()
    await expect(talk).not.toHaveAttribute("data-engaged", "true")
    await page.clock.runFor(20)
    await expect.poll(async () => (await state()).releases.map(({ grant }) => grant)).toEqual(["1"])
    expect((await state()).microphoneEnabled).toBe(false)
  } finally {
    await page.keyboard.up("Space")
  }
})

test("leaving Push to Talk releases a granted shortcut while both keys remain held", async ({ page }) => {
  await installRadio(page)
  await page.goto("/?port=" + port)
  test.skip(!(await page.evaluate(() => typeof RTCPeerConnection === "function")), "Browser WebRTC unavailable")
  const radio = page.getByRole("region", { name: "Radio connection", exact: true })
  const talk = radio.getByRole("button", { name: "Push to Talk", exact: true })
  const disconnect = radio.getByRole("button", { name: "Disconnect", exact: true })
  const state = () => page.evaluate(() => window.radioFixture.state())
  await radio.getByRole("button", { name: "Connect", exact: true }).click()
  await expect(talk).toBeEnabled()
  await talk.focus()
  await page.keyboard.down("Control")
  await page.keyboard.down("Space")
  try {
    await expect.poll(async () => (await state()).requests.length).toBe(1)
    await page.evaluate(() => window.radioFixture.grants())
    await page.waitForFunction(() => Number.isInteger(window.radioFixture.observation()?.rtpTimestamp))
    await page.evaluate(() => window.radioFixture.observe())
    await expect.poll(async () => (await state()).leases.length).toBeGreaterThan(0)

    await disconnect.focus()
    await expect(disconnect).toBeFocused()
    expect((await state()).microphoneEnabled).toBe(false)
    await expect.poll(async () => (await state()).releases.map(({ grant }) => grant)).toEqual(["1"])
    await talk.focus()
    await page.keyboard.down("Space")
    expect((await state()).requests).toHaveLength(1)
  } finally {
    await page.keyboard.up("Space")
    await page.keyboard.up("Control")
  }
  const closed = page.waitForResponse(response =>
    new URL(response.url()).pathname === member && response.request().method() === "DELETE")
  await radio.getByRole("button", { name: "Disconnect", exact: true }).click()
  await closed
  await page.unrouteAll({ behavior: "wait" })
})
