/** Clock coordinates on the wire are canonical unsigned 64-bit decimal strings. */
const MAX = (1n << 64n) - 1n
export function coordinate(value) {
  if (typeof value !== "string" || !/^(0|[1-9][0-9]{0,19})$/.test(value)) return
  const parsed = BigInt(value)
  if (parsed <= MAX) return parsed
}

export const isSsrc = value => Number.isInteger(value) && value >= 0 && value <= 0xffff_ffff

const REQUEST_WAIT = 2_000
const OBSERVATION_WAIT = 450
const LEASE_LIFETIME = 100
const RENEW_INTERVAL = 25

/** The reliable channel orders grants but has no request ID. A canceled
 * outstanding request remains fenced until its grant or a new Ready arrives. */
export class Talk {
  state = "idle"
  #generation
  #binding
  #lastGrant = 0n
  #pending
  #grant
  #observation
  #sentAt
  #sequence

  constructor(io) {
    this.io = io
  }

  #set(state) {
    this.state = state
    this.io.change()
  }

  ready(generation, binding) {
    if (this.#generation === generation && this.#binding === binding) return
    this.retire()
    this.#generation = generation
    this.#binding = binding
    this.io.change()
  }

  canStart() {
    return Boolean(this.#generation && !this.#pending && !this.#grant)
  }

  start() {
    if (!this.canStart() || !this.io.control({
      type: "request_observed_talk", ice_generation: this.#generation,
    })) return false
    this.#pending = { until: this.io.now() + REQUEST_WAIT, canceled: false }
    this.#set("requested")
    return true
  }

  stop(state = "idle") {
    const grant = this.#grant
    this.#grant = this.#observation = undefined
    this.io.microphone(false)
    if (grant) this.#release(grant)
    if (this.#pending) {
      this.#pending.canceled = true
      if (state === "idle") state = this.state === "expired" ? "expired" : "canceling"
    }
    this.#set(state)
  }

  retire() {
    this.#generation = this.#binding = this.#pending = undefined
    this.stop()
  }

  #release({ grant, epoch }) {
    this.io.control({ type: "release_talk", grant, epoch })
  }

  receive(message) {
    if (message.type === "talk_granted") {
      const id = coordinate(message.grant)
      if (id === undefined || id <= this.#lastGrant || !coordinate(message.epoch)) return
      this.#lastGrant = id
      const pending = this.#pending
      this.#pending = undefined
      if (!this.#generation || !pending || pending.canceled || this.io.now() >= pending.until) {
        this.#release(message)
        if (pending) this.#set("idle")
        return
      }
      this.#grant = { grant: message.grant, epoch: message.epoch, until: this.io.now() + OBSERVATION_WAIT }
      this.#sequence = 0n
      this.#sentAt = undefined
      this.io.microphone(true)
      this.#set("granted")
    } else if (message.type === "observed_rtp" && this.#grant) {
      const reference = message.reference
      if (reference?.binding !== this.#binding || reference.epoch !== this.#grant.epoch ||
          reference.source_generation !== this.#generation || !isSsrc(reference.ssrc)) return
      const sample = coordinate(reference.source_sample)
      const receivedAt = coordinate(message.received_at_ns)
      if (sample === undefined || sample !== coordinate(reference.rtp_timestamp) ||
          receivedAt === undefined) return
      const previous = this.#observation
      if (previous && (reference.ssrc !== previous.ssrc || sample <= previous.sample ||
          receivedAt <= previous.receivedAt)) return
      this.#observation = {
        first: previous?.first ?? sample, sample, receivedAt, ssrc: reference.ssrc, at: this.io.now(),
      }
      this.tick()
    }
  }

  tick() {
    const now = this.io.now()
    if (this.#pending && this.state !== "expired" && now >= this.#pending.until) {
      this.stop("expired")
    }
    if (!this.#grant) return
    if ((this.#sentAt === undefined && now >= this.#grant.until) ||
        (this.#sentAt !== undefined && now - this.#sentAt >= LEASE_LIFETIME)) {
      this.stop("expired")
      return
    }
    if (!this.#observation || (this.#sentAt !== undefined && now - this.#sentAt < RENEW_INTERVAL)) return

    // Bound the moving window around relative RTP time. The small overlap
    // covers capture/receipt variation and includes no pre-observation samples.
    const { first, sample, at } = this.#observation
    const estimate = sample + BigInt(Math.round(Math.max(0, now - at) * 48))
    const start = estimate - 12_000n > first ? estimate - 12_000n : first
    const end = estimate + 16_800n
    if (end > MAX || !this.io.timing({
      grant: this.#grant.grant, epoch: this.#grant.epoch,
      sequence: String(++this.#sequence), start: String(start), end: String(end),
    })) {
      this.stop("expired")
      return
    }
    this.#sentAt = now
    if (this.state !== "leased") this.#set("leased")
  }
}
