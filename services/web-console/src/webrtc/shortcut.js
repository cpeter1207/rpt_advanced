const preference = "rpt-console-ptt-shortcut"
const togglePreference = "rpt-console-ptt-toggle"
const defaultShortcut = "Control+Space"
const modifiers = [
  ["ctrlKey", "Control"], ["altKey", "Alt"], ["shiftKey", "Shift"], ["metaKey", "Meta"],
]
const reservedKeys = new Set([
  ...modifiers.map(([, name]) => name), "AltGraph", "Tab", "Escape", "Enter", "Dead", "Process", "Unidentified",
])

const navigationKey = /^(?:Space|Arrow(?:Left|Right|Up|Down)|Home|End|PageUp|PageDown|Backspace|Delete)$/u
const interactive = "button, a[href], summary, [role=button], [role=tab], [role=menuitem], [role=checkbox], [role=radio], [role=switch]"

function keyName(key) {
  if (key === " ") return "Space"
  if (key === "+") return "Plus"
  if (!key || reservedKeys.has(key)) return null
  if (/^\S$/u.test(key)) return key.toUpperCase()
  return /^[A-Za-z][A-Za-z0-9]{1,23}$/u.test(key) ? key : null
}

export function shortcutFromKey(event) {
  if (event.isComposing || event.getModifierState?.("AltGraph")) return null
  const key = keyName(event.key)
  if (!key) return null
  const pressed = modifiers.filter(([flag]) => event[flag]).map(([, name]) => name)
  return [...pressed, key].join("+")
}

export function readPreference(name) {
  try {
    return window.localStorage.getItem(name)
  } catch {
    return null
  }
}

export function writePreference(name, value) {
  try {
    if (value === null) window.localStorage.removeItem(name)
    else window.localStorage.setItem(name, value)
  } catch {
    // The current choice still works when storage is unavailable.
  }
}

export function loadShortcut() {
  const saved = readPreference(preference)
  if (saved === "") return saved
  if (saved && saved.length <= 48) {
    const keys = saved.split("+")
    const key = keys.pop()
    const prefix = modifiers.filter(([, name]) => keys.includes(name)).map(([, name]) => name)
    if (keyName(key) === key && keys.join("+") === prefix.join("+")) return saved
  }
  return defaultShortcut
}

export function storeShortcut(shortcut) { writePreference(preference, shortcut) }

export function loadToggleTalk() { return readPreference(togglePreference) === "true" }

export function storeToggleTalk(enabled) { writePreference(togglePreference, String(enabled)) }

export function createTalkHold(getSession) {
  let active
  function release(source, key, immediate) {
    if (!active || (source !== undefined && source !== active.source) ||
        (key !== undefined && key !== active.key)) return
    const { session } = active
    active = undefined
    session.stopTalk({ immediate })
  }
  return {
    start(source, key) {
      if (active) return false
      const session = getSession()
      if (!session?.startTalk()) return false
      active = { source, key, session }
      return true
    },
    owns(source) {
      return active?.source === source
    },
    forget(source) {
      if (active?.source === source) active = undefined
    },
    stop: (source, key) => release(source, key, false),
    cancel: (source, key) => release(source, key, true),
  }
}

export function watchShortcut(shortcut, hold) {
  const components = shortcut.split("+")
  components.pop()
  const requiredModifiers = modifiers.filter(([, name]) => components.includes(name))
  let heldKey

  function cancel() {
    heldKey = undefined
    hold.cancel()
  }

  function consume(event) {
    event.preventDefault()
    event.stopPropagation()
  }

  function keyDown(event) {
    const key = event.code || event.key
    if (key === heldKey) {
      consume(event)
      return
    }
    if (!shortcut || heldKey || event.repeat || event.defaultPrevented || document.hidden ||
        event.target?.isContentEditable ||
        event.target?.closest?.("input, textarea, select, [role=textbox], [role=combobox], [role=spinbutton]") ||
        shortcutFromKey(event) !== shortcut) return
    if (!requiredModifiers.length && navigationKey.test(shortcut) && event.target?.closest?.(interactive)) return
    if (!hold.start("shortcut", key)) return
    heldKey = key
    consume(event)
  }

  function keyUp(event) {
    const releasedKey = (event.code || event.key) === heldKey
    if (releasedKey) {
      consume(event)
      heldKey = undefined
    }
    if (releasedKey || requiredModifiers.some(([flag, name]) => !event[flag] || event.key === name)) {
      hold.stop("shortcut")
    }
  }

  function visibilityChanged() {
    if (document.hidden) cancel()
  }

  window.addEventListener("keydown", keyDown, true)
  window.addEventListener("keyup", keyUp, true)
  window.addEventListener("blur", cancel)
  document.addEventListener("visibilitychange", visibilityChanged)
  return () => {
    window.removeEventListener("keydown", keyDown, true)
    window.removeEventListener("keyup", keyUp, true)
    window.removeEventListener("blur", cancel)
    document.removeEventListener("visibilitychange", visibilityChanged)
    cancel()
  }
}
