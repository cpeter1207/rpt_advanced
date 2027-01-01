import { expect, test } from "./runner.js";
import AxeBuilder from "@axe-core/playwright";

import { homeHeading, homeActionName, installFixture, openHomePortActions, openNavigationPage, openPortConfiguration, openPortTask, port } from "./fixture.js";

test.beforeEach(({ page }) => installFixture(page));

test("the console discovers the same-origin default API when its root metadata is absent", async ({ page }) => {
  await page.route(url => url.pathname === "/", async route => {
    const document = await route.fetch();
    const markup = await document.text();
    const body = markup.replace(/<meta name="rpt-api-root" content="[^"]*">/u, "");
    expect(body).not.toBe(markup);
    await route.fulfill({ response: document, body });
  });
  const discovery = page.waitForRequest(request => new URL(request.url()).pathname === "/api/v1/");
  await page.goto("/");
  expect(new URL((await discovery).url()).origin).toBe(new URL(page.url()).origin);
  await expect(homeHeading(page)).toHaveText("River County Radio");
});

test("station header follows window resize when browser viewport and locale details are unavailable", async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "languages", { value: ["qaa"] });
    Object.defineProperty(Intl.Locale.prototype, "getTextInfo", { configurable: true, value: undefined });
    Object.defineProperty(Intl.Locale.prototype, "textInfo", { configurable: true, value: undefined });
    Object.defineProperty(window, "visualViewport", { value: undefined });
  });
  await page.setViewportSize({ width: 750, height: 700 });
  await page.goto("/");
  await expect(homeHeading(page)).toHaveText("River County Radio");
  await expect(page.locator("html")).toHaveAttribute("lang", "en-US");
  await expect(page.locator("html")).toHaveAttribute("dir", "ltr");
  const header = page.getByRole("banner");
  await expect(header).toHaveAttribute("data-sticky", "");
  await page.setViewportSize({ width: 750, height: 110 });
  await expect(header).not.toHaveAttribute("data-sticky", "");

  // Moving focus twice in one frame must not scroll the reader back to Settings.
  const settings = header.getByRole("button", { name: "Controller Settings", exact: true });
  await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
  await expect(settings).not.toBeInViewport();
  await settings.evaluate(async button => {
    button.focus({ preventScroll: true });
    document.getElementById("main-content").focus({ preventScroll: true });
    await new Promise(requestAnimationFrame);
  });
  await expect(page.getByRole("main")).toBeFocused();
  await expect(settings).not.toBeInViewport();
  await settings.evaluate(button => button.focus({ preventScroll: true }));
  await expect(settings).toBeInViewport();
});

test("mobile Home has an idle footer and Connect keeps the site route", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/");
  await expect(homeHeading(page)).toBeVisible();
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

  const name = "2 m repeater";
  const actions = page.getByRole("group", { name, exact: true });
  const cardAction = action => actions.getByRole("menuitem", { name: homeActionName(name, action) });
  await expect(actions.getByRole("button", { name, exact: true })).toHaveAttribute("aria-expanded", "false");
  await expect(actions.getByRole("button", { name: homeActionName(name, "Actions for") })).toHaveAccessibleName(homeActionName(name, "Actions for"));
  await expect(cardAction("Settings for")).toHaveCount(0);
  await openHomePortActions(page);
  await expect(cardAction("Settings for")).toBeVisible();
  await expect(cardAction("Remove")).toBeVisible();
  const statusRequest = page.waitForRequest(request =>
    new URL(request.url()).pathname === "/api/v1/status/ports/" + port + "/");
  await cardAction("Connect to").press("Enter");
  await statusRequest;
  const home = homeHeading(page);
  await expect(home).toBeVisible();
  expect(new URL(page.url()).search).toBe("");

  await expect(header.getByRole("button", { name: "Controller Settings", exact: true })).toBeVisible();
  await expect(header.getByRole("button", { name: /^(Home|Overview|Diagnostics)$/ })).toHaveCount(0);

  await openPortTask(page, name, "Station", "General Settings");
  await expect(page.getByRole("heading", { name: "General Settings", level: 1, exact: true })).toBeFocused();
  expect(new URL(page.url()).searchParams.get("port")).toBe(port);
  await expect(header).toHaveCount(0);
  await openNavigationPage(page, "Home");
  await expect(home).toBeFocused();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
});


test("the Radio pane size slider is at the divider in side-by-side and stacked layouts", async ({ page }) => {
  await page.setViewportSize({ width: 1200, height: 840 });
  await page.goto("/?view=configuration&port=" + port);
  const main = page.getByRole("main");
  const content = main.locator(".workspace-page");
  const radio = main.locator(".workspace-radio");
  const size = main.getByRole("slider", { name: "Radio pane size", exact: true });
  await expect(size).toBeVisible();

  for (const [width, axis, extent] of [[1200, "x", "width"], [600, "y", "height"]]) {
    await page.setViewportSize({ width, height: 840 });
    await size.press("Home");
    await expect(size).toHaveValue("25");

    const contentBox = await content.boundingBox();
    const sliderBox = await size.boundingBox();
    const initialRadio = await radio.boundingBox();
    const center = sliderBox[axis] + sliderBox[extent] / 2;
    expect(contentBox[axis] + contentBox[extent]).toBeLessThanOrEqual(center + 1);
    expect(initialRadio[axis]).toBeGreaterThanOrEqual(center - 1);

    await size.press("End");
    await expect(size).toHaveValue("75");
    await expect.poll(async () => (await radio.boundingBox())[extent]).toBeGreaterThan(initialRadio[extent]);
  }

  await radio.getByRole("button", { name: "Minimize radio", exact: true }).press("Enter");
  await expect(size).toBeHidden();
});

test("a saved Radio link opens General Settings for the selected port and replaces the legacy URL", async ({ page }) => {
  await page.addInitScript(() => {
    // A saved link can be followed from the console's same-document history.
    const savedLink = location.href;
    history.replaceState(null, "", "/");
    history.pushState(null, "", savedLink);
  });
  await page.goto("/?view=radio&port=" + port + "#main-content");
  const overviewHeading = page.getByRole("heading", { name: "General Settings", level: 1 });
  await expect(overviewHeading).toBeFocused();
  await expect(page).toHaveURL(new RegExp("\\?view=configuration&port=" + port + "#main-content$"));
  await expect(page).toHaveTitle("General Settings | 2 m repeater | River County Radio");
  await expect(page.getByRole("banner")).toHaveCount(0);

  await page.goBack();
  await expect(homeHeading(page)).toBeFocused();
  await expect(page).toHaveTitle("Home | River County Radio");
  expect(new URL(page.url()).search).toBe("");
});

test("the browser title falls back to a display label for an unnamed port", async ({ page }) => {
  const href = "/api/v1/configuration/ports/" + port + "/";
  await page.route("**" + href, route => route.fulfill({ json: { id: port, configuration: { name: port }, _links: {} } }));
  await page.goto("/?port=" + port);
  await expect(page).toHaveTitle("General Settings | Unnamed port | River County Radio");
});

test("a saved Radio link without a port opens the site Overview", async ({ page }) => {
  await page.goto("/?view=radio");
  const overview = homeHeading(page);
  await expect(overview).toBeFocused();
  expect(new URL(page.url()).search).toBe("");
});

test("site and port Settings open distinct scopes", async ({ page }) => {
  const href = "/api/v1/configuration/ports/" + port + "/";
  await page.route("**" + href, route => route.fulfill({ json: { id: port, configuration: { name: "2 m repeater" },
    _links: { "rpt:protocols": { href: href + "protocols/" } } } }));
  await page.route("**" + href + "protocols/", route => route.fulfill({ json: { _links: {} } }));
  await page.goto("/?view=connections&port=00000000-0000-4000-8000-ffffffffffff");
  const nav = page.getByRole("navigation", { name: "Menu", exact: true });
  await expect(homeHeading(page)).toBeVisible();
  await expect(page).not.toHaveURL(/port=/);
  await expect(nav.getByRole("button", { name: /^(Station|Radio|Links and Phone Patch|Overview)$/ })).toHaveCount(0);
  await expect(page.getByRole("main").getByRole("button", { name: "Station", exact: true })).toHaveCount(0);

  await openNavigationPage(page, "Controller Settings", "General Settings");
  await expect(page).toHaveTitle("General Settings | River County Radio");
  await openPortConfiguration(page);
  await expect(page).toHaveTitle("General Settings | 2 m repeater | River County Radio");

  await openNavigationPage(page, "Links and Phone Patch", "Accounts");
  await expect(page.getByRole("heading", { name: /Accounts$/, level: 1 })).toBeFocused();
  await openNavigationPage(page, "Home");
  await expect(homeHeading(page)).toBeFocused();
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

test("Controller Settings excludes access controls and System Settings exposes authorized user accounts", async ({ page }) => {
  let allowAccounts = false;
  await page.route("**/api/v1/", route => allowAccounts ? route.fulfill({ json: { _links: {
    "rpt:site": { href: "/api/v1/configuration/site/" },
    "rpt:access-users": { href: "/api/v1/access/users/" },
    "rpt:api-keys": { href: "/api/v1/access/api-keys/" },
  } } }) : route.fallback());
  await page.route(/\/api\/v1\/access\/(users|api-keys)\/$/, route => route.fulfill({ json: { _links: { item: [] } } }));
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/");
  await openNavigationPage(page, "Controller Settings");
  const side = page.getByRole("navigation", { name: "Settings categories", exact: true });
  await expect(page.getByRole("heading", { name: "Application Settings", level: 1 })).toBeFocused();
  await expect(page).toHaveURL(/view=preferences$/);
  await expect(side.getByRole("button", { name: "Application Settings", exact: true })).toBeVisible();
  await expect(side.getByRole("heading", { name: "Security", exact: true })).toHaveCount(0);

  allowAccounts = true;
  await page.goto("/");
  await openNavigationPage(page, "System Settings", "Users and API Keys");
  await expect(page.getByRole("heading", { name: "Users and API Keys", level: 1 })).toBeFocused();
  await expect(page).toHaveURL(/view=accounts$/);
  await expect(side).toHaveCount(0);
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
  expect(spoken).toMatch(/heading.*River County Radio|River County Radio.*heading/i);
});

test("Guidepup reads port General Settings before the front panel and radio controls", async ({ page }) => {
  await page.goto("/?port=" + port);
  await expect(page.getByRole("main").getByRole("heading", { name: "General Settings", level: 1 })).toBeVisible();
  const panel = page.getByRole("main");
  await expect(panel.getByRole("region", { name: "Front panel", exact: true })).toBeVisible();
  await expect(panel.getByRole("region", { name: "Radio connection", exact: true })).toBeVisible();
  const spoken = await page.locator("body").evaluate(async body => {
    const { readStructure } = await import("/test/browser/reader.js");
    return readStructure(body);
  });
  const headingIndex = name => spoken.findIndex(phrase => /\bheading\b/i.test(phrase) && phrase.includes(name));
  const overview = headingIndex("General Settings");
  const frontPanel = headingIndex("Front panel");
  const radio = headingIndex("Radio connection");
  expect(overview).toBeGreaterThanOrEqual(0);
  expect(frontPanel).toBeGreaterThan(overview);
  expect(radio).toBeGreaterThan(frontPanel);
  expect(spoken.join("\n")).not.toMatch(/Controller sections/i);
});

test("port General Settings opens scoped Diagnostics from the radio pane", async ({ page }) => {
  await page.goto("/?port=" + port);
  await expect(page.getByRole("heading", { name: "General Settings" })).toBeVisible();
  const request = page.waitForRequest((entry) => {
    const url = new URL(entry.url());
    return url.pathname.endsWith("/snapshot/") && url.searchParams.get("topics")?.includes("meters");
  });
  await page.getByRole("button", { name: "Show diagnostics" }).click();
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
    if (attempts <= 3) return route.fulfill({ status: 503, json: {} });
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
    await expect.poll(() => attempts).toBe(4);
    await expect(heading).toBeFocused();
  } finally {
    boot.resolve();
  }

  await expect(page.getByRole("heading", { name: "Diagnostics", exact: true })).toBeFocused();
  await expect(page.getByRole("button", { name: "Home", exact: true })).toBeVisible();
  await expect(page).toHaveTitle("Diagnostics | River County Radio");
  await expect(loading).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toHaveCount(0);
  expect(writes).toEqual([]);
});

test("a denied entry offers sign-in and clears the content area", async ({ page }) => {
  await page.route("**/api/v1/", (route) => route.fulfill({ status: 401, json: {} }));
  await page.goto("/");
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Add Port", exact: true })).toHaveCount(0);
});

test("compact authorization recovery focuses the Station bar Sign in button", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 720 });
  await page.route("**/api/v1/", route => route.fulfill({ status: 401, json: {} }));
  await page.goto("/");
  const station = page.getByRole("banner");
  const signIn = station.getByRole("button", { name: "Sign in", exact: true });
  await expect(signIn).toBeFocused();
  await expect(station.getByRole("button", { name: "Home", exact: true })).toHaveCount(0);
  await page.keyboard.press("Shift+Tab");
  await expect(station.getByRole("button", { name: "Help", exact: true })).toBeFocused();
  await page.keyboard.press("Shift+Tab");
  await expect(station.getByRole("button", { name: "Controller Settings", exact: true })).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(station.getByRole("button", { name: "Help", exact: true })).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(signIn).toBeFocused();
});

test("signed-out Settings activation focuses the current heading without adding history", async ({ page }) => {
  await page.route("**/api/v1/", route => route.fulfill({ status: 401, json: {} }));
  await page.goto("/?view=preferences");
  const station = page.getByRole("banner");
  await expect(station.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  const settings = station.getByRole("button", { name: "Controller Settings", exact: true });
  await expect(settings).toHaveAttribute("aria-current", "page");
  const historyLength = await page.evaluate(() => history.length);
  const currentUrl = page.url();
  await settings.press("Enter");
  await expect(page.getByRole("main").getByRole("heading", { name: "Application Settings", exact: true })).toBeFocused();
  await expect(page).toHaveURL(currentUrl);
  expect(await page.evaluate(() => history.length)).toBe(historyLength);
});

test("signed-out Settings activation can move from Accounts to Application Settings", async ({ page }) => {
  await page.route("**/api/v1/", route => route.fulfill({ status: 401, json: {} }));
  await page.goto("/?view=accounts");
  const station = page.getByRole("banner");
  await expect(station.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  const settings = station.getByRole("button", { name: "Controller Settings", exact: true });
  await expect(station.getByRole("button", { name: "System Settings", exact: true })).toHaveCount(0);
  await expect(settings).not.toHaveAttribute("aria-current", "page");
  await settings.press("Enter");
  await expect(page).toHaveURL(/\?view=preferences$/);
  await expect(page.getByRole("main").getByRole("heading", { name: "Application Settings", exact: true })).toBeFocused();
});

test("authorization expiry removes the visible controller identity", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  await page.route("**/api/v1/status/snapshot/?*", route =>
    new URL(page.url()).searchParams.get("view") === "diagnostics"
      ? route.fulfill({ status: 401, json: {} }) : route.fallback());
  await page.evaluate(id => {
    history.pushState(null, "", "/?view=diagnostics&port=" + id);
    window.dispatchEvent(new PopStateEvent("popstate"));
  }, port);
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await page.route("**/oauth2/**", route => route.fulfill({ status: 204 }));
  const signIn = page.waitForRequest(request => new URL(request.url()).pathname === "/oauth2/start");
  await page.getByRole("button", { name: "Sign in", exact: true }).press("Space");
  expect(new URL((await signIn).url()).searchParams.get("rd")).toBe("/?view=diagnostics&port=" + port);
  await expect(page.getByText("River County Radio")).toHaveCount(0);
  await expect(page.getByRole("group", { name: "2 m repeater", exact: true })).toHaveCount(0);
});

test("Sign in stays on the console when its configured endpoint has another origin", async ({ page }) => {
  let signedIn = false;
  await page.route(url => url.pathname === "/", async route => {
    const document = await route.fetch();
    const markup = await document.text();
    const body = markup.replace(
      /<meta name="rpt-sign-in" content="[^"]*">/u,
      '<meta name="rpt-sign-in" content="https://other.example/sign-in">',
    );
    expect(body).not.toBe(markup);
    await route.fulfill({ response: document, body });
  });
  await page.route("**/other.example/**", route => route.abort());
  await page.route("**/api/v1/", route => signedIn ? route.fallback() : route.fulfill({ status: 401, json: {} }));
  await page.goto("/?view=home");
  const signIn = page.getByRole("button", { name: "Sign in", exact: true });
  await expect(signIn).toBeVisible();
  const currentUrl = page.url();
  const reload = page.waitForRequest(request => request.isNavigationRequest() && request.url() === currentUrl);
  signedIn = true;
  await signIn.press("Enter");
  await reload;
  await expect(homeHeading(page)).toHaveText("River County Radio");
  await expect(page).toHaveURL(currentUrl);
});

test("sign out clears the console and follows the configured logout endpoint", async ({ page }) => {
  await page.route("**/oauth2/**", route => route.fulfill({ status: 204 }));
  await page.goto("/?view=diagnostics");
  await expect(page.getByText("River County Radio")).toBeVisible();
  const accountRequest = page.waitForRequest(request => new URL(request.url()).pathname.startsWith("/oauth2/"));
  await page.getByRole("button", { name: "Sign out", exact: true }).press("Enter");
  const target = new URL((await accountRequest).url());
  expect(target.pathname).toBe("/oauth2/sign_out");
  expect(target.searchParams.get("rd")).toBe("/");
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await expect(page.getByText("River County Radio")).toHaveCount(0);
});

test("sign out during a roster refresh prevents late port details from reappearing", async ({ page }) => {
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const finished = Promise.withResolvers();
  await page.goto("/");
  await expect(page.getByRole("group", { name: "2 m repeater", exact: true })).toBeVisible();
  await page.route("**/api/v1/configuration/ports/", async route => {
    started.resolve();
    await release.promise;
    try {
      await route.fallback();
    } finally {
      finished.resolve();
    }
  });
  await page.route("**/oauth2/**", route => route.fulfill({ status: 204 }));
  try {
    const refresh = page.getByRole("button", { name: "Refresh status", exact: true });
    await expect(refresh).toBeEnabled();
    await refresh.press("Enter");
    await started.promise;
    const loggedOut = page.waitForResponse(response => new URL(response.url()).pathname === "/oauth2/sign_out");
    await page.getByRole("button", { name: "Sign out", exact: true }).press("Enter");
    await loggedOut;
    await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
    release.resolve();
    await finished.promise;
    await expect(page.getByText("River County Radio")).toHaveCount(0);
    await expect(page.getByRole("group", { name: "2 m repeater", exact: true })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Add Port", exact: true })).toHaveCount(0);
  } finally {
    release.resolve();
  }
});

test("enlarged text reflows with visible and reachable navigation", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  await page.evaluate(() => { document.documentElement.style.fontSize = "200%"; });
  const skip = page.getByRole("button", { name: "Skip to main content" });
  await page.keyboard.press("Tab");
  await expect(skip).toBeFocused();
  await skip.press("Space");
  await expect(page.getByRole("main")).toBeFocused();
  await skip.focus();
  await expect(skip).toBeFocused();
  await page.keyboard.press("Tab");
  const stationActions = page.getByRole("banner").getByRole("navigation").getByRole("button");
  await expect(stationActions).toHaveText(["Controller Settings", "Help", "Sign out"]);
  await expect(stationActions.first()).toBeFocused();
  const style = await stationActions.first().evaluate((element) => {
    const { outlineColor, outlineWidth } = getComputedStyle(element);
    return { outlineColor, outlineWidth, width: document.documentElement.scrollWidth };
  });
  expect(style).toEqual({ outlineColor: "rgb(255, 255, 255)", outlineWidth: "3px", width: 320 });
  await page.keyboard.press("Tab");
  await expect(stationActions.nth(1)).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(stationActions.last()).toBeFocused();
  for (const item of await stationActions.all()) {
    const rect = await item.boundingBox();
    expect(rect.width).toBeGreaterThanOrEqual(44);
    expect(rect.height).toBeGreaterThanOrEqual(44);
  }
});

test("a port retired from Accounts returns to Home and leaves the roster", async ({ page }) => {
  let retired = false;
  const remove = Promise.withResolvers();
  const portHref = "/api/v1/configuration/ports/" + port + "/";
  const statusHref = "/api/v1/status/ports/" + port + "/";
  await page.route("**" + portHref, route => route.fulfill({ json: {
    id: port, configuration: { name: "2 m repeater" },
    _links: { "rpt:status": { href: statusHref }, "rpt:protocols": { href: portHref + "protocols/" } },
  } }));
  await page.route("**/api/v1/configuration/ports/", route => retired
    ? route.fulfill({ json: { configuration: { members: [] }, _links: { item: [] } } })
    : route.fallback());
  await page.route("**" + statusHref, async route => {
    await remove.promise;
    retired = true;
    return route.fulfill({ status: 404, json: {} });
  });
  try {
    await page.goto("/?view=configuration&task=accounts&port=" + port);
    await expect(page.getByRole("heading", { name: "Links and Phone Patch · Accounts", level: 1 })).toBeVisible();
    remove.resolve();
    await expect(homeHeading(page)).toBeFocused();
    await expect(page.getByRole("alert")).toHaveText("That port is unavailable. Showing the site.");
    await expect(page.getByRole("group", { name: "2 m repeater", exact: true })).toHaveCount(0);
    await expect(page).not.toHaveURL(/port=/);
    await expect(page.getByRole("button", { name: "Radio", exact: true })).toHaveCount(0);
  } finally {
    remove.resolve();
  }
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

test("port status retries after prolonged service unavailability and stops after a permanent rejection", async ({ page }) => {
  const status = "/api/v1/status/ports/" + port + "/";
  const collection = "/api/v1/configuration/ports/";
  let attempts = 0;
  let rosterReads = 0;
  await page.route("**" + collection, route => {
    rosterReads++;
    return route.fallback();
  });
  await page.route("**" + status, route => route.fulfill({
    status: ++attempts <= 3 ? 503 : 403,
    json: { error: attempts <= 3 ? "unavailable" : "forbidden" },
  }));

  await page.clock.install();
  const forbidden = page.waitForResponse(response => new URL(response.url()).pathname === status && response.status() === 403);
  await page.goto("/?view=diagnostics&port=" + port);
  await forbidden;
  await expect(page).toHaveURL(new RegExp("view=diagnostics&port=" + port + "$"));
  await expect(page.getByRole("region", { name: "Radio connection", exact: true })
    .getByRole("button", { name: "Connect", exact: true })).toHaveCount(0);
  await expect.poll(() => rosterReads).toBe(1);
  await page.clock.fastForward(5_000);
  expect(attempts).toBe(4);
});

test("right-to-left reflow keeps a long skip control fully visible with enlarged, spaced text", async ({ page }) => {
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
  const skip = page.locator(".skip-control");
  await skip.evaluate((link) => { link.textContent = "انتقالإلىالمحتوىالرئيسي".repeat(3); });
  const stationActions = page.getByRole("banner").getByRole("navigation").getByRole("button");
  await expect(stationActions).toHaveText(["Controller Settings", "Help", "Sign out"]);

  for (const viewport of [{ width: 320, height: 640 }, { width: 640, height: 320 }]) {
    await page.setViewportSize(viewport);
    await expect(stationActions.nth(0)).toBeVisible();
    await expect(stationActions.nth(1)).toBeVisible();
    await stationActions.nth(0).focus();
    await page.keyboard.press("Tab");
    await expect(stationActions.nth(1)).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(stationActions.last()).toBeFocused();
    await skip.focus();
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
    const settings = header.getByRole("button", { name: "Controller Settings", exact: true });
    await expect(site).toHaveCSS("direction", "rtl");
    await expect(html).toHaveAttribute("lang", "en-US");
    await expect(html).toHaveAttribute("dir", "ltr");
    await expect(page.getByRole("group", { name: portName, exact: true })).toBeVisible();

    // Exercise logical layout while retaining the shipped English catalog.
    await page.evaluate(() => {
      document.documentElement.dir = "rtl";
      document.documentElement.style.fontSize = "200%";
    });
    const textFits = name => name.evaluate(element => {
      const text = document.createRange();
      text.selectNodeContents(element);
      const rects = [...text.getClientRects()];
      return rects.length > 0 && rects.every(({ left, right }) => left >= 0 && right <= window.innerWidth + 1);
    });
    for (const viewport of [{ width: 320, height: 640 }, { width: 640, height: 320 }]) {
      await page.setViewportSize(viewport);
      await settings.focus();
      await expect(settings).toBeInViewport({ ratio: 1 });
      expect(await textFits(site)).toBe(true);

      await openPortConfiguration(page, portName);
      await expect(page.getByRole("heading", { name: "General Settings", exact: true })).toBeFocused();
      await expect(header).toHaveCount(0);
      const back = page.getByRole("button", { name: "Back", exact: true });
      await back.focus();
      await expect(back).toBeInViewport({ ratio: 1 });
      const radioHeading = page.getByRole("heading", { name: /radio$/ }).filter({ hasText: portName });
      await expect(radioHeading).toBeVisible();
      expect(await textFits(radioHeading)).toBe(true);
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(viewport.width);
      await openNavigationPage(page, "Home");
    }
    await expect(html).toHaveAttribute("lang", "en-US");
  });
});

test("forced colors keep the focused station controls distinguishable", async ({ page }) => {
  await page.emulateMedia({ forcedColors: "active", reducedMotion: "reduce" });
  await page.setViewportSize({ width: 320, height: 600 });
  await page.goto("/");
  await expect(page.getByText("River County Radio")).toBeVisible();
  test.skip(!(await page.evaluate(() => matchMedia("(forced-colors: active)").matches)),
    "This browser does not emulate forced colors");
  const menu = page.getByRole("button", { name: "Controller Settings", exact: true });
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
  await menu.press("Enter");
  await expect(page.getByRole("heading", { name: "Application Settings", level: 1 })).toBeFocused();
});
