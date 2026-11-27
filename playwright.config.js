import { defineConfig } from "@playwright/test";

const executablePath = process.env.RPT_CONSOLE_BROWSER;
const browserName = process.env.RPT_CONSOLE_BROWSER_ENGINE ?? "chromium";
if (!["chromium", "firefox", "webkit"].includes(browserName)) throw new Error("Invalid console test browser");
const port = Number(process.env.RPT_CONSOLE_TEST_PORT ?? 4173);
if (!Number.isInteger(port) || port < 1024 || port > 65535) throw new Error("Invalid console test port");
const baseURL = "http://127.0.0.1:" + port;
export default defineConfig({
  testDir: "./test/browser",
  use: {
    baseURL,
    browserName,
    launchOptions: executablePath ? { executablePath } : {},
  },
  webServer: {
    command: "npm run dev -- --port " + port + " --strictPort",
    url: baseURL,
  },
});
