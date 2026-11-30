import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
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
import { describePort, discoverConsole, discoverPorts, locationFor, normalizeRoute, readLocation } from "./navigation.js";
import { configurationMenu } from "./configuration/navigation.js";
import { SectionNavigation } from "./section-navigation.jsx";
import mapping from "./generated/mapping.js";
import "./styles.css";

const Configuration = lazy(() => import("./configuration/index.jsx").then(({ Configuration }) => ({ default: Configuration })));
const Connections = lazy(() => import("./configuration/index.jsx").then(({ Connections }) => ({ default: Connections })));
const Accounts = lazy(() => import("./account/index.jsx").then(({ Accounts }) => ({ default: Accounts })));
const PortHomeAction = lazy(() => import("./configuration/index.jsx").then(({ PortHomeAction }) => ({ default: PortHomeAction })));
const RemoteRig = lazy(() => import("./remote-rig.jsx").then(({ RemoteRig }) => ({ default: RemoteRig })));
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
  const [connectedPort, setConnectedPort] = useState(null);
  const [homeRadioFailure, setHomeRadioFailure] = useState(null);
  const [settingsParts, setSettingsParts] = useState({});
  const [minimized, setMinimized] = useState(false);
  const [diagnosticsOpen, setDiagnosticsOpen] = useState(false);
  const [radioSize, setRadioSize] = useState(50);
  const [diagnosticsSize, setDiagnosticsSize] = useState(45);
  const [portAction, setPortAction] = useState(null);
  const [preferencesHost, setPreferencesHost] = useState(null);
  const heading = useRef(null);
  const radioPane = useRef(null);
  const radioConnection = useRef(null);
  const signInLink = useRef(null);

  const endSession = useCallback((reason) => {
    setSignedOut(reason);
    setConnectedPort(null);
    setPortAction(null);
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
      if (next.view === "overview" && next.scope === "site") setMinimized(true);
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
    if (next.view === "overview" && next.scope === "site") setMinimized(true);
    if (replace) history.replaceState(null, "", locationFor(next));
    else history.pushState(null, "", locationFor(next));
    setRoute(next);
    if (!replace) setPortUnavailable(false);
    setFocusRevision((revision) => revision + 1);
  }, []);

  const choosePage = (target, current) => {
    if (current) {
      heading.current?.focus();
    } else move(target);
  };
  const onSettingsParts = useCallback((owner, key, available) => {
    setSettingsParts(current => {
      const previous = current[owner]?.[key];
      if (previous?.length === available.length && previous.every((item, index) =>
        item.key === available[index].key && item.title === available[index].title)) return current;
      return { ...current, [owner]: { ...current[owner], [key]: available } };
    });
  }, []);

  const forgetPort = useCallback((id) => {
    setConnectedPort(current => current?.id === id ? null : current);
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
    setConnectedPort(current => current && ports.some(({ body }) => body.id === current.id) ? current : null);
    setResources((current) => current?.entry === entry ? { ...current, ports } : current);
  }, [entry]);
  const refreshPorts = useCallback(async (signal) => {
    const ports = await discoverPorts(api, entry, signal);
    signal.throwIfAborted();
    updatePorts(ports);
    return ports.map(({ body }) => body.id);
  }, [api, entry, updatePorts]);

  const { scope } = route;
  const port = resources?.ports.find(({ body }) => body.id === scope);
  const visibleScope = port ? scope : "site";
  const { view } = normalizeRoute({ ...route, scope: visibleScope });
  const sections = configurationMenu(api, entry, port ?? resources?.site, visibleScope, t, label);
  const requestedTask = route.task ?? "metadata";
  const configSection = sections.find(section => section.choices.some(item => item.key === requestedTask)) ?? sections[0];
  const configTask = configSection?.choices.find(item => item.key === requestedTask) ?? configSection?.choices[0];
  const parts = settingsParts[visibleScope] ?? {};
  const resolvedTask = configTask?.key;
  const knownParts = parts[resolvedTask];
  const directTask = configTask && !configTask.member && resolvedTask !== "accounts";
  const activePart = directTask && resolvedTask === requestedTask
    && (!knownParts || knownParts.some(item => item.key === route.part)) ? route.part : undefined;
  useEffect(() => {
    if (view !== "configuration" || scope !== visibleScope || !resolvedTask) return;
    if (resolvedTask !== requestedTask || route.part !== activePart) {
      const corrected = normalizeRoute({ view, scope, task: resolvedTask, part: activePart });
      history.replaceState(history.state, "", locationFor(corrected) + location.hash);
      setRoute(corrected);
    }
  }, [view, scope, visibleScope, requestedTask, resolvedTask, route.part, activePart]);
  const summaryPorts = useMemo(() => resources?.ports.map(({ body }) => body.id).sort(), [resources]);
  useEffect(() => {
    if (resources && scope !== "site" && !port) {
      setPortUnavailable(true);
      move({ view, scope: "site" }, true);
    }
  }, [resources, scope, port, view, move]);

  const siteName = publicName(resources?.site?.body.configuration?.name);
  const configTitle = configTask?.key === "metadata" ? null : configTask?.title;
  const pageTitle = view === "configuration" && configTask
    ? [configSection.title, configTitle, activePart && t("config-task-credentials")].filter(Boolean).join(" · ")
    : t(view === "overview" && !port ? "console-home" : "console-" + view);
  useEffect(() => {
    document.title = [pageTitle, siteName].filter(Boolean).join(" | ");
  }, [pageTitle, siteName]);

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
  let statusView = view;
  if (port && ["preferences", "accounts"].includes(view)) statusView = "overview";
  if (diagnosticsOpen && port && (!connectedPort || connectedPort.id === scope)) statusView = "diagnostics";
  const activity = useStatus({
    snapshotHref: allPortsHref ?? (current && api.links(current, "rpt:status-snapshot")[0]),
    streamHref: !allPortsHref && current ? api.links(current, "rpt:status-stream")[0] : undefined,
    allPorts: Boolean(allPortsHref),
    portId: port?.body.id,
    portIds: scope === "site" && view === "overview" ? summaryPorts : undefined,
    view: signedOut ? null : statusView,
    onUnauthorized, onPortRemoved: forgetPort, isConfiguredPort, refreshPorts,
  });
  useEffect(() => {
    if (activity.phase === "removed" && port) retirePort(scope, view);
  }, [activity.phase, port, scope, view, retirePort]);

  const portDocument = scopedStatus?.value;
  const pinnedResource = connectedPort && resources?.ports.find(({ body }) => body.id === connectedPort.id);
  const pinned = pinnedResource ? connectedPort : null;
  useEffect(() => {
    if (!pinned?.requested || pinned.descriptor) return;
    const request = new AbortController();
    const { signal } = request;
    const fail = key => {
      if (!signal.aborted) {
        setHomeRadioFailure(key);
        setConnectedPort(current => current === pinned ? null : current);
      }
    };
    api.follow(pinned.resource, "rpt:status", { signal }).then(descriptor => {
      if (signal.aborted) return;
      if (api.links(descriptor, "rpt:webrtc-sessions").length) {
        setConnectedPort(current => current === pinned ? { ...current, descriptor } : current);
      } else fail("radio-no-session");
    }).catch(error => fail(error?.status === 403 ? "radio-phase-denied" : "radio-phase-unavailable"));
    return () => request.abort();
  }, [api, pinned]);
  const radioPort = pinned?.id ?? port?.body.id;
  const radioResource = pinned?.resource ?? port;
  const radioName = radioResource && (describePort(pinnedResource ?? radioResource).name ?? t("console-unnamed-port"));
  const radioDocument = pinned && pinned.id !== scope ? pinned.descriptor : portDocument ?? pinned?.descriptor;
  const sessionsHref = radioDocument && api.links(radioDocument, "rpt:webrtc-sessions")[0];
  const samePort = radioPort === port?.body.id;
  const detached = useStatus({
    snapshotHref: !samePort && api.links(radioDocument, "rpt:status-snapshot")[0],
    streamHref: !samePort && api.links(radioDocument, "rpt:status-stream")[0],
    portId: radioPort, view: pinned && !samePort ? (diagnosticsOpen ? "diagnostics" : "overview") : null,
    onUnauthorized, onPortRemoved: forgetPort, isConfiguredPort, refreshPorts,
  });
  const radioActivity = samePort ? activity : detached;
  const reportMedia = useCallback((value) => setMedia(value && { scope: radioPort, value }), [radioPort]);
  const statusProps = { status: activity, t, label, locale: statusLocale, portId: port?.body.id };
  const props = { api, entry: resources?.entry, scope, t, label };
  const hasAccounts = api.links(entry, "rpt:access-users").length > 0 && api.links(entry, "rpt:api-keys").length > 0;
  const home = scope === "site" && view === "overview";
  const radioShown = Boolean(radioPort || (home && resources));
  const compactRadio = radioShown && (minimized || !radioPort);
  const embeddedDiagnostics = radioPort && diagnosticsOpen && !minimized && (view !== "diagnostics" || !samePort);
  const split = radioShown && !compactRadio && (view !== "overview" || !samePort);
  useLayoutEffect(() => {
    if (!compactRadio || !radioPane.current) return;
    const footer = radioPane.current;
    const page = document.documentElement.style;
    const reserve = () => page.setProperty("--radio-footer-height", footer.offsetHeight + "px");
    const size = new ResizeObserver(reserve);
    reserve();
    size.observe(footer);
    return () => {
      size.disconnect();
      page.removeProperty("--radio-footer-height");
    };
  }, [compactRadio]);
  function homeAction(action, resource) {
    if (action === "connect") {
      if (pinned) return;
      if (typeof globalThis.RTCPeerConnection !== "function") {
        setHomeRadioFailure("radio-no-browser-rtc");
        return;
      }
      radioConnection.current?.prepareSpeaker();
      setHomeRadioFailure(null);
      setMinimized(true);
      setDiagnosticsOpen(false);
      setConnectedPort(current => current ?? { id: resource.body.id, resource, requested: true });
    } else if (action === "disconnect") {
      if (pinned?.id === resource.body.id) radioConnection.current?.disconnect();
    } else if (action === "configure") {
      if (!pinned) setMinimized(false);
      setDiagnosticsOpen(false);
      move({ view: "configuration", scope: resource.body.id });
    } else setPortAction({ action, resource });
  }
  const signIn = accountLink(meta("rpt-sign-in"), location.href, true) ?? location.href;
  const signOut = resources && accountLink(meta("rpt-sign-out"), location.href);

  return <>
    <a className="skip-link" href="#main-content">{t("console-skip")}</a>
    <header className="console-header">
      <SectionNavigation key={visibleScope} t={t} view={view} scope={visibleScope}
        sections={sections} parts={parts} activePart={activePart}
        activeTask={view === "configuration" ? configTask?.key : undefined} hasAccounts={hasAccounts} move={choosePage} />
      <div className="console-frame console-heading">
        {siteName && <p className="site-name"><bdi>{siteName}</bdi></p>}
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

    </header>
    <main className="console-frame console-main" id="main-content" tabIndex={-1}>
      <h1 tabIndex={-1} ref={heading}>{pageTitle}</h1>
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
        {split && !minimized && <label className="pane-size">{t("console-radio-size")}
          <input type="range" min="25" max="75" step="5" value={radioSize} onChange={e => setRadioSize(Number(e.target.value))} />
        </label>}
        <div className={"workspace" + (split ? " split" : "") + (compactRadio ? " minimized" : "")}
          style={{ "--radio-size": radioSize + "%", "--diagnostics-size": diagnosticsSize + "%" }}>
        <div className="view-content workspace-page">
          {view === "overview" && <>
            <Overview {...statusProps} portResources={resources.ports} radioPortId={pinned?.id} onPortAction={homeAction} />
            {port && !samePort && <>
              <h2>{describePort(port).name ?? t("console-unnamed-port")}</h2>
              <FrontPanel status={activity} portId={scope} locale={statusLocale} t={t} />
              <Suspense fallback={null}><RadioDtmf key={scope} {...props} portId={scope} status={portDocument} /></Suspense>
            </>}
          </>}
          {view === "connections" && <>
            <Diagnostics {...statusProps} api={api} portResource={port} mode="connections" />
            <Suspense fallback={<p>{t("console-loading")}</p>}>
              <Connections key={scope} {...props} />
            </Suspense>
          </>}
          {view === "accounts" && hasAccounts && <Suspense fallback={<p>{t("console-loading")}</p>}>
            <Accounts {...props} />
          </Suspense>}
          {view === "preferences" && <div ref={setPreferencesHost} />}
          {view === "configuration" && <Suspense fallback={<p>{t("console-loading")}</p>}>
            <Configuration key={scope} {...props} task={configTask?.key} part={activePart} onParts={onSettingsParts}
              activity={port ? activity : null} statusLocale={statusLocale}
              onMetadataReadback={updateMetadata} onPortsReadback={updatePorts} />
          </Suspense>}
          {view === "diagnostics" && <Diagnostics {...statusProps} api={api} portResource={port}
            media={media?.scope === scope ? media.value : null} />}
        </div>
        <div className="workspace-radio console-panel" ref={radioPane} data-minimized={compactRadio || undefined} hidden={!radioShown}>
          {radioPort && !compactRadio && <h2>{t("console-radio-title", { name: radioName })}</h2>}
          <div className={embeddedDiagnostics ? "radio-split" : undefined}>
            <div className="radio-controls">
              {radioPort && !minimized && <FrontPanel status={radioActivity} portId={radioPort} locale={statusLocale} t={t} />}
              <RadioConnection {...props} ref={radioConnection} scope={radioPort} portName={radioName}
                sessionsHref={sessionsHref} getIceServers={getIceServers}
                onMedia={reportMedia} onUnauthorized={onUnauthorized} minimized={compactRadio} preferencesHost={preferencesHost}
                onToggleMinimized={radioPort ? () => setMinimized(value => !value) : undefined}
                connectRequested={Boolean(pinned?.requested)}
                cancelConnectRequest={() => {
                  if (home && radioPane.current?.contains(document.activeElement)) setFocusRevision(value => value + 1);
                  setConnectedPort(current => current?.requested ? null : current);
                }}
                requestFailure={home ? homeRadioFailure : undefined}
                onOpen={() => {
                  setHomeRadioFailure(null);
                  setConnectedPort({ id: radioPort, resource: radioResource, descriptor: radioDocument });
                }}
                onClose={phase => {
                  const current = readLocation(location.search);
                  if (current.scope === "site" && current.view === "overview") {
                    if (phase !== "idle") setHomeRadioFailure("radio-phase-" + phase);
                    if (radioPane.current?.contains(document.activeElement)) setFocusRevision(value => value + 1);
                  }
                  setConnectedPort(null);
                }} />
              {radioPort && <div hidden={minimized}><Suspense fallback={null}>
                <RemoteRig key={"rig-" + radioPort} {...props} port={radioResource} status={radioDocument} />
                <RadioDtmf key={radioPort} {...props} portId={radioPort} status={radioDocument} />
              </Suspense></div>}
              {radioPort && view === "overview" && !minimized && <button type="button" onClick={() => move({ view: "diagnostics", scope: radioPort })}>{t("console-diagnostics")}</button>}
              {radioPort && !minimized && (view !== "diagnostics" || !samePort) && <button aria-expanded={diagnosticsOpen}
                onClick={() => setDiagnosticsOpen(!diagnosticsOpen)}>{t(diagnosticsOpen ? "console-hide-diagnostics" : "console-show-diagnostics")}</button>}
              {embeddedDiagnostics && <label className="pane-size">{t("console-diagnostics-size")}
                <input type="range" min="20" max="75" step="5" value={diagnosticsSize}
                  onChange={e => setDiagnosticsSize(Number(e.target.value))} /></label>}
            </div>
            {embeddedDiagnostics &&
              <section className="radio-diagnostics" aria-label={t("console-diagnostics")}>
                <h2>{t("console-diagnostics")}</h2>
                <Diagnostics {...statusProps} status={radioActivity} portId={radioPort} api={api} portResource={radioResource}
                  media={media?.scope === radioPort ? media.value : null} />
              </section>}
          </div>
        </div>
        </div>
        {portAction && <Suspense fallback={null}><PortHomeAction {...props} action={portAction.action}
          port={portAction.resource} onClose={() => setPortAction(null)} onPortsReadback={ports => {
            updatePorts(ports);
            if (portAction.action === "remove" && !ports.some(({ body }) => body.id === portAction.resource.body.id)) {
              setFocusRevision(value => value + 1);
            }
          }} /></Suspense>}
      </div>}
    </main>
  </>;
}

createRoot(document.getElementById("root")).render(<Console />);
