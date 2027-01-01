import { expect, test } from "./runner.js";
import { installFixture, port } from "./fixture.js";

async function emulateTouch(page) {
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: 320, height: 640, deviceScaleFactor: 1, mobile: true,
  });
  await cdp.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
  return cdp;
}

async function pinch(page, cdp, start, end) {
  const viewport = await page.evaluate(() => ({ width: visualViewport.width, height: visualViewport.height }));
  const points = distance => [-distance, distance].map((x, id) => ({
    x: viewport.width * (0.5 + x), y: viewport.height / 2, id,
  }));
  await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: points(start) });
  for (let step = 1; step <= 6; step++) {
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(resolve)));
    await cdp.send("Input.dispatchTouchEvent", {
      type: "touchMove", touchPoints: points(start + (end - start) * step / 6),
    });
  }
  await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
}

test("mobile pinch zoom magnifies and reduces the console while preserving scope", async ({ page, browserName }) => {
  test.skip(browserName !== "chromium", "The native pinch gesture uses the Chrome DevTools Protocol.");
  const cdp = await emulateTouch(page);
  await installFixture(page);
  await page.goto("/?view=diagnostics&port=" + port);
  const heading = page.getByRole("heading", { name: "Diagnostics", exact: true });

  await expect(heading).toBeVisible();
  await expect(page).toHaveURL("/?view=diagnostics&port=" + port);

  const scale = () => page.evaluate(() => visualViewport.scale);
  expect(await scale()).toBeCloseTo(1, 1);
  // A native gesture's magnification varies with its sampled touch moves.
  // Reach 200% using the same successive gestures an operator can make.
  for (let attempt = 0; attempt < 3 && await scale() < 2; attempt++) {
    const previous = await scale();
    await pinch(page, cdp, 0.06, 0.31);
    await expect.poll(scale).toBeGreaterThan(previous);
  }
  await expect.poll(scale).toBeGreaterThanOrEqual(2);
  await expect(page).toHaveURL("/?view=diagnostics&port=" + port);
  const enlarged = await scale();

  await pinch(page, cdp, 0.31, 0.06);
  await expect.poll(scale).toBeLessThan(enlarged - 0.2);
  await expect(page).toHaveURL("/?view=diagnostics&port=" + port);
  const settings = page.getByRole("banner").getByRole("button", { name: "Controller Settings", exact: true });
  await settings.focus();
  await expect(settings).toBeFocused();
  await expect(heading).toBeVisible();
  await cdp.detach();
});
