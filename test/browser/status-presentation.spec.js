import { expect, test } from "./runner.js";
import { installFixture, port } from "./fixture.js";

test("diagnostics keyboard controls reflow with enlarged and spaced text", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 });
  await installFixture(page);
  await page.goto("/?view=diagnostics&port=" + port);
  await page.addStyleTag({ content: `
    html { font-size: 200%; }
    * { line-height: 1.5 !important; letter-spacing: .12em !important; word-spacing: .16em !important; }
    p { margin-block-end: 2em !important; }
  ` });

  const main = page.getByRole("main");
  const pause = main.getByRole("button", { name: "Pause status updates" });
  const resume = main.getByRole("button", { name: "Resume status updates" });
  const refresh = main.getByRole("button", { name: "Refresh status" });
  const announce = main.getByRole("checkbox", { name: "Announce connection changes and observation failures" });

  for (const viewport of [{ width: 320, height: 640 }, { width: 640, height: 320 }]) {
    await page.setViewportSize(viewport);
    await pause.press("Space");
    await expect(resume).toBeFocused();
    await expect(resume).toBeInViewport({ ratio: 1 });
    await resume.press("Space");
    await expect(pause).toBeFocused();
    for (const control of [refresh, announce]) {
      await page.keyboard.press("Tab");
      await expect(control).toBeFocused();
      await expect(control).toBeInViewport({ ratio: 1 });
      const { width, height } = await control.boundingBox();
      expect(width).toBeGreaterThanOrEqual(44);
      expect(height).toBeGreaterThanOrEqual(44);
    }
    const checked = await announce.isChecked();
    await page.keyboard.press("Space");
    await expect(announce).toBeChecked({ checked: !checked });

    const layout = await announce.evaluate(input => {
      const { clientWidth, scrollWidth } = document.documentElement;
      const text = document.createRange();
      text.selectNodeContents(input.labels[0]);
      const labelWithinViewport = [...text.getClientRects()].every(({ left, right }) =>
        left >= 0 && right <= clientWidth + 1);
      return { clientWidth, scrollWidth, labelWithinViewport };
    });
    expect(layout).toEqual({ clientWidth: viewport.width, scrollWidth: viewport.width, labelWithinViewport: true });
  }
});
