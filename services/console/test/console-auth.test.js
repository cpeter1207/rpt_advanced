import assert from "node:assert/strict";
import { test } from "node:test";
import { accountLink, browserCsrfToken } from "../src/browser-auth.js";

const key = "1a".repeat(16);

test("uses the ingress CSRF cookie at write time and accepts the existing configured fallback", () => {
  assert.equal(browserCsrfToken("session=opaque; __Host-rpt-csrf=" + key), key);
  assert.equal(browserCsrfToken("rpt-csrf=" + key, "bootstrap"), "bootstrap");
  assert.equal(browserCsrfToken("__Host-rpt-csrf=invalid"), undefined);
  assert.equal(browserCsrfToken("__Host-rpt-csrf=" + key + "; __Host-rpt-csrf=" + key), undefined);
});

test("account links keep redirects on the console origin and recover the current view", () => {
  const base = "https://console.example/console/?view=radio&port=radio";
  const href = accountLink("/oauth2/start", base, true);
  assert.equal(new URL(href).searchParams.get("rd"), "/console/?view=radio&port=radio");
  assert.equal(accountLink("https://elsewhere.example", base, true), undefined);
  assert.equal(accountLink("https://user@console.example/oauth2/start", base, true), undefined);
  assert.equal(new URL(accountLink("/oauth2/start", "https://console.example//other", true)).searchParams.get("rd"), "/");
  assert.equal(new URL(accountLink("/oauth2/sign_out?rd=/", base)).searchParams.get("rd"), "/");
});

test("missing and malformed account endpoints do not produce navigation targets", () => {
  const base = "https://console.example/?view=diagnostics";
  assert.equal(accountLink(undefined, base), undefined);
  assert.equal(accountLink("https://[", base, true), undefined);
});
