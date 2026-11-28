import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { createHalClient } from "./hal/client.js";
import { useStatus, Overview, Diagnostics } from "./status/index.jsx";
import { StatusWarnings } from "./status/display.jsx";
import { FrontPanel } from "./front-panel/index.jsx";
import { RadioConnection } from "./webrtc/index.jsx";
import { createLocalization } from "./localization.js";
import { browserIceServers } from "./ice-config.js";
import { accountLink, browserCsrfToken } from "./browser-auth.js";
import { isUuid, publicName } from "./display-names.js";
import { describePort, discoverConsole, discoverPorts, locationFor, normalizeRoute, readLocation, viewsForScope } from "./navigation.js";
import mapping from "./generated/mapping.js";
import "./styles.css";

const Configuration = lazy(() => import("./configuration/index.jsx").then(({ Configuration }) => ({ default: Configuration })));
const Connections = lazy(() => import("./configuration/index.jsx").then(({ Connections }) => ({ default: Connections })));
const RadioDtmf = lazy(() => import("./radio-dtmf.jsx").then(({ RadioDtmf }) => ({ default: RadioDtmf })));

const catalogs = import.meta.glob(["./*.ftl", "./*/*.ftl"], { eager: true, query: "?raw", import: "default" });
const byLocale = new Map();
for (const [path, source] of Object.entries(catalogs)) {
  const tag = path.split("/").at(-1).slice(0, -4);
  byLocale.set(tag, [...(byLocale.get(tag) ?? []), source]);
}
const locale = navigator.languages.flatMap((tag) => [tag, tag.split("-")[0]])
  .find((tag) => byLocale.has(tag)) ?? "en-US";
const statusLocale = Intl.NumberFormat.supportedLocalesOf(navigator.languages)[0] ?? locale;
const { t, label } = createLocalization({
  locale,
  catalog: [mapping.catalog, ...byLocale.get("en-US")].join("\n"),
  localized: locale === "en-US" ? undefined : byLocale.get(locale)?.join("\n"),
  entries: mapping.entries,
});
const language = new Intl.Locale(locale);
document.documentElement.lang = locale;
document.documentElement.dir = (language.getTextInfo?.() ?? language.textInfo)?.direction ?? "ltr";

function meta(name) {
  return document.querySelector('meta[name="' + name + '"]')?.content || undefined;
}

function Console() {
  const [route, setRoute] = useState(() => readLocation(location.search));
  const [resources, setResources] = useState(null);
  const [discovery, setDiscovery] = useState("loading");
  const [signedOut, setSignedOut] = useState(null);
  const [portUnavailable, setPortUnavailable] = useState(false);
  const [retry, setRetry] = useState(0);
  const [media, setMedia] = useState(null);
  const [portStatus, setPortStatus] = useState(null);
  const [focusRevision, setFocusRevision] = useState(0);
  const heading = useRef(null);
  const signInLink = useRef(null);

  const endSession = useCallback((reason) => {
    setSignedOut(reason);
    setResources(null);
    setPortStatus(null);
    setMedia(null);
  }, []);
  const onUnauthorized = useCallback(() => endSession("unauthorized"), [endSession]);
  const api = useMemo(() => createHalClient({
    onUnauthorized,
    csrfToken: () => browserCsrfToken(document.cookie, meta("rpt-csrf-token")),
  }), [onUnauthorized]);

  const getIceServers = useMemo(() => browserIceServers(api, meta("rpt-browser-ice-config")), [api]);

  useEffect(() => {
    if (signedOut) return undefined;
    const controller = new AbortController();
    discoverConsole(api, meta("rpt-api-root") ?? "/api/v1/", controller.signal).then((value) => {
      if (!controller.signal.aborted) {
        setResources(value);
        setDiscovery("ready");
      }
    }).catch(() => {
      if (!controller.signal.aborted) setDiscovery("failed");
    });
    return () => controller.abort();
  }, [api, retry, signedOut]);

  useEffect(() => {
    const syncLocation = (popstate = false) => {
      const query = new URLSearchParams(location.search);
      const legacyRadio = query.get("view") === "radio";
      if (!popstate && !legacyRadio) return;
      const next = readLocation(query);
      if (legacyRadio) history.replaceState(history.state, "", locationFor(next) + location.hash);
      setRoute(next);
      setPortUnavailable(false);
      setFocusRevision((revision) => revision + 1);
    };
    const pop = () => syncLocation(true);
    syncLocation();
    window.addEventListener("popstate", pop);
    return () => window.removeEventListener("popstate", pop);
  }, []);

  const move = useCallback((target, replace = false) => {
    const next = normalizeRoute(target);
    if (replace) history.replaceState(null, "", locationFor(next));
    else history.pushState(null, "", locationFor(next));
    setRoute(next);
    if (!replace) setPortUnavailable(false);
    setFocusRevision((revision) => revision + 1);
  }, []);

  const forgetPort = useCallback((id) => {
    setResources((current) => current && {
      ...current,
      ports: current.ports.filter(({ body }) => body.id !== id),
    });
    setPortStatus((current) => current?.scope === id ? null : current);
  }, []);

  const retirePort = useCallback((id, view) => {
    forgetPort(id);
    setPortUnavailable(true);
    move({ view, scope: "site" }, true);
  }, [forgetPort, move]);

  const entry = resources?.entry;
  const isConfiguredPort = useCallback(async (id, signal) => {
    const roster = await api.follow(entry, "rpt:ports", { signal }).catch(() => undefined);
    const members = roster?.body?.configuration?.members;
    return Array.isArray(members) && members.every(isUuid) ? members.includes(id) : undefined;
  }, [api, entry]);
  const updateMetadata = useCallback((fresh) => {
    setResources((current) => {
      if (!current || current.entry !== entry) return current;
      const sameVersion = previous => previous === fresh || (fresh.etag && previous.etag === fresh.etag);
      if (current.site?.url === fresh.url) return sameVersion(current.site) ? current : { ...current, site: fresh };
      const index = current.ports.findIndex(({ url, body }) => url === fresh.url && body.id === fresh.body?.id);
      if (index === -1 || sameVersion(current.ports[index])) return current;
      const ports = current.ports.slice();
      ports[index] = fresh;
      return { ...current, ports };
    });
  }, [entry]);
  const updatePorts = useCallback((roster) => {
    const ports = roster.filter(({ body }) => isUuid(body?.id));
    setResources((current) => current?.entry === entry ? { ...current, ports } : current);
  }, [entry]);
  const refreshPorts = useCallback(async (signal) => {
    const ports = await discoverPorts(api, entry, signal);
    signal.throwIfAborted();
    updatePorts(ports);
    return ports.map(({ body }) => body.id);
  }, [api, entry, updatePorts]);

  const { scope } = route;
  const reportMedia = useCallback((value) => setMedia(value && { scope, value }), [scope]);
  const port = resources?.ports.find(({ body }) => body.id === scope);
  const visibleScope = port ? scope : "site";
  const { view } = normalizeRoute({ view: route.view, scope: visibleScope });
  const summaryPorts = useMemo(() => resources?.ports.map(({ body }) => body.id).sort(), [resources]);
  useEffect(() => {
    if (resources && scope !== "site" && !port) {
      setPortUnavailable(true);
      move({ view, scope: "site" }, true);
    }
  }, [resources, scope, port, view, move]);

  const siteName = publicName(resources?.site?.body.configuration?.name);
  useEffect(() => {
    document.title = [t("console-" + view), siteName].filter(Boolean).join(" | ");
  }, [t, view, siteName]);

  useEffect(() => {
    if (focusRevision > 0) heading.current?.focus();
  }, [focusRevision]);

  useEffect(() => {
    // The expired view may have contained the focused control.
    if (signedOut && document.activeElement === document.body) signInLink.current?.focus();
  }, [signedOut]);

  const hasPort = Boolean(port);
  const [portStatusHref] = api.links(port, "rpt:status");
  useEffect(() => {
    if (!hasPort || signedOut) return undefined;
    const controller = new AbortController();
    const { signal } = controller;
    let retry;
    async function readStatus() {
      try {
        const value = portStatusHref ? await api.get(portStatusHref, { signal }) : undefined;
        if (!signal.aborted) setPortStatus({ scope, value });
      } catch (error) {
        if (signal.aborted) return;
        if (error.status === 404) {
          const configured = await isConfiguredPort(scope, signal);
          if (signal.aborted) return;
          if (configured === false) {
            retirePort(scope, view);
            return;
          }
        } else if (error.status && error.status < 500) return;
        retry = setTimeout(readStatus, 1_500);
      }
    }
    readStatus();
    return () => {
      controller.abort();
      clearTimeout(retry);
    };
  }, [api, hasPort, isConfiguredPort, portStatusHref, scope, signedOut, view, retirePort]);

  const scopedStatus = portStatus?.scope === scope ? portStatus : null;
  const current = port ? scopedStatus && (scopedStatus.value ?? resources?.status) : resources?.status;
  const allPortsHref = scope === "site" && view === "overview"
    ? api.links(current, "rpt:status-all-ports")[0] : undefined;
  const activity = useStatus({
    snapshotHref: allPortsHref ?? (current && api.links(current, "rpt:status-snapshot")[0]),
    streamHref: !allPortsHref && current ? api.links(current, "rpt:status-stream")[0] : undefined,
    allPorts: Boolean(allPortsHref),
    portId: port?.body.id,
    portIds: scope === "site" && view === "overview" ? summaryPorts : undefined,
    view: signedOut ? null : view,
    onUnauthorized, onPortRemoved: forgetPort, isConfiguredPort, refreshPorts,
  });
  useEffect(() => {
    if (activity.phase === "removed" && port) retirePort(scope, view);
  }, [activity.phase, port, scope, view, retirePort]);

  const portDocument = scopedStatus?.value;
  const sessionsHref = portDocument && api.links(portDocument, "rpt:webrtc-sessions")[0];
  const statusProps = { status: activity, t, label, locale: statusLocale, portId: port?.body.id };
  const props = { api, entry: resources?.entry, scope, t, label };
  const signIn = accountLink(meta("rpt-sign-in"), location.href, true) ?? location.href;
  const signOut = resources && accountLink(meta("rpt-sign-out"), location.href);

  return <>
    <a className="skip-link" href="#main-content">{t("console-skip")}</a>
    <header className="console-header">
      <div className="console-frame console-heading">
        {siteName && <p className="site-name"><bdi>{siteName}</bdi></p>}
        <div className="scope-select">
          <label htmlFor="console-scope">{t("console-scope")}</label>
          <select id="console-scope" value={port ? scope : "site"} disabled={!resources || signedOut}
            onChange={(event) => move({ view, scope: event.target.value })}>
            <option value="site">{t("console-site")}</option>
            {resources?.ports.map(describePort).map(({ id, name, identity }) => {
              const title = name ?? identity ?? t("console-unnamed-port");
              return <option key={id} value={id}>{identity && identity !== title
                ? t("console-port-option", { name: title, identity }) : title}</option>;
            })}
          </select>
        </div>
        {(signedOut || signOut) && <div className="account-controls">
          {signedOut ? <a ref={signInLink} href={signIn}>{t("console-sign-in")}</a> :
            <a href={signOut} onClick={(event) => {
              if (event.button || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
              // Revoking the console state replaces the link with Sign in.
              event.preventDefault();
              endSession("signed-out");
              location.assign(signOut);
            }}>{t("console-sign-out")}</a>}
        </div>}
      </div>
      <nav className="console-frame section-nav">
        {viewsForScope(visibleScope).map((section) => <a key={section} href={locationFor({ view: section, scope: visibleScope })}
          aria-current={view === section ? "page" : undefined}
          onClick={(event) => {
            if (event.button || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
            event.preventDefault();
            if (section !== view) move({ view: section, scope: visibleScope });
          }}>{t("console-" + section)}</a>)}
      </nav>
    </header>
    <main className="console-frame console-main" id="main-content" tabIndex={-1}>
      <h1 tabIndex={-1} ref={heading}>{t("console-" + view)}</h1>
      {signedOut ? <p role={signedOut === "unauthorized" && discovery === "ready" ? "alert" : undefined}>
        {t("console-signed-out")}
      </p> : portUnavailable ? <p role="alert">{t("console-port-removed")}</p>
        : discovery === "loading" && <p>{t("console-loading")}</p>}
      {!signedOut && discovery === "failed" && <div>
        <p role="alert">{t("console-load-failed")}</p>
        <button type="button" onClick={() => {
          heading.current?.focus();
          setDiscovery("loading");
          setRetry((value) => value + 1);
        }}>{t("console-retry")}</button>
      </div>}
      {!signedOut && resources && <div className="view-content">
        <StatusWarnings status={activity} t={t} />
        <div className="view-content">
          {view === "overview" && <Overview {...statusProps} portResources={resources.ports} />}
          {view === "connections" && <>
            <Diagnostics {...statusProps} api={api} portResource={port} mode="connections" />
            <Suspense fallback={<p>{t("console-loading")}</p>}>
              <Connections key={scope} {...props} />
            </Suspense>
          </>}
          {view === "configuration" && <Suspense fallback={<p>{t("console-loading")}</p>}>
            <Configuration key={scope} {...props} activity={port ? activity : null} statusLocale={statusLocale}
              onMetadataReadback={updateMetadata} onPortsReadback={updatePorts} />
          </Suspense>}
          {view === "diagnostics" && <Diagnostics {...statusProps} api={api} portResource={port}
            media={media?.scope === scope ? media.value : null} />}
        </div>
      </div>}
    </main>
    {!signedOut && port && <footer className="console-frame console-footer">
      <div className="console-panel" key={scope}>
        <FrontPanel status={activity} portId={port.body.id} locale={statusLocale} t={t} />
        <RadioConnection {...props} sessionsHref={sessionsHref} getIceServers={getIceServers} onMedia={reportMedia}
          onUnauthorized={onUnauthorized} />
        <Suspense fallback={null}>
          <RadioDtmf {...props} portId={port.body.id} status={portDocument} />
        </Suspense>
      </div>
    </footer>}
  </>;
}

createRoot(document.getElementById("root")).render(<Console />);
