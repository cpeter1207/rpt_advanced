export const transmitRampMs = 20
const rampSeconds = transmitRampMs / 1000

/** Shape the live mono track without changing steady-state microphone gain. */
export function createTransmitAudio(context, stream, microphone) {
  const input = context.createMediaStreamSource(stream)
  const level = context.createGain()
  const output = context.createMediaStreamDestination()
  output.channelCount = 1
  const [track] = output.stream.getAudioTracks()
  const gain = level.gain
  gain.value = 0
  microphone.enabled = track.enabled = false
  try {
    input.connect(level).connect(output)
  } catch (error) {
    track.stop()
    throw error
  }
  let envelope = { start: 0, from: 0, to: 0 }

  function setLevel(now, value) {
    gain.cancelScheduledValues(now)
    gain.setValueAtTime(value, now)
  }

  function cut() {
    microphone.enabled = track.enabled = false
    const now = context.currentTime
    setLevel(now, 0)
    envelope = { start: now, from: 0, to: 0 }
  }

  return {
    track,
    get running() { return context.state === "running" },
    resume() {
      if (context.state !== "running") void context.resume().catch(() => {})
    },
    enable() { microphone.enabled = track.enabled = true },
    rampTo(to) {
      const now = context.currentTime
      // Preserve the current level if a new press reverses an unfinished fade.
      const progress = Math.max(0, Math.min(1, (now - envelope.start) / rampSeconds))
      const from = envelope.from + (envelope.to - envelope.from) * progress
      setLevel(now, from)
      gain.linearRampToValueAtTime(to, now + rampSeconds)
      envelope = { start: now, from, to }
    },
    cut,
    close() {
      cut()
      track.stop()
      input.disconnect()
      level.disconnect()
      void context.close().catch(() => {})
    },
  }
}
