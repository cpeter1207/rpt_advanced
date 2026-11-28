/** Observe only devices exposed to this document. Enumeration does not open a capture stream. */
export function watchAudioDevices(media, update) {
  let revision = 0
  async function refresh() {
    const current = ++revision
    let devices = []
    try {
      devices = await media?.enumerateDevices?.() ?? []
    } catch {
      // The default routes still work when device enumeration is restricted.
    }
    if (current === revision) update(devices.filter(device =>
      (device.kind === "audioinput" || device.kind === "audiooutput") &&
      device.deviceId && device.deviceId !== "default"))
  }
  media?.addEventListener?.("devicechange", refresh)
  refresh()
  return () => {
    revision++
    media?.removeEventListener?.("devicechange", refresh)
  }
}

/** Invoke the native picker directly from the operator gesture when no device was supplied. */
export async function routeSpeaker(element, media, device) {
  const selected = device ?? await media.selectAudioOutput()
  await element.setSinkId(selected.deviceId)
  return selected
}
