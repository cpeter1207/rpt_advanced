export const rawMicrophoneAudio = Object.freeze({
  autoGainControl: false,
  echoCancellation: false,
  noiseSuppression: false,
  voiceIsolation: false,
})

/** Observe only devices exposed to this document. Enumeration does not open a capture stream. */
export function watchAudioDevices(media, update) {
  let revision = 0
  let priorityPending = false
  let refreshPending = false
  async function refresh(prepare = false, priority = prepare) {
    // Safari carries a media gesture through enumeration. Passive refreshes
    // must not retire the result that can perform the route change.
    if (priorityPending && !priority) {
      refreshPending = true
      return
    }
    const current = ++revision
    priorityPending = priority
    let devices = []
    try {
      devices = await media?.enumerateDevices?.() ?? []
    } catch {
      // The default routes still work when device enumeration is restricted.
    }
    if (current !== revision) return
    priorityPending = false
    const visible = devices.filter(device =>
      (device.kind === "audioinput" || device.kind === "audiooutput") &&
      device.deviceId && device.deviceId !== "default")
    update(visible, devices.find(device => device.kind === "audiooutput" && device.deviceId === "default"),
      prepare, priority && !prepare)
    if (refreshPending) {
      refreshPending = false
      void refresh()
    }
  }
  const change = () => refresh(false, true)
  media?.addEventListener?.("devicechange", change)
  refresh()
  return { refresh, stop() {
    revision++
    media?.removeEventListener?.("devicechange", change)
  } }
}

export function handsetSpeaker(outputs) {
  const speaker = /^(?:(?:built-in|iphone) )?(?:speaker|speakerphone)$/iu
  const speakers = outputs.filter(device => speaker.test(device.label.trim()))
  if (speakers.length === 1) return speakers[0]
}

/** Automatic selection needs a distinct earpiece and loudspeaker. */
export function speakerphone(outputs, defaultOutput) {
  const receiver = /^(?:(?:built-in|iphone) )?(?:receiver|earpiece)$/iu
  const receivers = outputs.filter(device => receiver.test(device.label.trim()))
  const speaker = handsetSpeaker(outputs)
  if (receivers.length !== 1 || !speaker) return
  if (defaultOutput) {
    const label = defaultOutput.label.trim().toLowerCase()
    const named = outputs.filter(device => {
      const deviceLabel = device.label.trim().toLowerCase()
      return deviceLabel && (label === deviceLabel || label.endsWith(" - " + deviceLabel))
    })
    const matches = named.length ? named : outputs.filter(device => defaultOutput.groupId && defaultOutput.groupId === device.groupId)
    if (!matches.length || matches.some(device => device !== receivers[0] && device !== speaker)) return
  } else if (outputs.length !== 2) return
  return speaker
}

/** Invoke the native picker directly from the operator gesture when no device was supplied. */
export async function routeSpeaker(element, media, device) {
  const selected = device ?? await media.selectAudioOutput()
  await element.setSinkId(selected.deviceId)
  return selected
}
