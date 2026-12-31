import guidepup from "@guidepup/playwright";
import base from "./playwright.config.js";

export default guidepup.withGuidepup({
  ...base,
  testDir: "./test/assistive",
  outputDir: "./test-results/assistive",
  workers: 1,
});
