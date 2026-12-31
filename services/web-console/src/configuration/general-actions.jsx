import { ControlIcon } from "../icons.jsx";
import { createContext, useCallback, useReducer, useRef, useState } from 'react';

export const GeneralActions = createContext(null);

/** Coordinate the two advertised General resources while each editor owns its draft and receipt. */
export function GeneralEditors({ children, t }) {
  const [editors] = useState(() => new Map());
  const [, refresh] = useReducer(value => value + 1, 0);
  const register = useCallback((profile, actions) => {
    editors.set(profile, actions);
    refresh();
    return () => { editors.delete(profile); refresh(); };
  }, [editors]);
  const [saving, setSaving] = useState(false);
  const [removalHost, setRemovalHost] = useState(null);
  const running = useRef(false);
  const lastWrite = useRef(null);
  const currentSections = () => [...editors.values()].map(ref => ref.current);
  const sections = currentSections();
  const dirty = sections.filter(section => section.dirty);
  const canSave = dirty.length > 0 && dirty.every(section => !section.blocked);

  async function save() {
    const pending = currentSections().filter(section => section.dirty);
    if (running.current || !pending.length || !pending.every(section => !section.blocked && section.validate())) return;
    running.current = true;
    setSaving(true);
    try {
      // The interface device must be ready before changing the rig backend.
      // Metadata still precedes general radio settings regardless of HAL read order.
      for (const section of pending.sort((a, b) => a.order - b.order)) {
        const previous = lastWrite.current;
        const revision = await section.save(previous?.section !== section.url ? previous?.revision : undefined);
        if (!revision) break;
        lastWrite.current = { section: section.url, revision };
      }
    } finally {
      running.current = false;
      setSaving(false);
    }
  }

  return <GeneralActions.Provider value={{ register, save, saving, removalHost }}>
    {children}
    {sections.length > 0 && <form className="config-settings-editor" onSubmit={event => {
      event.preventDefault();
      void save();
    }}>
      <button type="submit" aria-disabled={saving || !canSave}><ControlIcon name="save" />{t('config-saved-submit')}</button>{' '}
      <button type="button" disabled={saving || !sections.some(section => section.canReset)}
        onClick={() => currentSections().filter(section => section.canReset).forEach(section => section.reset())}>
        <ControlIcon name="reset" />{t('config-reset-defaults')}
      </button>{' '}
      <button type="button" disabled={saving} onClick={() => currentSections().forEach(section => section.discard())}>
        <ControlIcon name="discard" />{t('config-discard')}
      </button>
    </form>}
    <div ref={setRemovalHost} />
  </GeneralActions.Provider>;
}
