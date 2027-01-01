import "./console-update.js";
import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { createHalClient } from "./hal/client.js";
import { useStatus, Diagnostics } from "./status/index.jsx";
import { SiteOverview } from "./status/site-overview.jsx";
import { StatusWarnings } from "./status/display.jsx";
import { TelemetryToast } from "./status/telemetry-toast.jsx";
import { FrontPanel } from "./front-panel/index.jsx";
import { RadioConnection } from "./webrtc/index.jsx";
import { consoleLocalization } from "./localization.js";
import { browserIceServers } from "./ice-config.js";
import { accountLink, browserCsrfToken } from "./browser-auth.js";
import { isUuid, publicName } from "./display-names.js";
import { adoptConsoleMetadata, adoptConsolePorts, describePort, discoverConsole, discoverPorts,
  locationFor, normalizeRoute, observeNavigationRead, readLocation, replaceCurrent } from "./navigation.js";
import { configurationMenu, singlePortSettings } from "./configuration/navigation.js";
import { SectionNavigation } from "./section-navigation.jsx";
import { ControlIcon } from "./icons.jsx";
import { useUnreadMessages } from "./account/unread.js";
import { accessCapability } from "./account/service.js";
import mapping from "./generated/mapping.js";
import "./styles.css";

const Configuration = lazy(() => import("./configuration/index.jsx").then(({ Configuration }) => ({ default: Configuration })));
const SettingsWorkspace = lazy(() => import("./configuration/workspace.jsx").then(({ SettingsWorkspace }) => ({ default: SettingsWorkspace })));
const Accounts = lazy(() => import("./account/index.jsx").then(({ Accounts }) => ({ default: Accounts })));
const VoiceInbox = lazy(() => import("./account/voice-inbox.jsx").then(({ VoiceInbox }) => ({ default: VoiceInbox })));
const Management = lazy(() => import("./management/index.jsx"));
const Help = lazy(() => import("./help.jsx"));
const PortHomeAction = lazy(() => import("./configuration/index.jsx").then(({ PortHomeAction }) => ({ default: PortHomeAction })));
const RemoteRig = lazy(() => import("./remote-rig.jsx").then(({ RemoteRig }) => ({ default: RemoteRig })));
const RadioDtmf = lazy(() => import("./radio-dtmf.jsx").then(({ RadioDtmf }) => ({ default: RadioDtmf })));

const catalogs = import.meta.glob(["./*.ftl", "./*/*.ftl"], { eager: true, query: "?raw", import: "default" });
const { locale, t, label } = consoleLocalization(catalogs, navigator.languages, mapping);
const statusLocale = Intl.NumberFormat.supportedLocalesOf(navigator.languages)[0] ?? locale;
const language = new Intl.Locale(locale);
document.title = t("console-overview");
document.documentElement.lang = locale;
document.documentElement.dir = (language.getTextInfo?.() ?? language.textInfo)?.direction ?? "ltr";

function meta(name) {
  return document.querySelector('meta[name="' + name + '"]')?.content || undefined;
}

function useConsoleInsets(headerRef, footerRef, showHeader, showFooter) {
  useLayoutEffect(() => {
    const header = showHeader ? headerRef.current : null;
    const footer = showFooter ? footerRef.current : null;
    const style = document.documentElement.style;
    const viewport = window.visualViewport;
    const reserve = () => {
      const headerHeight = header?.offsetHeight ?? 0;
      const footerHeight = footer?.offsetHeight ?? 0;
      const viewportHeight = viewport?.height ?? window.innerHeight;
      // Leave room for two touch targets when zoom or a long site name takes more space.
      const sticky = Boolean(header && headerHeight + footerHeight + 96 <= viewportHeight);
      header?.toggleAttribute("data-sticky", sticky);
      style.setProperty("--console-header-height", (sticky ? headerHeight : 0) + "px");
      style.setProperty("--radio-footer-height", footerHeight + "px");
    };
    const size = new ResizeObserver(reserve);
    if (header) size.observe(header, { box: "border-box" });
    if (footer) size.observe(footer, { box: "border-box" });
    const view = viewport ?? window;
    view.addEventListener("resize", reserve);
    reserve();
    return () => {
      size.disconnect();
      view.removeEventListener("resize", reserve);
      header?.removeAttribute("data-sticky");
      style.removeProperty("--console-header-height");
      style.removeProperty("--radio-footer-height");
    };
  }, [headerRef, footerRef, showHeader, showFooter]);
}

function Console() {
  const [route, setRoute] = useState(() => readLocation(location.search));
  const [resources, setResources] = useState(null);
  const [management, setManagement] = useState();
  const denyManagement = useCallback(() => setManagement(null), []);
  const [receipt, setReceipt] = useState(null);
  const [discovery, setDiscovery] = useState("loading");
  const [signedOut, setSignedOut] = useState(null);
  const [portUnavailable, setPortUnavailable] = useState(false);
  const [retry, setRetry] = useState(0);
  const [media, setMedia] = useState(null);
  const [portStatus, setPortStatus] = useState(null);
  const [focusRevision, setFocusRevision] = useState(0);
  const [returnControl, setReturnControl] = useState(null);
  const [connectedPort, setConnectedPort] = useState(null);
  const [homeRadioFailure, setHomeRadioFailure] = useState(null);
  const [settingsParts, setSettingsParts] = useState({});
  // Retain the current settings scope’s drafts while visiting another page.
  const [lastSettings, setLastSettings] = useState(null);
  const [minimized, setMinimized] = useState(false);
  const [diagnosticsOpen, setDiagnosticsOpen] = useState(false);
  const [radioSize, setRadioSize] = useState(50);
  const [diagnosticsSize, setDiagnosticsSize] = useState(45);
  const [portAction, setPortAction] = useState(null);
  const [preferencesHost, setPreferencesHost] = useState(null);
  const heading = useRef(null);
  const header = useRef(null);
  const radioPane = useRef(null);
  const radioConnection = useRef(null);

  const endSession = useCallback((reason) => {
    setSignedOut(reason);
    setConnectedPort(null);
    setPortAction(null);
    setResources(null);
    setManagement(null);
    setReceipt(null);
    setPortStatus(null);
    setMedia(null);
    setLastSettings(null);
  }, []);
  const onUnauthorized = useCallback(() => endSession("unauthorized"), [endSession]);
  const api = useMemo(() => createHalClient({
    onUnauthorized,
    csrfToken: () => browserCsrfToken(document.cookie, meta("rpt-csrf-token")),
  }), [onUnauthorized]);

  const getIceServers = useMemo(() => browserIceServers(api, meta("rpt-browser-ice-config")), [api]);

  // Authorize against the appliance independently, even on a stopped controller.
  useEffect(() => {
    if (signedOut) return;
    const request = new AbortController();
    const { signal } = request;
    const read = api.get("/api/v1/management/", { signal });
    void observeNavigationRead(read, signal, value => {
      setManagement(api.links(value, "rpt:operations").length ? value : null);
    }, () => setManagement(null));
    return () => request.abort();
  }, [api, retry, signedOut]);

  useEffect(() => {
    if (signedOut) return undefined;
    const request = new AbortController();
    const { signal } = request;
    const read = discoverConsole(api, meta("rpt-api-root") ?? "/api/v1/", signal);
    void observeNavigationRead(read, signal, value => {
      setResources(value);
      setDiscovery("ready");
    }, () => setDiscovery("failed"));
    return () => request.abort();
  }, [api, retry, signedOut]);

  useEffect(() => {
    const syncLocation = (popstate = false) => {
      const query = new URLSearchParams(location.search);
      const requested = query.get("view");
      const legacyView = ["radio", "connections"].includes(requested)
        || (query.has("port") && (requested === "overview" || !requested));
      if (history.state?.settingsAddPort) setPortAction({ action: "add", fromSettings: true });
      else if (popstate) setPortAction(current => current?.fromSettings ? { ...current, closing: true } : current);
      if (!popstate && !legacyView) return;
      const next = readLocation(query);
      if (next.view === "overview" && next.scope === "site") setMinimized(true);
      if (legacyView) history.replaceState(history.state, "", locationFor(next) + location.hash);
      setRoute(next);
      setReturnControl(history.state?.settingsControl ?? null);
      setPortUnavailable(false);
      setFocusRevision((revision) => revision + 1);
    };
    const pop = () => syncLocation(true);
    syncLocation();
    window.addEventListener("popstate", pop);
    return () => window.removeEventListener("popstate", pop);
  }, []);

  const move = useCallback((target, replace = false, state = null) => {
    const next = normalizeRoute(target);
    if (next.view === "overview" && next.scope === "site") setMinimized(true);
    if (replace) history.replaceState(state, "", locationFor(next));
    else history.pushState(state, "", locationFor(next));
    setReturnControl(null);
    setRoute(next);
    if (!replace) setPortUnavailable(false);
    setFocusRevision((revision) => revision + 1);
  }, []);

  const choosePage = (target, current) => {
    if (current && target.view === view) {
      heading.current?.focus();
    } else move(target);
  };
  const onSettingsParts = useCallback((owner, key, available) => {
    setSettingsParts(current => {
      const previous = current[owner]?.[key];
      // Settings resources only register the fixed Credentials subpage.
      if (previous?.length === available.length) return current;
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
  const canManagePorts = accessCapability(entry, "port_management");
  const canAddPort = canManagePorts && api.links(entry, "rpt:ports").length > 0;
  const isConfiguredPort = useCallback(async (id, signal) => {
    const roster = await api.follow(entry, "rpt:ports", { signal }).catch(() => undefined);
    const members = roster?.body?.configuration?.members;
    return Array.isArray(members) && members.every(isUuid) ? members.includes(id) : undefined;
  }, [api, entry]);
  const updateMetadata = useCallback((fresh) => {
    setResources((current) => adoptConsoleMetadata(current, entry, fresh));
  }, [entry]);
  const updatePorts = useCallback((roster) => {
    const ports = roster.filter(({ body }) => isUuid(body?.id));
    setConnectedPort(current => current && ports.some(({ body }) => body.id === current.id) ? current : null);
    setResources(current => adoptConsolePorts(current, entry, ports));
  }, [entry]);
  const refreshPorts = useCallback(async (signal) => {
    const ports = await discoverPorts(api, entry, signal);
    signal.throwIfAborted();
    updatePorts(ports);
    return ports.map(({ body }) => body.id);
  }, [api, entry, updatePorts]);

  const { scope } = route;
  const port = resources?.ports.find(({ body }) => body.id === scope);
  const multiport = resources?.site?.body.configuration?.multiport !== false;
  const singlePort = !multiport ? resources?.ports[0] : undefined;
  const visibleScope = port ? scope : "site";
  const { view } = normalizeRoute({ ...route, scope: visibleScope });
  const sections = configurationMenu(api, entry, port ?? resources?.site, visibleScope, t, label, resources?.site);
  const requestedTask = route.task ?? "metadata";
  const lostPortView = view === "configuration" && requestedTask === "accounts" ? "overview" : view;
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
  const configuring = view === "configuration";
  const securityPage = ["accounts", "roles", "user-groups"].includes(view);
  const siteWorkspaceView = view === "preferences" || securityPage;
  const messagesPage = !signedOut && view === "voice-messaging";
  const managementPage = !signedOut && view === "management";
  const helpPage = !signedOut && view === "help";
  const hideChrome = helpPage || managementPage || !signedOut && (configuring || siteWorkspaceView || messagesPage);
  useLayoutEffect(() => {
    if (configuring && resolvedTask && scope === visibleScope) {
      setLastSettings({ scope, task: resolvedTask, part: activePart });
    }
  }, [configuring, scope, visibleScope, resolvedTask, activePart]);
  const settings = configuring ? { scope, task: resolvedTask, part: activePart }
    : lastSettings && (lastSettings.scope === "site" || resources?.ports.some(({ body }) => body.id === lastSettings.scope))
      ? lastSettings : null;
  const summaryPorts = useMemo(() => resources?.ports.map(({ body }) => body.id).sort(), [resources]);
  useEffect(() => {
    if (resources && scope !== "site" && !port) {
      setPortUnavailable(true);
      move({ view: lostPortView, scope: "site" }, true);
    }
  }, [resources, scope, port, lostPortView, move]);

  const siteName = publicName(resources?.site?.body.configuration?.name);
  const portName = port && (describePort(port).name ?? t("console-unnamed-port"));
  const configTitle = configTask?.key === "metadata" ? null : configTask?.title;
  const pageTitle = view === "configuration" && configTask
    ? singlePort && port && configTask.key === "metadata"
      ? t("config-task-port-settings")
      : [configSection.title, configTitle, activePart && t("config-task-credentials")].filter(Boolean).join(" · ")
    : t(view === "overview" && !port ? "console-home" : "console-" + view);
  useEffect(() => {
    document.title = [pageTitle, portName, siteName].filter(Boolean).join(" | ");
  }, [pageTitle, portName, siteName]);

  useEffect(() => {
    if (focusRevision > 0 && !returnControl) heading.current?.focus();
  }, [focusRevision, returnControl]);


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
        signal.throwIfAborted();
        setPortStatus({ scope, value });
      } catch (error) {
        if (signal.aborted) return;
        if (error.status === 404) {
          const configured = await isConfiguredPort(scope, signal);
          if (signal.aborted) return;
          if (configured === false) {
            retirePort(scope, lostPortView);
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
  }, [api, hasPort, isConfiguredPort, portStatusHref, scope, signedOut, lostPortView, retirePort]);

  const scopedStatus = portStatus?.scope === scope ? portStatus : null;
  const current = port ? scopedStatus && (scopedStatus.value ?? resources?.status) : resources?.status;
  const allPortsHref = scope === "site" && view === "overview"
    ? api.links(current, "rpt:status-all-ports")[0] : undefined;
  let statusView = view;
  if (port && view === "configuration" && resolvedTask === "accounts") statusView = "link-accounts";
  if (diagnosticsOpen && port && (!connectedPort || connectedPort.id === scope)) statusView = "diagnostics";
  const activity = useStatus({
    snapshotHref: allPortsHref ?? (current && api.links(current, "rpt:status-snapshot")[0]),
    streamHref: !allPortsHref && current ? api.links(current, "rpt:status-stream")[0] : undefined,
    allPorts: Boolean(allPortsHref),
    portId: port?.body.id,
    playback: Boolean(port),
    portIds: scope === "site" && view === "overview" ? summaryPorts : undefined,
    view: signedOut ? null : statusView,
    onUnauthorized, onPortRemoved: forgetPort, isConfiguredPort, refreshPorts,
  });
  useEffect(() => {
    if (activity.phase === "removed" && port) retirePort(scope, lostPortView);
  }, [activity.phase, port, scope, lostPortView, retirePort]);

  const portDocument = scopedStatus?.value;
  const pinnedResource = connectedPort && resources?.ports.find(({ body }) => body.id === connectedPort.id);
  const pinned = pinnedResource ? connectedPort : null;
  useEffect(() => {
    if (!pinned?.requested || pinned.descriptor) return;
    const request = new AbortController();
    const { signal } = request;
    const adopt = next => setConnectedPort(current => replaceCurrent(current, pinned, next));
    const fail = key => {
      setHomeRadioFailure(key);
      adopt(null);
    };
    const read = api.follow(pinned.resource, "rpt:status", { signal });
    void observeNavigationRead(read, signal, descriptor => {
      if (api.links(descriptor, "rpt:webrtc-sessions").length) adopt({ ...pinned, descriptor });
      else fail("radio-no-session");
    }, error => fail(error?.status === 403 ? "radio-phase-denied" : "radio-phase-unavailable"));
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
    playback: !port && Boolean(pinned),
    onUnauthorized, onPortRemoved: forgetPort, isConfiguredPort, refreshPorts,
  });
  const radioActivity = samePort ? activity : detached;
  const reportMedia = useCallback((value) => setMedia(value && { scope: radioPort, value }), [radioPort]);
  const statusProps = { status: activity, t, label, locale: statusLocale, portId: port?.body.id };
  const props = { api, entry: resources?.entry, scope, t, label };
  const accessViews = [
    ...(api.links(entry, "rpt:access-users").length || api.links(entry, "rpt:api-keys").length ? ["accounts"] : []),
    ...(api.links(entry, "rpt:access-roles").length ? ["roles"] : []),
    ...(api.links(entry, "rpt:access-role-groups").length ? ["user-groups"] : []),
  ];
  const hasVoice = api.links(entry, "rpt:voice-messaging").length > 0;
  const unreadMessages = useUnreadMessages(api, entry);
  const home = scope === "site" && view === "overview";
  const radioShown = Boolean(radioPort || (home && resources));
  const compactRadio = radioShown && (minimized || !radioPort);
  const embeddedDiagnostics = radioPort && diagnosticsOpen && !minimized && (view !== "diagnostics" || !samePort);
  const radioVisible = radioShown && !messagesPage && (!compactRadio || !hideChrome);
  const split = radioVisible && !compactRadio && (view !== "overview" || !samePort);
  const dockedRadio = compactRadio && radioVisible;
  useConsoleInsets(header, radioPane, !hideChrome, dockedRadio);
  function homeAction(action, resource) {
    if (action === "connect") {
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
      radioConnection.current?.disconnect();
    } else if (action === "settings") configurePort({ view: "configuration", scope: resource.body.id });
    else setPortAction({ action, resource });
  }

  function configurePort(target, state) {
    if (!pinned) setMinimized(false);
    setDiagnosticsOpen(false);
    move(target, false, state);
  }

  function addSettingsPort() {
    history.replaceState({ ...history.state, settingsControl: "settings-port-add" }, "");
    history.pushState({ settingsAddPort: true }, "");
    setReturnControl(null);
    setPortAction({ action: "add", fromSettings: true });
  }

  function closePortAction() {
    if (history.state?.settingsAddPort) history.back();
    setPortAction(null);
  }

  const workspaceScope = siteWorkspaceView || (singlePort && settings) ? "site" : settings?.scope;
  const workspacePort = resources?.ports.find(({ body }) => body.id === workspaceScope);
  const workspaceOwner = workspacePort ?? resources?.site;
  const workspaceSections = scope === workspaceScope ? sections
    : configurationMenu(api, entry, workspaceOwner, workspaceScope, t, label, resources?.site);
  const siteChoice = (view, searchLabels = []) => ({ key: view, title: t("console-" + view), target: { view },
    searchLabels: searchLabels.map(key => t(key)) });
  const onePortSections = workspaceScope === "site" && singlePort
    ? singlePortSettings(api, entry, singlePort, resources.site, settingsParts[singlePort.body.id], t, label) : [];
  const linkSection = workspaceSections.find(({ family }) => family === "accounts");
  const siteCodecSettings = linkSection?.choices.find(({ key }) => key === "allstarlink-codecs");
  const siteLinks = siteCodecSettings ? { ...linkSection, choices: [siteCodecSettings] } : null;
  const siteSections = securityPage ? [
    { family: "security", title: t("config-workspace-security"), choices: accessViews.map(item => siteChoice(item)) },
  ] : workspaceScope === "site" ? [
    { family: "application", title: t("config-workspace-application"), choices: [siteChoice("preferences", [
      "radio-change-shortcut", "radio-toggle-ptt", "radio-device-input", "radio-device-output", "radio-volume", "radio-transmit-volume",
    ])] },
    ...workspaceSections.filter(({ family }) => ["general", "automation", "equipment"].includes(family))
      .map(section => section.family === "general"
        ? { ...section, choices: section.choices.filter(choice => choice.key === "metadata") } : section),
    ...(siteLinks && !onePortSections.some(({ family }) => family === "accounts") ? [siteLinks] : []),
    ...onePortSections.map(section => siteLinks && section.family === "accounts"
      ? { ...section, choices: [...siteLinks.choices, ...section.choices] } : section),
  ] : workspaceSections;
  const editor = settings && resources && <Configuration key={settings.scope} {...props} {...settings} visible={configuring} site={resources.site}
    singlePort={!multiport && settings.scope !== "site"}
    portResources={resources.ports} onParts={onSettingsParts}
    activity={configuring && port ? activity : null} statusLocale={statusLocale}
    onMetadataReadback={updateMetadata} onPortsReadback={updatePorts} />;
  const signOut = (resources || management) && accountLink(meta("rpt-sign-out"), location.href);
  const sessionAction = signedOut ? {
    key: "sign-in", title: t("console-sign-in"),
    activate: () => location.assign(accountLink(meta("rpt-sign-in"), location.href, true) ?? location.href),
  } : signOut && {
    key: "sign-out", title: t("console-sign-out"),
    activate: () => {
      endSession("signed-out");
      location.assign(signOut);
    },
  };

  return <>
    <button type="button" className="skip-control" hidden={hideChrome} onClick={event =>
      event.currentTarget.ownerDocument.getElementById("main-content")?.focus()}>{t("console-skip")}</button>
    <header className="console-header" ref={header} hidden={hideChrome} onFocus={event => {
      if (!event.currentTarget.hasAttribute("data-sticky")) {
        const control = event.target;
        requestAnimationFrame(() => {
          if (document.activeElement === control) control.scrollIntoView({ block: "nearest", inline: "nearest" });
        });
      }
    }}>
      <div className="console-frame station-bar">
        {home ? <h1 className="site-name" tabIndex={-1} ref={heading}><bdi>{siteName ?? pageTitle}</bdi></h1>
          : siteName && <p className="site-name"><bdi>{siteName}</bdi></p>}
        <SectionNavigation key={visibleScope} home={home} t={t} view={view} scope={visibleScope}
          sessionAction={sessionAction} hasManagement={Boolean(management || accessViews.length)} managementTarget={management ? "management" : accessViews[0]} busy={!signedOut && discovery === "loading"}
          settingsActive={view === "preferences" || configuring && scope === "site"} hasVoice={hasVoice} messageUnreadCount={unreadMessages.count} move={choosePage} />
      </div>
    </header>
    <main className="console-frame console-main" id="main-content" tabIndex={-1}>
      {messagesPage && <button type="button" className="console-page-back"
        onClick={() => move({ view: "overview", scope: "site" })}>
        <ControlIcon name="back" />{t("config-workspace-back")}
      </button>}
      <div className="console-page-heading">
        {!home && <h1 tabIndex={-1} ref={heading}>{pageTitle}</h1>}
        <TelemetryToast activity={port ? activity : detached}
          portId={port?.body.id ?? pinned?.id} t={t} />
      </div>
      {helpPage ? <Suspense fallback={<p>{t("console-loading")}</p>}>
        <Help t={t} back={() => move({ view: "overview", scope: "site" })} />
      </Suspense> : managementPage ? management ? <Suspense fallback={<p>{t("management-loading")}</p>}>
        <Management back={() => move({ view: "overview", scope: "site" })} api={api} entry={management} t={t} locale={statusLocale}
          accessViews={accessViews} selectAccess={name => move({ view: name, scope: "site" }, false, { fromSecurity: true })}
          receipt={receipt} setReceipt={setReceipt} onDenied={denyManagement} />
      </Suspense> : management === undefined ? <p>{t("management-loading")}</p> :
        <div>
          <p role="alert">{t("management-unavailable")}</p>
          <button type="button" onClick={() => setRetry(value => value + 1)}>{t("console-retry")}</button>
        </div> : signedOut ? <p role={signedOut === "unauthorized" && discovery === "ready" ? "alert" : undefined}>
        {t("console-signed-out")}
      </p> : portUnavailable ? <p role="alert">{t("console-port-removed")}</p>
        : discovery === "loading" && <p>{t("console-loading")}</p>}
      {!signedOut && !helpPage && !managementPage && discovery === "failed" && <div>
        <p role="alert">{t("console-load-failed")}</p>
        <button type="button" onClick={() => {
          heading.current?.focus();
          setDiscovery("loading");
          setRetry((value) => value + 1);
        }}>{t("console-retry")}</button>
      </div>}
      {!signedOut && !helpPage && resources && <div className="view-content">
        <StatusWarnings status={activity} t={t} />
        <div className={"workspace" + (split ? " split" : "") + (dockedRadio ? " minimized" : "")}
          style={{ "--radio-size": radioSize + "%", "--diagnostics-size": diagnosticsSize + "%" }}>
        <div className="view-content workspace-page">
          {view === "overview" && <SiteOverview {...statusProps} portResources={resources.ports} radioPortId={pinned?.id}
            onPortAction={homeAction} multiport={multiport} canManagePorts={canManagePorts} />}
          {view === "voice-messaging" && hasVoice && <Suspense fallback={<p>{t("console-loading")}</p>}>
            <VoiceInbox {...props} onInboxChanged={unreadMessages.refresh} />
          </Suspense>}
          {workspaceScope && <div hidden={!configuring && !siteWorkspaceView}>
            <Suspense fallback={<p>{t("console-loading")}</p>}>
              <SettingsWorkspace key={workspaceScope} api={api} entry={entry} owner={workspaceOwner} site={resources.site}
                scope={workspaceScope} currentScope={siteWorkspaceView ? "site" : settings?.scope}
                visible={configuring || siteWorkspaceView}
                sections={siteSections} parts={settingsParts[workspaceScope] ?? {}}
                task={siteWorkspaceView ? view : settings?.task} part={siteWorkspaceView ? undefined : settings?.part}
                t={t} label={label} ports={resources.ports} returnControl={portAction?.fromSettings ? null : returnControl}
                hasPrevious={history.state?.fromPorts}
                addPort={canAddPort ? addSettingsPort : undefined}
                back={() => history.state?.fromPorts || history.state?.fromSecurity ? history.back() : move({ view: "overview", scope: "site" })}
                select={({ task, part, scope: targetScope = workspaceScope, view: targetView = "configuration" }, control) => {
                  if (view === targetView && (siteWorkspaceView || settings?.scope === targetScope &&
                      settings?.task === task && settings?.part === part)) {
                    heading.current?.focus();
                  } else {
                    // Drill down through port settings using the browser's existing history.
                    const nested = control?.startsWith("settings-port-") || history.state?.fromPorts;
                    if (nested) history.replaceState({ ...history.state, settingsControl: control }, "");
                    const state = nested ? { fromPorts: true } : null;
                    if (targetView === "configuration") configurePort({ view: targetView, scope: targetScope, task, part }, state);
                    else move({ view: targetView, scope: "site" }, false, state);
                  }
                }}>
                {settings && <div hidden={!configuring}>{editor}</div>}
                {view === "preferences" && <div ref={setPreferencesHost} />}
                {accessViews.includes(view) && <Suspense fallback={<p>{t("console-loading")}</p>}>
                  <Accounts key={view} view={view} {...props} portResources={resources.ports} />
                </Suspense>}
              </SettingsWorkspace>
            </Suspense>
          </div>}
          {view === "diagnostics" && <Diagnostics {...statusProps} api={api} portResource={port}
            media={media?.scope === scope ? media.value : null} />}
        </div>
        {split && <div className="radio-pane-resizer">
          <input type="range" aria-label={t("console-radio-size")} min="25" max="75" step="5"
            value={radioSize} onChange={event => setRadioSize(Number(event.target.value))} />
        </div>}
        <div className="workspace-radio console-panel" ref={radioPane} data-minimized={compactRadio || undefined}
          hidden={!radioVisible}>
          {radioPort && !compactRadio && <h2>{t("console-radio-title", { name: radioName })}</h2>}
          <div className={embeddedDiagnostics ? "radio-split" : undefined}>
            <div className="radio-controls">
              {radioPort && !minimized && !home && <FrontPanel status={radioActivity} portId={radioPort} locale={statusLocale} t={t} />}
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
                <RemoteRig key={"rig-" + radioPort} {...props} port={radioResource} status={radioDocument}
                  revision={(radioActivity?.latestCut ?? radioActivity?.cut)?.active_revision} />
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
        {portAction && (!portAction.fromSettings || canAddPort) && <Suspense fallback={null}><PortHomeAction {...props} action={portAction.action}
          setup={!multiport && !portAction.fromSettings} fromSettings={portAction.fromSettings} closing={portAction.closing}
          returnFocusFallback={heading} port={portAction.resource} onClose={closePortAction}
          onMetadataReadback={updateMetadata} onPortsReadback={ports => {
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
