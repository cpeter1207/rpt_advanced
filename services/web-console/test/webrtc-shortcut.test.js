import assert from "node:assert/strict"
import test from "node:test"
import { createTalkHold, loadShortcut, shortcutFromKey, storeShortcut, watchShortcut } from "../src/webrtc/shortcut.js"

function radioPage(t) {
  const settings = new Map()
  const page = Object.assign(new EventTarget(), { hidden: false })
  const host = Object.assign(new EventTarget(), { localStorage: {
    getItem: name => settings.get(name) ?? null,
    setItem: (name, value) => settings.set(name, value),
    removeItem: name => settings.delete(name),
  } })
  globalThis.document = page
  globalThis.window = host
  const calls = []
  const session = {
    startTalk() { calls.push("start"); return true },
    stopTalk() { calls.push("stop") },
  }
  let stopWatching
  t.after(() => {
    stopWatching?.()
    delete globalThis.window
    delete globalThis.document
  })
  return {
    host, calls,
    open(talk = session) {
      stopWatching = watchShortcut(loadShortcut(), createTalkHold(() => talk))
    },
    key(type, key, modifiers) {
      return host.dispatchEvent(Object.assign(new Event(type, { cancelable: true }), { key, ...modifiers }))
    },
    visibility(hidden) {
      page.hidden = hidden
      page.dispatchEvent(new Event("visibilitychange"))
    },
  }
}

test("a saved shortcut releases when the tab hides and key repeat cannot restart talk on return", t => {
  const page = radioPage(t)
  storeShortcut("Alt+K")
  page.open()
  const chord = { altKey: true, code: "KeyK" }
  page.key("keydown", "k", chord)
  assert.deepEqual(page.calls, ["start"])
  page.visibility(true)
  assert.deepEqual(page.calls, ["start", "stop"])
  page.key("keydown", "k", chord)
  page.visibility(false)
  page.key("keydown", "k", { ...chord, repeat: true })
  page.key("keyup", "k", chord)
  assert.deepEqual(page.calls, ["start", "stop"])
  page.key("keydown", "k", chord)
  page.key("keyup", "k", chord)
  assert.deepEqual(page.calls, ["start", "stop", "start", "stop"])
})

test("a recorded function key survives reopening and releases push-to-talk on keyup", t => {
  const page = radioPage(t)
  const shortcut = shortcutFromKey({ key: "F8", code: "F8" })
  assert.equal(shortcut, "F8")
  storeShortcut(shortcut)
  page.open()
  assert.equal(page.key("keydown", "F8", { code: "F8" }), false)
  assert.equal(page.key("keydown", "F8", { code: "F8", repeat: true }), false)
  assert.deepEqual(page.calls, ["start"])
  assert.equal(page.key("keyup", "F8", { code: "F8" }), false)
  assert.deepEqual(page.calls, ["start", "stop"])
})

test("disabling a recorded shortcut stays disabled on reopening the Radio page", t => {
  const page = radioPage(t)
  storeShortcut("Alt+K")
  assert.equal(loadShortcut(), "Alt+K")
  storeShortcut("")
  page.open()
  assert.equal(loadShortcut(), "")
  for (const [key, modifiers] of [["k", { altKey: true }], [" ", { ctrlKey: true }]]) {
    assert.equal(page.key("keydown", key, modifiers), true, "ordinary input remains available")
    page.key("keyup", key, modifiers)
  }
  assert.deepEqual(page.calls, [])
})

test("unavailable preference storage leaves the default shortcut usable", t => {
  const page = radioPage(t)
  Object.defineProperty(page.host, "localStorage", { get() { throw new DOMException("Blocked", "SecurityError") } })
  storeShortcut("Alt+K")
  assert.equal(loadShortcut(), "Control+Space")
  page.open()
  page.key("keydown", " ", { ctrlKey: true })
  page.key("keyup", " ", { ctrlKey: true })
  assert.deepEqual(page.calls, ["start", "stop"])
})

test("shortcut preferences distinguish plus, invalid keys, and clearing a saved shortcut", t => {
  radioPage(t)
  assert.equal(shortcutFromKey({ key: "+", shiftKey: true }), "Shift+Plus")
  assert.equal(shortcutFromKey({ key: "k", getModifierState: name => name === "AltGraph" }), null)
  assert.equal(shortcutFromKey({ key: "!invalid" }), null)
  assert.equal(shortcutFromKey({ key: "Enter" }), null)
  for (const obsolete of ["Shift+Control+K", "Alt+Enter"]) {
    storeShortcut(obsolete)
    assert.equal(loadShortcut(), "Control+Space")
  }
  storeShortcut("Alt+K")
  storeShortcut(null)
  assert.equal(loadShortcut(), "Control+Space")
})

test("unmodified PTT keys leave keyboard controls operable and ignore requests the radio refuses", t => {
  const page = radioPage(t)
  const calls = []
  storeShortcut("Space")
  page.open({ startTalk() {
    calls.push("attempted")
    return false
  } })
  const dispatch = (target, key, code) => {
    const event = Object.assign(new Event("keydown", { cancelable: true }), { key, code })
    Object.defineProperty(event, "target", { value: target })
    return page.host.dispatchEvent(event)
  }
  assert.equal(dispatch({ closest: selector => selector.startsWith("button") }, " ", "Space"), true)
  assert.deepEqual(calls, [])
  assert.equal(dispatch(null, " ", "Space"), true)
  assert.deepEqual(calls, ["attempted"])
})
