import { expect, test } from "./runner.js";
import AxeBuilder from "@axe-core/playwright";

import { installFixture, openNavigationPage, openPortOverview, port } from "./fixture.js";

test.beforeEach(({ page }) => installFixture(page));

test("mobile Home has an idle footer and Connect keeps the site route", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Home" })).toBeVisible();
  await expect(page.getByText("River County Radio")).toBeVisible();
  const header = page.getByRole("banner");
  await expect(header.getByRole("combobox", { name: "Site or port" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Add Port", exact: true })).toBeVisible();
  const footer = page.getByRole("region", { name: "Radio connection", exact: true });
  const talk = footer.getByRole("button", { name: "Push to Talk", exact: true });
  const disconnect = footer.getByRole("button", { name: "Disconnect", exact: true });
  await expect(talk).toBeVisible();
  await expect(talk).toBeDisabled();
  await expect(disconnect).toHaveCount(0);
  await expect(footer.getByText(/^Connected to /)).toHaveCount(0);

  const actions = page.getByRole("group", { name: "2 m repeater", exact: true });
  await expect(actions.getByRole("button", { name: "Configure", exact: true })).toBeVisible();
  await expect(actions.getByRole("button", { name: "Remove", exact: true })).toBeVisible();
  const statusRequest = page.waitForRequest(request =>
    new URL(request.url()).pathname === "/api/v1/status/ports/" + port + "/");
  await actions.getByRole("button", { name: "Connect", exact: true }).press("Enter");
  await statusRequest;
  const home = page.getByRole("heading", { name: "Home", level: 1, exact: true });
  await expect(home).toBeVisible();
  expect(new URL(page.url()).search).toBe("");

  const menu = header.getByRole("button", { name: "Menu", exact: true });
  await menu.press("Enter");
  const items = page.getByRole("menu", { name: "Menu", exact: true });
  await expect(items.getByRole("menuitem", { name: "Home", exact: true })).toHaveAttribute("aria-current", "page");
  await expect(items.getByRole("menuitem", { name: "Overview", exact: true })).toHaveCount(0);
  await expect(items.getByRole("menuitem", { name: "Diagnostics", exact: true })).toHaveCount(0);
  await page.keyboard.press("Escape");

  await actions.getByRole("button", { name: "Configure", exact: true }).press("Enter");
  await expect(page.getByRole("heading", { name: "General", level: 1, exact: true })).toBeFocused();
  expect(new URL(page.url()).searchParams.get("port")).toBe(port);
  await page.goBack();
  await expect(home).toBeFocused();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
});


test("a saved Radio link opens Overview for the selected port and replaces the legacy URL", async ({ page }) => {
  await page.addInitScript(() => {
    // A saved link can be followed from the console's same-document history.
    const savedLink = location.href;
    history.replaceState(null, "", "/");
    history.pushState(null, "", savedLink);
  });
  await page.goto("/?view=radio&port=" + port + "#main-content");
  const overviewHeading = page.getByRole("heading", { name: "Overview", level: 1 });
  await expect(overviewHeading).toBeFocused();
  await expect(page).toHaveURL(new RegExp("\\?port=" + port + "#main-content$"));
  await expect(page).toHaveTitle("Overview | River County Radio");
  const nav = page.getByRole("navigation", { name: "Menu", exact: true });
  await expect(nav.getByRole("link", { name: "Radio", exact: true })).toHaveCount(0);
  await expect(nav.getByRole("link", { name: "Overview", exact: true })).toHaveAttribute("aria-current", "page");

  await page.goBack();
  await expect(page.getByRole("heading", { name: "Home", level: 1 })).toBeFocused();
  expect(new URL(page.url()).search).toBe("");
});

test("a saved Radio link without a port opens the site Overview", async ({ page }) => {
  await page.goto("/?view=radio");
  const overview = page.getByRole("heading", { name: "Home", level: 1 });
  await expect(overview).toBeFocused();
  expect(new URL(page.url()).search).toBe("");
});

test("site scope hides Connections and Home restores site context", async ({ page }) => {
  await page.goto("/?view=connections&port=00000000-0000-4000-8000-000000000001");
  const nav = page.getByRole("navigation", { name: "Menu", exact: true });
  const home = page.getByRole("heading", { name: "Home", level: 1, exact: true });
  const connectionLeaf = page.getByRole("menuitem", { name: "Connections", exact: true });
  const connections = nav.getByRole("link", { name: "Connections", exact: true });
  const links = nav.getByRole("button", { name: "Links and Phone Patch", exact: true });
  await expect(page).not.toHaveURL(/port=/);
  await expect(home).toBeVisible();
  await expect(connections).toHaveCount(0);
  await expect(page.getByRole("contentinfo")).toHaveCount(0);
  await expect(nav.getByRole("link", { name: "General", exact: true })).toBeVisible();
  await expect(nav.getByRole("link", { name: "Configuration", exact: true })).toHaveCount(0);
  await expect(nav.getByRole("link", { name: "Diagnostics", exact: true })).toHaveCount(0);

  await expect(links).toHaveCount(0);
  await openPortOverview(page);
  await expect(connections).toHaveCount(0);
  await expect(links).toBeVisible();
  await links.press("Enter");
  await expect(connectionLeaf).toBeFocused();
  await connectionLeaf.press("Enter");
  await expect(page.getByRole("heading", { name: "Connections", level: 1 })).toBeFocused();
  await openNavigationPage(page, "Home");
  await expect(home).toBeFocused();
  await expect(nav.getByRole("link", { name: "Home", exact: true })).toHaveAttribute("aria-current", "page");
  await expect(connections).toHaveCount(0);
  await expect(page.getByRole("contentinfo")).toHaveCount(0);
  expect(new URL(page.url()).search).toBe("");
});

test("the shared header announces the site name without a scope selector", async ({ page }) => {
  await page.goto("/");
  const header = page.getByRole("banner");
  const name = header.getByText("River County Radio", { exact: true });
  await expect(name).toBeVisible();
  await expect(header.getByText("Repeater controller", { exact: true })).toHaveCount(0);
  await expect(header.getByRole("combobox")).toHaveCount(0);
  await expect(page).toHaveTitle("Home | River County Radio");
  const spoken = await header.evaluate(async element => {
    const { readStructure } = await import("/test/browser/reader.js");
    return readStructure(element);
  });
  expect(spoken.some(phrase => phrase.includes("River County Radio"))).toBe(true);
  expect(spoken.some(phrase => phrase.includes("Site or port"))).toBe(false);

  for (const width of [1200, 320]) {
    await page.setViewportSize({ width, height: 800 });
    await expect(name).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width);
  }
});

test("Settings contains Application Settings and conditionally exposes Users and API Keys", async ({ page }) => {
  let allowAccounts = false;
  await page.route("**/api/v1/", route => allowAccounts ? route.fulfill({ json: { _links: {
    "rpt:site": { href: "/api/v1/configuration/site/" },
    "rpt:access-users": { href: "/api/v1/access/users/" },
    "rpt:api-keys": { href: "/api/v1/access/api-keys/" },
  } } }) : route.fallback());
  await page.goto("/");
  const setting = page.getByRole("button", { name: "Settings", exact: true });
  const menu = page.getByRole("menu", { name: "Settings", exact: true });
  const users = menu.getByRole("menuitem", { name: "Users and API Keys", exact: true });
  await setting.press("Enter");
  await expect(users).toHaveCount(0);
  await menu.getByRole("menuitem", { name: "Application Settings", exact: true }).press("Enter");
  await expect(page.getByRole("heading", { name: "Application Settings", level: 1 })).toBeFocused();
  await expect(page).toHaveURL(/view=preferences$/);

  allowAccounts = true;
  await page.goto("/");
  await expect(page.getByText("River County Radio", { exact: true })).toBeVisible();
  await setting.press("ArrowDown");
  await expect(users).toBeFocused();
  await users.press("Enter");
  await expect(page.getByRole("heading", { name: "Users and API Keys", level: 1 })).toBeFocused();
  await expect(page).toHaveURL(/view=accounts$/);
});

test("loaded shell has no automated accessibility violations", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  const report = await new AxeBuilder({ page })
    .options({ rules: { "color-contrast-enhanced": { enabled: true } } })
    .analyze();
  expect(report.violations).toEqual([]);
  expect(report.passes.map(({ id }) => id)).toContain("color-contrast-enhanced");
});

test("Guidepup virtual reader recognizes the main heading", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  const spoken = await page.evaluate(async () => {
    const { readConsole } = await import("/test/browser/reader.js");
    return readConsole();
  });
  expect(spoken).toMatch(/heading.*Home|Home.*heading/i);
});

test("Guidepup reads port Overview before the front panel and radio controls", async ({ page }) => {
  await page.goto("/?port=" + port);
  await expect(page.getByRole("main").getByRole("heading", { name: "Overview", level: 1 })).toBeVisible();
  const panel = page.getByRole("main");
  await expect(panel.getByRole("region", { name: "Front panel", exact: true })).toBeVisible();
  await expect(panel.getByRole("region", { name: "Radio connection", exact: true })).toBeVisible();
  const spoken = await page.locator("body").evaluate(async body => {
    const { readStructure } = await import("/test/browser/reader.js");
    return readStructure(body);
  });
  const headingIndex = name => spoken.findIndex(phrase => /\bheading\b/i.test(phrase) && phrase.includes(name));
  const overview = headingIndex("Overview");
  const frontPanel = headingIndex("Front panel");
  const radio = headingIndex("Radio connection");
  expect(overview).toBeGreaterThanOrEqual(0);
  expect(frontPanel).toBeGreaterThan(overview);
  expect(radio).toBeGreaterThan(frontPanel);
  expect(spoken.join("\n")).not.toMatch(/Controller sections/i);
});

test("a port Overview opens scoped Diagnostics from its resources", async ({ page }) => {
  await page.goto("/?port=" + port);
  await expect(page.getByRole("heading", { name: "Site resources" })).toBeVisible();
  const request = page.waitForRequest((entry) => {
    const url = new URL(entry.url());
    return url.pathname.endsWith("/snapshot/") && url.searchParams.get("topics")?.includes("meters");
  });
  await page.getByRole("button", { name: "Diagnostics", exact: true }).click();
  expect((await request).method()).toBe("GET");
});

test("keyboard retry recovers an unavailable controller and keeps focus in the current view", async ({ page }) => {
  const boot = Promise.withResolvers();
  let attempts = 0;
  const writes = [];
  page.on("request", (request) => {
    if (!["GET", "HEAD"].includes(request.method())) writes.push(request.method());
  });
  await page.route("**/api/v1/", async (route) => {
    attempts += 1;
    if (attempts === 1) return route.fulfill({ status: 503, json: {} });
    await boot.promise;
    return route.fallback();
  });

  const heading = page.getByRole("heading", { name: "Diagnostics", exact: true });
  const loading = page.getByText("Loading controller resources…", { exact: true });
  try {
    await page.goto("/?view=diagnostics");
    await expect(page.getByRole("alert", { name: "" }).filter({ hasText: "The controller resources could not be loaded." })).toBeVisible();
    await page.getByRole("button", { name: "Try again", exact: true }).press("Enter");
    await expect(loading).toBeVisible();
    await expect(page.getByRole("status").filter({ hasText: "Loading controller resources" })).toHaveCount(0);
    await expect.poll(() => attempts).toBe(2);
    await expect(heading).toBeFocused();
  } finally {
    boot.resolve();
  }

  await expect(page.getByRole("heading", { name: "Diagnostics", exact: true })).toBeFocused();
  await expect(page.getByRole("link", { name: "Home", exact: true })).toBeVisible();
  await expect(page).toHaveTitle("Diagnostics | River County Radio");
  await expect(loading).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toHaveCount(0);
  expect(writes).toEqual([]);
});

test("a denied entry offers sign-in and clears the content area", async ({ page }) => {
  await page.route("**/api/v1/", (route) => route.fulfill({ status: 401, json: {} }));
  await page.goto("/");
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Add Port", exact: true })).toHaveCount(0);
});

test("authorization expiry removes the visible controller identity", async ({ page }) => {
  await page.goto("/?port=" + port);
  await expect(page.getByText("River County Radio")).toBeVisible();
  await page.route("**/api/v1/status/snapshot/?*", route =>
    new URL(page.url()).searchParams.get("view") === "diagnostics"
      ? route.fulfill({ status: 401, json: {} }) : route.fallback());
  await page.getByRole("button", { name: "Diagnostics", exact: true }).click();
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeVisible();
  const signIn = await page.getByRole("link", { name: "Sign in", exact: true }).getAttribute("href");
  expect(new URL(signIn).searchParams.get("rd")).toBe("/?view=diagnostics&port=" + port);
  await expect(page.getByText("River County Radio")).toHaveCount(0);
  await expect(page.getByRole("group", { name: "2 m repeater", exact: true })).toHaveCount(0);
});

test("sign out clears the console and follows the configured logout endpoint", async ({ page }) => {
  await page.route("**/oauth2/**", route => route.fulfill({ status: 204 }));
  await page.goto("/?view=diagnostics");
  await expect(page.getByText("River County Radio")).toBeVisible();
  const accountRequest = page.waitForRequest(request => new URL(request.url()).pathname.startsWith("/oauth2/"));
  await page.getByRole("link", { name: "Sign out", exact: true }).press("Enter");
  const target = new URL((await accountRequest).url());
  expect(target.pathname).toBe("/oauth2/sign_out");
  expect(target.searchParams.get("rd")).toBe("/");
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByText("River County Radio")).toHaveCount(0);
});

test("enlarged text reflows with visible and reachable navigation", async ({ page, browserName }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  await page.evaluate(() => { document.documentElement.style.fontSize = "200%"; });
  const signOut = page.getByRole("link", { name: "Sign out", exact: true });
  const skip = page.getByRole("link", { name: "Skip to main content" });
  // The default WebKit harness tab preference omits links. Focus the skip link
  // before testing the menu and the next header control.
  if (browserName === "webkit") await skip.focus();
  else await page.keyboard.press("Tab");
  await expect(skip).toBeFocused();
  await page.keyboard.press("Tab");
  const menu = page.getByRole("button", { name: "Menu", exact: true });
  await expect(menu).toBeFocused();
  if (browserName === "webkit") await signOut.focus();
  else await page.keyboard.press("Tab");
  await expect(signOut).toBeFocused();
  const style = await signOut.evaluate((element) => {
    const { outlineColor, outlineWidth } = getComputedStyle(element);
    return { outlineColor, outlineWidth, width: document.documentElement.scrollWidth };
  });
  expect(style).toEqual({ outlineColor: "rgb(255, 255, 255)", outlineWidth: "3px", width: 320 });
  await menu.click();
  const items = page.getByRole("menu", { name: "Menu", exact: true }).getByRole("menuitem");
  await expect(items).not.toHaveCount(0);
  for (const item of await items.all()) {
    const rect = await item.boundingBox();
    expect(rect.width).toBeGreaterThanOrEqual(44);
    expect(rect.height).toBeGreaterThanOrEqual(44);
  }
});

test("a retired port returns to Home and leaves the roster", async ({ page }) => {
  let retired = false;
  await page.route("**/api/v1/configuration/ports/", route => retired
    ? route.fulfill({ json: { configuration: { members: [] }, _links: { item: [] } } })
    : route.fallback());
  await page.route("**/api/v1/status/ports/" + port + "/", route => {
    retired = true;
    return route.fulfill({ status: 404, json: {} });
  });
  await page.goto("/?view=connections&port=" + port);
  await expect(page.getByRole("alert")).toHaveText("That port is unavailable. Showing the site.");
  await expect(page.getByRole("group", { name: "2 m repeater", exact: true })).toHaveCount(0);
  await expect(page).not.toHaveURL(/port=/);
  await expect(page.getByRole("heading", { name: "Home", exact: true })).toBeFocused();
  await expect(page.getByRole("link", { name: "Radio", exact: true })).toHaveCount(0);
});

test("a configured port keeps its scope while its status descriptor recovers", async ({ page }) => {
  const status = "/api/v1/status/ports/" + port + "/";
  const collection = "/api/v1/configuration/ports/";
  const ready = Promise.withResolvers();
  let attempts = 0;
  let rosterRechecked = false;
  const writes = [];
  page.on("request", request => {
    if (!["GET", "HEAD"].includes(request.method())) writes.push(request.method());
  });
  await page.route("**" + collection, route => {
    if (attempts >= 2) rosterRechecked = true;
    return route.fulfill({ json: {
      configuration: { members: [port] },
      _links: { item: [{ href: collection + port + "/" }] },
    } });
  });
  await page.route("**" + status, async route => {
    attempts++;
    if (attempts === 1) return route.fulfill({ status: 503, json: { error: "unavailable" } });
    if (attempts === 2) return route.fulfill({ status: 404, json: { error: "not_found" } });
    await ready.promise;
    return route.fulfill({ json: { _links: {
      "rpt:status-snapshot": { href: "/api/v1/status/snapshot/?port=" + port },
      "rpt:webrtc-sessions": { href: status + "webrtc-sessions/" },
    } } });
  });

  const connect = page.getByRole("region", { name: "Radio connection", exact: true })
    .getByRole("button", { name: "Connect", exact: true });
  const url = new RegExp("view=diagnostics&port=" + port + "$");
  try {
    await page.goto("/?view=diagnostics&port=" + port);
    await expect.poll(() => attempts, { timeout: 10_000 }).toBe(3);
    expect(rosterRechecked).toBe(true);
    await expect(page).toHaveURL(url);
    await expect(connect).toHaveCount(0);
    const snapshot = page.waitForResponse(response => {
      const target = new URL(response.url());
      return target.pathname === "/api/v1/status/snapshot/" &&
        target.searchParams.get("port") === port && response.ok();
    });
    ready.resolve();
    await snapshot;
    await expect(connect).toBeVisible();
    await expect(page).toHaveURL(url);
    expect(writes).toEqual([]);
  } finally {
    ready.resolve();
  }
});

test("right-to-left reflow keeps a long skip link fully visible with enlarged, spaced text", async ({ page }) => {
  const siteName = "محطة " + "ر".repeat(65);
  await page.route("**/api/v1/configuration/site/", (route) => route.fulfill({
    json: { configuration: { name: siteName }, _links: {} },
  }));
  await page.goto("/");
  await expect(page.getByText(siteName)).toBeVisible();
  await page.evaluate(() => { document.documentElement.dir = "rtl"; });
  await page.addStyleTag({ content: `
    html { font-size: 200%; }
    * { line-height: 1.5 !important; letter-spacing: .12em !important; word-spacing: .16em !important; }
    p { margin-block-end: 2em !important; }
  ` });
  const skip = page.locator(".skip-link");
  await skip.evaluate((link) => { link.textContent = "انتقالإلىالمحتوىالرئيسي".repeat(3); });
  const menu = page.getByRole("button", { name: "Menu", exact: true });
  const menuItems = page.getByRole("menu", { name: "Menu", exact: true }).getByRole("menuitem");
  let order;

  for (const viewport of [{ width: 320, height: 640 }, { width: 640, height: 320 }]) {
    await page.setViewportSize(viewport);
    await menu.press("Enter");
    await expect(page.getByRole("menuitem", { name: "Home", exact: true })).toBeVisible();
    const visibleOrder = await menuItems.allTextContents();
    order ??= visibleOrder;
    expect(visibleOrder).toEqual(order);
    await skip.focus();
    await expect(menuItems).toHaveCount(0);
    await expect(skip).toBeInViewport({ ratio: 1 });
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(viewport.width);
  }
  await page.keyboard.press("Enter");
  await expect(page.getByRole("main")).toBeFocused();
});

test.describe("mixed-script controller names", () => {
  test.use({ locale: "ar-SA" });

  test("long operator names remain readable while changing scope in RTL layout", async ({ page }) => {
    const siteName = "محطة وادي النهر الشمالية — RiverValleyEmergencyCommunications";
    const portName = "NorthRidgeInteroperability 2 m — תחנת הממסר בצפון (146.940 MHz)";
    const callsign = "K0RVD";
    const statusHref = "/api/v1/status/ports/" + port + "/";
    await installFixture(page, {
      resources: {
        "/api/v1/configuration/site/": { configuration: { name: siteName }, _links: {} },
        ["/api/v1/configuration/ports/" + port + "/"]: {
          id: port, key: "two-meters", configuration: { name: portName, callsign },
          _links: { "rpt:status": { href: statusHref } },
        },
      },
      statusSnapshot: (selection, snapshot) => {
        if (selection.ports.includes(port)) snapshot.status.ports[port].radio = { physical_ptt: false };
        return snapshot;
      },
    });
    await page.goto("/");
    const html = page.locator("html");
    const header = page.getByRole("banner");
    const site = header.getByText(siteName, { exact: true });
    const menu = header.getByRole("button", { name: "Menu", exact: true });
    await expect(site).toHaveCSS("direction", "rtl");
    await expect(html).toHaveAttribute("lang", "en-US");
    await expect(html).toHaveAttribute("dir", "ltr");
    await expect(page.getByRole("group", { name: portName, exact: true })).toBeVisible();

    // Exercise logical layout while retaining the shipped English catalog.
    await page.evaluate(() => {
      document.documentElement.dir = "rtl";
      document.documentElement.style.fontSize = "200%";
    });
    await page.setViewportSize({ width: 320, height: 640 });
    await openPortOverview(page, portName);
    const overview = page.getByRole("heading", { name: "Overview", exact: true });
    await expect(overview).toBeFocused();
    const radioHeading = page.getByRole("heading", { name: new RegExp("radio$") }).filter({ hasText: portName });
    await expect(radioHeading).toBeVisible();

    for (const viewport of [{ width: 320, height: 640 }, { width: 640, height: 320 }]) {
      await page.setViewportSize(viewport);
      await menu.focus();
      await expect(menu).toBeInViewport({ ratio: 1 });
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(viewport.width);
      for (const name of [site, radioHeading]) {
        expect(await name.evaluate(element => {
          const text = document.createRange();
          text.selectNodeContents(element);
          const rects = [...text.getClientRects()];
          return rects.length > 0 && rects.every(({ left, right }) =>
            left >= 0 && right <= document.documentElement.clientWidth + 1);
        })).toBe(true);
      }
    }
    await expect(html).toHaveAttribute("lang", "en-US");
  });
});

test("forced colors keep the active navigation and focused menu distinguishable", async ({ page }) => {
  await page.emulateMedia({ forcedColors: "active", reducedMotion: "reduce" });
  await page.setViewportSize({ width: 320, height: 600 });
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  test.skip(!(await page.evaluate(() => matchMedia("(forced-colors: active)").matches)),
    "This browser does not emulate forced colors");
  const menu = page.getByRole("button", { name: "Menu", exact: true });
  await menu.focus();
  await expect(menu).toBeInViewport({ ratio: 1 });
  const outline = await menu.evaluate((element) => {
    const { outlineColor, outlineStyle, outlineWidth } = getComputedStyle(element);
    const { backgroundColor } = getComputedStyle(element.closest("header"));
    return { outlineColor, outlineStyle, outlineWidth, backgroundColor };
  });
  expect(outline.outlineStyle).toBe("solid");
  expect(Number.parseFloat(outline.outlineWidth)).toBeGreaterThanOrEqual(2);
  expect(outline.outlineColor).not.toBe(outline.backgroundColor);
  await page.getByRole("button", { name: "Menu", exact: true }).press("Enter");
  await expect(page.getByRole("menuitem", { name: "Home", exact: true })).toHaveCSS("border-block-start-style", "solid");
});
