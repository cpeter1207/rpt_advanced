import { defineConfig } from "@playwright/test";

const executablePath = process.env.RPT_CONSOLE_BROWSER;
const browserName = process.env.RPT_CONSOLE_BROWSER_ENGINE ?? "chromium";
if (!["chromium", "firefox", "webkit"].includes(browserName)) throw new Error("Invalid console test browser");
const port = Number(process.env.RPT_CONSOLE_TEST_PORT ?? 4173);
if (!Number.isInteger(port) || port < 1024 || port > 65535) throw new Error("Invalid console test port");
const baseURL = "http://127.0.0.1:" + port;
const command = process.env.RPT_CONSOLE_BROWSER_COVERAGE
  ? "python3 -m http.server " + port + " --bind 127.0.0.1 --directory dist"
  : process.env.RPT_CONSOLE_STATIC_SITE
    ? "python3 -m http.server " + port + ' --bind 127.0.0.1 --directory "$RPT_CONSOLE_STATIC_SITE"'
    : "npm run dev -- --port " + port + " --strictPort";
export default defineConfig({
  testDir: "./test/browser",
  use: {
    baseURL,
    browserName,
    launchOptions: executablePath ? { executablePath } : {},
  },
  webServer: {
    command,
    url: baseURL,
  },
});
