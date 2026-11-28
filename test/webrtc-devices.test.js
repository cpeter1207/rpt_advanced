import assert from "node:assert/strict"
import test from "node:test"
import { watchAudioDevices, routeSpeaker } from "../src/webrtc/devices.js"

test("enumeration publishes the latest visible audio choices and ignores retired results", async () => {
  const requests = []
  const media = Object.assign(new EventTarget(), { enumerateDevices() {
    const request = Promise.withResolvers()
    requests.push(request)
    return request.promise
  } })
  const updates = []
  const stop = watchAudioDevices(media, devices => updates.push(devices))
  media.dispatchEvent(new Event("devicechange"))
  const input = { kind: "audioinput", deviceId: "usb", label: "Headset" }
  const output = { kind: "audiooutput", deviceId: "out", label: "" }
  requests[1].resolve([input, output, { kind: "videoinput", deviceId: "cam" },
    { kind: "audioinput", deviceId: "" }, { kind: "audiooutput", deviceId: "default" }])
  requests[0].resolve([])
  await new Promise(setImmediate)
  assert.deepEqual(updates, [[input, output]])
  media.dispatchEvent(new Event("devicechange"))
  stop()
  requests[2].resolve([input])
  media.dispatchEvent(new Event("devicechange"))
  await new Promise(setImmediate)
  assert.equal(requests.length, 3)
  assert.equal(updates.length, 1)
})

test("unavailable or denied enumeration leaves the system default available", async () => {
  for (const media of [undefined, { enumerateDevices() { throw new Error("blocked") } }]) {
    const updates = []
    const stop = watchAudioDevices(media, devices => updates.push(devices))
    await new Promise(setImmediate)
    assert.deepEqual(updates, [[]])
    stop()
  }
})

test("speaker routing applies the permitted device or system default and surfaces refusal", async () => {
  const routed = []
  const element = { async setSinkId(id) { routed.push(id) } }
  const chosen = { deviceId: "headset", label: "Headphones" }
  let prompts = 0
  const media = { async selectAudioOutput() { prompts++; return chosen } }
  assert.equal(await routeSpeaker(element, media), chosen)
  await routeSpeaker(element, undefined, { deviceId: "other" })
  await routeSpeaker(element, media, { deviceId: "" })
  assert.deepEqual(routed, ["headset", "other", ""])
  assert.equal(prompts, 1)
  await assert.rejects(routeSpeaker(element, { async selectAudioOutput() { throw new Error("denied") } }), /denied/)
  assert.deepEqual(routed, ["headset", "other", ""])
  await assert.rejects(routeSpeaker({ async setSinkId() { throw new Error("unplugged") } }, media, chosen), /unplugged/)
})
