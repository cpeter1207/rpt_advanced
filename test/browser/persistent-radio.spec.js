import { expect, test } from "./runner.js"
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
  await page.goto("/?view=radio&port=" + port)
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

  const navigation = page.getByRole("navigation")
  for (const name of ["Configuration", "Overview", "Connections", "Diagnostics"]) {
    await navigation.getByRole("link", { name, exact: true }).press("Enter")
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
  await expect(radio).toHaveCount(0)
  await expect.poll(() => ownership).toEqual(["POST", "DELETE"])
  await stream.dispose()
})
