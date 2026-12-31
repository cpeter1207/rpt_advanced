import { configurationTaskKeys } from "./configuration/navigation.js";
import { publicName } from "./display-names.js";

export const consoleViews = ["overview", "configuration", "diagnostics", "preferences", "accounts", "roles", "user-groups", "voice-messaging", "management", "help"];
const rigPages = new Map([
  ["limits", "rig-settings"], ["power", "rig-settings"], ["rig-timing", "rig-settings"], ["scan-lists", "scanning"],
]);
const resourceId = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;

export function normalizeRoute({ view, scope, task = "metadata", part }) {
  const selected = resourceId.test(scope) ? scope : "site";
  const selectedTask = rigPages.get(task) ?? task;
  if (view === "connections" && selected !== "site") {
    return { view: "configuration", scope: selected, task: "accounts" };
  }
  const requested = consoleViews.includes(view) ? view : "overview";
  if (["preferences", "accounts", "roles", "user-groups", "management", "help"].includes(requested)) {
    return { view: requested, scope: "site" };
  }
  if (requested === "overview" && selected !== "site") return { view: "configuration", scope: selected };
  const route = { view: requested, scope: selected };
  if (route.view === "configuration" && selectedTask !== "radio" && configurationTaskKeys.has(selectedTask)) {
    if (selectedTask !== "metadata") route.task = selectedTask;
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

/** Adopt a settings readback only for an unchanged console discovery and resource identity. */
export function adoptConsoleMetadata(current, entry, fresh) {
  if (!current || current.entry !== entry) return current;
  const sameVersion = previous => previous === fresh || (fresh.etag && previous.etag === fresh.etag);
  if (current.site?.url === fresh.url) return sameVersion(current.site) ? current : { ...current, site: fresh };
  const index = current.ports.findIndex(({ url, body }) => url === fresh.url && body.id === fresh.body?.id);
  if (index === -1 || sameVersion(current.ports[index])) return current;
  const ports = current.ports.slice();
  ports[index] = fresh;
  return { ...current, ports };
}

/** Install a refreshed roster only in the discovery that requested it. */
export function adoptConsolePorts(current, entry, ports) {
  return current?.entry === entry ? { ...current, ports } : current;
}

/** Finish an action without replacing a successor queued in the meantime. */
export function replaceCurrent(current, owner, replacement) {
  return current === owner ? replacement : current;
}

/** Report success or failure only while the navigation read is still active. */
export function observeNavigationRead(read, signal, onValue, onError) {
  return read.then(value => {
    signal.throwIfAborted();
    onValue(value);
  }).catch(error => {
    if (!signal.aborted) onError(error);
  });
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
