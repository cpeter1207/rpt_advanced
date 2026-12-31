import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { compileMapping } from "../scripts/compile-mapping.js";
import { consoleLocalization, createLocalization, selectLocale } from "../src/localization.js";
import { rigModelLabel } from "../src/configuration/presentation.js";
import { draftPatch } from "../src/configuration/authoring.js";
import { createHalClient } from "../src/hal/client.js";
import { locationFor, readLocation, discoverConsole, discoverPorts, describePort, consoleViews, adoptConsoleMetadata,
  adoptConsolePorts, observeNavigationRead, replaceCurrent } from "../src/navigation.js";

const mappingSource = readFileSync(new URL("../contracts/controller-react-fluent-mapping.tsv", import.meta.url), "utf8");
const schema = JSON.parse(readFileSync(new URL("../contracts/repeater-management.schema.json", import.meta.url), "utf8"));

test("approved keys and labels resolve without localizing wire values", () => {
  const { catalog, entries } = compileMapping(mappingSource, schema);
  const { label, t } = createLocalization({ catalog, entries });
  assert.equal(label({ profile: "site", pointer: "/configuration/name", key: "name" }), "Site display name");
  assert.equal(label({ profile: "memories", pointer: "/configuration/entries/19/frequency", key: "frequency" }), "Memory frequency (MHz)");
  assert.equal(label({ key: "access", value: "locked" }), "Locked");
  assert.equal(t("controller-ui-field-hal-links"), "Resource links");
  assert.equal(label({ key: "extension_unrecognized" }), undefined);
  assert.throws(() => compileMapping(mappingSource, { properties: { missing_label: {} } }), /missing_label/);
});

test("receive signaling labels identify the RF DTMF detector gain", () => {
  const { catalog, entries } = compileMapping(mappingSource, schema);
  const { label } = createLocalization({ catalog, entries });
  assert.equal(label({ profile: "rx-signaling", pointer: "/configuration/dtmf", key: "dtmf" }), "DTMF decoder");
  assert.equal(label({ profile: "rx-signaling", pointer: "/configuration/dtmf/gain_db", key: "gain_db" }),
    "DTMF decoder input gain (dB)");
  assert.equal(label({ profile: "rx-signaling", pointer: "/configuration/ctcss/gain_db", key: "gain_db" }), "Gain (dB)");
});

test("catalog selection keeps the closest installed language and script", () => {
  const installed = new Set(["en-US", "fr", "zh", "zh-Hant"]);
  assert.equal(selectLocale(["zh-hant-TW-u-nu-hanidec", "fr"], installed), "zh-Hant");
  assert.equal(selectLocale(["de", "fr-CA"], installed), "fr");
  assert.equal(selectLocale(["en-US", "fr"], installed), "en-US");
  assert.equal(selectLocale(["de"], installed), "en-US");
});

test("console catalogs combine the preferred language with English UI and protocol labels", () => {
  const sources = {
    "./en-US.ftl": "console-title = Station",
    "./configuration/en-US.ftl": "console-settings = Settings",
    "./fr.ftl": "console-title = Station radio",
    "./configuration/fr.ftl": "console-settings = Réglages",
  };
  const mapping = compileMapping(mappingSource, schema);
  const french = consoleLocalization(sources, ["de", "fr-CA", "en-US"], mapping);
  assert.equal(french.locale, "fr");
  assert.equal(french.t("console-title"), "Station radio");
  assert.equal(french.t("console-settings"), "Réglages");
  assert.equal(french.label({ profile: "site", pointer: "/configuration/name", key: "name" }), "Site display name");
  const english = consoleLocalization(sources, ["de"], mapping);
  assert.equal(english.locale, "en-US");
  assert.equal(english.t("console-settings"), "Settings");
});

test("Fluent uses locale fallback, and formats contextual values as text", () => {
  const { t } = createLocalization({
    locale: "fr",
    entries: [],
    catalog: "console-name = Controller\nconsole-port = Port { $name }\n",
    localized: "console-name = Contrôleur\n",
  });
  assert.equal(t("console-name"), "Contrôleur");
  assert.ok(t("console-port", { name: "<em>station</em>" }).includes("<em>station</em>"));
});

test("rig model labels prefer the selected locale and preserve the configured identifier", () => {
  const catalog = readFileSync(new URL("../src/rig-control/en-US.ftl", import.meta.url), "utf8");
  const { t } = createLocalization({
    locale: "fr", catalog, entries: [],
    localized: "rig-model-tmv71 = Émetteur-récepteur Kenwood TM-V71A / TM-V71E",
  });
  const model = "RIG_MODEL_TMV71";
  assert.equal(rigModelLabel(model, {}, t), "Émetteur-récepteur Kenwood TM-V71A / TM-V71E");
  assert.equal(rigModelLabel("rbi-1", {}, t), "Doug Hall RBI-1");
  assert.equal(rigModelLabel("RIG_MODEL_FUTURE", { RIG_MODEL_FUTURE: "Future rig" }, t), "Future rig");
  assert.deepEqual(draftPatch({}, { model }), [{ op: "add", path: "/model", value: "RIG_MODEL_TMV71" }]);
});

test("localized options and field labels follow their profile and pointer", () => {
  const { label, t } = createLocalization({
    locale: "fr",
    catalog: `field = Mode
memory = Memory mode
memory-fm = FM memory
fm = FM
announcement = Ready
`,
    localized: `memory-fm = Mémoire FM
announcement = Prêt pour { $unavailable }
`,
    entries: [
      ["field", "*", "mode", "", "field"],
      ["override", "memories#/entries/*/mode", "mode", "", "memory"],
      ["option", "memories#/entries/*/mode", "mode", "FM", "memory-fm"],
      ["option", "*", "*", "FM", "fm"],
    ],
  });
  const memory = { profile: "memories", pointer: "/entries/1/mode", key: "mode" };
  assert.equal(label(memory), "Memory mode");
  assert.equal(label({ ...memory, value: "FM" }), "Mémoire FM");
  assert.equal(label({ ...memory, pointer: "/metadata/mode" }), "Mode");
  assert.equal(label({ ...memory, profile: "radio", value: "FM" }), "FM");
  assert.equal(label({ key: "*", value: "FM" }), "FM");
  assert.equal(t("announcement"), "Ready");
  assert.equal(t("missing-key"), "missing-key");
});

test("configuration step messages preserve the schema's one-hertz frequency precision", () => {
  const catalog = readFileSync(new URL("../src/configuration/en-US.ftl", import.meta.url), "utf8");
  const { t } = createLocalization({ catalog, entries: [] });
  const step = schema.$defs.memoryOffset.properties.frequency.multipleOf;
  assert.match(t("config-invalid-step", { step }), /\b0\.000001\b/);
  assert.match(t("config-invalid-step", { step: 100 }), /\b100\b/);
});

test("labels follow locale scope even when a form has no JSON pointer", () => {
  const { label } = createLocalization({
    catalog: "generic = Name\nsite = Site name\nport = Port name\nlabel = Generic label\n",
    entries: [
      ["override", "*", "label", "", "label"],
      ["override", "site#/configuration/name", "name", "", "site"],
      ["override", "port", "name", "", "port"],
      ["field", "*", "name", "", "generic"],
    ],
  });
  assert.equal(label({ profile: "site", key: "label" }), "Generic label");
  assert.equal(label({ profile: "site", key: "name" }), "Name");
  assert.equal(label({ profile: "port", key: "name" }), "Port name");
  assert.equal(label({ profile: "site", pointer: "/configuration/name", key: "name" }), "Site name");
});

const uuid = "be09725c-7817-4c84-9521-6a70bd882612";
test("deep links keep exact scope UUIDs and a recoverable view", () => {
  const route = locationFor({ view: "diagnostics", scope: uuid });
  assert.deepEqual(readLocation(route), { view: "diagnostics", scope: uuid });
  for (const query of ["?view=radio&port=", "?view=overview&port=", "?port="]) {
    assert.deepEqual(readLocation(query + uuid), { view: "configuration", scope: uuid });
  }
  assert.deepEqual(readLocation("?view=radio&port=invalid"), { view: "overview", scope: "site" });
  assert.deepEqual(consoleViews, ["overview", "configuration", "diagnostics", "preferences", "accounts", "roles", "user-groups", "voice-messaging", "management", "help"]);
  assert.deepEqual(readLocation("?view=management&port=" + uuid), { view: "management", scope: "site" });
  const voiceInbox = { view: "voice-messaging", scope: "site" };
  assert.equal(locationFor(voiceInbox), "?view=voice-messaging");
  assert.deepEqual(readLocation(locationFor(voiceInbox)), voiceInbox);
  const linkAccounts = { view: "configuration", scope: uuid, task: "accounts" };
  assert.deepEqual(readLocation("?view=connections&port=" + uuid), linkAccounts);
  assert.equal(locationFor({ view: "connections", scope: uuid }), "?view=configuration&task=accounts&port=" + uuid);
  assert.deepEqual(readLocation("?view=other&port=123456"), { view: "overview", scope: "site" });
  assert.deepEqual(readLocation("?view=radio"), { view: "overview", scope: "site" });
  assert.deepEqual(readLocation("?view=connections&port=invalid"), { view: "overview", scope: "site" });
  assert.equal(locationFor({ view: "connections", scope: "site" }), "?");
  assert.deepEqual(readLocation(locationFor({ view: "configuration", scope: "site" })), { view: "configuration", scope: "site" });
});

test("configuration links round-trip their settings page and credential section", () => {
  const route = { view: "configuration", scope: uuid, task: "command", part: "credentials" };
  assert.equal(locationFor(route), "?view=configuration&task=command&part=credentials&port=" + uuid);
  assert.deepEqual(readLocation(locationFor(route)), route);
  assert.deepEqual(readLocation("?view=configuration&task=extra&part=credentials"), { view: "configuration", scope: "site" });
  assert.deepEqual(readLocation("?view=configuration&task=rx-audio&part=extra"),
    { view: "configuration", scope: "site", task: "rx-audio" });
  assert.deepEqual(readLocation("?view=diagnostics&task=rx-audio"),
    { view: "diagnostics", scope: "site" });
  assert.deepEqual(readLocation("?view=configuration&task=radio&port=" + uuid),
    { view: "configuration", scope: uuid });
});

test("console discovery follows HAL rather than synthesizing URLs", async () => {
  const resources = new Map([
    ["/api/v1/", { _links: { "rpt:site": { href: "site" }, "rpt:ports": { href: "ports" }, "rpt:status": { href: "observe" } } }],
    ["site", { configuration: { name: "Test site" } }],
    ["ports", { _links: { item: [{ href: "radio-seven" }] } }],
    ["radio-seven", { id: uuid, key: "studio", configuration: { name: "2 m repeater" }, _links: { "rpt:status": { href: "observe-seven" } } }],
    ["observe", { _links: { "rpt:status-snapshot": { href: "cut" } } }],
  ]);
  const api = {
    get: async (target) => ({ url: target, body: resources.get(target) }),
    follow: async (resource, rel) => resource.body._links?.[rel]
      ? api.get(resource.body._links[rel].href)
      : undefined,
    links: (resource, rel) => (resource.body._links?.[rel] ?? []).map((link) => link.href),
  };
  const result = await discoverConsole(api, "/api/v1/");
  assert.equal(result.site.body.configuration.name, "Test site");
  assert.deepEqual(result.ports.map((port) => port.body.id), [uuid]);
  assert.equal(result.status.url, "observe");
  assert.deepEqual(describePort(result.ports[0]), { id: uuid, name: "2 m repeater", identity: "studio" });
});

test("port discovery retires missing members and reports denied members", async () => {
  const origin = "https://console.test";
  const entry = { url: origin + "/api/v1/", body: { _links: { "rpt:ports": { href: "ports/" } } } };
  let unavailable = 404;
  const api = createHalClient({ origin, fetcher: async (url) => {
    switch (new URL(url).pathname) {
      case "/api/v1/ports/":
        return Response.json({ _links: { item: [{ href: "available/" }, { href: "other/" }] } });
      case "/api/v1/ports/available/":
        return Response.json({ id: uuid, configuration: { name: "Test radio" } });
      case "/api/v1/ports/other/":
        return Response.json({ error: unavailable === 404 ? "missing" : "forbidden" }, { status: unavailable });
      default:
        assert.fail("Unexpected port discovery URI " + url);
    }
  } });
  const roster = await discoverPorts(api, entry);
  assert.deepEqual(roster.map(port => port.body.id), [uuid]);
  unavailable = 403;
  await assert.rejects(discoverPorts(api, entry), { status: 403, code: "forbidden" });
});

test("port display names use public metadata while retaining the internal resource UUID", () => {
  const body = { id: uuid, key: uuid, configuration: { name: "Port " + uuid, callsign: "K1ABC" } };
  assert.deepEqual(describePort({ body }), { id: uuid, name: "K1ABC", identity: "K1ABC" });
  assert.deepEqual(describePort({ body: { id: uuid } }), { id: uuid, name: undefined, identity: undefined });
  assert.deepEqual(describePort({ body: { id: uuid, configuration: { node_number: 123456 } } }),
    { id: uuid, name: "123456", identity: "123456" });
});

test("settings readback adopts only the active console's matching resource and revision", () => {
  const entry = { url: "/api/v1/" };
  const site = { url: "/api/v1/configuration/site/", etag: '"site-1"', body: { configuration: { name: "Station" } } };
  const first = { url: "/api/v1/configuration/ports/first/", etag: '"port-1"', body: { id: uuid } };
  const second = { url: "/api/v1/configuration/ports/second/", body: { id: "d6d9ffcc-3073-4bb6-a48c-15ef472b48f2" } };
  const current = { entry, site, ports: [first, second], status: { url: "/api/v1/status/" } };
  const freshSite = { ...site, etag: '"site-2"', body: { configuration: { name: "New station" } } };
  assert.equal(adoptConsoleMetadata(undefined, entry, freshSite), undefined);
  assert.equal(adoptConsoleMetadata(current, { ...entry }, freshSite), current);
  assert.equal(adoptConsoleMetadata(current, entry, { ...site }), current);
  const siteUpdate = adoptConsoleMetadata(current, entry, freshSite);
  assert.equal(siteUpdate.site, freshSite);
  assert.equal(siteUpdate.ports, current.ports);
  assert.equal(siteUpdate.status, current.status);

  const fresh = { ...first, etag: '"port-2"', body: { ...first.body, configuration: { name: "New radio" } } };
  assert.equal(adoptConsoleMetadata(current, entry, first), current);
  assert.equal(adoptConsoleMetadata(current, entry, { ...fresh, body: second.body }), current);
  assert.equal(adoptConsoleMetadata(current, entry, { ...fresh, url: "/other/" }), current);
  assert.equal(adoptConsoleMetadata(current, entry, { ...fresh, etag: first.etag }), current);
  const updated = adoptConsoleMetadata(current, entry, fresh);
  assert.deepEqual(updated.ports, [fresh, second]);
  assert.equal(updated.site, site);
  assert.equal(updated.ports[0], fresh);
  assert.equal(updated.ports[1], second);
  assert.deepEqual(current.ports, [first, second]);
});

test("retired navigation reads cannot publish either a result or an error", async () => {
  const owner = new AbortController();
  const first = Promise.withResolvers();
  const second = Promise.withResolvers();
  const received = [];
  const accepted = result => received.push(result);
  const rejected = error => received.push(error.message);
  const reading = [first, second].map(({ promise }) => observeNavigationRead(promise, owner.signal, accepted, rejected));
  owner.abort();
  first.resolve("retired result");
  second.reject(new Error("retired error"));
  await Promise.all(reading);
  assert.deepEqual(received, []);

  const current = new AbortController();
  await observeNavigationRead(Promise.resolve("new resource"), current.signal, accepted, rejected);
  await observeNavigationRead(Promise.reject(new Error("read unavailable")), current.signal, accepted, rejected);
  assert.deepEqual(received, ["new resource", "read unavailable"]);
});

test("a roster read and pending action only replace the state they originally owned", () => {
  const entry = { url: "/api/v1/" };
  const replacementEntry = { ...entry };
  const port = { body: { id: uuid } };
  const current = { entry: replacementEntry, ports: [port] };
  assert.equal(adoptConsolePorts(current, entry, []), current);
  assert.equal(adoptConsolePorts(null, entry, []), null);
  assert.deepEqual(adoptConsolePorts(current, replacementEntry, []), { entry: replacementEntry, ports: [] });

  const first = { id: uuid, requested: true };
  const retried = { ...first };
  const connected = { id: uuid, descriptor: { url: "/api/v1/status/" } };
  assert.equal(replaceCurrent(retried, first, null), retried);
  assert.equal(replaceCurrent(retried, first, connected), retried);
  assert.equal(replaceCurrent(retried, retried, connected), connected);
  assert.equal(replaceCurrent(retried, retried, null), null);
});
