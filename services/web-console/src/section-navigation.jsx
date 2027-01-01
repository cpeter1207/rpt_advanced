import { ControlIcon } from "./icons.jsx";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";

const desktop = "(min-width: 48rem)";

function navigationItems({ t, view, scope, home, settingsActive, hasVoice, hasManagement, managementTarget, messageUnreadCount, sessionAction }) {
  const page = name => ({
    key: name, title: t("console-" + name), current: view === name, target: { view: name, scope },
  });
  const messages = page("voice-messaging");
  if (messageUnreadCount > 0) {
    messages.badge = t("voice-unread-badge", { count: messageUnreadCount });
    messages.accessibleTitle = t("voice-messages-with-unread", { count: messageUnreadCount });
  }
  return [
    ...(!home ? [{ key: "home", title: t("console-home"), target: { view: "overview", scope: "site" } }] : []),
    ...(hasVoice ? [messages] : []),
    ...(hasManagement ? [{ ...page("management"), current: ["management", "accounts", "roles", "user-groups"].includes(view), target: { view: managementTarget, scope: "site" } }] : []),
    { key: "settings", title: t("console-settings"), current: settingsActive,
      target: { view: "preferences", scope: "site" } },
    page("help"),
    ...(sessionAction ? [sessionAction] : []),
  ];
}

function PageLabel({ item }) {
  return <>
    <ControlIcon name={item.icon ?? item.key} />{item.title}
    {item.badge && <span className="nav-unread-count" aria-hidden="true">{item.badge}</span>}
  </>;
}

export function menuItems(menu) {
  return [...menu.querySelectorAll('[role="menuitem"]')];
}

export function PopupMenu({ frame, id, children, onKeyDown }) {
  const panel = useRef(null);
  useLayoutEffect(() => {
    const menu = panel.current;
    const anchor = frame.anchor;
    const gap = 4;
    const margin = 8;
    const fit = (value, size, limit) => Math.max(margin, Math.min(value, limit - size - margin));
    const position = () => {
      const rect = anchor.getBoundingClientRect();
      const width = menu.offsetWidth;
      const height = menu.offsetHeight;
      const { clientWidth, clientHeight } = document.documentElement;
      const rtl = getComputedStyle(menu).direction === "rtl";
      const left = rtl ? rect.right - width : rect.left;
      let top = rect.bottom + gap;
      if (top + height > clientHeight - margin && rect.top - height - gap >= margin) {
        top = rect.top - height - gap;
      }
      menu.style.left = fit(left, width, clientWidth) + "px";
      menu.style.top = fit(top, height, clientHeight) + "px";
    };
    position();
    window.addEventListener("resize", position);
    window.addEventListener("scroll", position, true);
    const geometry = new ResizeObserver(position);
    geometry.observe(menu);
    geometry.observe(anchor);
    return () => {
      geometry.disconnect();
      window.removeEventListener("scroll", position, true);
      window.removeEventListener("resize", position);
    };
  }, [frame.anchor]);

  return <ul className="nav-popup" id={id} role="menu" aria-label={frame.item.accessibleTitle ?? frame.item.title}
    ref={panel} onKeyDown={onKeyDown}>
    {frame.item.items.map(children)}
  </ul>;
}

export function SectionNavigation({ t, move, sessionAction, busy, ...props }) {
  const items = navigationItems({ t, sessionAction, ...props });
  const sessionButton = useRef(null);
  const sessionKey = sessionAction?.key;
  useEffect(() => {
    if (sessionKey === "sign-in" && document.activeElement === document.body) sessionButton.current.focus();
  }, [sessionKey]);
  return <nav className="station-actions section-nav" aria-label={t("console-menu")} aria-busy={busy}>
    <div className="page-list">
      {items.map(item => <button key={item.key} type="button" className="nav-page-button"
        ref={item === sessionAction ? sessionButton : undefined}
        aria-label={item.accessibleTitle} aria-current={item.current ? "page" : undefined}
        onClick={() => item.activate ? item.activate() : move(item.target, item.current)}><PageLabel item={item} /></button>)}
    </div>
  </nav>;
}

export function PortActionsMenu({ t, name, connect, disconnect, connected, radioBusy, remove, settings, expanded }) {
  const id = useId();
  const root = useRef(null);
  const trigger = useRef(null);
  const inlineRadio = useRef(null);
  const restoreInlineFocus = useRef(false);
  const [opening, setOpening] = useState(null);
  const opened = opening !== null;
  const title = t("console-port-actions");
  const accessibleTitle = t("console-port-actions-for", { name });
  const radio = connected ? "disconnect" : "connect";
  const action = (key, activate) => ({
    key, title: t("console-" + key + "-port"),
    accessibleTitle: t("console-" + key + "-named-port", { name }),
    activate,
  });
  const radioAction = { ...action(radio, connected ? disconnect : connect), key: "radio-connection", icon: radio,
    disabled: radioBusy && !connected };
  const items = [radioAction];
  if (settings) items.push({ key: "settings", title: t("console-port-settings"),
    accessibleTitle: t("console-port-settings-for", { name }), activate: settings });
  if (remove) items.push(action("remove", remove));

  useEffect(() => {
    const screen = matchMedia(desktop);
    const resized = () => setOpening(null);
    screen.addEventListener("change", resized);
    return () => screen.removeEventListener("change", resized);
  }, []);
  useEffect(() => {
    if (!opened) return;
    const outside = event => {
      if (!root.current?.contains(event.target)) setOpening(null);
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [opened]);

  const focusEdge = edge => {
    const choices = menuItems(root.current.ownerDocument.getElementById(id));
    choices.at(edge === "last" ? -1 : 0).focus();
  };
  useLayoutEffect(() => {
    if (!opened) return;
    if (!expanded) {
      focusEdge(opening);
      return;
    }
    if (restoreInlineFocus.current && document.activeElement === document.body) inlineRadio.current.focus();
    restoreInlineFocus.current = false;
    setOpening(null);
  }, [expanded, id, opened, opening]);

  const close = restore => {
    restoreInlineFocus.current = false;
    if (restore) trigger.current.focus();
    setOpening(null);
  };
  const open = edge => {
    if (opened) focusEdge(edge);
    else setOpening(edge);
  };
  const popupKeys = event => {
    const choices = menuItems(event.currentTarget);
    const index = choices.indexOf(event.target);
    switch (event.key) {
      case "ArrowDown": (choices[index + 1] ?? trigger.current).focus(); break;
      case "ArrowUp": (choices[index - 1] ?? trigger.current).focus(); break;
      case "Home": choices[0].focus(); break;
      case "End": choices.at(-1).focus(); break;
      case "ArrowLeft":
      case "ArrowRight": break;
      case "Escape": close(true); break;
      case "Tab": close(true); return;
      default: return;
    }
    event.preventDefault();
  };

  return <div ref={root} className="site-port-menu" aria-label={expanded ? accessibleTitle : undefined}
    role={expanded ? "group" : undefined} data-inline={expanded || undefined} onKeyDown={event => {
      if (event.key === "Enter" && event.repeat) event.preventDefault();
    }} onBlur={event => {
      if (opened && event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) close(false);
    }}>
    {expanded ? <div className="page-list">
      {items.map(item => <button type="button" className="nav-page-button" key={item.key}
        ref={item === radioAction ? inlineRadio : undefined} aria-label={item.accessibleTitle}
        disabled={item.disabled || undefined} onClick={item.activate}><PageLabel item={item} /></button>)}
    </div> : <button type="button" className="nav-menu-button" ref={trigger}
      aria-label={accessibleTitle} aria-haspopup="menu" aria-expanded={opened} aria-controls={opened ? id : undefined}
      onClick={() => opened ? close(true) : open("first")} onKeyDown={event => {
        if (opened && (event.key === "Escape" || event.key === "Tab")) {
          if (event.key === "Escape") event.preventDefault();
          close(true);
        } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          event.preventDefault();
          open(event.key === "ArrowDown" ? "first" : "last");
        }
      }}><ControlIcon name="more" />{title}</button>}
    {opened && !expanded && <PopupMenu frame={{ anchor: trigger.current, item: { title, accessibleTitle, items } }}
      id={id} onKeyDown={popupKeys}>
      {item => <li role="none" key={item.key}>
        <button type="button" role="menuitem" tabIndex={-1} aria-label={item.accessibleTitle}
          aria-disabled={item.disabled || undefined} onClick={event => {
            if (item.disabled) return;
            if (item === radioAction) restoreInlineFocus.current = event.currentTarget === document.activeElement;
            else close(true);
            item.activate();
          }}><PageLabel item={item} /></button>
      </li>}
    </PopupMenu>}
  </div>;
}
