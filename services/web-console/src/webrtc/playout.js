import { coordinate, isSsrc } from "./talk.js"

const WRAP = 1n << 32n
// The controller sends one 20 ms Opus packet at 48 kHz. A wider
// RTP stride may have an unobserved or concealed packet in the middle.
const OPUS_PACKET_SAMPLES = 960n
const MAX_OBSERVATION_GAP_MS = 100
const DELIVERY_LIFETIME = 250
const MAX_PENDING = 32
const UNALIGNED = Object.freeze({ quality: "unaligned" })
const PENDING = Object.freeze({ quality: "pending" })
const STALE = Object.freeze({ quality: "stale" })

/** Select the 32-bit RTP cycle nearest an established extended timestamp. */
export function unwrap(raw, near) {
  let position = near - near % WRAP + BigInt(raw)
  if (position - near > WRAP / 2n) position -= WRAP
  if (near - position > WRAP / 2n) position += WRAP
  return position
}

function sameAnchor(a, b) {
  return a?.binding === b?.binding && a?.epoch === b?.epoch && a?.ssrc === b?.ssrc &&
    a?.source_generation === b?.source_generation && a?.source_sample === b?.source_sample &&
    a?.rtp_timestamp === b?.rtp_timestamp
}

/** Browser track delivery correlation from server sample spans and observed RTP.
 * No wall clock, network delay, or speaker clock enters this mapping. */
export class PlayoutTimeline {
  #receiver
  #anchor
  #graph
  #recent
  #eligible
  #freshAfter = -Infinity
  #unsupported = false
  #windows = new Map()

  track(receiver) {
    if (this.#receiver !== receiver) {
      if (this.#receiver) this.clear()
      this.#receiver = receiver
    }
  }

  clear() {
    if (this.#anchor) this.resetSamples()
    this.#anchor = this.#graph = undefined
  }

  resetSamples(now = performance.now()) {
    // The receiver can still report packets delivered before this reset.
    this.#freshAfter = Math.max(this.#freshAfter, now, this.#recent?.timestamp ?? -Infinity)
    this.#recent = this.#eligible = undefined
    this.#unsupported = false
    this.#windows.clear()
  }

  bind(reference) {
    if (!reference?.binding || !isSsrc(reference.ssrc) ||
        ["epoch", "source_generation", "source_sample", "rtp_timestamp"].some(
          key => coordinate(reference[key]) === undefined)) return
    const current = this.#anchor
    if (current && coordinate(reference.epoch) <= coordinate(current.epoch)) return
    this.clear()
    this.#anchor = reference
  }

  observe(now) {
    const anchor = this.#anchor
    if (!anchor || typeof this.#receiver?.getSynchronizationSources !== "function") return
    let sources
    try {
      sources = this.#receiver.getSynchronizationSources()
    } catch {
      // A failed observation is invalidated below.
    }
    // Sources are newest first and include cached SSRCs from prior audio.
    const source = sources?.[0]
    if (sources?.length === 0 && !this.#recent) return
    if (source?.source !== anchor.ssrc || !isSsrc(source.rtpTimestamp) || !Number.isFinite(source.timestamp)) {
      this.resetSamples(now)
      this.#unsupported = true
      return
    }
    // Browsers report packet delivery on either the epoch or performance timeline.
    const timestamp = source.timestamp >= performance.timeOrigin
      ? source.timestamp - performance.timeOrigin : source.timestamp
    if (timestamp <= this.#freshAfter || now - timestamp > DELIVERY_LIFETIME) return
    this.#unsupported = false
    const prior = this.#recent
    if (prior && timestamp <= prior.timestamp) return
    const rtp = unwrap(source.rtpTimestamp, prior?.rtp ?? coordinate(anchor.rtp_timestamp))
    if (prior && rtp <= prior.rtp) return
    this.#recent = { rtp, timestamp }
    for (const [end, window] of this.#windows) {
      if (!window.state && rtp >= end) {
        if (now - window.at > DELIVERY_LIFETIME || !prior || prior.rtp > end ||
            rtp - prior.rtp > OPUS_PACKET_SAMPLES || timestamp - prior.timestamp > MAX_OBSERVATION_GAP_MS) {
          window.state = STALE
          continue
        }
        const fraction = Number(end - prior.rtp) / Number(rtp - prior.rtp)
        window.state = {
          quality: "aligned", reading: window.reading,
          delivery: prior.timestamp + fraction * (timestamp - prior.timestamp),
        }
        if (!this.#eligible || end > this.#eligible.end) this.#eligible = { end, state: window.state }
      }
    }
  }

  meter(reading, graph, now = performance.now()) {
    const anchor = this.#anchor
    if (!anchor || typeof this.#receiver?.getSynchronizationSources !== "function") return UNALIGNED
    const generation = coordinate(graph?.graph_generation)
    if (generation !== undefined && this.#graph !== undefined && generation < this.#graph) return STALE

    const matchesAnchor = value => value?.quality === "valid" && value.track === "audio" &&
      value.direction === "egress" && value.binding === anchor.binding && sameAnchor(value.anchor, anchor)
    if (generation === undefined || graph.sample_rate_hz !== 48_000 || !matchesAnchor(graph.media_correlation)) {
      this.resetSamples(now)
      return UNALIGNED
    }
    if (this.#graph !== generation) {
      if (this.#graph !== undefined) this.resetSamples(now)
      this.#graph = generation
    }
    if (reading?.quality === "stale") return STALE
    const correlation = reading?.media_correlation
    if (reading?.graph_generation !== graph.graph_generation || reading.chain_id !== graph.chain_id ||
        reading.stage_id !== "opus_encoder_input" ||
        reading.audio_position?.source_generation !== anchor.source_generation ||
        reading.audio_position?.rate_hz !== 48_000 || !matchesAnchor(correlation)) return UNALIGNED
    const window = correlation.window
    const first = coordinate(window?.first_sample)
    const end = coordinate(window?.end_sample)
    const startRtp = coordinate(window?.first_rtp_timestamp)
    const endRtp = coordinate(window?.end_rtp_timestamp)
    const base = coordinate(anchor.source_sample)
    const offset = coordinate(anchor.rtp_timestamp) - base
    if (first === undefined || end === undefined || first < base || first >= end ||
        window.end_sample !== reading.audio_position.end_sample ||
        first + offset !== startRtp || end + offset !== endRtp) return UNALIGNED

    this.observe(now)
    if (this.#unsupported) return UNALIGNED
    const previous = this.#windows.get(endRtp)
    let state = PENDING
    if (previous) {
      state = now - previous.at > DELIVERY_LIFETIME ? STALE : previous.state ?? PENDING
    } else {
      if (this.#recent?.rtp >= endRtp) return STALE
      if (this.#windows.size === MAX_PENDING) this.#windows.delete(this.#windows.keys().next().value)
      this.#windows.set(endRtp, { at: now, reading })
    }
    const eligible = this.#eligible?.state
    if (state !== STALE && eligible && now - eligible.delivery <= DELIVERY_LIFETIME) {
      return { ...state, eligible }
    }
    return state
  }
}
