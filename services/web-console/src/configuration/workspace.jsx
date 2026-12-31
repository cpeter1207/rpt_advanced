import { useId, useLayoutEffect, useRef, useState } from 'react';
import { describePort } from '../navigation.js';
import { ControlIcon } from '../icons.jsx';
import { SettingsSearch } from './settings-search.jsx';
import './workspace.css';

const sidebarMinimum = 520;

function SettingButton({ title, task, target, scope, currentScope, currentTask, currentPart, select }) {
  const current = (target.scope ?? scope) === currentScope && task === currentTask && target.part === currentPart;
  const id = ['settings-choice', target.scope ?? scope, target.view ?? task, target.part].filter(Boolean).join('-');
  return <button id={id} type="button" aria-current={current ? 'page' : undefined}
    onClick={() => select(target, id)}>{title}</button>;
}

function SettingsChoices({ choices, parts, ...navigation }) {
  return <ul className="port-settings-choices">
    {choices.map(choice => {
      const target = choice.target ?? { task: choice.key };
      const children = (choice.parts ?? parts[choice.key] ?? []).filter(item => item.key !== 'settings');
      return <li key={choice.key}>
        <SettingButton title={choice.title} task={choice.key} target={target} {...navigation} />
        {children.length > 0 && <ul className="port-settings-related">
          {children.map(item => <li key={item.key}>
            <SettingButton title={item.title} task={choice.key} target={{ ...target, part: item.key }} {...navigation} />
          </li>)}
        </ul>}
      </li>;
    })}
  </ul>;
}

function Categories({ sections, parts, scope, currentScope, currentTask, currentPart, select, ports, portsOpen, setPortsOpen, addPort, t }) {
  const listId = useId();
  return <nav className="port-settings-categories" aria-label={t('config-workspace-categories')}>
    {sections.map(({ family, icon = family, title, choices }) => {
      const visible = choices.filter(choice => choice.key !== 'permanent-groups');
      if (!visible.length) return null;
      const categories = new Map();
      for (const choice of visible) {
        if (!categories.has(choice.group)) categories.set(choice.group, []);
        categories.get(choice.group).push(choice);
      }
      const buttons = choices => <SettingsChoices {...{ choices, parts, scope, currentScope, currentTask, currentPart, select }} />;
      return <div className="port-settings-category" key={family}>
        <h2><ControlIcon name={icon} />{title}</h2>
        {[...categories].map(([group, choices]) => group ? <div className="port-settings-subcategory" key={group}>
          <h3>{t('config-group-' + group)}</h3>
          {buttons(choices)}
        </div> : <div key="direct">{buttons(choices)}</div>)}
      </div>;
    })}
    {(addPort || ports.length > 0) && <div className="port-settings-category">
      <h2><button type="button" aria-expanded={portsOpen} aria-controls={listId}
        onClick={() => setPortsOpen(!portsOpen)}><ControlIcon name={portsOpen ? 'up' : 'down'} />{t('config-workspace-ports')}</button></h2>
      <ul id={listId} className="port-settings-choices" hidden={!portsOpen}>
        {addPort && <li><button type="button" id="settings-port-add" onClick={addPort}>{t('console-add-port')}</button></li>}
        {ports.map(resource => {
          const { id, name } = describePort(resource);
          const control = 'settings-port-' + id;
          return <li key={id}><button type="button" id={control} aria-current={currentScope === id && currentTask === 'metadata' ? 'page' : undefined}
            onClick={() => select({ scope: id, task: 'metadata' }, control)}><bdi>{name ?? t('console-unnamed-port')}</bdi></button></li>;
        })}
      </ul>
    </div>}
  </nav>;
}

function stationFirst(sections, t) {
  const general = sections.find(section => section.family === 'general');
  if (!general) return sections;
  const station = sections.find(section => section.family === 'automation');
  return [
    { family: 'automation', title: t('config-task-tab-automation'),
      choices: [...general.choices, ...(station?.choices ?? [])] },
    ...sections.filter(section => !['general', 'automation'].includes(section.family)),
  ];
}

/** Keep navigation and the editor in place when changing settings pages. */
export function SettingsWorkspace({ api, entry, owner, site, scope, sections: menu, parts, t, label,
  currentScope, task, part, select, back, hasPrevious, returnControl, ports = [], addPort, visible, children }) {
  const layout = useRef(null);
  const controls = useRef(null);
  const categoryDisclosure = useRef(null);
  const wasVisible = useRef(false);
  const [compact, setCompact] = useState(() => window.innerWidth < sidebarMinimum);
  const [categoriesOpen, setCategoriesOpen] = useState(true);
  const [portsOpen, setPortsOpen] = useState(false);
  const sections = stationFirst(menu, t);
  useLayoutEffect(() => {
    const element = layout.current;
    const measure = width => { if (width > 0) setCompact(width < sidebarMinimum); };
    measure(element.clientWidth);
    const observer = new ResizeObserver(entries => measure(entries[0].contentRect.width));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => {
    if (visible && !wasVisible.current) {
      setCategoriesOpen(true);
      setPortsOpen(false);
    }
    wasVisible.current = visible;
  }, [visible]);
  useLayoutEffect(() => {
    if (!visible || !returnControl) return;
    setCategoriesOpen(true);
    if (returnControl.startsWith('settings-port-')) setPortsOpen(true);
    const frame = requestAnimationFrame(() => {
      const invoker = document.getElementById(returnControl);
      (invoker ?? categoryDisclosure.current.querySelector('summary')).focus();
    });
    return () => cancelAnimationFrame(frame);
  }, [visible, returnControl]);
  const selectSetting = (target, control) => {
    // Close immediately even if the native open event is still queued.
    categoryDisclosure.current.open = false;
    setCategoriesOpen(false);
    select(target, control);
  };

  return <div ref={layout} className="port-settings-workspace" data-compact={compact || undefined}>
    <SettingsSearch {...{ api, entry, owner, site, scope, sections, parts, t, label }} select={selectSetting}>
      {({ search, results, clear }) => {
        const choose = (target, control) => {
          clear();
          selectSetting(target, control);
        };
        const goBack = () => {
          if (results != null) {
            clear();
            controls.current.querySelector('input[type="search"]')?.focus();
          } else if (part && !hasPrevious) choose({ task, scope: currentScope });
          else back();
        };
        const categories = <Categories {...{ sections, parts, scope, currentScope, ports, portsOpen, setPortsOpen, addPort, t }}
          currentTask={task} currentPart={part} select={choose} />;
        return <>
          <div className="port-settings-header" ref={controls}>
            <button type="button" onClick={goBack}><ControlIcon name="back" />{t('config-workspace-back')}</button>
            {search}
          </div>
          <div className="port-settings-grid">
            <details className="port-settings-disclosure" ref={categoryDisclosure} open={categoriesOpen}
              onToggle={event => setCategoriesOpen(event.currentTarget.open)}>
              <summary>{t('config-workspace-categories')}</summary>
              {categories}
            </details>
            <div className="port-settings-content">
              {results}
              <div hidden={results != null}>{children}</div>
            </div>
          </div>
        </>;
      }}
    </SettingsSearch>
  </div>;
}
