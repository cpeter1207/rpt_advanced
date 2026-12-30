import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { locationFor, viewsForScope } from "./navigation.js";

const desktop = "(min-width: 48rem)";
const rootMenuKey = "console-pages";

function settingsSection({ family, title, choices }, { t, scope, activeTask, activePart, parts }) {
  const current = choices.some(choice => choice.key === activeTask);
  const section = { key: "config-" + family, title, current };
  if (family === "general") return { ...section, current: activeTask === "metadata",
    target: { view: "configuration", scope } };

  const groups = new Map();
  const items = [];
  for (const choice of choices) {
    const target = { view: "configuration", scope, task: choice.key };
    const active = choice.key === activeTask;
    const item = { key: choice.key, title: choice.title, current: active };
    const related = parts[choice.key];
    if (related?.length) {
      item.items = [
        { key: "settings", title: t("config-page-settings"), target, current: active && !activePart },
        ...related.map(({ key, title }) => ({ key, title, target: { ...target, part: key }, current: active && key === activePart })),
      ];
    } else item.target = target;

    if (!choice.group) {
      items.push(item);
      continue;
    }
    if (!groups.has(choice.group)) {
      const group = { key: "group-" + choice.group, title: t("config-group-" + choice.group), items: [] };
      groups.set(choice.group, group);
      items.push(group);
    }
    const group = groups.get(choice.group);
    group.items.push(item);
    group.current ||= active;
  }
  return { ...section, items };
}

function navigationItems({ t, view, scope, activeTask, activePart, sections, parts, hasAccounts }) {
  const page = name => ({
    key: name, title: t("console-" + name), current: view === name, target: { view: name, scope },
  });
  const settings = sections.map(section => settingsSection(section, { t, scope, activeTask, activePart, parts }));
  if (scope !== "site") {
    let links = settings.find(item => item.key === "config-accounts");
    if (!links) {
      links = { key: "config-accounts", title: t("config-task-tab-accounts"), items: [] };
      const afterRadio = settings.findIndex(item => item.key === "config-radio");
      settings.splice(afterRadio < 0 ? Math.min(1, settings.length) : afterRadio + 1, 0, links);
    }
    links.items.unshift(page("connections"));
    links.current ||= view === "connections";
  }
  return [
    { key: "home", title: t("console-home"), current: view === "overview" && scope === "site",
      target: { view: "overview", scope: "site" } },
    ...viewsForScope(scope).flatMap(name => {
      switch (name) {
        case "overview": return scope === "site" ? [] : [page(name)];
        case "configuration": return settings;
        case "preferences": return [{ key: "settings", title: t("console-settings"),
          current: view === "preferences" || view === "accounts",
          items: [...(hasAccounts ? [page("accounts")] : []), page("preferences")] }];
        case "accounts":
        case "connections":
        case "diagnostics": return [];
        default: return [page(name)];
      }
    }),
  ];
}

function pageClick(event, item, activate) {
  if (event.button || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
  event.preventDefault();
  activate(item);
}

function menuItems(menu) {
  return [...(menu?.querySelectorAll('[role="menuitem"]') ?? [])]
    .filter(item => item.closest('[role="menu"]') === menu);
}

function MenuButton({ item, expanded, controls, open, className }) {
  return <button type="button" className={className} data-current={item.current || undefined} aria-haspopup="menu"
    aria-expanded={expanded} aria-controls={expanded ? controls : undefined}
    onClick={event => open(item, event.currentTarget, expanded ? "close" : "first")}
    onKeyDown={event => {
      if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
      event.preventDefault();
      open(item, event.currentTarget, event.key === "ArrowDown" ? "first" : "last");
    }}>{item.title}</button>;
}

function PopupMenu({ frame, id, depth, nested, back, children, onKeyDown }) {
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
      const start = rect.left - width - gap;
      const end = rect.right + gap;
      let left = rtl ? rect.right - width : rect.left;
      if (nested) {
        left = rtl ? start : end;
        if (left < margin || left + width > clientWidth - margin) left = rtl ? end : start;
      }
      let top = nested ? rect.top : rect.bottom + gap;
      if (!nested && top + height > clientHeight - margin && rect.top - height - gap >= margin) {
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
  }, [frame.anchor, nested]);

  return <ul className="nav-popup" id={id} role="menu" aria-label={frame.item.title} data-menu-depth={depth} ref={panel}
    onKeyDown={event => {
      if (event.target.closest('[role="menu"]') === event.currentTarget) onKeyDown(event, depth);
    }}>
    {back && <li role="none"><button type="button" role="menuitem" tabIndex={-1} data-menu-key="back" className="nav-menu-back"
      onClick={back.activate}>{back.title}</button></li>}
    {frame.item.items.map(children)}
  </ul>;
}

export function SectionNavigation({ t, scope, move, ...props }) {
  const id = useId();
  const nav = useRef(null);
  const pendingFocus = useRef(null);
  const [chain, setChain] = useState([]);
  const [compact, setCompact] = useState(() => !matchMedia(desktop).matches);
  const items = navigationItems({ t, scope, ...props });
  const rootItem = { key: rootMenuKey, title: t("console-menu"), items };
  let choices = [rootItem, ...items];
  const menus = [];
  for (const frame of chain) {
    const item = choices.find(choice => choice.key === frame.key);
    if (!item?.items) break;
    menus.push({ item, anchor: frame.anchor });
    choices = item.items;
  }
  const root = menus[0];
  const opened = Boolean(root);
  const menuId = depth => id + "-menu-" + depth;

  useEffect(() => {
    const screen = matchMedia(desktop);
    const resized = () => {
      setChain([]);
      setCompact(!screen.matches);
    };
    screen.addEventListener("change", resized);
    return () => screen.removeEventListener("change", resized);
  }, []);

  useEffect(() => {
    if (!opened) return;
    const outside = event => {
      if (!nav.current?.contains(event.target)) setChain([]);
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [opened]);

  useLayoutEffect(() => {
    if (!pendingFocus.current) return;
    const { depth, key, edge } = pendingFocus.current;
    const menu = nav.current?.querySelector('[data-menu-depth="' + depth + '"]');
    const candidates = menuItems(menu);
    const item = key ? candidates.find(candidate => candidate.dataset.menuKey === key)
      : edge === "last" ? candidates.at(-1) : candidates.find(candidate => candidate.dataset.menuKey !== "back");
    item?.focus();
    pendingFocus.current = null;
  }, [chain]);

  function close(restore = false) {
    if (restore) root?.anchor.focus();
    setChain([]);
  }

  function open(item, anchor, edge, depth = 0) {
    if (edge === "close") {
      close(true);
      return;
    }
    pendingFocus.current = { depth, edge };
    setChain(previous => [...previous.slice(0, depth), { key: item.key, anchor }]);
  }

  function back(depth) {
    if (depth === 0) {
      close(true);
      return;
    }
    pendingFocus.current = { depth: depth - 1, key: menus[depth].item.key };
    setChain(previous => previous.slice(0, depth));
  }

  function activate(item) {
    close();
    move(item.target, item.current);
  }

  function menuKey(event, depth) {
    const menu = event.currentTarget;
    const candidates = menuItems(menu);
    const item = event.target;
    const index = candidates.indexOf(item);
    const rtl = getComputedStyle(menu).direction === "rtl";
    const forward = rtl ? "ArrowLeft" : "ArrowRight";
    const backward = rtl ? "ArrowRight" : "ArrowLeft";
    let destination;
    switch (event.key) {
      case "ArrowDown": destination = candidates[(index + 1) % candidates.length]; break;
      case "ArrowUp": destination = candidates[(index + candidates.length - 1) % candidates.length]; break;
      case "Home": destination = candidates[0]; break;
      case "End": destination = candidates.at(-1); break;
      case "Escape": back(depth); break;
      case forward: if (item.getAttribute("aria-haspopup") === "menu") item.click(); break;
      case backward: if (depth > 0) back(depth); break;
      case " ":
        if (item.tagName !== "A") return;
        item.click();
        break;
      case "Tab":
        close(true);
        return;
      default: return;
    }
    event.preventDefault();
    if (destination) {
      if (menus.length > depth + 1) setChain(previous => previous.slice(0, depth + 1));
      destination.focus();
    }
  }

  function popup(depth) {
    const openFrame = menus[depth];
    const child = menus[depth + 1]?.item.key;
    return <PopupMenu frame={compact ? { item: openFrame.item, anchor: root.anchor } : openFrame} id={menuId(depth)}
      depth={depth} nested={!compact && depth > 0} onKeyDown={menuKey}
      back={compact && depth > 0 ? { title: t("console-menu-back"), activate: () => back(depth) } : undefined}>
      {item => <li role="none" key={item.key}>
        {item.items ? <>
          <button type="button" role="menuitem" tabIndex={-1} data-menu-key={item.key}
            aria-haspopup="menu" aria-expanded={child === item.key}
            aria-controls={child === item.key ? menuId(depth + 1) : undefined}
            data-current={item.current || undefined}
            onClick={event => open(item, event.currentTarget, "first", depth + 1)}>{item.title}</button>
          {child === item.key && !compact && popup(depth + 1)}
        </> : <a href={locationFor(item.target)} role="menuitem" tabIndex={-1} data-menu-key={item.key}
          aria-current={item.current ? "page" : undefined} onClick={event => pageClick(event, item, activate)}>{item.title}</a>}
      </li>}
    </PopupMenu>;
  }

  return <nav ref={nav} className="console-frame section-nav" aria-label={rootItem.title} onBlur={event => {
    if (root && event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) close();
  }}>
    <MenuButton item={rootItem} controls={menuId(menus.length - 1)} expanded={root?.item.key === rootMenuKey}
      className="menu-toggle nav-menu-button" open={open} />
    <ul className="page-list">
      {items.map(item => <li key={item.key}>
        {item.items ? <MenuButton item={item} expanded={root?.item.key === item.key} controls={menuId(0)}
          className="nav-menu-button" open={open} />
          : <a href={locationFor(item.target)} aria-current={item.current ? "page" : undefined}
            onClick={event => pageClick(event, item, activate)}>{item.title}</a>}
      </li>)}
    </ul>
    {root && popup(compact ? menus.length - 1 : 0)}
  </nav>;
}
