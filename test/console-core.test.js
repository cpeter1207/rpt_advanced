import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { compileMapping } from "../scripts/compile-mapping.js";
import { createLocalization } from "../src/localization.js";
import { createHalClient } from "../src/hal/client.js";
import { locationFor, readLocation, discoverConsole, discoverPorts, describePort, viewsForScope } from "../src/navigation.js";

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

const uuid = "be09725c-7817-4c84-9521-6a70bd882612";
test("deep links keep exact scope UUIDs and a recoverable view", () => {
  const route = locationFor({ view: "diagnostics", scope: uuid });
  assert.deepEqual(readLocation(route), { view: "diagnostics", scope: uuid });
  assert.deepEqual(readLocation("?view=radio&port=" + uuid), { view: "overview", scope: uuid });
  assert.deepEqual(readLocation("?view=radio&port=invalid"), { view: "overview", scope: "site" });
  assert.deepEqual(viewsForScope(uuid), ["overview", "connections", "configuration", "diagnostics", "preferences", "accounts"]);
  assert.deepEqual(viewsForScope("site"), ["overview", "configuration", "diagnostics", "preferences", "accounts"]);
  assert.deepEqual(readLocation("?view=other&port=524950"), { view: "overview", scope: "site" });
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
  assert.deepEqual(describePort({ body: { id: uuid, configuration: { node_number: 524950 } } }),
    { id: uuid, name: "524950", identity: "524950" });
});
