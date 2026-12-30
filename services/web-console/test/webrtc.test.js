import assert from "node:assert/strict"
import test from "node:test"
import { coordinate, Talk } from "../src/webrtc/talk.js"
import { PlayoutTimeline, unwrap } from "../src/webrtc/playout.js"
import { CandidateRound } from "../src/webrtc/candidates.js"

const MAX = 18_446_744_073_709_551_615n

test("wire coordinates use canonical unsigned 64-bit decimal strings", () => {
  assert.equal(coordinate(String(MAX)), MAX)
  for (const value of [1, "", "01", "-1", "1e2", " 1", String(MAX + 1n)]) {
    assert.equal(coordinate(value), undefined)
  }
})

function talkFixture() {
  let now = 1_000
  let microphone = false
  const control = [], timing = []
  const talk = new Talk({
    now: () => now,
    control: message => { control.push(message); return true },
    timing: message => { timing.push(message); return true },
    microphone: enabled => { microphone = enabled },
    change: () => {},
  })
  return {
    talk, control, timing,
    advance: milliseconds => { now += milliseconds; talk.tick() },
    microphone: () => microphone,
  }
}
const grant = (id = "1") => ({ type: "talk_granted", grant: id, epoch: id })
const observed = (overrides = {}) => ({
  type: "observed_rtp",
  reference: {
    binding: "binding", source_generation: "2", epoch: "1", ssrc: 17,
    source_sample: "9007199254740993", rtp_timestamp: "9007199254740993", ...overrides,
  },
  received_at_ns: "90000000000",
})

test("only current Ready, grant, and observed RTP enable microphone leases", () => {
  const { talk, microphone, control, timing, advance } = talkFixture()
  assert.equal(talk.start(), false)
  talk.ready("2", "binding")
  assert.equal(talk.start(), true)
  assert.deepEqual(control[0], { type: "request_observed_talk", ice_generation: "2" })
  assert.equal(microphone(), false)
  talk.receive(grant())
  assert.equal(microphone(), true)
  talk.receive(observed({ source_generation: "1" }))
  talk.receive(observed({ binding: "other" }))
  assert.equal(timing.length, 0)
  talk.receive(observed())
  assert.equal(timing.length, 1)
  assert.equal(timing[0].start, "9007199254740993")
  assert.equal(timing[0].sequence, "1")
  assert.ok(BigInt(timing[0].end) - BigInt(timing[0].start) <= 48_000n)
  advance(30)
  assert.equal(timing[1].sequence, "2")
  assert.ok(BigInt(timing[1].end) > BigInt(timing[0].end))
  advance(100)
  assert.equal(talk.state, "expired")
  assert.equal(microphone(), false)
  assert.deepEqual(control.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
  advance(30)
  assert.equal(timing.length, 2)
})

test("fresh receiver observations keep a held lease on the media clock", () => {
  const { talk, timing, advance } = talkFixture()
  const first = BigInt(observed().reference.source_sample)
  const feedback = (offset, receivedAt, overrides) => {
    const sample = String(first + offset)
    return {
      ...observed({ source_sample: sample, rtp_timestamp: sample, ...overrides }),
      received_at_ns: receivedAt,
    }
  }

  talk.ready("2", "binding")
  talk.start()
  talk.receive(grant())
  talk.receive(observed())
  for (let i = 0; i < 16; i++) advance(25)

  talk.receive(feedback(14_000n, "90300000000"))
  advance(25)
  assert.equal(timing.at(-1).end, String(first + 32_000n))
  assert.equal(timing.at(-1).start, String(first + 3_200n))
  assert.equal(timing.at(-1).sequence, "18")

  // Unusable coordinates or an obsolete observation cannot steer the active range.
  for (const invalid of [
    feedback(16_000n, "90400000000", { source_sample: "016000" }),
    feedback(16_000n, "90400000000", { rtp_timestamp: String(first + 16_001n) }),
    feedback(16_000n, 90400000000),
    feedback(16_000n, "90300000000"),
    feedback(13_000n, "90400000000"),
    feedback(16_000n, "90400000000", { ssrc: 18 }),
    feedback(16_000n, "90400000000", { epoch: "2" }),
  ]) talk.receive(invalid)
  advance(25)
  assert.equal(timing.at(-1).end, String(first + 33_200n))
  assert.equal(timing.at(-1).sequence, "19")
  assert.equal(talk.state, "leased")
})

test("a grant without observed RTP expires and a late observation cannot start a lease", () => {
  const { talk, control, microphone, timing, advance } = talkFixture()
  talk.ready("2", "binding")
  assert.equal(talk.start(), true)
  talk.receive(grant())
  assert.equal(microphone(), true)
  advance(449)
  assert.equal(talk.state, "granted")
  assert.deepEqual(timing, [])
  advance(1)
  assert.equal(talk.state, "expired")
  assert.equal(microphone(), false)
  assert.deepEqual(control.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
  talk.receive(observed())
  assert.deepEqual(timing, [])
  assert.equal(microphone(), false)
})

test("late grants after cancellation are released before another request is allowed", () => {
  const { talk, control, timing, microphone } = talkFixture()
  talk.ready("2", "binding")
  talk.start()
  talk.stop()
  assert.equal(talk.start(), false)
  talk.receive(grant())
  assert.deepEqual(control.at(-1), { type: "release_talk", grant: "1", epoch: "1" })
  assert.equal(talk.start(), true)
  talk.receive(grant())
  assert.equal(microphone(), false)
  talk.receive(grant("2"))
  assert.equal(microphone(), true)
  talk.receive(observed())
  assert.equal(timing.length, 0)
})

test("releasing an expired ungranted request preserves its warning and fence", () => {
  const { talk, advance } = talkFixture()
  talk.ready("2", "binding")
  assert.equal(talk.start(), true)
  advance(2_000)
  assert.equal(talk.state, "expired")
  talk.stop()
  assert.equal(talk.state, "expired")
  assert.equal(talk.canStart(), false)
})

test("restart fences canceled talk and requires a new deliberate request", () => {
  const { talk, control, microphone, timing, advance } = talkFixture()
  talk.ready("2", "binding")
  talk.start()
  advance(2_000)
  assert.equal(talk.state, "expired")
  assert.equal(talk.start(), false)
  talk.retire()
  talk.receive(grant())
  assert.equal(microphone(), false)
  assert.equal(timing.length, 0)
  talk.ready("3", "binding")
  assert.equal(control.filter(x => x.type === "request_observed_talk").length, 1)
  assert.equal(talk.start(), true)
  assert.equal(control.at(-1).ice_generation, "3")
})

const anchor = {
  binding: "binding", ssrc: 17, epoch: "9", source_generation: "2",
  rtp_timestamp: "4294967000", source_sample: "9007199254740993",
}

test("ICE ignores unidentified offers and accepts candidates without a username fragment", () => {
  const round = new CandidateRound("1")
  assert.equal(round.matchesOffer(undefined), false)
  round.localOffer("a=ice-ufrag:active\r\n")
  assert.equal(round.matchesOffer("a=ice-ufrag:active\r\n"), true)
  assert.equal(round.matchesOffer("a=ice-ufrag:retired\r\n"), false)
  round.gather({ candidate: null })
  assert.equal(round.nextLocal(), undefined)
  round.gather({ candidate: { usernameFragment: "active", candidate: "" } })
  round.gather({ candidate: { candidate: "candidate:" + "x".repeat(4096) } })
  round.gather({ candidate: { candidate: "candidate:browser" } })
  assert.deepEqual(round.nextLocal(), { ice_generation: "1", sequence: 0, candidate: "candidate:browser" })
})

test("a retired media anchor cannot displace audio correlation", () => {
  const timeline = new PlayoutTimeline()
  const { graph, reading } = meterFixture()
  timeline.track({ getSynchronizationSources: () => [] })
  timeline.bind(anchor)
  timeline.bind({ ...anchor, epoch: "8", ssrc: 18 })
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
  // A valid previous-cycle packet belongs just before the wrap, not a cycle ahead.
  assert.equal(unwrap(4_294_967_290, 20n), -6n)
})
function meterFixture(reference = anchor) {
  const correlation = { anchor: reference, binding: reference.binding, direction: "egress", track: "audio", quality: "valid" }
  const epoch = "10"
  const graph = { graph_generation: epoch, chain_id: "link:webrtc:binding:egress", sample_rate_hz: 48_000, media_correlation: correlation }
  const reading = {
    chain_id: graph.chain_id, graph_generation: epoch, stage_id: "opus_encoder_input", quality: "valid",
    audio_position: { rate_hz: 48_000, source_generation: reference.source_generation, end_sample: "9007199254741593" },
    media_correlation: {
      ...correlation,
      window: {
        first_sample: reference.source_sample, end_sample: "9007199254741593",
        first_rtp_timestamp: reference.rtp_timestamp, end_rtp_timestamp: "4294967600",
      },
    },
  }
  return { graph, reading }
}

function shiftMeterEnd(reading, samples) {
  const next = structuredClone(reading)
  const window = next.media_correlation.window
  window.end_sample = String(BigInt(window.end_sample) + samples)
  window.end_rtp_timestamp = String(BigInt(window.end_rtp_timestamp) + samples)
  next.audio_position.end_sample = window.end_sample
  return next
}

test("aligns end-exclusive codec windows across RTP wrap at browser track delivery", () => {
  const { graph, reading } = meterFixture()
  let sources = [{ source: 17, timestamp: 100, rtpTimestamp: 4294967290 }]
  const timeline = new PlayoutTimeline()
  timeline.track({ getSynchronizationSources: () => sources })
  assert.equal(timeline.meter(reading, graph, 100).quality, "unaligned")
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
  sources = [{ source: 17, timestamp: 120, rtpTimestamp: 954 }]
  const state = timeline.meter(reading, graph, 120)
  assert.equal(state.quality, "aligned")
  assert.equal(state.delivery, 100 + 20 * 310 / 960)
  assert.equal(unwrap(954, 4294967290n), 4294968250n)
  timeline.clear()
  assert.equal(timeline.meter(reading, graph, 120).quality, "unaligned")
})

test("a newly anchored track keeps meter levels pending until the first complete delivery bracket", () => {
  const { graph, reading } = meterFixture()
  const window = shiftMeterEnd(reading, 4200n)
  const timeline = new PlayoutTimeline()
  let sources = []
  timeline.track({ getSynchronizationSources: () => sources })
  timeline.bind(anchor)
  assert.deepEqual(timeline.meter(window, graph, 90), { quality: "pending" })

  // The 100 ms measured window ends after an RTP wrap. The last two packets are 960 samples apart.
  sources = [{ source: anchor.ssrc, timestamp: 100, rtpTimestamp: 3544 }]
  assert.deepEqual(timeline.meter(window, graph, 100), { quality: "pending" })
  sources = [{ source: anchor.ssrc, timestamp: 120, rtpTimestamp: 4504 }]
  const state = timeline.meter(window, graph, 120)
  assert.equal(state.quality, "aligned")
  assert.equal(state.reading, window)
  assert.equal(state.delivery, 120)

  // Product3 keeps the graph anchor but omits correlation for an expired measurement.
  const stale = { ...window, quality: "stale",
    media_correlation: { ...graph.media_correlation, quality: "unavailable" } }
  assert.deepEqual(timeline.meter(stale, graph, 130), { quality: "stale" })
})

test("a malformed replacement anchor leaves the current track correlation usable", () => {
  const { graph, reading } = meterFixture()
  const timeline = new PlayoutTimeline()
  let source = { source: anchor.ssrc, timestamp: 100, rtpTimestamp: 4294967290 }
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")

  timeline.bind({ ...anchor, epoch: "10", rtp_timestamp: "invalid" })
  source = { ...source, timestamp: 120, rtpTimestamp: 954 }
  const state = timeline.meter(reading, graph, 120)
  assert.equal(state.quality, "aligned")
  assert.equal(state.reading, reading)
})

test("out-of-order meter windows do not move the eligible level backward", () => {
  const { graph, reading: earlier } = meterFixture()
  const later = shiftMeterEnd(earlier, 480n)
  const timeline = new PlayoutTimeline()
  let source = { source: anchor.ssrc, timestamp: 100, rtpTimestamp: 4294967290 }
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(later, graph, 100).quality, "pending")
  assert.equal(timeline.meter(earlier, graph, 100).quality, "pending")

  source = { ...source, timestamp: 120, rtpTimestamp: 954 }
  const state = timeline.meter(earlier, graph, 120)
  assert.equal(state.quality, "aligned")
  assert.equal(state.reading, earlier)
  assert.equal(state.eligible.reading, later)
  assert.ok(state.eligible.delivery > state.delivery)
})

test("a later browser timestamp cannot advance a repeated or older RTP observation", () => {
  const { graph, reading } = meterFixture()
  const timeline = new PlayoutTimeline()
  let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")

  source = { ...source, timestamp: 105, rtpTimestamp: 4294967280 }
  assert.equal(timeline.meter(reading, graph, 105).quality, "pending")
  source = { ...source, timestamp: 110, rtpTimestamp: 4294967290 }
  assert.equal(timeline.meter(reading, graph, 110).quality, "pending")

  source = { ...source, timestamp: 120, rtpTimestamp: 954 }
  const delivered = timeline.meter(reading, graph, 120)
  assert.equal(delivered.quality, "aligned")
  assert.equal(delivered.delivery, 100 + 20 * 310 / 960)
})

test("playout rejects invalid end-exclusive sample and RTP coordinates", () => {
  const { graph, reading } = meterFixture()
  const timeline = new PlayoutTimeline()
  let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  const { end_sample, end_rtp_timestamp } = reading.media_correlation.window
  for (const [name, window, sampleEnd = end_sample] of [
    ["sample before the anchor", { first_sample: "9007199254740992", first_rtp_timestamp: "4294966999" }],
    ["empty sample interval", { first_sample: end_sample, first_rtp_timestamp: end_rtp_timestamp }],
    ["measurement end disagrees with the interval", {}, "9007199254741594"],
    ["RTP start disagrees with the anchor", { first_rtp_timestamp: "4294967001" }],
    ["RTP end disagrees with the exclusive sample end", { end_rtp_timestamp: "4294967601" }],
  ]) {
    const invalid = structuredClone(reading)
    Object.assign(invalid.media_correlation.window, window)
    invalid.audio_position.end_sample = sampleEnd
    assert.deepEqual(timeline.meter(invalid, graph, 100), { quality: "unaligned" }, name)
  }
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
  source = { ...source, timestamp: 120, rtpTimestamp: 954 }
  assert.equal(timeline.meter(reading, graph, 120).quality, "aligned")
})

test("a delayed reading or discontinuous receiver observation cannot claim alignment", () => {
  const { graph, reading } = meterFixture()
  let sources = [{ source: 17, timestamp: 100, rtpTimestamp: 4294967290 }]
  const timeline = new PlayoutTimeline()
  timeline.track({ getSynchronizationSources: () => sources })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
  sources = [{ source: 17, timestamp: 300, rtpTimestamp: 8000 }]
  assert.equal(timeline.meter(reading, graph, 300).quality, "stale")
  const other = { ...reading, stage_id: "other_mix" }
  assert.equal(timeline.meter(other, graph, 300).quality, "unaligned")
})

test("candidate rounds preserve order, discard stale generations and complete once", async () => {
  const round = new CandidateRound("2")
  round.localOffer("a=ice-ufrag:next\r\n")
  round.gather({ candidate: { usernameFragment: "old", candidate: "candidate:old" } })
  round.gather({ candidate: { usernameFragment: "next", candidate: "candidate:local" } })
  round.gather({ candidate: null }, true)
  round.gather({ candidate: null }, true)
  assert.deepEqual(round.nextLocal(), { ice_generation: "2", sequence: 0, candidate: "candidate:local" })
  round.acceptLocal()
  assert.deepEqual(round.nextLocal(), { ice_generation: "2", sequence: 1, candidate: null })
  round.acceptLocal()
  assert.equal(round.nextLocal(), undefined)
  const applied = []
  const add = candidate => applied.push(candidate)
  await round.remote({ ice_generation: "1", candidates: [{ sequence: 0, candidate: "candidate:old" }] }, add)
  await assert.rejects(round.remote({ ice_generation: "2", candidates: [{ sequence: 1, candidate: "candidate:gapped" }] }, add))
  const complete = {
    ice_generation: "2",
    candidates: [{ sequence: 0, candidate: "a=candidate:remote" }, { sequence: 1, candidate: null }],
  }
  await round.remote(complete, add)
  await round.remote(complete, add)
  assert.deepEqual(applied, ["candidate:remote", null])
})

test("superseded meter windows remain available at track delivery while a newer window waits", () => {
  const { graph, reading } = meterFixture()
  let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
  const timeline = new PlayoutTimeline()
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")

  const newer = shiftMeterEnd(reading, 960n)
  source = { source: 17, timestamp: 120, rtpTimestamp: 954 }
  const result = timeline.meter(newer, graph, 120)
  assert.equal(result.quality, "pending")
  assert.equal(result.eligible.reading, reading)
  assert.equal(result.eligible.quality, "aligned")
  timeline.resetSamples()
  assert.equal(timeline.meter(newer, graph, 120).eligible, undefined)
})

test("retiring a meter graph discards its pending and delivered windows", () => {
  const { graph, reading } = meterFixture()
  let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
  const timeline = new PlayoutTimeline()
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
  source = { source: 17, timestamp: 120, rtpTimestamp: 954 }
  assert.equal(timeline.meter(reading, graph, 120).quality, "aligned")

  const replacement = { ...graph, graph_generation: "11" }
  assert.equal(timeline.meter(undefined, replacement, 130).quality, "unaligned")
  assert.equal(timeline.meter(reading, graph, 130).quality, "stale")

  const nextReading = { ...reading, graph_generation: "11" }
  source = { source: 17, timestamp: 140, rtpTimestamp: 1914 }
  assert.equal(timeline.meter(nextReading, replacement, 140).eligible, undefined)
  assert.equal(timeline.meter(undefined, undefined, 150).quality, "unaligned")
  assert.equal(timeline.meter(nextReading, replacement, 155).eligible, undefined)
})

test("expires a synchronization-source observation on the browser performance clock", () => {
  const { graph, reading } = meterFixture()
  let source = { source: 17, timestamp: performance.timeOrigin + 100, rtpTimestamp: 4294967290 }
  const timeline = new PlayoutTimeline()
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
  source = { source: 17, timestamp: performance.timeOrigin + 120, rtpTimestamp: 954 }
  const delivered = timeline.meter(reading, graph, 120)
  assert.equal(delivered.quality, "aligned")
  assert.equal(delivered.delivery, 100 + 20 * 310 / 960)
  assert.equal(timeline.meter(reading, graph, 400).quality, "stale")
})

test("a skipped Opus packet cannot be interpolated as a delivered meter window", () => {
  const { graph, reading } = meterFixture()
  let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
  const timeline = new PlayoutTimeline()
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
  source = { source: 17, timestamp: 140, rtpTimestamp: 1914 }
  assert.equal(timeline.meter(reading, graph, 140).quality, "stale")
})

test("source changes and unsupported observations retire cached meter delivery", async (t) => {
  const changes = [
    ["the current SSRC differs from the cached anchor SSRC",
      source => [{ source: 99, timestamp: 125, rtpTimestamp: 1000 }, source]],
    ["the receiver no longer reports an SSRC", () => []],
    ["the receiver reports an unsupported observation", source => [{ ...source, rtpTimestamp: undefined }]],
    ["the observation method fails", () => { throw new Error("fixture receiver failure") }],
  ]
  for (const [name, unavailable] of changes) {
    await t.test(name, () => {
      const { graph, reading } = meterFixture()
      const newer = shiftMeterEnd(reading, 960n)
      const timeline = new PlayoutTimeline()
      let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
      let observe = () => [source]
      timeline.track({ getSynchronizationSources: () => observe() })
      timeline.bind(anchor)
      assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
      source = { source: 17, timestamp: 120, rtpTimestamp: 954 }
      assert.equal(timeline.meter(reading, graph, 120).quality, "aligned")

      observe = () => unavailable(source)
      assert.deepEqual(timeline.meter(newer, graph, 125), { quality: "unaligned" })
      observe = () => [source]
      assert.deepEqual(timeline.meter(newer, graph, 130), { quality: "unaligned" })
      source = { source: 17, timestamp: 140, rtpTimestamp: 1914 }
      assert.deepEqual(timeline.meter(newer, graph, 140), { quality: "stale" })
    })
  }
})

test("a device reset requires two fresh observations before alignment resumes", () => {
  const { graph, reading } = meterFixture()
  const newer = shiftMeterEnd(reading, 960n)
  const next = shiftMeterEnd(reading, 1920n)
  const timeline = new PlayoutTimeline()
  let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
  source = { source: 17, timestamp: 120, rtpTimestamp: 954 }
  assert.equal(timeline.meter(reading, graph, 120).quality, "aligned")

  timeline.resetSamples(125)
  assert.deepEqual(timeline.meter(newer, graph, 125), { quality: "pending" })
  source = { source: 17, timestamp: 140, rtpTimestamp: 1914 }
  assert.deepEqual(timeline.meter(newer, graph, 140), { quality: "stale" })
  assert.deepEqual(timeline.meter(next, graph, 140), { quality: "pending" })
  source = { source: 17, timestamp: 160, rtpTimestamp: 2874 }
  assert.equal(timeline.meter(next, graph, 160).quality, "aligned")
})

test("an older graph with no active media cannot discard the current graph's pending window", () => {
  const { graph, reading } = meterFixture()
  const current = { ...graph, graph_generation: "11" }
  const currentReading = { ...reading, graph_generation: "11" }
  const timeline = new PlayoutTimeline()
  let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(currentReading, current, 100).quality, "pending")
  assert.deepEqual(timeline.meter(reading, { ...graph, media_correlation: null }, 110), { quality: "stale" })
  source = { source: 17, timestamp: 120, rtpTimestamp: 954 }
  assert.equal(timeline.meter(currentReading, current, 120).quality, "aligned")
})

test("a graph change cannot reuse an observation newer than the meter's clock update", () => {
  const { graph, reading } = meterFixture()
  const replacement = { ...graph, graph_generation: "11" }
  const newer = { ...shiftMeterEnd(reading, 960n), graph_generation: "11" }
  const timeline = new PlayoutTimeline()
  let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph, 100).quality, "pending")
  source = { source: 17, timestamp: 120, rtpTimestamp: 954 }
  timeline.observe(120)

  // The receiving session can observe newer packets between meter refreshes.
  assert.deepEqual(timeline.meter(newer, replacement, 115), { quality: "pending" })
  source = { source: 17, timestamp: 140, rtpTimestamp: 1914 }
  assert.deepEqual(timeline.meter(newer, replacement, 140), { quality: "stale" })
})

test("a new media epoch needs its own SSRC and a different receiver needs a fresh anchor", (t) => {
  let now = 100
  t.mock.method(performance, "now", () => now)
  const { graph, reading } = meterFixture()
  const timeline = new PlayoutTimeline()
  let source = { source: 17, timestamp: now, rtpTimestamp: 4294967290 }
  const getSynchronizationSources = () => [source]
  timeline.track({ getSynchronizationSources })
  timeline.bind(anchor)
  assert.equal(timeline.meter(reading, graph).quality, "pending")

  timeline.bind({ ...anchor, epoch: "8", ssrc: 19 })
  now = 120
  source = { source: 17, timestamp: now, rtpTimestamp: 954 }
  assert.equal(timeline.meter(reading, graph).quality, "aligned")

  const nextAnchor = { ...anchor, epoch: "10", ssrc: 19, source_generation: "3" }
  const next = meterFixture(nextAnchor)
  const newer = shiftMeterEnd(next.reading, 960n)
  timeline.bind(nextAnchor)
  assert.deepEqual(timeline.meter(reading, graph), { quality: "unaligned" })
  assert.deepEqual(timeline.meter(newer, next.graph), { quality: "unaligned" })

  now = 140
  source = { source: 19, timestamp: now, rtpTimestamp: 954 }
  assert.deepEqual(timeline.meter(newer, next.graph), { quality: "pending" })
  now = 160
  source = { source: 19, timestamp: now, rtpTimestamp: 1914 }
  assert.equal(timeline.meter(newer, next.graph).quality, "aligned")

  timeline.track({ getSynchronizationSources })
  assert.deepEqual(timeline.meter(newer, next.graph), { quality: "unaligned" })
})

test("a full pending buffer drops its oldest window", () => {
  const { graph, reading } = meterFixture()
  const timeline = new PlayoutTimeline()
  let source = { source: 17, timestamp: 100, rtpTimestamp: 4294967290 }
  timeline.track({ getSynchronizationSources: () => [source] })
  timeline.bind(anchor)
  const windows = Array.from({ length: 33 }, (_, index) => shiftMeterEnd(reading, BigInt(index)))
  for (const window of windows) assert.equal(timeline.meter(window, graph, 100).quality, "pending")
  source = { source: 17, timestamp: 120, rtpTimestamp: 954 }
  assert.deepEqual(timeline.meter(windows[0], graph, 120), { quality: "stale" })
  assert.equal(timeline.meter(windows.at(-1), graph, 120).quality, "aligned")
})
