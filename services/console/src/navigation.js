import { configurationTaskKeys } from "./configuration/navigation.js";
import { publicName } from "./display-names.js";

const VIEWS = ["overview", "connections", "configuration", "diagnostics", "preferences", "accounts"];
const SITE_VIEWS = VIEWS.filter(view => view !== "connections");
const resourceId = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;

export function viewsForScope(scope) {
  return scope === "site" ? SITE_VIEWS : VIEWS;
}

export function normalizeRoute({ view, scope, task = "metadata", part }) {
  const selected = resourceId.test(scope) ? scope : "site";
  const route = { view: viewsForScope(selected).includes(view) ? view : "overview", scope: selected };
  if (route.view === "configuration" && task !== "radio" && configurationTaskKeys.has(task)) {
    if (task !== "metadata") route.task = task;
    if (part === "credentials") route.part = part;
  }
  return route;
}

export function readLocation(search) {
  const params = new URLSearchParams(search);
  const view = params.get("view");
  const scope = params.get("port");
  return normalizeRoute({ view: view === "radio" ? "overview" : view, scope,
    task: params.get("task") ?? "metadata", part: params.get("part") });
}

export function locationFor(route) {
  const { view, scope, task, part } = normalizeRoute(route);
  const params = new URLSearchParams();
  if (view !== "overview") params.set("view", view);
  if (task) params.set("task", task);
  if (part) params.set("part", part);
  if (scope !== "site") params.set("port", scope);
  return "?" + params.toString();
}

export function describePort({ body }) {
  const config = body.configuration ?? {};
  return {
    id: body.id,
    name: publicName(config.name, config.callsign, config.node_number, body.key),
    identity: publicName(config.callsign, config.node_number, body.key),
  };
}

/** Load port identities and links from the discovered controller entry point. */
export async function discoverConsole(api, href, signal) {
  const entry = await api.get(href, { signal });
  const [site, ports, status] = await Promise.all([
    api.follow(entry, "rpt:site", { signal }),
    discoverPorts(api, entry, signal),
    api.follow(entry, "rpt:status", { signal }),
  ]);
  return { entry, site, ports, status };
}

/** Resolve the advertised port collection and its still-visible members. */
export async function discoverPorts(api, entry, signal) {
  const collection = await api.follow(entry, "rpt:ports", { signal });
  return collection
    ? (await Promise.all(api.links(collection, "item").map(async (target) => {
      try {
        return await api.get(target, { signal });
      } catch (error) {
        if (error.status === 404) return undefined;
        throw error;
      }
    }))).filter((port) => resourceId.test(port?.body?.id))
    : [];
}
