import { expect, test } from "@playwright/test";
import AxeBuilder from "@axe-core/playwright";

import { installFixture, port } from "./fixture.js";

test.beforeEach(({ page }) => installFixture(page));

test("mobile scope and navigation preserve context and put focus on the heading", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Overview" })).toBeVisible();
  await expect(page.getByText("River County Radio")).toBeVisible();
  await page.getByRole("combobox", { name: "Site or port" }).selectOption(port);
  await page.getByRole("link", { name: "Radio", exact: true }).click();
  const heading = page.getByRole("heading", { name: "Radio", exact: true });
  await expect(heading).toBeFocused();
  await expect(page).toHaveURL(new RegExp("view=radio&port=" + port));
  await page.goBack();
  await expect(page.getByRole("heading", { name: "Overview" })).toBeFocused();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
});

test("loaded shell has no automated accessibility violations", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  const report = await new AxeBuilder({ page }).analyze();
  expect(report.violations).toEqual([]);
});

test("Guidepup virtual reader recognizes the main heading", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  const spoken = await page.evaluate(async () => {
    const { readConsole } = await import("/test/browser/reader.js");
    return readConsole();
  });
  expect(spoken).toMatch(/heading.*Overview|Overview.*heading/i);
});

test("a complete scoped snapshot renders an observed controller revision", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("test-1")).toBeVisible();
  const request = page.waitForRequest((entry) => {
    const url = new URL(entry.url());
    return url.pathname.endsWith("/snapshot/") && url.searchParams.get("topics")?.includes("meters");
  });
  await page.getByRole("link", { name: "Diagnostics" }).click();
  expect((await request).method()).toBe("GET");
});

test("a denied entry offers sign-in and clears the content area", async ({ page }) => {
  await page.route("**/api/v1/", (route) => route.fulfill({ status: 401, json: {} }));
  await page.goto("/");
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Site or port" })).toBeDisabled();
});

test("authorization expiry removes the visible controller identity", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  await page.route("**/api/v1/status/snapshot/?*", (route) => route.fulfill({ status: 401, json: {} }));
  await page.getByRole("link", { name: "Diagnostics" }).click();
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeVisible();
  const signIn = await page.getByRole("link", { name: "Sign in", exact: true }).getAttribute("href");
  expect(new URL(signIn).searchParams.get("rd")).toBe("/?view=diagnostics");
  await expect(page.getByText("River County Radio")).toHaveCount(0);
  await expect(page.getByRole("option", { name: /2 m repeater/ })).toHaveCount(0);
});

test("enlarged text reflows with visible and reachable navigation", async ({ page, browserName }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  await page.evaluate(() => { document.documentElement.style.fontSize = "200%"; });
  const scope = page.getByRole("combobox", { name: "Site or port" });
  const skip = page.getByRole("link", { name: "Skip to main content" });
  // The default WebKit harness tab preference omits links. Focus the skip link
  // before testing the ensuing keyboard move to the native select.
  if (browserName === "webkit") await skip.focus();
  else await page.keyboard.press("Tab");
  await expect(skip).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(scope).toBeFocused();
  const style = await scope.evaluate((element) => {
    const { outlineColor, outlineWidth } = getComputedStyle(element);
    return { outlineColor, outlineWidth, width: document.documentElement.scrollWidth };
  });
  expect(style).toEqual({ outlineColor: "rgb(255, 255, 255)", outlineWidth: "3px", width: 320 });
  for (const link of await page.getByRole("navigation").getByRole("link").all()) {
    const rect = await link.boundingBox();
    expect(rect.width).toBeGreaterThanOrEqual(44);
    expect(rect.height).toBeGreaterThanOrEqual(44);
  }
});

test("a retired port returns to site scope and leaves the selector", async ({ page }) => {
  await page.route("**/api/v1/status/ports/" + port + "/", (route) => route.fulfill({ status: 404, json: {} }));
  await page.goto("/?view=radio&port=" + port);
  await expect(page.getByText("That port is unavailable. Showing the site.")).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Site or port" })).toHaveValue("site");
  await expect(page.getByRole("option", { name: /2 m repeater/ })).toHaveCount(0);
  await expect(page).not.toHaveURL(/port=/);
});
