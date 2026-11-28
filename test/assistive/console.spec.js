import { expect } from "@playwright/test";
import guidepup from "@guidepup/playwright";
const { screenReaderTest: test } = guidepup;
import { installFixture } from "../browser/fixture.js";

test("the screen reader can find the main heading and identify the scope select", async ({ page, screenReader }) => {
  await installFixture(page);
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  await page.bringToFront();
  await screenReader.navigateToWebContent();
  await screenReader.nextHeading();
  await expect.poll(async () => (await screenReader.spokenPhraseLog()).join(" ")).toMatch(/overview/i);

  await screenReader.clearSpokenPhraseLog();
  await page.getByRole("combobox", { name: "Site or port" }).focus();
  await expect.poll(async () => (await screenReader.spokenPhraseLog()).join(" ")).toMatch(/site or port/i);
});

test("the screen reader announces that the session expired", async ({ page, screenReader }) => {
  await installFixture(page);
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  await page.bringToFront();
  await screenReader.navigateToWebContent();
  await screenReader.clearSpokenPhraseLog();
  await page.route("**/api/v1/status/snapshot/?*", (route) => route.fulfill({ status: 401, json: {} }));
  await page.getByRole("link", { name: "Diagnostics" }).press("Enter");
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByRole("alert")).toHaveText("Sign in to access the controller.");
  await expect.poll(async () => (await screenReader.spokenPhraseLog()).join(" ")).toMatch(/sign in to access the controller/i);
});
