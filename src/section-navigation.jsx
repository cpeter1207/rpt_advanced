import { useId, useRef, useState } from "react";
import { locationFor, viewsForScope } from "./navigation.js";

function Disclosure({ title, current, children }) {
  const id = useId();
  const control = useRef(null);
  const [expanded, setExpanded] = useState(false);
  return <li className="nav-branch" onKeyDown={event => {
    if (event.key !== "Escape" || !expanded) return;
    event.stopPropagation();
    event.preventDefault();
    setExpanded(false);
    control.current?.focus();
  }}>
    <button type="button" ref={control} className="nav-disclosure" data-current={current || undefined}
      aria-controls={id} aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>{title}</button>
    <ul id={id} className="nav-submenu" hidden={!expanded}>{children}</ul>
  </li>;
}

function PageLink({ target, current, children, move }) {
  return <li><a href={locationFor(target)} aria-current={current ? "page" : undefined} onClick={event => {
    if (event.button || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
    event.preventDefault();
    move(target, current);
  }}>{children}</a></li>;
}

function SettingsLink({ item, activeTask, activePart, parts, scope, move, t }) {
  const current = item.key === activeTask;
  const target = { view: "configuration", scope, task: item.key };
  const sections = parts[item.key];
  if (!sections?.length) return <PageLink target={target} current={current} move={move}>{item.title}</PageLink>;
  return <Disclosure title={item.title} current={current}>
    <PageLink target={target} current={current && !activePart} move={move}>{t("config-page-settings")}</PageLink>
    {sections.map(({ key, title }) => <PageLink key={key} target={{ ...target, part: key }} move={move}
      current={current && activePart === key}>{title}</PageLink>)}
  </Disclosure>;
}

function SettingsSection({ section, ...props }) {
  const buckets = new Map();
  for (const choice of section.choices) {
    const choices = buckets.get(choice.group) ?? [];
    choices.push(choice);
    buckets.set(choice.group, choices);
  }
  const links = choices => choices.map(item => <SettingsLink key={item.key} item={item} {...props} />);
  return <Disclosure title={section.title} current={section.choices.some(item => item.key === props.activeTask)}>
    {[...buckets].map(([group, choices]) => group
      ? <li key={group}><span className="nav-subheading">{props.t("config-group-" + group)}</span>
        <ul>{links(choices)}</ul></li>
      : links(choices))}
  </Disclosure>;
}

export function SectionNavigation({ t, view, scope, activeTask, activePart, sections, parts, hasAccounts, move,
  menuOpen, setMenuOpen }) {
  const toggle = useRef(null);
  return <nav className="console-frame section-nav" aria-label={t("console-menu")} onKeyDown={event => {
    if (event.key !== "Escape" || !menuOpen) return;
    event.preventDefault();
    setMenuOpen(false);
    toggle.current?.focus();
  }}>
    <button type="button" className="menu-toggle" ref={toggle} aria-expanded={menuOpen} aria-controls="console-pages"
      onClick={() => setMenuOpen(!menuOpen)}>{t("console-menu")}</button>
    <ul className="page-list" id="console-pages" data-open={menuOpen}>
      {viewsForScope(scope).map(name => name === "configuration"
        ? sections.map(section => <SettingsSection key={section.family} section={section} activeTask={activeTask}
          activePart={activePart} parts={parts} scope={scope} move={move} t={t} />)
        : (name !== "accounts" || hasAccounts) && <PageLink key={name} target={{ view: name, scope }}
          current={name === view} move={move}>{t(name === "overview" && scope === "site" ? "console-home" : "console-" + name)}</PageLink>)}
    </ul>
  </nav>;
}
