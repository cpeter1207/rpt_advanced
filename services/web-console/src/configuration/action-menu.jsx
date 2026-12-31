import { ControlIcon } from "../icons.jsx";
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { menuItems, PopupMenu } from '../section-navigation.jsx';

export function ActionMenu({ title, name, items, t }) {
  if (items.length === 0) return null;
  if (items.length === 1) {
    const [item] = items;
    return <button type="button" disabled={item.disabled}
      aria-label={name ? t('config-account-direct-action', { action: item.label, name }) : undefined}
      aria-haspopup={item.dialog ? 'dialog' : undefined} onClick={item.activate}>
      <ControlIcon name={item.icon ?? item.key} />{item.label}</button>;
  }
  return <ActionPopup {...{ title, items, t }} />;
}

export function ActionPopup({ title, items, t }) {
  const [open, setOpen] = useState(null);
  const root = useRef(null);
  const button = useRef(null);
  const id = useId();
  const close = () => {
    button.current?.focus();
    setOpen(null);
  };
  useLayoutEffect(() => {
    if (!open) return;
    const choices = menuItems(button.current.ownerDocument.getElementById(id));
    choices.at(open === 'last' ? -1 : 0)?.focus();
  }, [id, open]);
  useEffect(() => {
    if (!open) return;
    const element = root.current;
    const outside = event => { if (!element.contains(event.target)) setOpen(null); };
    element.ownerDocument.addEventListener('pointerdown', outside);
    return () => element.ownerDocument.removeEventListener('pointerdown', outside);
  }, [open]);
  const keys = event => {
    const choices = menuItems(event.currentTarget);
    const index = choices.indexOf(event.target);
    switch (event.key) {
      case 'ArrowDown': choices[(index + 1) % choices.length]?.focus(); break;
      case 'ArrowUp': choices[(index + choices.length - 1) % choices.length]?.focus(); break;
      case 'Home': choices[0]?.focus(); break;
      case 'End': choices.at(-1)?.focus(); break;
      case 'Escape': close(); break;
      case 'Tab': close(); return;
      default: return;
    }
    event.preventDefault();
    event.stopPropagation();
  };
  return <div ref={root} className="account-action-menu" onBlur={event => {
    if (!event.currentTarget.contains(event.relatedTarget)) setOpen(null);
  }}>
    <button type="button" ref={button} aria-label={title} aria-haspopup="menu" aria-expanded={Boolean(open)}
      aria-controls={open ? id : undefined} onClick={() => setOpen(value => value ? null : 'first')}
      onKeyDown={event => {
        if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
        event.preventDefault();
        setOpen(event.key === 'ArrowUp' ? 'last' : 'first');
      }}><ControlIcon name="more" />{t('config-account-actions')}</button>
    {open && <PopupMenu id={id} frame={{ anchor: button.current, item: { title, items } }}
      onKeyDown={keys}>{item => <li key={item.key} role="none">
        <button type="button" role="menuitem" tabIndex={-1} aria-disabled={item.disabled || undefined}
          aria-haspopup={item.dialog ? 'dialog' : undefined} onClick={() => {
            if (item.disabled) return;
            close();
            item.activate();
          }}><ControlIcon name={item.icon ?? item.key} />{item.label}</button>
      </li>}</PopupMenu>}
  </div>;
}
