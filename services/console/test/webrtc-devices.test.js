import assert from "node:assert/strict"
import test from "node:test"
import { watchAudioDevices, routeSpeaker, speakerphone } from "../src/webrtc/devices.js"

test("enumeration publishes the latest visible audio choices and ignores retired results", async () => {
  const requests = []
  const media = Object.assign(new EventTarget(), { enumerateDevices() {
    const request = Promise.withResolvers()
    requests.push(request)
    return request.promise
  } })
  const updates = []
  const { stop } = watchAudioDevices(media, devices => updates.push(devices))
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

test("a passive refresh waits for the Connect gesture's enumeration", async () => {
  const requests = []
  const media = { enumerateDevices() {
    const request = Promise.withResolvers()
    requests.push(request)
    return request.promise
  } }
  const updates = []
  const watcher = watchAudioDevices(media, (_devices, _defaultOutput, preparing) => updates.push(preparing))
  const priority = watcher.refresh(true)
  await watcher.refresh()
  assert.equal(requests.length, 2)
  requests[1].resolve([])
  await priority
  assert.deepEqual(updates, [true])
  assert.equal(requests.length, 3)
  requests[2].resolve([])
  requests[0].resolve([])
  await new Promise(setImmediate)
  watcher.stop()
  assert.deepEqual(updates, [true, false])
})

test("unavailable or denied enumeration leaves the system default available", async () => {
  for (const media of [undefined, { enumerateDevices() { throw new Error("blocked") } }]) {
    const updates = []
    const { stop } = watchAudioDevices(media, devices => updates.push(devices))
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

const receiver = { deviceId: "phone-receiver", groupId: "receiver", label: "Receiver" }
const speaker = { deviceId: "phone-speaker", groupId: "speaker", label: "Speaker" }
const headphones = { deviceId: "headphones", groupId: "external", label: "Headphones" }
const defaultOutput = device => ({ ...device, deviceId: "default" })

test("an exposed handset receiver and loudspeaker select the loudspeaker", () => {
  assert.equal(speakerphone([receiver, speaker]), speaker)
  assert.equal(speakerphone([receiver, speaker, headphones], defaultOutput(receiver)), speaker)
  assert.equal(speakerphone([receiver, speaker, headphones], { label: "Default - Receiver" }), speaker)
  assert.equal(speakerphone([receiver, speaker], defaultOutput(speaker)), speaker)
  assert.equal(speakerphone([receiver, speaker, headphones], { label: "", groupId: "receiver" }), speaker)
})

test("speakerphone selection leaves external and ambiguous outputs alone", () => {
  assert.equal(speakerphone([receiver, speaker, headphones], defaultOutput(headphones)), undefined)
  assert.equal(speakerphone([receiver, speaker, headphones], { label: "", groupId: "other" }), undefined)
  assert.equal(speakerphone([receiver, speaker, headphones]), undefined)
  assert.equal(speakerphone([receiver, speaker, { ...speaker, deviceId: "another-speaker" }]), undefined)
  assert.equal(speakerphone([speaker]), undefined)
  assert.equal(speakerphone([receiver, { ...speaker, label: "Desk speaker" }]), undefined)
})
