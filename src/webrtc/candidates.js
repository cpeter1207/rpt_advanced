const LIMIT = 256
const MAX_LENGTH = 4096
const ufrags = sdp => Array.from(sdp?.matchAll(/^a=ice-ufrag:([^\r\n]+)$/gm) ?? [], match => match[1])

/** One offer owns an ordered prefix and its single end-of-candidates marker. */
export class CandidateRound {
  #ufrags = new Set()
  #local = []
  #localCursor = 0
  #remoteCursor = 0
  remoteComplete = false

  constructor(generation) {
    this.generation = generation
  }

  localOffer(sdp) {
    this.#ufrags = new Set(ufrags(sdp))
  }

  matchesOffer(sdp) {
    const found = ufrags(sdp)
    return found.length > 0 && found.every(value => this.#ufrags.has(value))
  }

  gather({ candidate }, complete = false) {
    if (this.#local.at(-1) === null) return
    if (!candidate) {
      if (complete) this.#local.push(null)
      return
    }
    if (candidate.usernameFragment && !this.#ufrags.has(candidate.usernameFragment)) return
    if (candidate.candidate && candidate.candidate.length <= MAX_LENGTH && this.#local.length < LIMIT - 1) {
      this.#local.push(candidate.candidate)
    }
  }

  nextLocal() {
    if (this.#localCursor < this.#local.length) return {
      ice_generation: this.generation,
      sequence: this.#localCursor,
      candidate: this.#local[this.#localCursor],
    }
  }

  acceptLocal() {
    if (this.#local[this.#localCursor] !== null) this.#local[this.#localCursor] = undefined
    this.#localCursor++
  }

  async remote(body, add) {
    if (body?.ice_generation !== this.generation) return
    const rows = body.candidates
    if (!Array.isArray(rows) || rows.length > LIMIT || rows.some((row, index) =>
      row?.sequence !== index || (row.candidate === null
        ? index !== rows.length - 1
        : typeof row.candidate !== "string" || !/^(?:a=)?candidate:/.test(row.candidate) ||
          row.candidate.length > MAX_LENGTH))) throw new Error("invalid-candidates")
    while (this.#remoteCursor < rows.length && !this.remoteComplete) {
      const raw = rows[this.#remoteCursor].candidate
      await add(raw === null ? null : raw.replace(/^a=/, ""))
      this.#remoteCursor++
      this.remoteComplete = raw === null
    }
  }
}
