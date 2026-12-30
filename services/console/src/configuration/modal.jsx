import { useEffect, useId, useRef } from 'react';
import { createPortal } from 'react-dom';
import './modal.css';

/** Use the native modal focus boundary and return focus to the invoking control. */
export function SettingsModal({ title, onClose, children, t, container }) {
  const heading = useId();
  const dialog = useRef(null);
  useEffect(() => {
    const element = dialog.current;
    const invoker = element.ownerDocument.activeElement;
    element.showModal();
    element.firstElementChild?.focus();
    return () => {
      element.close();
      if (invoker?.isConnected) invoker.focus();
    };
  }, []);
  return createPortal(<dialog className="config-dialog" ref={dialog} aria-labelledby={heading}
    onCancel={event => { event.preventDefault(); onClose(); }} onSubmit={event => event.stopPropagation()}>
    <h2 id={heading} tabIndex={-1}>{title}</h2>
    {children}
    <button type="button" onClick={onClose}>{t('config-close-dialog')}</button>
  </dialog>, container ?? document.body);
}
