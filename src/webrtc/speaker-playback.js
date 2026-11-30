import { useCallback, useEffect, useRef, useState } from "react"

function usesIPhoneWebKit() {
  const agent = globalThis.navigator?.userAgent ?? ""
  return /\b(iPhone|iPad|iPod)\b/u.test(agent) && agent.includes("AppleWebKit")
}

// The destination track is local, so it does not use WebKit's incoming WebRTC
// mixer, which can override the chosen iPhone output (WebKit bug 320087).
export function useSpeakerPlayback(input, speakerSelected) {
  const active = useRef(null)
  const [output, setOutput] = useState(null)
  const handsetWebKit = usesIPhoneWebKit()

  const resume = useCallback(() => {
    const context = active.current?.context
    if (context && context.state !== "running") void context.resume().catch(() => {})
  }, [])

  const stop = useCallback(() => {
    const bridge = active.current
    if (!bridge) return
    active.current = null
    const { context, source, level, stream, update } = bridge
    context.removeEventListener("statechange", update)
    source.disconnect()
    level.disconnect()
    for (const track of stream.getTracks()) track.stop()
    void context.close().catch(() => {})
    setOutput(null)
  }, [])

  useEffect(() => {
    if (!input || !speakerSelected || !handsetWebKit || typeof globalThis.AudioContext !== "function") return
    let context, source, level, destination
    try {
      context = new AudioContext()
      source = context.createMediaStreamSource(input)
      level = context.createGain()
      destination = context.createMediaStreamDestination()
      destination.channelCount = 1
      source.connect(level).connect(destination)
    } catch {
      for (const track of destination?.stream.getTracks() ?? []) track.stop()
      if (context) void context.close().catch(() => {})
      return
    }

    const bridge = { context, source, level, stream: destination.stream, update }
    function update() {
      if (active.current !== bridge) return
      const running = context.state === "running"
      setOutput({ input, bridge: running ? bridge : null, waiting: !running && context.state !== "closed" })
    }
    active.current = bridge
    context.addEventListener("statechange", update)
    update()
    resume()
    return stop
  }, [handsetWebKit, input, resume, speakerSelected, stop])

  const current = speakerSelected && output?.input === input ? output : null
  return { bridge: current?.bridge, waiting: current?.waiting, resume, stop, handsetWebKit }
}
