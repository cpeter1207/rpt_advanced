import { expect } from "@playwright/test";
import guidepup from "@guidepup/playwright";
import { homeHeading, installFixture, port } from "../browser/fixture.js";
const { screenReaderTest: test } = guidepup;

test("the screen reader can find the station heading and identify the Settings button", async ({ page, screenReader }) => {
  await installFixture(page);
  await page.goto("/");
  await expect(homeHeading(page)).toHaveText("River County Radio");
  await page.bringToFront();
  await screenReader.navigateToWebContent();
  await screenReader.nextHeading();
  await expect.poll(async () => (await screenReader.spokenPhraseLog()).join(" ")).toMatch(/river county radio/i);

  await screenReader.clearSpokenPhraseLog();
  await page.getByRole("banner").getByRole("button", { name: "Controller Settings", exact: true }).focus();
  await expect.poll(async () => (await screenReader.spokenPhraseLog()).join(" ")).toMatch(/settings/i);
});

test("the screen reader announces that the session expired", async ({ page, screenReader }) => {
  await installFixture(page);
  await page.goto("/?port=" + port);
  await expect(page.getByRole("heading", { name: "General Settings", exact: true })).toBeVisible();
  await page.bringToFront();
  await screenReader.navigateToWebContent();
  await screenReader.clearSpokenPhraseLog();
  await page.route("**/api/v1/status/snapshot/?*", (route) => route.fulfill({ status: 401, json: {} }));
  await page.getByRole("button", { name: "Show diagnostics pane", exact: true }).press("Enter");
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByRole("alert")).toHaveText("Sign in to access the controller.");
  await expect.poll(async () => (await screenReader.spokenPhraseLog()).join(" ")).toMatch(/sign in to access the controller/i);
});
