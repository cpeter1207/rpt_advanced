//! One provisional physical radio. Callbacks withhold programme and hold no management locks.
use super::{
    Audio, Device, DeviceHandoff, GenerationControl, GenerationSettings, Host, MAXIMUM_FRAMES,
    maintenance, native::RadioTicket,
};
use crate::{
    abi,
    commissioning::{
        self as setup, Capabilities, CosSource, DtmfDeemphasis, Input, Interface, Measurement,
        MeasurementPrompt, MeasurementState, Observations, PortHardware, Reading, ReceiverNoise,
        ResultStatus, Selection, Settings, TestSignal, ToneFamily,
    },
    commissioning_calibration::{VoiceCalibration, calibrate_dtmf, ctcss_gain_delta},
    commissioning_hardware,
    commissioning_noise::{DEEMPHASIS_CORNER_HZ, NoiseSpectrum},
    commissioning_presets, commissioning_sa818,
    lifecycle::Engine,
    radio_feedback::{FRESH_MS, PhysicalTransmit, bit},
    services::{Radio, StationBinding, StationFinish, StationStage},
    status_meter::{SpeechCapture, SpeechLevels},
};
use rpt_advanced_core::{
    audio::DtmfDetector,
    config::resources::{
        PortKey,
        candidate::{ResourceId, ResourceScope},
        profiles::radio::{AudioBackend, OutputRoute, RadioPortProfile, SignalSource, TurnoffMode},
    },
    config::{FanMode, SiteBackend},
    runtime::{Runtime, RuntimeError},
};
use rtrb::{Consumer, Producer, RingBuffer};
use serde_json::{Map, Value, json};
use std::{
    cell::UnsafeCell,
    ffi::c_void,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const SITE_PERMIT_MS: u64 = 250;
const LEASE_MS: u64 = setup::LEASE_SECONDS * 1_000;
const TEST_MS: u64 = setup::TEST_SECONDS * 1_000;
const TRANSMIT_HEARTBEAT_MS: u64 = setup::REFERENCE_HEARTBEAT_SECONDS * 1_000;
const SQUELCH_SAMPLE_MS: u64 = 750;
const SQUELCH_STABLE_MS: u64 = 180;
const GUIDED_RECEIVE_MS: u64 = 24_000;
const VOICE_OBSERVATION_MS: u64 = 30_000;
const VOICE_OBSERVATION_FRAMES: u64 =
    crate::status_meter::NATIVE_RATE as u64 * VOICE_OBSERVATION_MS / 1_000;
const CTCSS_SETTLE_MS: u64 = 500;
const CTCSS_LEVEL_WINDOW_MS: u64 = 300;
const CTCSS_LOCK_MS: u64 = 300;
const DSP_VERIFY_MS: u64 = 30_000;
const CTCSS_MAX_GAIN_STEPS: u8 = 6;
const CTCSS_TARGET_CODES: std::ops::RangeInclusive<f64> = 2_300.0..=2_500.0;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TestDrive {
    Carrier,
    Dcs,
    Reference,
    Verify,
    CtcssReference,
}

impl TestDrive {
    fn renewable(self) -> bool {
        self == Self::Reference || self.signaling_calibration()
    }

    fn signaling_calibration(self) -> bool {
        matches!(self, Self::Dcs | Self::CtcssReference)
    }
}

const TEST_DRIVE_BITS: u32 = 3;

/// Native callback authority. A stale control loop can neither hold nor rekey PTT.
struct Drive {
    configuration_inhibit: Arc<AtomicBool>,
    site_until: AtomicU64,
    lease_until: AtomicU64,
    test: AtomicU64,
}

impl Drive {
    fn new(inhibit: Arc<AtomicBool>) -> Self {
        Self {
            configuration_inhibit: inhibit,
            site_until: AtomicU64::new(0),
            lease_until: AtomicU64::new(LEASE_MS),
            test: AtomicU64::new(0),
        }
    }

    fn refresh_site(&self, now: u64, permit: bool) {
        if !permit {
            self.site_until.store(0, Ordering::Release);
            self.stop();
            return;
        }
        if now >= self.site_until.load(Ordering::Acquire) {
            self.stop();
        }
        self.site_until
            .store(now.saturating_add(SITE_PERMIT_MS), Ordering::Release);
    }

    fn keepalive(&self, now: u64) {
        let test = self.test.load(Ordering::Acquire);
        if let Some(signal) = self.active(now).filter(|signal| signal.renewable()) {
            let next = Self::test_until(now.saturating_add(TRANSMIT_HEARTBEAT_MS), signal);
            // The callback may clear the drive at any time. A renewal never restores it.
            let _ = self
                .test
                .compare_exchange(test, next, Ordering::AcqRel, Ordering::Acquire);
        }
        self.lease_until
            .store(now.saturating_add(LEASE_MS), Ordering::Release);
    }

    fn lease_current(&self, now: u64) -> bool {
        now < self.lease_until.load(Ordering::Acquire)
    }

    fn permitted(&self, now: u64) -> bool {
        self.lease_current(now)
            && now < self.site_until.load(Ordering::Acquire)
            && !self.configuration_inhibit.load(Ordering::Acquire)
    }

    fn arm(&self, now: u64, signal: TestDrive, timeout: u64) -> Result<(), RuntimeError> {
        if !self.permitted(now) || self.active(now).is_some() {
            return Err(RuntimeError::Busy);
        }
        let duration = if signal.renewable() {
            TRANSMIT_HEARTBEAT_MS
        } else {
            timeout.min(TEST_MS)
        };
        let until = now
            .saturating_add(duration)
            .min(self.lease_until.load(Ordering::Acquire));
        self.test
            .store(Self::test_until(until, signal), Ordering::Release);
        Ok(())
    }

    fn test_until(until: u64, signal: TestDrive) -> u64 {
        (until.min(u64::MAX >> TEST_DRIVE_BITS) << TEST_DRIVE_BITS) | signal as u64
    }

    fn active(&self, now: u64) -> Option<TestDrive> {
        const DRIVES: [TestDrive; 5] = [
            TestDrive::Carrier,
            TestDrive::Dcs,
            TestDrive::Reference,
            TestDrive::Verify,
            TestDrive::CtcssReference,
        ];
        let test = self.test.load(Ordering::Acquire);
        if now < (test >> TEST_DRIVE_BITS) && self.permitted(now) {
            let drive = (test & ((1 << TEST_DRIVE_BITS) - 1)) as usize;
            DRIVES.get(drive).copied()
        } else {
            if test != 0 {
                let _ = self
                    .test
                    .compare_exchange(test, 0, Ordering::AcqRel, Ordering::Acquire);
            }
            None
        }
    }

    fn stop(&self) {
        self.test.store(0, Ordering::Release);
    }
}

const VOICE_CAPTURE: u64 = 1;
// A fresh gain trial within an already armed transmission.
const VOICE_CONTINUATION: u64 = 1 << 63;
const DTMF_CAPTURE: u64 = 2;
const DTMF_IDLE_SETTLE_MS: u64 = 750;
const DTMF_KEYPAD_MS: u64 = 8_000;
const NOISE_CAPTURE: u64 = 3;
const CAPTURE_SAMPLES: usize = 12 * 48_000;
const NOISE_SAMPLES: usize = 2 * 48_000;
const NOISE_RETRIES: u8 = 4;
const REFERENCE_PEAK: f32 = 0.298_538_27;
// A shared DAC must fit both peaks at every phase without triggering the native limiter.
const SHARED_CTCSS_REFERENCE_MAX_DBFS: f64 = -3.1;
const MIXERS: [u32; 3] = [
    abi::URP_AST_MIXER_RECEIVE,
    abi::URP_AST_MIXER_TRANSMIT_A,
    abi::URP_AST_MIXER_TRANSMIT_B,
];

const PROBE_PACKET: usize = 480;
struct ProbePcm {
    token: u64,
    samples: [f32; PROBE_PACKET],
    len: usize,
}

#[derive(Clone, Copy)]
enum ProbeEvent {
    Carrier {
        keyed: bool,
        at: u64,
    },
    Speech {
        levels: SpeechLevels,
        frames: usize,
    },
    Digit(char),
    DtmfComplete(bool),
    Noise {
        peak: f32,
        spectrum: Option<ReceiverNoise>,
    },
}

struct ReceiveProbe {
    epochs: u64,
    keyed: Option<bool>,
    voiced: bool,
    sent_speech: bool,
    voice_gap: bool,
    speech: SpeechCapture,
    detector: Option<DtmfDetector>,
    adjusted: Box<[f32]>,
    dtmf_released_at: Option<u64>,
    events: Producer<(u64, ProbeEvent)>,
    pcm: Producer<ProbePcm>,
    count: usize,
    peak: f32,
    noise: NoiseSpectrum,
}

impl ReceiveProbe {
    fn new(events: Producer<(u64, ProbeEvent)>, pcm: Producer<ProbePcm>) -> Self {
        Self {
            epochs: 0,
            keyed: None,
            voiced: false,
            sent_speech: false,
            voice_gap: false,
            speech: SpeechCapture::new(),
            detector: DtmfDetector::new(false).ok(),
            adjusted: vec![0.0; MAXIMUM_FRAMES].into_boxed_slice(),
            dtmf_released_at: None,
            events,
            pcm,
            count: 0,
            peak: 0.0,
            noise: NoiseSpectrum::new(),
        }
    }

    fn observe(&mut self, request: u64, keyed: bool, samples: &[f32], dtmf_gain: f32, now: u64) {
        if self.epochs != request {
            self.epochs = request;
            self.keyed = None;
            self.voiced = request & VOICE_CONTINUATION != 0;
            self.sent_speech = false;
            self.voice_gap = false;
            self.dtmf_released_at = None;
            self.speech.clear();
            self.count = 0;
            self.peak = 0.0;
            self.noise.clear();
            if let Some(detector) = &mut self.detector {
                detector.process(false, &mut [], |_| {});
            }
        }
        let previous_keyed = self.keyed;
        if request & 3 == VOICE_CAPTURE {
            if self.voiced && !keyed {
                // Deliver the last measured syllables before the matching release.
                self.publish_voice_window(request);
                self.speech.clear();
                self.voiced = false;
            }
            if self.voice_gap {
                // A full queue lost evidence. Invalidate it before admitting a release.
                let gap = ProbeEvent::Speech {
                    levels: SpeechLevels::default(),
                    frames: 0,
                };
                if self.events.push((request, gap)).is_err() {
                    return;
                }
                self.voice_gap = false;
            }
        }
        if request != 0
            && self.keyed != Some(keyed)
            && self
                .events
                .push((request, ProbeEvent::Carrier { keyed, at: now }))
                .is_ok()
        {
            self.keyed = Some(keyed);
        }
        match request & 3 {
            VOICE_CAPTURE if keyed && (self.voiced || previous_keyed == Some(false)) => {
                self.voiced = true;
                let mut remaining = samples;
                while !remaining.is_empty() {
                    let consumed = self.speech.observe(remaining);
                    remaining = &remaining[consumed..];
                    if self.speech.frames() == SpeechCapture::WINDOW_FRAMES {
                        self.publish_voice_window(request);
                        self.speech.clear_window();
                    }
                }
            }
            DTMF_CAPTURE if self.voiced || previous_keyed == Some(false) => {
                if let Some(detector) = &mut self.detector {
                    let pcm = &mut self.adjusted[..samples.len()];
                    for (target, sample) in pcm.iter_mut().zip(samples) {
                        *target = *sample * dtmf_gain;
                    }
                    detector.process(keyed, pcm, |digit| {
                        let _ = self.events.push((request, ProbeEvent::Digit(digit)));
                    });
                }
                if !self.sent_speech {
                    self.capture_dtmf(request, keyed, samples, now);
                }
            }
            NOISE_CAPTURE if !self.sent_speech && keyed => {
                let take = samples.len().min(NOISE_SAMPLES - self.count);
                for sample in &samples[..take] {
                    self.peak = self.peak.max(sample.abs());
                    self.noise.observe(*sample);
                }
                self.count += take;
                if self.count == NOISE_SAMPLES {
                    self.sent_speech = true;
                    let _ = self.events.push((
                        request,
                        ProbeEvent::Noise {
                            peak: self.peak,
                            spectrum: self.noise.classify(),
                        },
                    ));
                }
            }
            _ => {}
        }
    }

    fn publish_voice_window(&mut self, request: u64) {
        if let Some(levels) = self.speech.levels() {
            let window = ProbeEvent::Speech {
                levels,
                frames: self.speech.frames(),
            };
            self.voice_gap |= self.events.push((request, window)).is_err();
        }
    }

    fn capture_dtmf(&mut self, request: u64, keyed: bool, samples: &[f32], now: u64) {
        if keyed {
            self.voiced = true;
            self.dtmf_released_at = None;
            if samples.len() > CAPTURE_SAMPLES - self.count {
                self.finish_dtmf(request, false);
                return;
            }
            for input in samples.chunks(PROBE_PACKET) {
                if !self.push_dtmf_pcm(request, input) {
                    return;
                }
                self.count += input.len();
            }
        } else if self.voiced {
            if let Some(released) = self.dtmf_released_at {
                if now.saturating_sub(released) >= DTMF_IDLE_SETTLE_MS {
                    self.finish_dtmf(request, true);
                }
            } else {
                // A zero-frame packet preserves the detector's carrier-loss reset in replay.
                self.dtmf_released_at = Some(now);
                self.push_dtmf_pcm(request, &[]);
            }
        }
    }

    fn push_dtmf_pcm(&mut self, request: u64, input: &[f32]) -> bool {
        let mut samples = [0.0; PROBE_PACKET];
        samples[..input.len()].copy_from_slice(input);
        if self
            .pcm
            .push(ProbePcm {
                token: request,
                samples,
                len: input.len(),
            })
            .is_err()
        {
            self.finish_dtmf(request, false);
            return false;
        }
        true
    }

    fn finish_dtmf(&mut self, request: u64, complete: bool) {
        self.sent_speech = true;
        let _ = self
            .events
            .push((request, ProbeEvent::DtmfComplete(complete)));
    }
}

struct Callbacks {
    epoch: Instant,
    drive: Drive,
    receive_ms: AtomicU64,
    feedback: AtomicU64,
    ptt_idle_ms: AtomicU64,
    cached_gpio_service: bool,
    probe: UnsafeCell<ReceiveProbe>,
    probe_request: AtomicU64,
    probe_after: AtomicU64,
    probe_until: AtomicU64,
    dtmf_gain: AtomicU32,
    reference_phase: AtomicU32,
    reference: [f32; 48],
}

// SAFETY: only the serial native receive callback accesses the mutable probe.
// Control, TX, and feedback use only the separately synchronized scalar fields.
unsafe impl Sync for Callbacks {}

impl Callbacks {
    fn now(&self) -> u64 {
        self.epoch
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }
}

unsafe extern "C" fn receive(
    context: *mut c_void,
    info: *const abi::UrpNativeReceiveMetadata,
    samples: *mut f32,
    frames: u32,
) -> i32 {
    // SAFETY: the native owner retains this callback context through confirmed retirement.
    let Some(callback) = (unsafe { context.cast::<Callbacks>().as_ref() }) else {
        return -1;
    };
    if info.is_null() {
        return -1;
    }
    // SAFETY: the native endpoint supplies the promised v8 prefix and full record.
    let Some(metadata) = (unsafe { abi::native_receive_v2(info) }).map(|record| &record.v1) else {
        callback.receive_ms.store(0, Ordering::Release);
        return -1;
    };
    if metadata.status != 0
        || metadata.frame_count != frames
        || metadata.raw_receiver_keyed > 1
        || samples.is_null()
        || frames as usize > MAXIMUM_FRAMES
    {
        callback.receive_ms.store(0, Ordering::Release);
        return -1;
    }
    let now = callback.now();
    callback
        .receive_ms
        .store(now.saturating_add(1), Ordering::Release);
    let request = callback.probe_request.load(Ordering::Acquire);
    let active = if now >= callback.probe_after.load(Ordering::Acquire)
        && now < callback.probe_until.load(Ordering::Acquire)
    {
        request
    } else {
        0
    };
    // SAFETY: this endpoint alone owns the preallocated probe. The native
    // callback lends the complete PCM span for this turn.
    unsafe {
        (*callback.probe.get()).observe(
            active,
            metadata.raw_receiver_keyed == 1,
            std::slice::from_raw_parts(samples, frames as usize),
            f32::from_bits(callback.dtmf_gain.load(Ordering::Acquire)),
            now,
        );
    }
    0
}

unsafe extern "C" fn transmit(
    context: *mut c_void,
    samples: *mut f32,
    frames: u32,
    keyed: *mut u32,
    ctcss: *mut u32,
) -> i32 {
    // SAFETY: the native owner retains this callback context and writable results.
    let (Some(callback), Some(keyed), Some(ctcss)) = (unsafe {
        (
            context.cast::<Callbacks>().as_ref(),
            keyed.as_mut(),
            ctcss.as_mut(),
        )
    }) else {
        return -1;
    };
    *keyed = 0;
    *ctcss = 0;
    if samples.is_null() || frames as usize > MAXIMUM_FRAMES {
        return -1;
    }
    // SAFETY: The validated native callback borrows an exact writable PCM block.
    unsafe { ptr::write_bytes(samples, 0, frames as usize) };
    let active = callback.drive.active(callback.now());
    *keyed = u32::from(active.is_some());
    *ctcss = u32::from(matches!(
        active,
        Some(TestDrive::Dcs | TestDrive::CtcssReference | TestDrive::Verify)
    ));
    if matches!(
        active,
        Some(TestDrive::Reference | TestDrive::CtcssReference | TestDrive::Verify)
    ) {
        let phase = callback.reference_phase.load(Ordering::Relaxed) as usize;
        // SAFETY: the native callback lent this validated writable span to the renderer.
        let output = unsafe { std::slice::from_raw_parts_mut(samples, frames as usize) };
        for (index, pcm) in output.iter_mut().enumerate() {
            *pcm = callback.reference[(phase + index) % 48];
        }
        callback
            .reference_phase
            .store(((phase + frames as usize) % 48) as u32, Ordering::Relaxed);
    }
    0
}

unsafe extern "C" fn feedback(context: *mut c_void, input: *const abi::UrpRadioFeedback) {
    // SAFETY: the callback lease retains the state and scalar SDK feedback prefix.
    let Some(state) = (unsafe { context.cast::<Callbacks>().as_ref() }) else {
        return;
    };
    let now = state.now();
    let (reading, idle) =
        unsafe { PhysicalTransmit::read_commissioning(input, now, state.cached_gpio_service) };
    state
        .feedback
        .store(reading.map_or(0, PhysicalTransmit::word), Ordering::Release);
    state.ptt_idle_ms.store(
        if idle { now.saturating_add(1) } else { 0 },
        Ordering::Release,
    );
}

/// The saved station's driver and callback owners while testing its interface.
pub(super) struct SuspendedPort {
    session: ResourceId,
    device: Device,
    settings: GenerationSettings,
    restoring: bool,
    reopened: bool,
    finished: Option<PortHardware>,
}

/// The radio field is retired before callback storage is destroyed.
pub(super) struct ProvisionalRadio {
    radio: Radio,
    callbacks: Box<Callbacks>,
    id: ResourceId,
    revision: String,
    hardware: PortHardware,
    settings: Settings,
    profile: RadioPortProfile,
    measurement: Option<Check>,
    events: Consumer<(u64, ProbeEvent)>,
    pcm: Consumer<ProbePcm>,
    next_probe: u64,
    closing: bool,
    finishing: bool,
    original_mixers: [Option<u16>; 3],
    changed_mixers: [bool; 3],
    temporary: bool,
    close_started: Option<Instant>,
    restoration_failed: bool,
    hardware_cos_inversion: Option<bool>,
    receiver_noise: Option<ReceiverNoise>,
    dtmf_deemphasis: Option<DtmfDeemphasis>,
    dtmf_deemphasis_changed: bool,
    sa818_monitor: Option<commissioning_sa818::Channel>,
    sa818_monitor_suspended: bool,
    dsp_squelch_verified: bool,
}

struct Check {
    kind: Measurement,
    started: u64,
    expires: u64,
    transitions: u8,
    token: u64,
    carrier: Option<(bool, u64)>,
    voice: VoiceCalibration,
    voice_released: bool,
    retiring_voice: Option<(u64, f64)>,
    digits: Vec<char>,
    pcm: Vec<f32>,
    dtmf_carrier_ends: Vec<usize>,
    dtmf_complete: Option<bool>,
    noise_peak: Option<f32>,
    noise_spectrum: Option<ReceiverNoise>,
    noise_retries: u8,
    idle_discriminator_noise: Option<i32>,
    tested_squelch_level: Option<u16>,
    squelch_state_since: Option<u64>,
    last_detector_sample: Option<u64>,
    raw_peak: f32,
    original_clips: Option<u64>,
    clipped: bool,
    adjusted: bool,
    idle_cos: Option<bool>,
    fallback_cos: bool,
    ctcss: CtcssProbe,
    passed: bool,
}

#[derive(Default)]
struct CtcssProbe {
    carrier_active: bool,
    carrier_since: Option<u64>,
    lock_since: Option<u64>,
    level_window: Option<(u64, f64)>,
    peak: Option<f64>,
    trial_gain_db: Option<f64>,
    gain_steps: u8,
}

impl Check {
    fn new(kind: Measurement, started: u64, expires: u64, token: u64, clips: Option<u64>) -> Self {
        Self {
            kind,
            started,
            expires,
            transitions: 0,
            token,
            carrier: None,
            original_clips: clips,
            voice: VoiceCalibration::default(),
            voice_released: false,
            retiring_voice: None,
            digits: Vec::new(),
            pcm: Vec::new(),
            dtmf_carrier_ends: Vec::new(),
            dtmf_complete: None,
            noise_peak: None,
            noise_spectrum: None,
            noise_retries: 0,
            idle_discriminator_noise: None,
            tested_squelch_level: None,
            squelch_state_since: None,
            last_detector_sample: None,
            raw_peak: 0.0,
            clipped: false,
            adjusted: false,
            idle_cos: None,
            fallback_cos: false,
            ctcss: CtcssProbe::default(),
            passed: false,
        }
    }

    fn supports_carrier_fallback(&self, now: u64) -> bool {
        !self.passed
            && match self.kind {
                Measurement::Noise => self.noise_peak.is_some() || now >= self.expires,
                Measurement::Squelch => now >= self.expires,
                _ => false,
            }
    }

    fn observe_carrier(&mut self, keyed: bool, at: u64) {
        if self.kind == Measurement::Voice && self.transitions != 0 && at < self.expires {
            if keyed {
                self.expires = self.expires.max(at.saturating_add(VOICE_OBSERVATION_MS));
            } else if self.carrier.is_some_and(|(was_keyed, _)| was_keyed)
                && (self.voice.levels.is_some() || self.voice.frames != 0)
            {
                self.voice_released = true;
            }
        }
        self.carrier = Some((keyed, at));
        if matches!(
            self.kind,
            Measurement::Voice | Measurement::Dtmf | Measurement::DtmfFull
        ) && !keyed
        {
            self.transitions = 1;
        }
    }

    // Count fresh receiver observations, independent of the wizard's polling interval.
    fn detector_sample(&mut self, at: u64) {
        if self
            .last_detector_sample
            .replace(at)
            .is_some_and(|previous| at < previous || at - previous > FRESH_MS)
        {
            self.squelch_state_since = None;
            self.ctcss.lock_since = None;
            self.ctcss.carrier_since = None;
            self.ctcss.level_window = None;
            self.ctcss.peak = None;
        }
    }

    fn observe_dsp_squelch(&mut self, open: Option<bool>, now: u64) -> bool {
        self.detector_sample(now);
        if self.tested_squelch_level.is_some() && self.transitions < 3 {
            if open == Some(self.transitions == 1) {
                let since = *self.squelch_state_since.get_or_insert(now);
                let required = if self.transitions == 0 {
                    SQUELCH_STABLE_MS
                } else {
                    DSP_VERIFY_MS
                };
                if now.saturating_sub(since) >= required {
                    self.transitions += 1;
                    self.squelch_state_since = None;
                }
            } else {
                self.squelch_state_since = None;
            }
        }
        self.transitions == 3
    }

    fn observe_hardware_cos(&mut self, level: Option<bool>) -> bool {
        let open = level.map(|level| level != *self.idle_cos.get_or_insert(level));
        if self.transitions < 3 && open == Some(self.transitions == 1) {
            self.transitions += 1;
        }
        self.transitions == 3
    }

    fn observe_ctcss(
        &mut self,
        carrier: Option<bool>,
        detected: Option<bool>,
        peak_codes: Option<f64>,
        external: bool,
        at: u64,
    ) -> bool {
        if self.clipped || at >= self.expires {
            return false;
        }
        if !external {
            self.detector_sample(at);
            if self.transitions == 2 {
                // Check idle at the final trial gain before committing it.
                if carrier == Some(false) && detected == Some(false) {
                    let since = *self.ctcss.lock_since.get_or_insert(at);
                    if at.saturating_sub(since) >= DSP_VERIFY_MS {
                        self.transitions = 3;
                    }
                } else {
                    self.ctcss.lock_since = None;
                }
                return self.transitions == 3;
            }
        }
        match carrier {
            Some(true) if self.transitions == 1 => {
                if self.ctcss.carrier_since.is_none() {
                    self.ctcss.carrier_since = Some(at);
                    self.ctcss.peak = None;
                }
                if !external
                    && self
                        .ctcss
                        .carrier_since
                        .is_some_and(|since| at.saturating_sub(since) >= CTCSS_SETTLE_MS)
                {
                    if let Some(peak) = peak_codes {
                        // The native center slicer discharges between tone crests.
                        let window = self.ctcss.level_window.get_or_insert((at, peak));
                        window.1 = window.1.max(peak);
                        if at.saturating_sub(window.0) >= CTCSS_LEVEL_WINDOW_MS {
                            self.ctcss.peak = Some(window.1);
                            self.ctcss.level_window = None;
                        }
                    } else {
                        self.ctcss.peak = None;
                        self.ctcss.level_window = None;
                    }
                }
                let in_range = self
                    .ctcss
                    .peak
                    .is_some_and(|peak| CTCSS_TARGET_CODES.contains(&peak));
                if detected == Some(true) && (external || in_range) {
                    let lock_since = *self.ctcss.lock_since.get_or_insert(at);
                    let required = if external {
                        CTCSS_LOCK_MS
                    } else {
                        DSP_VERIFY_MS
                    };
                    if at.saturating_sub(lock_since) >= required {
                        self.transitions = 2;
                        self.ctcss.lock_since = None;
                    }
                } else {
                    self.ctcss.lock_since = None;
                }
            }
            Some(false) | None => {
                self.ctcss.carrier_since = None;
                self.ctcss.lock_since = None;
                self.ctcss.level_window = None;
                if carrier == Some(false) && detected == Some(false) {
                    match self.transitions {
                        0 => self.transitions = 1,
                        2 => self.transitions = 3,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        self.transitions == 3
    }

    fn next_ctcss_gain(&self, now: u64, draft_gain_db: f64) -> Option<f64> {
        if self.transitions != 1
            || self.ctcss.carrier_since.is_none()
            || self.clipped
            || self.ctcss.gain_steps >= CTCSS_MAX_GAIN_STEPS
            || now.saturating_add(CTCSS_SETTLE_MS + CTCSS_LEVEL_WINDOW_MS + 2 * DSP_VERIFY_MS)
                >= self.expires
        {
            return None;
        }
        let peak = self
            .ctcss
            .peak
            .filter(|peak| !CTCSS_TARGET_CODES.contains(peak))?;
        let current = self.ctcss.trial_gain_db.unwrap_or(draft_gain_db);
        // A sub-code signal can read zero until the decoder gain is raised.
        let limits = setup::CTCSS_GAIN_DB_RANGE;
        let gain =
            (current + ctcss_gain_delta(peak.max(1.0))?).clamp(*limits.start(), *limits.end());
        (gain != current).then_some(gain)
    }

    fn apply_ctcss_gain(&mut self, gain_db: f64, now: u64) {
        self.ctcss.trial_gain_db = Some(gain_db);
        self.ctcss.gain_steps += 1;
        self.ctcss.carrier_since = Some(now);
        self.ctcss.lock_since = None;
        self.ctcss.level_window = None;
        self.ctcss.peak = None;
    }

    fn result_prompt(
        &mut self,
        now: u64,
        state: MeasurementState,
        carrier: Option<bool>,
    ) -> Option<MeasurementPrompt> {
        if self.kind == Measurement::Ctcss {
            self.ctcss.carrier_active = carrier.unwrap_or(self.ctcss.carrier_active);
            if state == MeasurementState::NeedsVerification && self.ctcss.carrier_active {
                return Some(MeasurementPrompt::UnkeyRadio);
            }
        }
        (state == MeasurementState::Running
            && !(self.kind == Measurement::Dtmf && self.dtmf_complete.is_some()))
        .then(|| self.prompt(now))
    }

    fn prompt(&self, now: u64) -> MeasurementPrompt {
        use MeasurementPrompt::*;

        let carrier_after_idle = self.carrier.filter(|_| self.transitions != 0);
        match self.kind {
            Measurement::Noise => MeasureNoise,
            Measurement::Cos => match self.transitions {
                0 => WaitForIdle,
                1 => OpenSquelch,
                _ => CloseSquelch,
            },
            Measurement::Squelch if self.transitions == 1 && self.squelch_state_since.is_some() => {
                HoldCarrier
            }
            Measurement::Squelch | Measurement::Receive => match self.transitions {
                0 => WaitForIdle,
                1 => KeyRadio,
                _ => UnkeyRadio,
            },
            Measurement::Ctcss => match self.transitions {
                0 => WaitForIdle,
                1 if self.ctcss.carrier_since.is_some() => HoldCarrier,
                1 => KeyRadio,
                _ => UnkeyRadio,
            },
            Measurement::Voice => match carrier_after_idle {
                None => WaitForIdle,
                Some((false, _)) => KeyRadio,
                Some((true, _))
                    if self.voice.converged && self.voice.frames >= VOICE_OBSERVATION_FRAMES =>
                {
                    UnkeyRadio
                }
                Some((true, _)) if self.voice.confirmable => ConfirmVoice,
                Some((true, _)) => RecordVoice,
            },
            Measurement::Dtmf | Measurement::DtmfFull => match carrier_after_idle {
                None => WaitForIdle,
                Some((false, _)) => KeyRadio,
                Some((true, began))
                    if now.saturating_sub(began) < DTMF_KEYPAD_MS
                        && !(self.kind == Measurement::Dtmf
                            && self.digits == ['1', 'A', 'D', '*'])
                        && !(self.kind == Measurement::DtmfFull && self.digits.len() == 16) =>
                {
                    SendDigits
                }
                Some((true, _)) => UnkeyRadio,
            },
        }
    }
}

fn receive_check_window(kind: Measurement) -> u64 {
    match kind {
        Measurement::Noise | Measurement::Voice => 12_000,
        // Allow a clean retry of each continuous interval inside the same session.
        Measurement::Squelch | Measurement::Ctcss => 4 * DSP_VERIFY_MS + GUIDED_RECEIVE_MS,
        _ => GUIDED_RECEIVE_MS,
    }
}

fn idle_squelch_level(noise: i32) -> Option<u16> {
    // Match the USBRadioPlus tuner: lower discriminator-noise codes are quieter.
    // The extra margin keeps ordinary fluctuations in idle noise from opening squelch.
    (0..=32_767)
        .contains(&noise)
        .then(|| ((((32_767 - noise) * 999) / 32_767) + 150).min(999) as u16)
}

fn detector_multiplier(gain_db: f64) -> u32 {
    (10_f64.powf(gain_db / 20.0) as f32).to_bits()
}

fn level_dbfs(level: f32) -> Option<f64> {
    (level.is_finite() && level > 0.0).then(|| 20.0 * f64::from(level).log10())
}

fn tune_receive(profile: &mut RadioPortProfile, kind: Measurement, cos_inverted: bool) {
    let p = &mut profile.settings;
    let rx = &mut p.signals.rx;
    match kind {
        Measurement::Noise => {
            p.rx_audio.enabled = true;
            p.rx_audio.deemphasis.enabled = true;
            p.rx_audio.deemphasis.corner_hz = DEEMPHASIS_CORNER_HZ;
            p.rx_audio.input_gain_db = 0.0;
            p.rx_audio.output_gain_db = 0.0;
            p.processing.local = None;
            rx.squelch.enabled = false;
            rx.squelch_delay_ms = 0;
            rx.vad_enabled = false;
            rx.on_delay_blocks = 0;
            rx.ctcss.enabled = false;
            rx.dcs.enabled = false;
        }
        Measurement::Cos => {
            rx.squelch.enabled = true;
            if rx.squelch.binding.source == SignalSource::Dsp {
                rx.squelch.binding.source = SignalSource::SoundChipGpio;
                rx.squelch.binding.pins.clear();
            }
            rx.squelch.binding.inverted = cos_inverted;
            rx.ctcss.enabled = false;
            rx.dcs.enabled = false;
            rx.vad_enabled = false;
        }
        Measurement::Squelch | Measurement::Voice | Measurement::Dtmf | Measurement::DtmfFull => {
            if kind == Measurement::Squelch {
                rx.squelch.enabled = true;
                rx.squelch.binding.source = SignalSource::Dsp;
                rx.squelch.binding.inverted = false;
                rx.squelch.binding.pins.clear();
                p.rx_audio.deemphasis.enabled = true;
            } else if kind == Measurement::Dtmf {
                // Replay exactly one known de-emphasis stage against the same PCM.
                p.rx_audio.deemphasis.enabled = false;
                p.processing.local = None;
            } else if kind == Measurement::Voice {
                // The probe uses the ordinary receive gain with optional dynamics bypassed.
                p.processing.local = None;
            }
            rx.ctcss.enabled = false;
            rx.dcs.enabled = false;
            rx.vad_enabled = false;
        }
        Measurement::Ctcss | Measurement::Receive => {}
    }
}

fn tune_transmit(profile: &mut RadioPortProfile, drive: TestDrive) {
    let p = &mut profile.settings;
    let tx = &mut p.signals.tx;
    if matches!(drive, TestDrive::Carrier | TestDrive::Reference) {
        tx.ctcss.enabled = false;
        tx.dcs.enabled = false;
    }
    if matches!(drive, TestDrive::Reference | TestDrive::CtcssReference) {
        p.tx_audio.enabled = true;
        p.tx_audio.preemphasis.enabled = false;
        p.processing.voice_telemetry = None;
    }
    if drive == TestDrive::CtcssReference && p.tx_audio.routes.contains(&OutputRoute::Composite) {
        tx.ctcss.level_dbfs = tx.ctcss.level_dbfs.min(SHARED_CTCSS_REFERENCE_MAX_DBFS);
    }
    if drive == TestDrive::Reference {
        for lane in &mut p.tx_audio.routes {
            *lane = match *lane {
                OutputRoute::Voice | OutputRoute::Composite => OutputRoute::Voice,
                _ => OutputRoute::Disabled,
            };
        }
        if p.interface.audio.output_device_channels == 1 {
            // The released adapter averages the canonical A/B samples for mono playback.
            p.tx_audio.routes = [OutputRoute::Voice; 2];
        }
    }
}

fn provisional_native_profile(profile: &RadioPortProfile) -> RadioPortProfile {
    let mut profile = profile.clone();
    let audio = &mut profile.settings.interface.audio;
    audio.input_gain_db = None;
    audio.output_a_gain_db = None;
    audio.output_b_gain_db = None;
    audio.eeprom_enabled = false;
    // Every staged profile must release promptly when the test authority is lost.
    let tx = &mut profile.settings.signals.tx;
    tx.ctcss.turnoff = TurnoffMode::None;
    tx.dcs.turnoff_enabled = false;
    tx.off_delay_ms = 0;
    tx.off_delay_blocks = 0;
    profile
}

impl ProvisionalRadio {
    fn stop(&self) {
        self.callbacks.drive.stop();
    }

    fn open_sa818_squelch(
        &mut self,
        channel: commissioning_sa818::Channel,
    ) -> Result<(), RuntimeError> {
        if self.sa818_monitor.as_ref() == Some(&channel) {
            return self.suspend_sa818_monitor(false);
        }
        if channel.squelch == 0 {
            return Ok(());
        }
        self.restore_sa818_squelch()?;
        let monitor = channel.monitor();
        // A lost acknowledgement can still follow a successful write.
        self.sa818_monitor = Some(channel);
        commissioning_sa818::retune(&monitor)
    }

    fn suspend_sa818_monitor(&mut self, suspend: bool) -> Result<(), RuntimeError> {
        if let Some(channel) = &self.sa818_monitor
            && suspend != self.sa818_monitor_suspended
        {
            if suspend {
                commissioning_sa818::retune(channel)?;
            } else {
                // An unacknowledged command may still have opened the hardware squelch.
                self.sa818_monitor_suspended = false;
                commissioning_sa818::retune(&channel.monitor())?;
            }
            self.sa818_monitor_suspended = suspend;
        }
        Ok(())
    }

    fn restore_sa818_squelch(&mut self) -> Result<(), RuntimeError> {
        self.suspend_sa818_monitor(true)?;
        self.sa818_monitor = None;
        self.sa818_monitor_suspended = false;
        Ok(())
    }

    fn poll_close(&mut self) -> Result<bool, RuntimeError> {
        self.stop();
        self.closing = true;
        self.callbacks.probe_request.store(0, Ordering::Release);
        // The SDK commands require a running station, so restore before quiescing.
        let started = *self.close_started.get_or_insert_with(Instant::now);
        if self.finishing
            && self.dsp_squelch_verified
            && self.settings.cos_source == CosSource::Dsp
            && let Some(channel) = &self.sa818_monitor
        {
            // Later quiescence polls must retain the channel captured before restoration.
            self.hardware.sa818_restore = Some(channel.clone());
        }
        if self.restore_sa818_squelch().is_err() {
            self.restoration_failed = true;
        }
        if !self.restoration_failed {
            for (index, target) in MIXERS.into_iter().enumerate() {
                if self.changed_mixers[index]
                    && self
                        .set_mixer(target, self.original_mixers[index].expect("captured mixer"))
                        .is_ok()
                {
                    self.changed_mixers[index] = false;
                }
            }
            if self.changed_mixers.into_iter().any(|changed| changed) {
                if started.elapsed() < Duration::from_millis(250) {
                    return Ok(false);
                }
                // Keep output retirement available even after losing the mixer.
                self.restoration_failed = true;
            }
        }
        self.radio
            .poll_quiesce()
            .map_err(|_| RuntimeError::Unavailable)
    }

    fn stage(&mut self, binding: &StationBinding) -> Result<(), RuntimeError> {
        let until = Instant::now() + Duration::from_millis(250);
        let staged = (|| {
            loop {
                match self.radio.stage_station_binding(binding) {
                    Ok(StationStage::Staged) => break,
                    Ok(StationStage::Pending) if Instant::now() < until => {
                        std::thread::park_timeout(Duration::from_millis(5));
                    }
                    _ => return Err(RuntimeError::Preparation),
                }
            }
            loop {
                match self.radio.finish_station_binding(true) {
                    Ok(StationFinish::Complete) => return Ok(()),
                    Ok(StationFinish::Pending) if Instant::now() < until => {
                        std::thread::park_timeout(Duration::from_millis(5));
                    }
                    _ => return Err(RuntimeError::Preparation),
                }
            }
        })();
        if staged.is_err() {
            self.stop();
            let _ = self.radio.finish_station_binding(false);
            self.closing = true;
        }
        staged
    }

    fn reading(&mut self) -> Reading {
        let now = self.callbacks.now();
        while let Ok((token, observation)) = self.events.pop() {
            if let Some(check) = self.measurement.as_mut() {
                if token != check.token {
                    // A release may already be queued when a gain trial completes.
                    // It ends the original transmission even if it rekeyed during staging.
                    if let Some((_, old_gain)) =
                        check.retiring_voice.filter(|(prior, _)| *prior == token)
                        && !check.voice_released
                        && !check.adjusted
                    {
                        match observation {
                            ProbeEvent::Carrier { keyed: false, at } => {
                                check.observe_carrier(false, at)
                            }
                            ProbeEvent::Speech { levels, frames } => {
                                check.voice.check_retiring_window(levels, frames, old_gain)
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                match observation {
                    ProbeEvent::Carrier { keyed, at } => {
                        // A brief edge can fall between physical meter reads.
                        if check.transitions > 0 && keyed != (check.transitions == 1) {
                            check.squelch_state_since = None;
                            check.ctcss.lock_since = None;
                        }
                        check.observe_carrier(keyed, at);
                    }
                    ProbeEvent::Speech { levels, frames }
                        if !check.voice_released && !check.adjusted =>
                    {
                        let prior = check.voice.frames;
                        check
                            .voice
                            .observe(levels, frames, self.settings.rx_gain_db);
                        if check.voice.frames != prior && now < check.expires {
                            // A keyed talker can continue beyond thirty seconds. Loss of the
                            // input stream or management lease still stops the measurement.
                            check.expires = check
                                .expires
                                .max(now.saturating_add(receive_check_window(Measurement::Voice)));
                        }
                    }
                    ProbeEvent::Speech { .. } => {}
                    ProbeEvent::Noise { peak, spectrum } => {
                        check.noise_peak = Some(peak);
                        check.noise_spectrum = spectrum;
                    }
                    ProbeEvent::DtmfComplete(complete) => check.dtmf_complete = Some(complete),
                    ProbeEvent::Digit(digit) => {
                        let keep = !check.passed
                            && !check.adjusted
                            && check.digits.len() < 16
                            && (check.kind != Measurement::DtmfFull
                                || !check.digits.contains(&digit));
                        if keep {
                            check.digits.push(digit);
                        }
                    }
                }
            }
        }
        while let Ok(packet) = self.pcm.pop() {
            // The receive probe caps samples before queueing them under each token.
            if let Some(check) = self
                .measurement
                .as_mut()
                .filter(|check| check.token == packet.token)
            {
                if packet.len == 0 {
                    check.dtmf_carrier_ends.push(check.pcm.len());
                } else {
                    check.pcm.extend_from_slice(&packet.samples[..packet.len]);
                }
            }
        }
        let last_rx = self.callbacks.receive_ms.load(Ordering::Acquire);
        let physical = (last_rx != 0 && now.saturating_sub(last_rx - 1) <= FRESH_MS)
            .then(|| self.radio.physical_status_raw())
            .flatten();
        let carrier = physical.and_then(|status| bit(status.carrier_active));
        let independent =
            PhysicalTransmit::from_word(self.callbacks.feedback.load(Ordering::Acquire), now);
        let mut observations = Observations {
            dsp_squelch_verified: self.dsp_squelch_verified,
            hardware_cos_verified: self.hardware_cos_inversion.is_some(),
            hardware_cos_inverted: self.hardware_cos_inversion,
            ptt_requested: Some(self.callbacks.drive.active(now).is_some()),
            physical_ptt: independent.and_then(|value| value.observed),
            receiver_noise: self.receiver_noise,
            dtmf_deemphasis: self.dtmf_deemphasis,
            dtmf_deemphasis_changed: self.dtmf_deemphasis_changed,
            ..Observations::default()
        };
        if let Some(physical) = physical {
            let test_source = self
                .measurement
                .as_ref()
                .filter(|_| self.temporary)
                .map(|check| check.kind);
            if test_source == Some(Measurement::Cos) {
                observations.cos = carrier;
            } else if test_source == Some(Measurement::Squelch)
                || self.settings.cos_source == CosSource::Dsp
            {
                observations.squelch_open = carrier;
            } else {
                observations.cos = carrier;
            }
            observations.raw_peak_dbfs = level_dbfs(physical.receive_input_peak);
            if self.profile.interface.audio.output_device_channels == 2
                || self.callbacks.drive.active(now) == Some(TestDrive::Reference)
            {
                observations.tx_peak_dbfs = level_dbfs(physical.transmit_output_peak);
            }
            observations.adc_clipped = Some(physical.receive_input_rail_samples != 0);
            if let Some(check) = self
                .measurement
                .as_mut()
                .filter(|check| now >= check.started && !check.passed)
            {
                if check.kind == Measurement::Squelch
                    && check.tested_squelch_level.is_none()
                    && physical.receive_rssi_updated != 0
                    && idle_squelch_level(physical.receive_rssi_peak).is_some()
                {
                    let noise = physical.receive_rssi_peak;
                    check.idle_discriminator_noise = Some(
                        check
                            .idle_discriminator_noise
                            .map_or(noise, |prior| prior.min(noise)),
                    );
                }
                check.raw_peak = check.raw_peak.max(physical.receive_input_peak);
                let start = check
                    .original_clips
                    .get_or_insert(physical.input_clip_sample_count);
                check.clipped |= physical.receive_input_rail_samples != 0
                    || *start != physical.input_clip_sample_count;
            }
            if self.settings.receive_tone_family() == ToneFamily::Ctcss {
                if self.settings.rx_ctcss_source == setup::CtcssSource::Dsp {
                    observations.ctcss_detected = Some(physical.ctcss_decode_index >= 0);
                    let peak = f64::from(physical.receive_ctcss_decoder_peak) * 32_768.0;
                    observations.ctcss_decoder_peak_codes =
                        (peak >= 0.0 && peak.is_finite()).then_some(peak);
                } else {
                    observations.ctcss_detected = bit(physical.subaudible_active);
                }
            }
        }
        let result = self.measurement.as_mut().map(|check| {
            if check.kind == Measurement::Noise && check.noise_peak.is_some() {
                observations.raw_peak_dbfs = level_dbfs(check.raw_peak);
                observations.deemphasized_peak_dbfs = check.noise_peak.and_then(level_dbfs);
                observations.adc_clipped = check.original_clips.map(|_| check.clipped);
                if !check.clipped {
                    self.receiver_noise = check.noise_spectrum;
                    observations.receiver_noise = self.receiver_noise;
                }
            } else if check.kind == Measurement::Noise
                && now >= check.expires
                && physical.is_some()
                && check.raw_peak < 0.001
            {
                self.receiver_noise = Some(ReceiverNoise::Silence);
                observations.receiver_noise = self.receiver_noise;
            }
            if check.kind == Measurement::Voice {
                self.callbacks
                    .probe_until
                    .store(check.expires, Ordering::Release);
            }
            if let Some(levels) = check.voice.levels {
                observations.voice_peak_dbfs = levels.peak_dbfs;
                observations.voice_rms_dbfs = levels.rms_dbfs;
                observations.voice_lufs = levels.lufs;
            }
            if check.kind == Measurement::Voice {
                observations.adc_clipped =
                    physical.and(check.original_clips).map(|_| check.clipped);
            }
            check.passed |= now < check.expires
                && now.saturating_sub(check.started) >= FRESH_MS
                && match check.kind {
                    Measurement::Noise => {
                        check.noise_spectrum != Some(ReceiverNoise::Silence)
                            && check
                                .noise_peak
                                .is_some_and(|peak| peak > 0.0 && peak < 1.0)
                            && check.raw_peak > 0.0
                            && check.raw_peak < 1.0
                            && !check.clipped
                    }
                    Measurement::Cos => check.observe_hardware_cos(observations.cos),
                    Measurement::Squelch => check
                        .observe_dsp_squelch(observations.squelch_open, last_rx.saturating_sub(1)),
                    Measurement::Ctcss => check.observe_ctcss(
                        carrier,
                        observations.ctcss_detected,
                        observations.ctcss_decoder_peak_codes,
                        self.settings.rx_ctcss_source == setup::CtcssSource::External,
                        last_rx.saturating_sub(1),
                    ),
                    Measurement::Receive => {
                        let qualified = physical.and_then(|status| bit(status.receiver_keyed));
                        if check.transitions < 3
                            && qualified == Some(check.transitions == 1)
                            && (check.transitions != 1
                                || physical.is_some_and(|status| status.receive_output_peak > 0.0))
                        {
                            check.transitions += 1;
                        }
                        check.transitions == 3 && !check.clipped
                    }
                    Measurement::Voice | Measurement::Dtmf => false,
                    Measurement::DtmfFull => {
                        !check.clipped
                            && check.carrier.is_some_and(|(keyed, _)| !keyed)
                            && "123A456B789C*0#D"
                                .chars()
                                .all(|digit| check.digits.contains(&digit))
                    }
                };
            if check.kind == Measurement::Cos && check.passed && !check.adjusted {
                let inverted = check.idle_cos.map(|idle| self.settings.cos_inverted ^ idle);
                self.hardware_cos_inversion = inverted;
                observations.hardware_cos_verified = inverted.is_some();
                observations.hardware_cos_inverted = inverted;
            } else if check.kind == Measurement::Ctcss {
                observations.ctcss_decoder_peak_codes = check.ctcss.peak.or(observations
                    .ctcss_decoder_peak_codes
                    .filter(|_| carrier == Some(true)));
                observations.adc_clipped = check.original_clips.map(|_| check.clipped);
                if check.passed
                    && let Some(gain) = check.ctcss.trial_gain_db.take()
                {
                    // The verified trial is already the active native profile.
                    self.settings.ctcss_gain_db = gain;
                    self.profile.settings.signals.rx.ctcss.gain_db = gain;
                    self.temporary = false;
                }
            }
            let state = if check.passed {
                MeasurementState::Passed
            } else if check.kind == Measurement::Squelch
                && now >= check.expires
                && self.receiver_noise == Some(ReceiverNoise::Filtered)
            {
                MeasurementState::NotApplicable
            } else if now >= check.expires
                || (check.kind == Measurement::Ctcss && check.clipped)
                || (check.kind == Measurement::Voice && check.adjusted)
                || check.noise_peak.is_some()
                || (check.kind == Measurement::Dtmf
                    && check.dtmf_complete.is_some()
                    && (check.adjusted || check.clipped))
            {
                MeasurementState::NeedsVerification
            } else {
                MeasurementState::Running
            };
            let prompt = match check.result_prompt(now, state, carrier) {
                Some(MeasurementPrompt::ConfirmVoice | MeasurementPrompt::UnkeyRadio)
                    if check.kind == Measurement::Voice
                        && observations.adc_clipped != Some(false) =>
                {
                    Some(MeasurementPrompt::RecordVoice)
                }
                prompt => prompt,
            };
            ResultStatus {
                kind: check.kind,
                state,
                prompt,
                received: check.digits.iter().map(char::to_string).collect(),
            }
        });
        Reading {
            settings: self.settings.clone(),
            observations,
            result,
        }
    }

    fn mixer(&mut self, target: u32) -> Result<u16, RuntimeError> {
        let mut request = maintenance::request(2);
        request.command.command = abi::URP_AST_COMMAND_GET_MIXER;
        request.command.target = target;
        self.radio
            .maintenance(&mut request)
            .map_err(|_| RuntimeError::Unavailable)?;
        u16::try_from(request.command.value)
            .ok()
            .filter(|level| *level <= 999)
            .ok_or(RuntimeError::Unavailable)
    }

    fn retry_noise(&mut self, now: u64) -> Result<(), RuntimeError> {
        let check = self.measurement.as_ref().expect("active probe");
        if check.passed
            || check.noise_peak.is_none()
            || check.noise_retries >= NOISE_RETRIES
            || now.saturating_add(2_150) >= check.expires
            || !self.hardware.selected.capabilities.capture_gain
            || !(check.clipped
                || check.raw_peak >= 1.0
                || check.noise_peak.is_some_and(|peak| peak >= 1.0))
        {
            return Ok(());
        }
        let origin = self.original_mixers[0].ok_or(RuntimeError::Unavailable)?;
        let current = self.mixer(MIXERS[0])?;
        if current <= 16 {
            return Ok(());
        }
        // Step toward roughly 3 dB of reserve, then verify with fresh PCM.
        // Normalized mixer codes are not assumed to be a linear acoustic scale.
        let level = (f64::from(current) * 0.707).floor().max(16.0) as u16;
        self.changed_mixers[0] = true;
        self.set_mixer(MIXERS[0], level)?;
        self.changed_mixers[0] = origin != level;
        self.settings.capture_gain = Some(level);

        self.callbacks.probe_request.store(0, Ordering::Release);
        let token = (self.next_probe << 2) | NOISE_CAPTURE;
        self.next_probe = self
            .next_probe
            .checked_add(1)
            .ok_or(RuntimeError::Preparation)?;
        let check = self.measurement.as_mut().expect("active probe");
        check.started = now.saturating_add(100);
        check.token = token;
        check.noise_retries += 1;
        check.noise_peak = None;
        check.noise_spectrum = None;
        check.raw_peak = 0.0;
        check.original_clips = None;
        check.clipped = false;
        self.callbacks
            .probe_after
            .store(check.started, Ordering::Release);
        self.callbacks.probe_request.store(token, Ordering::Release);
        Ok(())
    }

    fn calibration(&mut self, now: u64) -> Option<(Settings, RadioPortProfile)> {
        let check = self.measurement.as_mut()?;
        if check.adjusted
            || (check.clipped
                && !matches!(
                    check.kind,
                    Measurement::Cos | Measurement::Squelch | Measurement::Voice
                ))
        {
            return None;
        }
        let mut settings = self.settings.clone();
        let mut profile = self.profile.clone();
        match check.kind {
            Measurement::Dtmf if check.dtmf_complete.is_some() => {
                check.adjusted = true;
                self.dtmf_deemphasis = Some(DtmfDeemphasis::Inconclusive);
                if check.dtmf_complete != Some(true) {
                    return None;
                }
                let fitted = calibrate_dtmf(
                    &check.pcm,
                    &check.dtmf_carrier_ends,
                    &['1', 'A', 'D', '*'],
                    settings.dtmf_gain_db,
                    settings.deemphasis,
                    profile.settings.rx_audio.deemphasis.corner_hz,
                )?;
                if let Some(enabled) = fitted.deemphasis {
                    self.dtmf_deemphasis = Some(if enabled {
                        DtmfDeemphasis::Enabled
                    } else {
                        DtmfDeemphasis::AlreadyDeemphasized
                    });
                    self.dtmf_deemphasis_changed = enabled != settings.deemphasis;
                    settings.deemphasis = enabled;
                    profile.settings.rx_audio.deemphasis.enabled = enabled;
                }
                settings.dtmf_gain_db = fitted.gain_db;
                profile.settings.signals.rx.dtmf_gain_db = settings.dtmf_gain_db;
                return Some((settings, profile));
            }
            Measurement::Cos if check.passed => {
                let inverted = self.hardware_cos_inversion?;
                if check.fallback_cos {
                    settings.cos_source = CosSource::Hardware;
                    settings.cos_pin = None;
                    if self.receiver_noise == Some(ReceiverNoise::Filtered) {
                        settings.deemphasis = false;
                        profile.settings.rx_audio.deemphasis.enabled = false;
                    }
                    let binding = &mut profile.settings.signals.rx.squelch.binding;
                    binding.source = SignalSource::SoundChipGpio;
                    binding.pins.clear();
                }
                if settings.cos_source != CosSource::Dsp {
                    settings.cos_inverted = inverted;
                    profile.settings.signals.rx.squelch.binding.inverted = inverted;
                }
            }
            Measurement::Squelch if check.passed => {
                settings.cos_source = CosSource::Dsp;
                settings.cos_inverted = false;
                settings.squelch_level = check.tested_squelch_level?;
                settings.deemphasis = true;
                settings.rx_ctcss_source = setup::CtcssSource::Dsp;
                let rx = &mut profile.settings.signals.rx;
                rx.squelch.binding.source = SignalSource::Dsp;
                rx.squelch.binding.pins.clear();
                rx.squelch.binding.inverted = false;
                rx.squelch.level = u32::from(settings.squelch_level);
                rx.ctcss.binding.source = SignalSource::Dsp;
                rx.ctcss.binding.pins.clear();
                rx.ctcss.binding.inverted = false;
                profile.settings.rx_audio.deemphasis.enabled = true;
            }
            Measurement::Squelch if now >= check.expires => {
                if self.receiver_noise == Some(ReceiverNoise::Filtered) {
                    settings.deemphasis = false;
                    profile.settings.rx_audio.deemphasis.enabled = false;
                }
                if let Some(inverted) = self.hardware_cos_inversion {
                    settings.cos_source = CosSource::Hardware;
                    settings.cos_inverted = inverted;
                    let squelch = &mut profile.settings.signals.rx.squelch.binding;
                    squelch.source = SignalSource::SoundChipGpio;
                    squelch.inverted = inverted;
                }
            }
            _ => return None,
        }
        check.adjusted = true;
        (settings != self.settings).then_some((settings, profile))
    }

    fn set_mixer(&mut self, target: u32, level: u16) -> Result<(), RuntimeError> {
        let mut request = maintenance::request(2);
        request.command.command = abi::URP_AST_COMMAND_SET_MIXER;
        request.command.target = target;
        request.command.value = i64::from(level);
        self.radio
            .maintenance(&mut request)
            .map_err(|_| RuntimeError::Preparation)?;
        (self.mixer(target)? == level)
            .then_some(())
            .ok_or(RuntimeError::Preparation)
    }

    fn capture_mixers(&mut self) -> Result<(), RuntimeError> {
        let capabilities = &self.hardware.selected.capabilities;
        let present = [
            capabilities.capture_gain,
            capabilities.tx_a_gain,
            capabilities.tx_b_gain,
        ];
        for (index, (target, present)) in MIXERS.into_iter().zip(present).enumerate() {
            if present {
                self.original_mixers[index] = Some(self.mixer(target)?);
            }
        }
        self.settings.capture_gain = self
            .settings
            .capture_gain
            .or(self.original_mixers[0].map(|level| level.max(16)));
        self.settings.tx_a_gain = self
            .settings
            .tx_a_gain
            .or(self.original_mixers[1].map(|level| level.max(16)));
        self.settings.tx_b_gain = self
            .settings
            .tx_b_gain
            .or(self.original_mixers[2].map(|level| level.max(16)));
        Ok(())
    }

    fn apply_mixers(&mut self, settings: &Settings) -> Result<(), RuntimeError> {
        let desired = [
            settings.capture_gain,
            settings.tx_a_gain,
            settings.tx_b_gain,
        ];
        for (index, level) in desired.into_iter().enumerate() {
            self.apply_mixer(index, level)?;
        }
        Ok(())
    }

    fn apply_mixer(&mut self, index: usize, desired: Option<u16>) -> Result<(), RuntimeError> {
        let Some(level) = desired.or_else(|| {
            self.changed_mixers[index]
                .then_some(self.original_mixers[index])
                .flatten()
        }) else {
            return Ok(());
        };
        let original = self.original_mixers[index].ok_or(RuntimeError::Unavailable)?;
        if desired.is_some() && !(16..=999).contains(&level) {
            return Err(RuntimeError::Rejected);
        }
        let target = MIXERS[index];
        if self.mixer(target)? != level {
            self.changed_mixers[index] = true;
            self.set_mixer(target, level)?;
        }
        self.changed_mixers[index] = level != original;
        Ok(())
    }

    fn apply_output_gains(&mut self, settings: Settings) -> Result<(), RuntimeError> {
        let update = (|| {
            if self.settings.tx_a_gain != settings.tx_a_gain {
                self.apply_mixer(1, settings.tx_a_gain)?;
            }
            if self.settings.tx_b_gain != settings.tx_b_gain {
                self.apply_mixer(2, settings.tx_b_gain)?;
            }
            Ok(())
        })();
        if update.is_err() {
            self.stop();
            self.closing = true;
        } else {
            self.settings = settings;
            self.callbacks.drive.keepalive(self.callbacks.now());
        }
        update
    }

    fn persist_mixers(&mut self) {
        let audio = self
            .hardware
            .interface
            .get_mut("audio")
            .and_then(Value::as_object_mut)
            .expect("bound audio settings");
        for (index, (field, level)) in [
            ("input_gain_db", self.settings.capture_gain),
            ("output_a_gain_db", self.settings.tx_a_gain),
            ("output_b_gain_db", self.settings.tx_b_gain),
        ]
        .into_iter()
        .enumerate()
        {
            if self.id != self.profile.id
                && level == self.original_mixers[index].map(|level| level.max(16))
            {
                continue;
            }
            if let Some(level) = level {
                audio.insert(
                    field.into(),
                    json!(20.0 * (f64::from(level) / 500.0).log10()),
                );
            }
        }
    }
}

fn physical_interface(info: commissioning_hardware::AudioInterface) -> Interface {
    let control_note = info
        .identity
        .as_ref()
        .and_then(commissioning_presets::separate_control);
    let separate_control = control_note.is_some();
    let recommended = info
        .identity
        .as_ref()
        .filter(|_| !separate_control)
        .and_then(commissioning_presets::recommend);
    let label = recommended
        .map(|preset| preset.describe().name.to_owned())
        .unwrap_or_else(|| {
            format!(
                "{} ({})",
                info.identity
                    .as_ref()
                    .and_then(|identity| identity.product.as_deref())
                    .unwrap_or("USB radio"),
                info.device_identifier
            )
        });
    Interface {
        id: format!("usb:{}", info.device_identifier),
        label,
        available: !separate_control,
        location: Some(info.usb_interface_path),
        serial: info.serial,
        device_identifier: info.device_identifier,
        audio: Some(public_pair(info.audio)),
        capabilities: Capabilities {
            capture_gain: info.mixers.adc_gain,
            tx_a_gain: info.mixers.dac_a_gain,
            tx_b_gain: info.mixers.dac_b_gain,
            cos: !separate_control,
            external_ctcss: !separate_control,
            ptt: !separate_control,
            dsp_squelch: true,
            dsp_ctcss: true,
            dcs: true,
        },
        control_pins: Vec::new(),
        usb_identity: info.identity,
        presets: if separate_control {
            Vec::new()
        } else {
            commissioning_presets::choices(recommended)
        },
        recommended_preset: recommended,
        selected_preset: None,
        control_note,
    }
}

fn public_pair(pair: commissioning_hardware::AudioPair) -> setup::AudioPair {
    setup::AudioPair {
        alsa_card: pair.alsa_card_index,
        capture_index: pair.capture_index as i32,
        playback_index: pair.playback_index as i32,
        capture_channels: pair.input_channels,
        playback_channels: pair.output_channels,
    }
}

fn hardware(
    mut interface: Interface,
    usb: bool,
    selected: Option<setup::PresetId>,
) -> PortHardware {
    let backend = if usb { "radio_interface" } else { "alsa" };
    let pair = interface.audio.as_ref().expect("bound audio pair");
    let mut audio = json!({
        "backend":backend,
        "device_selection":"exact",
        "device_identifier":interface.device_identifier,
        "input_device_channels":pair.capture_channels,
        "output_device_channels":pair.playback_channels
    });
    if let Some(serial) = &interface.serial {
        audio["usb_serial"] = json!(serial);
    }
    let mut fields = Map::from_iter([("audio".into(), audio)]);
    if let Some(preset) = selected {
        let wiring = preset.wiring();
        fields.insert("gpio".into(), json!({"wiring_profile": wiring}));
        interface.selected_preset = Some(preset);
        interface.capabilities.external_ctcss = preset.dedicated_ctcss();
        if preset.radioless() {
            interface.capabilities.ptt = false;
            interface.capabilities.dsp_squelch = false;
            interface.capabilities.dsp_ctcss = false;
            interface.capabilities.dcs = false;
        }
        if preset == setup::PresetId::DingotelSph {
            interface.control_pins.push("3".into());
        }
    }
    PortHardware {
        selected: interface,
        interface: fields,
        sa818_restore: None,
    }
}

impl Host {
    pub(super) fn suspend_setup_port(
        &mut self,
        session: ResourceId,
        profile: &RadioPortProfile,
    ) -> Result<(), RuntimeError> {
        if self.suspended_setup_port.is_none() {
            let name = profile.id.to_string();
            let settings = self
                .runtime
                .settings(&name)
                .ok_or(RuntimeError::MissingNode)?;
            let lease = self
                .leases
                .iter()
                .rev()
                .find(|(local, _)| *local == name)
                .map(|(_, lease)| Arc::clone(lease))
                .ok_or(RuntimeError::MissingNode)?;
            let priority = lease.lock().unwrap_or_else(|err| err.into_inner());
            if priority.maintenance.is_some() || priority.binding.preview.occupied() {
                return Err(RuntimeError::Rejected);
            }
            drop(priority);
            self.suspended_setup_port = Some(SuspendedPort {
                session,
                settings: GenerationSettings {
                    node: name.clone(),
                    device: profile.interface.audio.device_identifier.clone(),
                    receive_maximum: MAXIMUM_FRAMES,
                    transmit_maximum: MAXIMUM_FRAMES,
                    squelch_delay_ms: settings.squelch_delay_ms,
                    status_snapshot_interval_ms: settings.status_snapshot_interval_ms,
                },
                device: Device {
                    name,
                    lease,
                    services: self.services,
                },
                restoring: false,
                reopened: false,
                finished: None,
            });
        }
        let prior = self
            .suspended_setup_port
            .as_mut()
            .expect("retained port owner");
        if prior.session != session || prior.restoring || !prior.device.quiesce() {
            return Err(RuntimeError::Busy);
        }
        prior.device.close();
        Ok(())
    }

    pub(super) fn resume_setup_port(&mut self) -> Result<(), RuntimeError> {
        let Some(prior) = self.suspended_setup_port.as_mut() else {
            return Ok(());
        };
        prior.restoring = true;
        if !prior.reopened {
            if !prior.device.quiesce() {
                return Err(RuntimeError::Busy);
            }
            prior.device.close();
            if !prior.device.restore(&prior.settings) {
                return Err(RuntimeError::Busy);
            }
            prior.reopened = true;
        }
        if !prior.device.activation_ready()? {
            return Err(RuntimeError::Busy);
        }
        self.suspended_setup_port = None;
        Ok(())
    }

    fn commissioning_permitted(
        runtime: &mut Runtime<Audio, GenerationControl>,
        port: &PortKey,
    ) -> bool {
        let enabled = runtime
            .modular_configuration()
            .filter(|domain| {
                !domain.scopes.values().any(|scope| {
                    scope.metadata.enabled
                        && scope.equipment.settings.fans.iter().any(|fan| {
                            fan.enabled
                                && fan.mode != FanMode::Temperature
                                && fan.ptt_nodes.contains(port)
                        })
                })
            })
            .map(|domain| {
                domain
                    .scopes
                    .iter()
                    .filter(|(scope, settings)| {
                        matches!(scope, ResourceScope::Site(_)) || settings.metadata.enabled
                    })
                    .map(|(scope, _)| match scope {
                        ResourceScope::Site(id) | ResourceScope::Port(id) => id.to_string(),
                    })
                    .collect::<Vec<_>>()
            });
        enabled.is_some_and(|scopes| {
            scopes.into_iter().all(|name| {
                runtime
                    .site_controller(&name)
                    .is_some_and(|site| !site.transmit_inhibited())
            })
        })
    }

    fn inventory_commissioning(
        &self,
        excluded_port: Option<ResourceId>,
    ) -> Result<Vec<Interface>, RuntimeError> {
        let live = self.runtime.modular_configuration();
        let mut devices = commissioning_hardware::inventory()?
            .into_iter()
            .map(physical_interface)
            .collect::<Vec<_>>();
        if let Some(live) = live {
            use rpt_advanced_core::config::resources::profiles::radio::{
                AudioBackend, DeviceSelection,
            };
            for port in live
                .registry
                .port_keys()
                .filter_map(|(_, id)| live.radio.port(id))
                .filter(|profile| profile.metadata.enabled)
                .filter(|profile| Some(profile.id) != excluded_port)
            {
                let audio = &port.interface.audio;
                if audio.backend == AudioBackend::NetworkHub {
                    continue;
                }
                for interface in &mut devices {
                    if interface.device_identifier == audio.device_identifier
                        || interface.location.as_ref() == Some(&audio.device_identifier)
                        || (!audio.usb_serial.is_empty()
                            && interface.serial.as_ref() == Some(&audio.usb_serial))
                        || (audio.backend == AudioBackend::SoundChip
                            && audio.selection == DeviceSelection::Automatic)
                        || audio
                            .device_identifier
                            .strip_prefix("hw:")
                            .and_then(|route| route.split(',').next()?.parse::<u32>().ok())
                            .is_some_and(|card| {
                                interface
                                    .audio
                                    .as_ref()
                                    .is_some_and(|pair| pair.alsa_card == card)
                            })
                    {
                        interface.available = false;
                        interface.control_note = None;
                    }
                }
            }
        }
        if let Some(current) = &self.commissioning {
            let pair = current
                .hardware
                .selected
                .audio
                .as_ref()
                .expect("bound audio pair");
            for interface in &mut devices {
                if interface
                    .audio
                    .as_ref()
                    .is_some_and(|other| pair.alsa_card == other.alsa_card)
                {
                    interface.available = false;
                    interface.control_note = None;
                }
            }
        }
        Ok(devices)
    }

    fn unassigned_sa818_devices(&self) -> Result<Vec<String>, RuntimeError> {
        let live = self
            .runtime
            .modular_configuration()
            .ok_or(RuntimeError::Unavailable)?;
        let mut reserved = std::collections::BTreeSet::new();
        let setup_port = self.commissioning.as_ref().map(|owner| owner.profile.id);
        for (_, id) in live.registry.port_keys() {
            let Some(profile) = live.radio.port(id).filter(|port| port.metadata.enabled) else {
                continue;
            };
            if Some(id) != setup_port
                && let Some(path) = &profile.interface.serial.device
            {
                reserved.extend(commissioning_sa818::serial_identity(path));
            }
            for key in ["rig_pathname", "ptt_pathname", "dcd_pathname"] {
                if let Some(path) = profile.remote.hamlib_options.get(key) {
                    reserved.extend(commissioning_sa818::serial_identity(path));
                }
            }
        }
        for settings in live.acquisition.values() {
            let endpoints = settings
                .sensors
                .iter()
                .filter(|item| item.enabled)
                .filter_map(|item| item.endpoint.as_ref())
                .chain(
                    settings
                        .inputs
                        .iter()
                        .filter(|item| item.enabled)
                        .filter_map(|item| item.endpoint.as_ref()),
                )
                .chain(
                    settings
                        .outputs
                        .iter()
                        .filter(|item| item.enabled)
                        .filter_map(|item| item.endpoint.as_ref()),
                );
            reserved.extend(
                endpoints
                    .filter(|endpoint| endpoint.backend == SiteBackend::Serial)
                    .filter_map(|endpoint| commissioning_sa818::serial_identity(&endpoint.device)),
            );
        }
        let ports = commissioning_sa818::devices();
        Ok(ports
            .into_iter()
            .filter(|device| {
                commissioning_sa818::serial_identity(device)
                    .is_some_and(|identity| !reserved.contains(&identity))
            })
            .collect())
    }

    fn bind_commissioning(&self, selection: &Selection) -> Result<PortHardware, RuntimeError> {
        let (selector, requested) = match selection {
            Selection::Existing { existing_port } => {
                let live = self
                    .runtime
                    .modular_configuration()
                    .ok_or(RuntimeError::Unavailable)?;
                let profile = live
                    .radio
                    .port(*existing_port)
                    .ok_or(RuntimeError::MissingNode)?;
                let audio = &profile.interface.audio;
                if audio.backend == AudioBackend::NetworkHub {
                    return Err(RuntimeError::Unavailable);
                }
                let selector = &audio.device_identifier;
                if audio.backend == AudioBackend::Alsa {
                    return self.bind_commissioning(&Selection::Manual {
                        manual: setup::ManualSelection {
                            backend: setup::Backend::Alsa,
                            device_identifier: selector.clone(),
                        },
                    });
                }
                let mut inventory = self.inventory_commissioning(Some(*existing_port))?;
                let index = inventory
                    .iter()
                    .position(|entry| {
                        &entry.device_identifier == selector
                            || entry.location.as_ref() == Some(selector)
                            || !audio.usb_serial.is_empty()
                                && entry.serial.as_ref() == Some(&audio.usb_serial)
                    })
                    .ok_or(RuntimeError::MissingNode)?;
                let entry = inventory.swap_remove(index);
                if !entry.available {
                    return Err(RuntimeError::Busy);
                }
                let preset = entry.recommended_preset;
                return Ok(hardware(entry, true, preset));
            }
            Selection::Discovered {
                interface_id,
                preset,
            } => (interface_id, *preset),
            Selection::Manual { manual } if manual.backend == setup::Backend::Usb => {
                (&manual.device_identifier, None)
            }
            Selection::Manual { manual } => {
                let id = manual.device_identifier.clone();
                let pair = commissioning_hardware::resolve_manual(&id, 1, 1)?;
                let entry = Interface {
                    id: id.clone(),
                    label: format!("ALSA {id}"),
                    available: self.commissioning.is_none(),
                    device_identifier: id,
                    serial: None,
                    location: None,
                    audio: Some(public_pair(pair)),
                    capabilities: Capabilities {
                        dsp_squelch: true,
                        dsp_ctcss: true,
                        dcs: true,
                        ..Capabilities::default()
                    },
                    control_pins: Vec::new(),
                    usb_identity: None,
                    presets: Vec::new(),
                    recommended_preset: None,
                    selected_preset: None,
                    control_note: None,
                };
                return Ok(hardware(entry, false, None));
            }
        };
        let entry = self
            .inventory_commissioning(None)?
            .into_iter()
            .find(|entry| {
                &entry.id == selector
                    || &entry.device_identifier == selector
                    || entry.location.as_ref() == Some(selector)
            })
            .ok_or(RuntimeError::MissingNode)?;
        if !entry.available {
            return Err(RuntimeError::Busy);
        }
        let selected = requested.or(entry.recommended_preset);
        if selected.is_some_and(|id| !entry.presets.iter().any(|preset| preset.id == id)) {
            return Err(RuntimeError::Rejected);
        }
        Ok(hardware(entry, true, selected))
    }

    fn open_commissioning(
        &mut self,
        id: ResourceId,
        hardware: PortHardware,
        settings: Settings,
        profile: RadioPortProfile,
        revision: String,
    ) -> Result<Reading, RuntimeError> {
        if self.commissioning.is_some() || !self.modular_revision_matches(&revision) {
            return Err(RuntimeError::Busy);
        }
        let audio = &profile.interface.audio;
        if audio.device_identifier != hardware.selected.device_identifier
            || audio.usb_serial.as_str() != hardware.selected.serial.as_deref().unwrap_or_default()
        {
            return Err(RuntimeError::Rejected);
        }
        if self.radio_preparation.api.is_none() {
            self.radio_preparation.api = Some(
                crate::configuration_radio::RadioPreparationApi::open()
                    .map_err(|_| RuntimeError::Preparation)?,
            );
        }
        let api = self
            .radio_preparation
            .api
            .as_ref()
            .expect("commissioning station API");
        let station = api
            .prepare_station(&provisional_native_profile(&profile), "6")
            .map_err(|_| RuntimeError::Preparation)?;
        let binding = self
            .services
            .prepare_station_binding(&station, RadioTicket::next_serial()?)
            .map_err(|_| RuntimeError::Preparation)?;
        if profile.id != id && profile.metadata.enabled {
            self.suspend_setup_port(id, &profile)?;
        }
        let radio = binding
            .open_radio(MAXIMUM_FRAMES)
            .map_err(|_| RuntimeError::Device)?;
        let (events_send, events) = RingBuffer::new(32);
        let (pcm_send, pcm) = RingBuffer::new(CAPTURE_SAMPLES / PROBE_PACKET + 32);
        let reference_peak = if hardware
            .selected
            .selected_preset
            .is_some_and(setup::PresetId::radioless)
        {
            0.063_095_73 // −24 dBFS for direct speaker playback.
        } else {
            REFERENCE_PEAK
        };
        let callbacks = Box::new(Callbacks {
            epoch: Instant::now(),
            drive: Drive::new(self.runtime.configuration_gate()),
            receive_ms: AtomicU64::new(0),
            feedback: AtomicU64::new(0),
            ptt_idle_ms: AtomicU64::new(0),
            cached_gpio_service: profile.interface.audio.backend == AudioBackend::SoundChip
                && profile.signals.tx.ptt.source == SignalSource::SoundChipGpio,
            probe: UnsafeCell::new(ReceiveProbe::new(events_send, pcm_send)),
            probe_request: AtomicU64::new(0),
            probe_after: AtomicU64::new(0),
            probe_until: AtomicU64::new(0),
            dtmf_gain: AtomicU32::new(detector_multiplier(settings.dtmf_gain_db)),
            reference_phase: AtomicU32::new(0),
            reference: std::array::from_fn(|i| {
                (std::f32::consts::TAU * i as f32 / 48.0).sin() * reference_peak
            }),
        });
        let mut owner = ProvisionalRadio {
            radio,
            callbacks,
            id,
            revision,
            hardware,
            settings,
            profile,
            measurement: None,
            events,
            pcm,
            next_probe: 1,
            closing: false,
            finishing: false,
            original_mixers: [None; 3],
            changed_mixers: [false; 3],
            temporary: false,
            close_started: None,
            restoration_failed: false,
            hardware_cos_inversion: None,
            receiver_noise: None,
            dtmf_deemphasis: None,
            dtmf_deemphasis_changed: false,
            sa818_monitor: None,
            sa818_monitor_suspended: false,
            dsp_squelch_verified: false,
        };
        let context = ptr::from_ref(owner.callbacks.as_ref())
            .cast::<c_void>()
            .cast_mut();
        // SAFETY: the stable boxed callback state is retained until confirmed radio retirement.
        let activated = unsafe {
            owner.radio.bind_feedback(abi::UrpRadioFeedbackPort {
                struct_size: size_of::<abi::UrpRadioFeedbackPort>() as u32,
                abi_version: abi::URP_RADIO_FEEDBACK_ABI_VERSION,
                context,
                publish: Some(feedback),
            });
            owner
                .radio
                .activate(Some(receive), context, Some(transmit), context)
        };
        let result = if activated.is_err() {
            Err(RuntimeError::Device)
        } else {
            owner
                .capture_mixers()
                .and_then(|()| owner.apply_mixers(&owner.settings.clone()))
                .map(|()| owner.reading())
        };
        if result.is_err() {
            owner.closing = true;
        }
        self.commissioning = Some(owner);
        result
    }

    pub(super) fn maintain_commissioning(&mut self) {
        let Some(owner) = self.commissioning.as_ref() else {
            if self
                .suspended_setup_port
                .as_ref()
                .is_some_and(|port| port.restoring && port.finished.is_none())
            {
                let _ = self.resume_setup_port();
            }
            return;
        };
        let permitted = Self::commissioning_permitted(&mut self.runtime, &owner.profile.key);
        let current = self.modular_revision_matches(&owner.revision)
            && owner.callbacks.drive.lease_current(owner.callbacks.now());
        let owner = self.commissioning.as_mut().expect("retained owner");
        if !current || owner.closing {
            if owner.poll_close() == Ok(true) && (!current || !owner.finishing) {
                self.commissioning = None;
                let _ = self.resume_setup_port();
            }
            return;
        }
        owner
            .callbacks
            .drive
            .refresh_site(owner.callbacks.now(), permitted);
        if owner.radio.service().is_err() {
            owner.stop();
            owner.closing = true;
            return;
        }
        let Some(kind) = owner.measurement.as_ref().map(|check| check.kind) else {
            return;
        };
        let now = owner.callbacks.now();
        let reading = owner.reading();
        if kind == Measurement::Voice {
            if self
                .maintain_voice(now, reading.observations.adc_clipped)
                .is_err()
            {
                let owner = self.commissioning.as_mut().expect("retained owner");
                owner.stop();
                owner.closing = true;
            }
            return;
        }
        if kind == Measurement::Ctcss {
            let check = owner.measurement.as_ref().expect("active probe");
            if now >= check.expires || check.clipped {
                if self.restore_commissioning_profile().is_err() {
                    self.commissioning.as_mut().expect("retained owner").closing = true;
                }
            } else if let Some(gain) = check.next_ctcss_gain(now, owner.settings.ctcss_gain_db) {
                let mut profile = owner.profile.clone();
                profile.settings.signals.rx.ctcss.gain_db = gain;
                if self.apply_commissioning_profile(&profile, true).is_err() {
                    self.commissioning.as_mut().expect("retained owner").closing = true;
                } else {
                    let owner = self.commissioning.as_mut().expect("retained owner");
                    let at = owner.callbacks.now();
                    owner
                        .measurement
                        .as_mut()
                        .expect("active probe")
                        .apply_ctcss_gain(gain, at);
                }
            }
            return;
        }
        if kind == Measurement::Noise {
            if owner.retry_noise(now).is_err() {
                owner.stop();
                owner.closing = true;
            }
            return;
        }
        if kind == Measurement::Squelch {
            let check = owner.measurement.as_ref().expect("active probe");
            if check.passed {
                owner.dsp_squelch_verified = true;
            } else if now >= check.expires && owner.restore_sa818_squelch().is_err() {
                owner.closing = true;
                return;
            }
        }
        if kind == Measurement::Cos
            && owner.settings.cos_source == CosSource::Dsp
            && owner.dsp_squelch_verified
            && owner
                .measurement
                .as_ref()
                .is_some_and(|check| check.passed || now >= check.expires)
            && owner.suspend_sa818_monitor(false).is_err()
        {
            owner.closing = true;
            return;
        }
        let threshold = owner.measurement.as_ref().and_then(|check| {
            (kind == Measurement::Squelch
                && check.tested_squelch_level.is_none()
                && now.saturating_sub(check.started) >= SQUELCH_SAMPLE_MS
                && now < check.expires)
                .then_some(check.idle_discriminator_noise)
                .flatten()
                .and_then(idle_squelch_level)
        });
        if let Some(level) = threshold {
            let mut profile = owner.profile.clone();
            tune_receive(&mut profile, Measurement::Squelch, false);
            profile.settings.signals.rx.squelch.level = u32::from(level);
            if self.apply_commissioning_profile(&profile, true).is_err() {
                self.commissioning.as_mut().expect("retained owner").closing = true;
                return;
            }
            let owner = self.commissioning.as_mut().expect("retained owner");
            let check = owner.measurement.as_mut().expect("active probe");
            check.tested_squelch_level = Some(level);
            check.started = owner.callbacks.now();
            return;
        }
        if let Some((settings, profile)) = owner.calibration(now) {
            let mut measurement_profile = profile.clone();
            if !matches!(
                kind,
                Measurement::Squelch | Measurement::Cos | Measurement::Dtmf
            ) {
                tune_receive(&mut measurement_profile, kind, settings.cos_inverted);
            }
            if self
                .apply_commissioning_profile(&measurement_profile, measurement_profile != profile)
                .is_err()
            {
                self.commissioning.as_mut().expect("retained owner").closing = true;
                return;
            }
            let owner = self.commissioning.as_mut().expect("retained owner");
            owner.callbacks.dtmf_gain.store(
                detector_multiplier(settings.dtmf_gain_db),
                Ordering::Release,
            );
            owner.settings = settings;
            owner.profile = profile;
            let check = owner.measurement.as_mut().expect("active probe");
            if kind == Measurement::Dtmf {
                check.passed = true;
                check.digits = vec!['1', 'A', 'D', '*'];
            }
        } else if owner.measurement.as_ref().is_some_and(|check| match kind {
            Measurement::Squelch => !check.passed && now >= check.expires,
            Measurement::Cos => check.passed || now >= check.expires,
            Measurement::Dtmf => {
                !check.passed && (check.adjusted || check.clipped || now >= check.expires)
            }
            _ => false,
        }) {
            if kind == Measurement::Dtmf {
                owner
                    .dtmf_deemphasis
                    .get_or_insert(DtmfDeemphasis::Inconclusive);
            }
            if self.restore_commissioning_profile().is_err() {
                self.commissioning.as_mut().expect("retained owner").closing = true;
            }
        }
    }

    /// Stage gain trials without changing retained settings. Only a carrier release
    /// with actual unclipped evidence can select a gain for the saved draft.
    fn maintain_voice(&mut self, now: u64, clipped: Option<bool>) -> Result<(), RuntimeError> {
        let owner = self.commissioning.as_mut().expect("retained owner");
        let check = owner.measurement.as_mut().expect("active probe");
        if check.adjusted {
            return Ok(());
        }
        if check.voice_released || check.clipped || now >= check.expires {
            owner.callbacks.probe_request.store(0, Ordering::Release);
            check.adjusted = true;
            if check.voice_released
                && clipped == Some(false)
                && now < check.expires
                && let Some((gain, levels)) = check.voice.confirmed
            {
                // An operator may have released while an optional finer trial was
                // being applied. Restore the most recent gain actually verified.
                owner.settings.rx_gain_db = gain;
                owner.profile.settings.rx_audio.input_gain_db = gain;
                check.voice.levels = Some(levels);
                check.passed = true;
            }
            return self.restore_commissioning_profile();
        }
        if let Some(gain) = check.voice.next_gain
            && clipped == Some(false)
        {
            let mut profile = owner.profile.clone();
            profile.settings.rx_audio.input_gain_db = gain;
            tune_receive(
                &mut profile,
                Measurement::Voice,
                owner.settings.cos_inverted,
            );
            self.apply_commissioning_profile(&profile, true)?;
            let owner = self.commissioning.as_mut().expect("retained owner");
            let check = owner.measurement.as_mut().expect("active probe");
            let token = (owner.next_probe << 2) | VOICE_CONTINUATION | VOICE_CAPTURE;
            owner.next_probe = owner
                .next_probe
                .checked_add(1)
                .ok_or(RuntimeError::Preparation)?;
            check.retiring_voice = Some((
                check.token,
                check.voice.trial_gain.unwrap_or(owner.settings.rx_gain_db),
            ));
            check.voice.begin_trial(gain);
            check.token = token;
            owner
                .callbacks
                .probe_request
                .store(token, Ordering::Release);
        }
        Ok(())
    }

    fn commissioning_owner(
        &mut self,
        id: ResourceId,
    ) -> Result<&mut ProvisionalRadio, RuntimeError> {
        self.maintain_commissioning();
        self.commissioning
            .as_mut()
            .filter(|owner| owner.id == id && !owner.closing)
            .ok_or(RuntimeError::MissingNode)
    }

    fn prepare_commissioning_update(
        &self,
        profile: &RadioPortProfile,
    ) -> Result<StationBinding, RuntimeError> {
        let api = self
            .radio_preparation
            .api
            .as_ref()
            .ok_or(RuntimeError::Unavailable)?;
        let station = api
            .prepare_station(&provisional_native_profile(profile), "6")
            .map_err(|_| RuntimeError::Preparation)?;
        self.services
            .prepare_station_binding(&station, RadioTicket::next_serial()?)
            .map_err(|_| RuntimeError::Preparation)
    }

    fn apply_commissioning_profile(
        &mut self,
        profile: &RadioPortProfile,
        temporary: bool,
    ) -> Result<(), RuntimeError> {
        let binding = self.prepare_commissioning_update(profile)?;
        let owner = self
            .commissioning
            .as_mut()
            .ok_or(RuntimeError::MissingNode)?;
        owner.stage(&binding)?;
        owner.temporary = temporary;
        Ok(())
    }

    fn restore_commissioning_profile(&mut self) -> Result<(), RuntimeError> {
        let owner = self
            .commissioning
            .as_ref()
            .ok_or(RuntimeError::MissingNode)?;
        if owner.temporary {
            let profile = owner.profile.clone();
            self.apply_commissioning_profile(&profile, false)?;
        }
        Ok(())
    }

    fn input_commissioning(
        &mut self,
        id: ResourceId,
        input: Input,
        profile: Option<RadioPortProfile>,
    ) -> Result<Reading, RuntimeError> {
        let owner = self.commissioning_owner(id)?;
        let now = owner.callbacks.now();
        match input {
            Input::Keepalive => owner.callbacks.drive.keepalive(now),
            Input::Stop => {
                owner.stop();
                owner.callbacks.probe_request.store(0, Ordering::Release);
                owner.measurement = None;
                owner.suspend_sa818_monitor(owner.settings.cos_source != CosSource::Dsp)?;
                self.restore_commissioning_profile()?;
            }
            Input::Measure(kind) | Input::Sa818Measure(kind, _) => {
                owner.stop();
                owner.callbacks.probe_request.store(0, Ordering::Release);
                if kind == Measurement::Cos && !owner.hardware.selected.capabilities.cos {
                    return Err(RuntimeError::Unavailable);
                }
                if let Input::Sa818Measure(_, channel) = input {
                    if !matches!(kind, Measurement::Noise | Measurement::Squelch)
                        || !owner.hardware.selected.capabilities.dsp_squelch
                    {
                        return Err(RuntimeError::Rejected);
                    }
                    if let Err(error) = owner.open_sa818_squelch(channel) {
                        owner.restore_sa818_squelch()?;
                        return Err(error);
                    }
                } else if kind == Measurement::Cos {
                    owner.suspend_sa818_monitor(true)?;
                } else if owner.dsp_squelch_verified {
                    owner.suspend_sa818_monitor(owner.settings.cos_source != CosSource::Dsp)?;
                }
                if kind == Measurement::Noise {
                    owner.receiver_noise = None;
                } else if kind == Measurement::Dtmf {
                    owner.dtmf_deemphasis = None;
                    owner.dtmf_deemphasis_changed = false;
                }
                let fallback_cos = kind == Measurement::Cos
                    && owner.settings.cos_source == CosSource::Dsp
                    && !owner.dsp_squelch_verified
                    && owner
                        .measurement
                        .as_ref()
                        .is_some_and(|check| check.supports_carrier_fallback(now));
                let baseline = owner.profile.clone();
                let mut profile = baseline.clone();
                tune_receive(&mut profile, kind, owner.settings.cos_inverted);
                if profile != baseline {
                    self.apply_commissioning_profile(&profile, true)?;
                } else {
                    self.restore_commissioning_profile()?;
                }
                let owner = self.commissioning.as_mut().expect("retained owner");
                if kind == Measurement::Squelch {
                    owner.dsp_squelch_verified = false;
                } else if kind == Measurement::Cos {
                    owner.hardware_cos_inversion = None;
                }
                let mode = match kind {
                    Measurement::Noise => NOISE_CAPTURE,
                    Measurement::Voice => VOICE_CAPTURE,
                    Measurement::Dtmf | Measurement::DtmfFull => DTMF_CAPTURE,
                    _ => 0,
                };
                let sequence = owner.next_probe;
                owner.next_probe = sequence.checked_add(1).ok_or(RuntimeError::Preparation)?;
                let token = (sequence << 2) | mode;
                let started = owner.callbacks.now();
                let window = if kind == Measurement::Ctcss
                    && owner.settings.rx_ctcss_source == setup::CtcssSource::External
                {
                    GUIDED_RECEIVE_MS
                } else {
                    receive_check_window(kind)
                };
                let expires = started.saturating_add(window);
                let original_clips = owner
                    .radio
                    .physical_status_raw()
                    .map(|status| status.input_clip_sample_count);
                let mut check = Check::new(kind, started, expires, token, original_clips);
                check.fallback_cos = fallback_cos;
                owner.measurement = Some(check);
                owner
                    .callbacks
                    .probe_after
                    .store(started, Ordering::Release);
                owner
                    .callbacks
                    .probe_until
                    .store(expires, Ordering::Release);
                owner
                    .callbacks
                    .probe_request
                    .store(token, Ordering::Release);
            }
            Input::Settings(settings) => {
                if owner.settings.same_except_output_gains(&settings) {
                    owner.apply_output_gains(settings)?;
                    return Ok(owner.reading());
                }
                let profile = profile.ok_or(RuntimeError::Rejected)?;
                if profile.id != owner.profile.id
                    || profile.interface.audio != owner.profile.interface.audio
                {
                    owner.stop();
                    return Err(RuntimeError::Rejected);
                }
                let mut expected = owner.settings.clone();
                expected.tx_a_gain = settings.tx_a_gain;
                expected.tx_b_gain = settings.tx_b_gain;
                expected.tx_signaling_level_dbfs = settings.tx_signaling_level_dbfs;
                let live_tone = owner
                    .callbacks
                    .drive
                    .active(now)
                    .filter(|test| expected == settings && test.signaling_calibration());
                let recheck_cos = owner
                    .measurement
                    .as_ref()
                    .filter(|check| check.kind == Measurement::Cos)
                    .filter(|_| owner.settings.cos_inverted != settings.cos_inverted)
                    .map(|check| check.token);
                if live_tone.is_none() {
                    owner.stop();
                }
                owner.measurement = None;
                owner.callbacks.probe_request.store(0, Ordering::Release);
                let mut active_profile = profile.clone();
                if let Some(test) = live_tone {
                    tune_transmit(&mut active_profile, test);
                }
                if recheck_cos.is_some() {
                    tune_receive(&mut active_profile, Measurement::Cos, settings.cos_inverted);
                }
                if let Err(error) =
                    self.apply_commissioning_profile(&active_profile, active_profile != profile)
                {
                    self.commissioning.as_ref().expect("retained owner").stop();
                    return Err(error);
                }
                let owner = self.commissioning.as_mut().expect("retained owner");
                if let Err(error) = owner.apply_mixers(&settings) {
                    owner.stop();
                    owner.closing = true;
                    return Err(error);
                }
                owner.callbacks.dtmf_gain.store(
                    detector_multiplier(settings.dtmf_gain_db),
                    Ordering::Release,
                );
                if let Some(token) = recheck_cos {
                    let started = owner.callbacks.now();
                    owner.measurement = Some(Check::new(
                        Measurement::Cos,
                        started,
                        started.saturating_add(GUIDED_RECEIVE_MS),
                        token,
                        None,
                    ));
                }
                if owner.settings.squelch_level != settings.squelch_level {
                    owner.dsp_squelch_verified = false;
                }
                if owner.settings.cos_pin != settings.cos_pin {
                    owner.hardware_cos_inversion = None;
                }
                if let Err(error) = owner.suspend_sa818_monitor(
                    recheck_cos.is_some() || settings.cos_source != CosSource::Dsp,
                ) {
                    owner.stop();
                    owner.closing = true;
                    return Err(error);
                }
                owner.profile = profile;
                owner.settings = settings;
                if live_tone.is_some() {
                    // The prepared station update and mixer writes retain the running TX.
                    // A slow or failed update cannot revive expired drive authority.
                    owner.callbacks.drive.keepalive(owner.callbacks.now());
                }
            }
            Input::Test(signal) => {
                if owner.callbacks.drive.active(now).is_some() {
                    return Err(RuntimeError::Busy);
                }
                owner.measurement = None;
                owner.callbacks.probe_request.store(0, Ordering::Release);
                owner.suspend_sa818_monitor(owner.settings.cos_source != CosSource::Dsp)?;
                let tx = &owner.profile.settings.signals.tx;
                let speaker = signal == TestSignal::Reference
                    && tx.ptt.source == SignalSource::NoActuator
                    && owner
                        .hardware
                        .selected
                        .selected_preset
                        .is_some_and(setup::PresetId::radioless);
                if !speaker
                    && (!owner.hardware.selected.capabilities.ptt
                        || tx.ptt.source == SignalSource::NoActuator)
                {
                    return Err(RuntimeError::Unavailable);
                }
                let drive = match signal {
                    TestSignal::Carrier => TestDrive::Carrier,
                    TestSignal::Reference => TestDrive::Reference,
                    TestSignal::Signaling if tx.ctcss.enabled => TestDrive::CtcssReference,
                    TestSignal::Signaling if tx.dcs.enabled => TestDrive::Dcs,
                    TestSignal::Verify => TestDrive::Verify,
                    _ => return Err(RuntimeError::Unavailable),
                };
                let timeout = if tx.timeout_ms == 0 {
                    TEST_MS
                } else {
                    u64::from(tx.timeout_ms)
                };
                let baseline = owner.profile.clone();
                let mut profile = baseline.clone();
                tune_transmit(&mut profile, drive);
                if profile != baseline {
                    self.apply_commissioning_profile(&profile, true)?;
                } else {
                    self.restore_commissioning_profile()?;
                }
                let owner = self.commissioning_owner(id)?;
                owner.apply_mixer(1, owner.settings.tx_a_gain)?;
                owner.apply_mixer(2, owner.settings.tx_b_gain)?;
                let now = owner.callbacks.now();
                let idle = owner.callbacks.ptt_idle_ms.load(Ordering::Acquire);
                if !speaker && (idle == 0 || now.saturating_sub(idle - 1) > FRESH_MS) {
                    return Err(RuntimeError::Unavailable);
                }
                owner.callbacks.drive.arm(now, drive, timeout)?;
                owner.callbacks.ptt_idle_ms.store(0, Ordering::Release);
            }
        }
        Ok(self
            .commissioning
            .as_mut()
            .expect("retained owner")
            .reading())
    }

    pub(super) fn close_commissioning(&mut self) -> Result<(), RuntimeError> {
        if let Some(owner) = &mut self.commissioning {
            owner.finishing = false;
            if !owner.poll_close()? {
                return Err(RuntimeError::Busy);
            }
            let restoration_failed = owner.restoration_failed;
            self.commissioning = None;
            if restoration_failed {
                let _ = self.resume_setup_port();
                return Err(RuntimeError::Preparation);
            }
        }
        self.resume_setup_port()
    }
}

impl Engine {
    pub(crate) fn commissioning_supports_native(self: &Arc<Self>) -> bool {
        self.run(|host| Ok(host.services.supports_station_binding()))
            .unwrap_or(false)
    }
    pub(crate) fn commissioning_inventory_native(
        self: &Arc<Self>,
    ) -> Result<Vec<Interface>, RuntimeError> {
        self.run(|host| host.inventory_commissioning(None))
    }
    pub(crate) fn commissioning_sa818_devices_native(self: &Arc<Self>) -> Vec<String> {
        self.run(|host| host.unassigned_sa818_devices())
            .unwrap_or_default()
    }
    fn check_sa818(host: &mut Host, id: ResourceId, device: &str) -> Result<(), RuntimeError> {
        let owner = host.commissioning_owner(id)?;
        let now = owner.callbacks.now();
        let idle = owner.callbacks.ptt_idle_ms.load(Ordering::Acquire);
        if owner.callbacks.drive.active(now).is_some()
            || idle == 0
            || now.saturating_sub(idle - 1) > FRESH_MS
        {
            return Err(RuntimeError::Busy);
        }
        host.unassigned_sa818_devices()?
            .iter()
            .any(|candidate| candidate == device)
            .then_some(())
            .ok_or(RuntimeError::Unavailable)
    }

    pub(crate) fn commissioning_check_sa818_native(
        self: &Arc<Self>,
        id: ResourceId,
        device: String,
    ) -> Result<(), RuntimeError> {
        self.run(move |host| Self::check_sa818(host, id, &device))
    }

    pub(crate) fn commissioning_prepare_sa818_native(
        self: &Arc<Self>,
        id: ResourceId,
        device: String,
    ) -> Result<Reading, RuntimeError> {
        self.run(move |host| {
            Self::check_sa818(host, id, &device)?;
            host.commissioning_owner(id)?.restore_sa818_squelch()?;
            host.input_commissioning(id, Input::Stop, None)
        })
    }
    pub(crate) fn commissioning_bind_native(
        self: &Arc<Self>,
        selection: Selection,
    ) -> Result<PortHardware, RuntimeError> {
        self.run(move |host| host.bind_commissioning(&selection))
    }
    pub(crate) fn commissioning_open_native(
        self: &Arc<Self>,
        id: ResourceId,
        hardware: PortHardware,
        settings: Settings,
        profile: RadioPortProfile,
        revision: String,
    ) -> Result<Reading, RuntimeError> {
        self.run(move |host| host.open_commissioning(id, hardware, settings, profile, revision))
    }
    pub(crate) fn commissioning_snapshot_native(
        self: &Arc<Self>,
        id: ResourceId,
    ) -> Result<Reading, RuntimeError> {
        self.run(move |host| Ok(host.commissioning_owner(id)?.reading()))
    }
    pub(crate) fn commissioning_input_native(
        self: &Arc<Self>,
        id: ResourceId,
        input: Input,
        profile: Option<RadioPortProfile>,
    ) -> Result<Reading, RuntimeError> {
        self.run(move |host| host.input_commissioning(id, input, profile))
    }
    pub(crate) fn commissioning_close_native(
        self: &Arc<Self>,
        id: ResourceId,
    ) -> Result<(), RuntimeError> {
        self.run(move |host| {
            if host
                .commissioning
                .as_ref()
                .is_some_and(|owner| owner.id != id)
                || host
                    .suspended_setup_port
                    .as_ref()
                    .is_some_and(|port| port.session != id)
            {
                return Err(RuntimeError::MissingNode);
            }
            host.close_commissioning()
        })
    }
    pub(crate) fn commissioning_finish_native(
        self: &Arc<Self>,
        id: ResourceId,
    ) -> Result<PortHardware, RuntimeError> {
        self.run(move |host| {
            if let Some(hardware) = host
                .suspended_setup_port
                .as_ref()
                .filter(|port| port.session == id)
                .and_then(|port| port.finished.clone())
            {
                host.resume_setup_port()?;
                return Ok(hardware);
            }
            let owner = host
                .commissioning
                .as_mut()
                .filter(|owner| owner.id == id)
                .ok_or(RuntimeError::MissingNode)?;
            owner.finishing = true;
            let stop = owner.poll_close()?;
            if !stop {
                return Err(RuntimeError::Busy);
            }
            let mut owner = host.commissioning.take().expect("confirmed owner");
            if owner.restoration_failed {
                let restored = owner.restore_sa818_squelch();
                drop(owner);
                let _ = host.resume_setup_port();
                restored?;
                return Err(RuntimeError::Preparation);
            }
            owner.persist_mixers();
            let hardware = owner.hardware.clone();
            drop(owner);
            if let Some(prior) = &mut host.suspended_setup_port {
                prior.finished = Some(hardware.clone());
                host.resume_setup_port()?;
            }
            Ok(hardware)
        })
    }
}

#[cfg(test)]
#[path = "native_commissioning_host_tests.rs"]
mod native_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commissioning_persists_only_adjusted_mixers_on_a_saved_port() {
        use crate::{
            fixture::{self, station},
            host::tests::{clock, media},
            services::HostServices,
        };
        use rpt_advanced_core::config::resources::candidate::ResourceKind;
        use std::sync::Mutex;

        unsafe extern "C" fn mixer_control(
            context: *mut c_void,
            radio: *mut c_void,
            request: *mut abi::rptadv_radio_control_v1,
            sink: abi::rptadv_text_sink_v1,
            sink_context: *mut c_void,
        ) -> i32 {
            // SAFETY: the fixture retains the request and mixer state throughout the call.
            let control = unsafe { &mut *request };
            if control.operation != 2 {
                // SAFETY: the original fixture handles all other operations for this same radio.
                return unsafe {
                    ((*fixture::host_descriptor()).radio_control.unwrap())(
                        context,
                        radio,
                        request,
                        sink,
                        sink_context,
                    )
                };
            }
            let Some(index) = MIXERS.iter().position(|pin| *pin == control.command.target) else {
                return -1;
            };
            // SAFETY: the context points to the mixer's live Mutex<[i64; 3]>.
            let mut levels = unsafe { &*context.cast::<Mutex<[i64; 3]>>() }
                .lock()
                .unwrap();
            match control.command.command {
                abi::URP_AST_COMMAND_GET_MIXER => control.command.value = levels[index],
                abi::URP_AST_COMMAND_SET_MIXER => levels[index] = control.command.value,
                _ => return -1,
            }
            0
        }

        let _serial = fixture::LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let initial_levels = [5_i64, 500, 620];
        let levels = Mutex::new(initial_levels);
        // SAFETY: the fixture descriptor is static and the replacement mixer state lives through the host.
        let mut services = unsafe { fixture::host_descriptor().read() };
        services.context = ptr::from_ref(&levels).cast_mut().cast();
        services.radio_control = Some(mixer_control);
        let services = unsafe { HostServices::open(Box::leak(Box::new(services))) }.unwrap();
        let saved_port = station::LOCAL.parse().unwrap();
        let configuration = station::prepare(
            &[(station::LOCAL, "radio", json!({}))],
            &[(
                station::LOCAL,
                ResourceKind::Interface,
                "",
                json!({"audio":{"device_identifier":"usb"}}),
            )],
        );
        let baseline = configuration
            .runtime()
            .radio
            .port(saved_port)
            .unwrap()
            .clone();
        let mut host =
            Host::fixture_start(configuration, media(), services, Instant::now(), clock()).unwrap();
        let revision = host.radio_preparation.revision.clone().unwrap();
        let session = "5c9bc062-0a2f-4aec-b769-669d05dacc84".parse().unwrap();
        let hardware = hardware(
            Interface {
                id: "usb".into(),
                label: "Fixture mixer".into(),
                available: true,
                device_identifier: "usb".into(),
                serial: None,
                location: None,
                audio: Some(setup::AudioPair {
                    alsa_card: 0,
                    capture_index: 0,
                    playback_index: 0,
                    capture_channels: 1,
                    playback_channels: 2,
                }),
                capabilities: Capabilities {
                    capture_gain: true,
                    tx_a_gain: true,
                    tx_b_gain: true,
                    ..Capabilities::default()
                },
                control_pins: Vec::new(),
                usb_identity: None,
                presets: Vec::new(),
                recommended_preset: None,
                selected_preset: None,
                control_note: None,
            },
            true,
            None,
        );

        let reading = host
            .open_commissioning(
                session,
                hardware.clone(),
                Settings::default(),
                baseline.clone(),
                revision.clone(),
            )
            .unwrap();
        assert_eq!(reading.settings.capture_gain, Some(16));
        assert_eq!(reading.settings.tx_a_gain, Some(500));
        assert_eq!(reading.settings.tx_b_gain, Some(620));
        assert_eq!(*levels.lock().unwrap(), [16, 500, 620]);
        let owner = host.commissioning.as_mut().unwrap();
        owner.persist_mixers();
        assert_eq!(owner.hardware.interface, hardware.interface);

        owner
            .apply_output_gains(Settings {
                tx_a_gain: Some(250),
                ..reading.settings
            })
            .unwrap();
        assert_eq!(*levels.lock().unwrap(), [16, 250, 620]);
        owner.persist_mixers();
        let mut expected = hardware.interface.clone();
        expected.get_mut("audio").unwrap()["output_a_gain_db"] = json!(20.0 * 0.5_f64.log10());
        assert_eq!(owner.hardware.interface, expected);
        host.close_commissioning().unwrap();
        assert_eq!(*levels.lock().unwrap(), initial_levels);

        let mut new_profile = baseline;
        new_profile.id = session;
        host.open_commissioning(
            session,
            hardware,
            Settings::default(),
            new_profile,
            revision,
        )
        .unwrap();
        let owner = host.commissioning.as_mut().unwrap();
        owner.persist_mixers();
        let audio = &owner.hardware.interface["audio"];
        assert_eq!(
            audio["input_gain_db"],
            json!(20.0 * (16.0_f64 / 500.0).log10())
        );
        assert_eq!(audio["output_a_gain_db"], 0.0);
        assert_eq!(
            audio["output_b_gain_db"],
            json!(20.0 * (620.0_f64 / 500.0).log10())
        );
        host.close_commissioning().unwrap();
        assert_eq!(*levels.lock().unwrap(), initial_levels);
        assert!(host.fixture_stop(20));
    }

    #[test]
    fn commissioning_dtmf_has_time_for_keypad_and_release_after_a_late_start() {
        let keyed_at = 4_000;
        let release_at = keyed_at + DTMF_KEYPAD_MS;
        for measurement in [Measurement::Dtmf, Measurement::DtmfFull] {
            let expires = receive_check_window(measurement);
            let mut check = Check::new(measurement, 0, expires, 4, Some(0));
            check.observe_carrier(false, 0);
            check.observe_carrier(true, keyed_at);
            assert_eq!(check.prompt(release_at - 1), MeasurementPrompt::SendDigits);
            assert_eq!(check.prompt(release_at), MeasurementPrompt::UnkeyRadio);
            assert!(release_at + DTMF_IDLE_SETTLE_MS < expires);
        }
    }

    #[test]
    fn dsp_squelch_must_remain_closed_open_and_closed_at_the_measured_threshold() {
        use MeasurementPrompt::*;

        let mut check = Check::new(Measurement::Squelch, 0, 130_000, 4, Some(0));
        assert_eq!(idle_squelch_level(-1), None);
        assert_eq!(idle_squelch_level(32_768), None);
        assert_eq!(idle_squelch_level(10_000), Some(844));
        assert!(!check.observe_dsp_squelch(Some(false), 200));
        assert_eq!(check.prompt(200), WaitForIdle);

        check.tested_squelch_level = idle_squelch_level(10_000);
        assert!(!check.observe_dsp_squelch(Some(false), 300));
        assert!(!check.observe_dsp_squelch(Some(false), 480));
        assert_eq!(check.prompt(480), KeyRadio);
        assert!(!check.observe_dsp_squelch(Some(true), 500));
        assert!(!check.observe_dsp_squelch(Some(false), 520));
        assert_eq!(check.prompt(520), KeyRadio);
        assert!(!check.observe_dsp_squelch(Some(true), 600));
        for at in (1_000..30_600).step_by(400) {
            assert!(!check.observe_dsp_squelch(Some(true), at));
        }
        assert_eq!(check.prompt(30_599), HoldCarrier);
        assert!(!check.observe_dsp_squelch(Some(true), 30_600));
        assert_eq!(check.prompt(30_600), UnkeyRadio);
        for at in (31_000..61_000).step_by(400) {
            assert!(!check.observe_dsp_squelch(Some(false), at));
        }
        assert!(!check.observe_dsp_squelch(Some(true), 60_999));
        assert!(!check.observe_dsp_squelch(Some(false), 61_000));
        assert!(!check.observe_dsp_squelch(Some(false), 91_000));
        for at in (91_400..121_000).step_by(400) {
            assert!(!check.observe_dsp_squelch(Some(false), at));
        }
        assert!(check.observe_dsp_squelch(Some(false), 121_000));
    }

    #[test]
    fn stale_carrier_readings_and_missing_levels_restart_the_window() {
        let mut check = Check::new(Measurement::Squelch, 0, 130_000, 4, Some(0));
        check.tested_squelch_level = Some(800);
        check.transitions = 1;
        for at in (0..DSP_VERIFY_MS).step_by(300) {
            assert!(!check.observe_dsp_squelch(Some(true), at));
        }
        assert!(!check.observe_dsp_squelch(Some(true), DSP_VERIFY_MS + FRESH_MS));
        assert_eq!(check.transitions, 1);
        assert!(!check.observe_dsp_squelch(None, DSP_VERIFY_MS + FRESH_MS + 1));
        assert_eq!(check.squelch_state_since, None);
    }

    fn verify_dsp_tone(check: &mut Check, start: u64, peak: f64) {
        for at in (start..start + DSP_VERIFY_MS).step_by(300) {
            assert!(!check.observe_ctcss(Some(true), Some(true), Some(peak), false, at));
        }
        let dropout = start + DSP_VERIFY_MS - 1;
        assert!(!check.observe_ctcss(Some(true), Some(false), Some(peak), false, dropout));
        let restart = dropout + 1;
        let release = restart + DSP_VERIFY_MS;
        for at in (restart..=release).step_by(300) {
            assert!(!check.observe_ctcss(Some(true), Some(true), Some(peak), false, at));
        }
        assert_eq!(check.prompt(release), MeasurementPrompt::UnkeyRadio);
        for at in (release + 100..release + 2_000).step_by(300) {
            assert!(!check.observe_ctcss(Some(false), Some(false), None, false, at));
        }
        assert!(!check.observe_ctcss(Some(false), Some(true), None, false, release + 2_000));
        let idle = release + 2_100;
        for at in (idle..idle + DSP_VERIFY_MS).step_by(300) {
            assert!(!check.observe_ctcss(Some(false), Some(false), None, false, at));
        }
        assert!(check.observe_ctcss(Some(false), Some(false), None, false, idle + DSP_VERIFY_MS));
    }

    #[test]
    fn ctcss_adjusts_before_decode_then_requires_in_range_lock_and_carrier_release() {
        use MeasurementPrompt::*;

        let mut check = Check::new(Measurement::Ctcss, 0, 130_000, 5, Some(0));
        assert!(!check.observe_ctcss(Some(true), Some(false), Some(33.0), false, 500));
        assert_eq!(check.prompt(500), WaitForIdle);
        assert!(!check.observe_ctcss(Some(false), Some(false), None, false, 600));
        assert_eq!(check.prompt(600), KeyRadio);
        assert!(!check.observe_ctcss(Some(true), Some(false), Some(33.0), false, 800));
        assert_eq!(check.prompt(800), HoldCarrier);
        assert_eq!(check.next_ctcss_gain(800, 0.0), None);

        assert!(!check.observe_ctcss(Some(true), Some(false), Some(33.0), false, 1_300));
        assert_eq!(check.next_ctcss_gain(1_300, 0.0), None);
        assert!(!check.observe_ctcss(Some(true), Some(false), Some(33.0), false, 1_600));
        assert_eq!(check.next_ctcss_gain(1_600, 0.0), Some(12.0));
        check.apply_ctcss_gain(12.0, 1_600);
        assert_eq!(check.next_ctcss_gain(1_600, 0.0), None);
        assert!(!check.observe_ctcss(Some(true), Some(true), Some(577.0), false, 2_100));
        assert!(!check.observe_ctcss(Some(true), Some(true), Some(577.0), false, 2_400));
        assert_eq!(check.next_ctcss_gain(2_400, 0.0), Some(24.0));
        check.apply_ctcss_gain(24.0, 2_400);

        assert!(!check.observe_ctcss(Some(true), Some(true), Some(2_387.0), false, 2_900));
        assert_eq!(check.next_ctcss_gain(2_900, 0.0), None);
        assert_eq!(check.prompt(2_900), HoldCarrier);
        assert!(!check.observe_ctcss(Some(true), Some(true), Some(2_387.0), false, 3_200));
        assert_eq!(check.prompt(3_200), HoldCarrier);
        assert!(!check.observe_ctcss(Some(true), Some(false), Some(2_387.0), false, 3_300));
        assert!(!check.observe_ctcss(None, Some(false), None, false, 3_400));
        assert!(!check.observe_ctcss(Some(false), Some(false), None, false, 3_500));
        verify_dsp_tone(&mut check, 3_600, 2_387.0);
    }

    #[test]
    fn ctcss_uses_window_peak_despite_normal_center_slicer_decay_between_frames() {
        let mut check = Check::new(Measurement::Ctcss, 0, 130_000, 5, Some(0));
        assert!(!check.observe_ctcss(Some(false), Some(false), None, false, 500));
        assert!(!check.observe_ctcss(Some(true), Some(true), Some(2_240.0), false, 600));
        // The released decoder reports these extrema on continuous 67 Hz with DSP carrier.
        for (at, peak) in [
            (1_100, 2_240.0),
            (1_200, 2_445.0),
            (1_300, 2_240.0),
            (1_400, 2_240.0),
        ] {
            assert!(!check.observe_ctcss(Some(true), Some(true), Some(peak), false, at));
            assert_eq!(check.next_ctcss_gain(at, 30.0), None);
        }
        assert_eq!(check.ctcss.peak, Some(2_445.0));
        verify_dsp_tone(&mut check, 1_400, 2_445.0);
    }

    #[test]
    fn ctcss_fits_weak_100_hz_tone_above_voice_and_dtmf_gain_limits() {
        let mut check = Check::new(Measurement::Ctcss, 0, 130_000, 5, Some(0));
        assert!(!check.observe_ctcss(Some(false), Some(false), None, false, 500));
        for at in [600, 1_100, 1_400] {
            assert!(!check.observe_ctcss(Some(true), Some(true), Some(1_657.0), false, at));
        }
        let gain = check.next_ctcss_gain(1_400, 30.0).unwrap();
        // The released decoder reaches 2,387 codes with this correction.
        assert!((gain - 33.218).abs() < 0.001);
        check.apply_ctcss_gain(gain, 1_400);
        for at in [1_900, 2_200] {
            assert!(!check.observe_ctcss(Some(true), Some(true), Some(2_387.0), false, at));
        }
        verify_dsp_tone(&mut check, 2_200, 2_387.0);

        let settings = Settings::default();
        let edit = |key: &str, value| Map::from_iter([(key.into(), json!(value))]);
        assert_eq!(
            settings
                .update(edit("ctcss_gain_db", gain))
                .unwrap()
                .ctcss_gain_db,
            gain
        );
        let cap = *setup::CTCSS_GAIN_DB_RANGE.end();
        assert!(settings.update(edit("ctcss_gain_db", cap)).is_ok());
        assert!(settings.update(edit("ctcss_gain_db", cap + 0.1)).is_err());
        assert!(settings.update(edit("rx_gain_db", gain)).is_err());
        assert!(settings.update(edit("dtmf_gain_db", gain)).is_err());
    }

    #[test]
    fn terminal_ctcss_failure_requests_release_until_carrier_actually_closes() {
        let mut check = Check::new(Measurement::Ctcss, 0, 24_000, 5, Some(0));
        let failure = MeasurementState::NeedsVerification;
        assert_eq!(
            check.result_prompt(24_000, failure, Some(true)),
            Some(MeasurementPrompt::UnkeyRadio)
        );
        assert_eq!(
            check.result_prompt(24_500, failure, None),
            Some(MeasurementPrompt::UnkeyRadio)
        );
        assert_eq!(check.result_prompt(25_000, failure, Some(false)), None);
    }

    #[test]
    fn ctcss_rejects_clipping_and_stops_adjusting_at_gain_limit_or_expiry() {
        let mut check = Check::new(Measurement::Ctcss, 0, 4_000, 5, Some(0));
        assert!(!check.observe_ctcss(Some(false), Some(false), None, false, 500));
        assert!(!check.observe_ctcss(Some(true), Some(false), Some(40.0), false, 600));
        assert!(!check.observe_ctcss(Some(true), Some(false), Some(40.0), false, 1_100));
        assert!(!check.observe_ctcss(Some(true), Some(false), Some(40.0), false, 1_400));
        let cap = *setup::CTCSS_GAIN_DB_RANGE.end();
        assert_eq!(check.next_ctcss_gain(1_400, cap), None);
        assert_eq!(check.next_ctcss_gain(4_000, 0.0), None);
        check.clipped = true;
        assert_eq!(check.next_ctcss_gain(1_400, 0.0), None);
        assert!(!check.observe_ctcss(Some(true), Some(true), Some(2_387.0), false, 1_500));
        assert!(!check.observe_ctcss(Some(true), Some(true), Some(2_387.0), false, 1_800));
        assert!(!check.observe_ctcss(Some(false), Some(false), None, false, 2_100));
    }

    #[test]
    fn commissioning_ctcss_bounds_calibration_trials_with_gain_remaining() {
        let mut check = Check::new(
            Measurement::Ctcss,
            0,
            receive_check_window(Measurement::Ctcss),
            4,
            Some(0),
        );
        let draft_gain = -24.0;
        let mut keyed_at = 100;
        assert!(!check.observe_ctcss(Some(false), Some(false), None, false, 0));
        assert!(!check.observe_ctcss(Some(true), Some(false), None, false, keyed_at));

        for attempt in 0..=CTCSS_MAX_GAIN_STEPS {
            let first = keyed_at + CTCSS_SETTLE_MS;
            let second = first + CTCSS_LEVEL_WINDOW_MS;
            for at in [first, second] {
                assert!(!check.observe_ctcss(Some(true), Some(false), Some(1_200.0), false, at));
            }
            assert_eq!(check.ctcss.peak, Some(1_200.0));
            if attempt < CTCSS_MAX_GAIN_STEPS {
                let gain = check.next_ctcss_gain(second, draft_gain).unwrap();
                assert!(gain < *setup::CTCSS_GAIN_DB_RANGE.end());
                check.apply_ctcss_gain(gain, second);
                keyed_at = second;
            } else {
                assert_eq!(check.next_ctcss_gain(second, draft_gain), None);
            }
        }
        assert!(!check.observe_ctcss(Some(true), Some(true), Some(2_400.0), false, check.expires));
    }

    #[test]
    fn commissioning_hardware_fallback_requires_an_inconclusive_receiver_check() {
        let mut check = Check::new(Measurement::Noise, 0, 1_000, 4, Some(0));
        assert!(!check.supports_carrier_fallback(999));
        assert!(check.supports_carrier_fallback(1_000));
        check.noise_peak = Some(0.5);
        assert!(check.supports_carrier_fallback(900));
        check.passed = true;
        assert!(!check.supports_carrier_fallback(1_000));

        let mut check = Check::new(Measurement::Squelch, 0, 1_000, 8, Some(0));
        assert!(!check.supports_carrier_fallback(999));
        assert!(check.supports_carrier_fallback(1_000));
        check.passed = true;
        assert!(!check.supports_carrier_fallback(1_000));
    }

    #[test]
    fn voice_guidance_requires_measured_convergence_before_requesting_release() {
        use MeasurementPrompt::*;

        let mut check = Check::new(Measurement::Voice, 0, 12_000, 5, Some(0));
        assert_eq!(check.prompt(0), WaitForIdle);
        check.observe_carrier(true, 50);
        assert_eq!(check.prompt(50), WaitForIdle);
        check.observe_carrier(false, 100);
        assert_eq!(check.prompt(100), KeyRadio);
        check.observe_carrier(true, 200);
        assert_eq!(check.prompt(30_000), RecordVoice);
        let levels = SpeechLevels {
            peak_dbfs: Some(-9.0),
            rms_dbfs: Some(-24.0),
            lufs: Some(-23.0),
        };
        for _ in 0..9 {
            check.voice.observe(levels, 144_000, 0.0);
        }
        assert_eq!(check.prompt(30_001), ConfirmVoice);
        check.voice.observe(SpeechLevels::default(), 144_000, 0.0);
        assert_eq!(check.prompt(33_001), ConfirmVoice);
        check.voice.observe(levels, 144_000, 0.0);
        assert_eq!(check.prompt(36_001), UnkeyRadio);
        let quiet = SpeechLevels {
            lufs: Some(-34.0),
            ..levels
        };
        check.voice.observe(quiet, 144_000, 0.0);
        assert_eq!(check.prompt(39_001), RecordVoice);
        assert!(!check.passed);
    }

    #[test]
    fn dtmf_capture_keeps_pcm_after_a_short_carrier_dropout() {
        let (events, mut received) = RingBuffer::new(16);
        let (pcm, mut captured) = RingBuffer::new(16);
        let mut probe = ReceiveProbe::new(events, pcm);
        let token = DTMF_CAPTURE | 4;
        let samples = [0.01; PROBE_PACKET];
        probe.observe(token, false, &samples, 1.0, 0);
        probe.observe(token, true, &samples, 1.0, 20);
        probe.observe(token, false, &samples, 1.0, 30);
        probe.observe(token, true, &samples, 1.0, 150);
        probe.observe(token, false, &samples, 1.0, 160);
        let settled = 160 + DTMF_IDLE_SETTLE_MS;
        probe.observe(token, false, &samples, 1.0, settled - 1);

        let lengths: Vec<_> = std::iter::from_fn(|| captured.pop().ok())
            .map(|packet| packet.len)
            .collect();
        assert_eq!(lengths, [PROBE_PACKET, 0, PROBE_PACKET, 0]);
        assert!(
            std::iter::from_fn(|| received.pop().ok())
                .all(|(_, event)| !matches!(event, ProbeEvent::DtmfComplete(_)))
        );

        probe.observe(token, false, &samples, 1.0, settled);
        assert!(matches!(
            received.pop().unwrap().1,
            ProbeEvent::DtmfComplete(true)
        ));
    }

    #[test]
    fn commissioning_dtmf_still_captures_pcm_without_a_streaming_decoder() {
        let (events, mut received) = RingBuffer::new(8);
        let (pcm, mut captured) = RingBuffer::new(4);
        let mut probe = ReceiveProbe::new(events, pcm);
        probe.detector = None;
        let token = DTMF_CAPTURE | 4;
        let samples = [0.02; PROBE_PACKET];
        probe.observe(token, false, &samples, 1.0, 0);
        probe.observe(token, true, &samples, 1.0, 20);
        probe.observe(token, false, &samples, 1.0, 40);
        probe.observe(token, false, &samples, 1.0, 40 + DTMF_IDLE_SETTLE_MS);

        let packet = captured.pop().unwrap();
        assert_eq!(packet.token, token);
        assert_eq!(packet.samples, samples);
        assert_eq!(packet.len, samples.len());
        assert_eq!(captured.pop().unwrap().len, 0);
        assert!(captured.pop().is_err());
        let events: Vec<_> = std::iter::from_fn(|| received.pop().ok())
            .map(|(_, event)| event)
            .collect();
        assert!(matches!(
            events.last(),
            Some(ProbeEvent::DtmfComplete(true))
        ));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, ProbeEvent::Digit(_)))
        );
    }

    #[test]
    fn voice_capture_reports_whole_windows_while_keyed_and_partial_before_release() {
        let (events, mut received) = RingBuffer::new(16);
        let (pcm, _) = RingBuffer::new(1);
        let mut probe = ReceiveProbe::new(events, pcm);
        let samples: [f32; 481] =
            std::array::from_fn(|i| (std::f32::consts::TAU * i as f32 / 48.0).sin() * 0.1);
        let token = VOICE_CAPTURE | 4;
        let observe = |probe: &mut ReceiveProbe, keyed, frames: usize| {
            let mut remaining = frames;
            while remaining > 0 {
                let count = remaining.min(samples.len());
                probe.observe(token, keyed, &samples[..count], 1.0, 0);
                remaining -= count;
            }
        };
        // Opening the wizard on an already keyed station must not collect that speech.
        observe(&mut probe, true, SpeechCapture::WINDOW_FRAMES);
        observe(&mut probe, false, 1);
        assert!(matches!(
            received.pop().unwrap().1,
            ProbeEvent::Carrier { keyed: true, .. }
        ));
        assert!(matches!(
            received.pop().unwrap().1,
            ProbeEvent::Carrier { keyed: false, .. }
        ));
        assert!(received.pop().is_err());

        let tail = 24_119;
        observe(&mut probe, true, 2 * SpeechCapture::WINDOW_FRAMES + tail);
        assert!(matches!(
            received.pop().unwrap().1,
            ProbeEvent::Carrier { keyed: true, .. }
        ));
        for _ in 0..2 {
            let ProbeEvent::Speech { levels, frames } = received.pop().unwrap().1 else {
                panic!("expected a keyed speech window");
            };
            assert_eq!(frames, SpeechCapture::WINDOW_FRAMES);
            assert!(levels.lufs.is_some());
        }
        assert!(received.pop().is_err());
        observe(&mut probe, false, 1);
        assert!(
            matches!(received.pop().unwrap().1, ProbeEvent::Speech { frames, .. } if frames == tail)
        );
        assert!(matches!(
            received.pop().unwrap().1,
            ProbeEvent::Carrier { keyed: false, .. }
        ));
        assert!(received.pop().is_err());
    }

    #[test]
    fn a_new_voice_gain_trial_discards_old_pcm_without_requiring_another_key_press() {
        let (events, mut received) = RingBuffer::new(8);
        let (pcm, _) = RingBuffer::new(1);
        let mut probe = ReceiveProbe::new(events, pcm);
        let token = VOICE_CAPTURE | 4;
        probe.observe(token, false, &[], 1.0, 0);
        let samples = [0.1; PROBE_PACKET];
        for _ in 0..50 {
            probe.observe(token, true, &samples, 1.0, 1);
        }
        let trial = VOICE_CONTINUATION | VOICE_CAPTURE | 8;
        let quiet = [0.0; PROBE_PACKET];
        for _ in 0..50 {
            probe.observe(trial, true, &quiet, 1.0, 2);
        }
        probe.observe(trial, false, &[], 1.0, 3);
        let windows: Vec<_> = std::iter::from_fn(|| received.pop().ok())
            .filter_map(|(epoch, event)| match event {
                ProbeEvent::Speech { levels, frames } => Some((epoch, levels.lufs, frames)),
                _ => None,
            })
            .collect();
        assert_eq!(windows, [(trial, None, 50 * PROBE_PACKET)]);
    }

    #[test]
    fn voice_queue_loss_is_reported_before_an_unkey_can_verify_the_previous_level() {
        let (events, mut received) = RingBuffer::new(2);
        let (pcm, _) = RingBuffer::new(1);
        let mut probe = ReceiveProbe::new(events, pcm);
        let token = VOICE_CAPTURE | 4;
        let block = [0.1; PROBE_PACKET];
        probe.observe(token, false, &[], 1.0, 0);
        for _ in 0..SpeechCapture::WINDOW_FRAMES / PROBE_PACKET {
            probe.observe(token, true, &block, 1.0, 1);
        }
        probe.observe(token, false, &[], 1.0, 2);
        assert!(matches!(
            received.pop().unwrap().1,
            ProbeEvent::Carrier { keyed: false, .. }
        ));
        assert!(matches!(
            received.pop().unwrap().1,
            ProbeEvent::Carrier { keyed: true, .. }
        ));
        probe.observe(token, false, &[], 1.0, 3);
        assert!(matches!(
            received.pop().unwrap().1,
            ProbeEvent::Speech { frames: 0, .. }
        ));
        assert!(matches!(
            received.pop().unwrap().1,
            ProbeEvent::Carrier { keyed: false, .. }
        ));
    }

    #[test]
    fn hardware_cos_verifies_closed_open_closed_without_changing_dsp_selection() {
        let mut dsp = Check::new(Measurement::Squelch, 0, 24_000, 4, Some(0));
        dsp.passed = true;
        assert!(!dsp.supports_carrier_fallback(24_000));
        let mut check = Check::new(Measurement::Cos, 0, 24_000, 5, Some(0));
        assert!(!check.observe_hardware_cos(None));
        assert!(!check.observe_hardware_cos(Some(true)));
        assert!(!check.observe_hardware_cos(Some(true)));
        assert!(!check.observe_hardware_cos(Some(false)));
        assert!(check.observe_hardware_cos(Some(true)));
        assert!(check.observe_hardware_cos(Some(false)));
        assert_eq!(check.idle_cos, Some(true));
        assert!(!check.fallback_cos);
    }

    #[test]
    fn voice_release_during_refinement_uses_only_the_last_confirmed_gain() {
        let levels = SpeechLevels {
            peak_dbfs: Some(-11.0),
            rms_dbfs: Some(-28.0),
            lufs: Some(-27.0),
        };
        let mut voice = VoiceCalibration::default();
        voice.observe(levels, 144_000, 0.0);
        assert!(voice.confirmable);
        assert!(voice.next_gain.is_none());
        voice.observe(levels, 144_000, 0.0);
        let gain = voice.next_gain.unwrap();
        voice.begin_trial(gain);
        assert_eq!(voice.confirmed.unwrap().0, 0.0);
        assert!(!voice.confirmable);
        voice.observe(SpeechLevels::default(), 24_000, 0.0);
        assert_eq!(voice.confirmed.unwrap().0, 0.0);
        // A loud final syllable or a lost window revokes earlier permission.
        for (tail, frames) in [
            (SpeechLevels::default(), 0),
            (
                SpeechLevels {
                    peak_dbfs: Some(-1.0),
                    ..SpeechLevels::default()
                },
                480,
            ),
        ] {
            voice.observe(levels, 144_000, 0.0);
            assert!(voice.confirmable);
            voice.observe(tail, frames, 0.0);
            assert!(voice.confirmed.is_none());
        }
    }

    #[test]
    fn hardware_cos_probe_uses_operator_polarity_while_normal_carrier_remains_dsp() {
        let id = crate::fixture::station::LOCAL;
        let configuration = crate::fixture::station::prepare(
            &[(id, "radio", json!({}))],
            &[(
                id,
                rpt_advanced_core::config::resources::candidate::ResourceKind::RxSignaling,
                "",
                json!({"squelch":{"enabled":true,"source":"dsp"}}),
            )],
        );
        let normal = configuration
            .runtime()
            .radio
            .port(id.parse().unwrap())
            .unwrap();
        assert_eq!(normal.signals.rx.squelch.binding.source, SignalSource::Dsp);
        for inverted in [false, true] {
            let mut temporary = normal.clone();
            tune_receive(&mut temporary, Measurement::Cos, inverted);
            let carrier = &temporary.signals.rx.squelch.binding;
            assert_eq!(carrier.source, SignalSource::SoundChipGpio);
            assert_eq!(carrier.inverted, inverted);
            assert!(carrier.pins.is_empty());
            assert_eq!(normal.signals.rx.squelch.binding.source, SignalSource::Dsp);
        }
    }

    #[test]
    fn commissioning_transmit_callback_combines_reference_and_native_ctcss() {
        let (events, _) = RingBuffer::new(2);
        let (pcm, _) = RingBuffer::new(2);
        let callbacks = Callbacks {
            epoch: Instant::now(),
            drive: Drive::new(Arc::new(AtomicBool::new(false))),
            receive_ms: AtomicU64::new(0),
            feedback: AtomicU64::new(0),
            ptt_idle_ms: AtomicU64::new(0),
            cached_gpio_service: false,
            probe: UnsafeCell::new(ReceiveProbe::new(events, pcm)),
            probe_request: AtomicU64::new(0),
            probe_after: AtomicU64::new(0),
            probe_until: AtomicU64::new(0),
            dtmf_gain: AtomicU32::new(0),
            reference_phase: AtomicU32::new(0),
            reference: std::array::from_fn(|i| {
                (std::f32::consts::TAU * i as f32 / 48.0).sin() * REFERENCE_PEAK
            }),
        };
        let context = ptr::from_ref(&callbacks).cast_mut().cast();
        for (drive, keyed, signaling, reference) in [
            (Some(TestDrive::CtcssReference), 1, 1, true),
            (Some(TestDrive::Dcs), 1, 1, false),
            (Some(TestDrive::Reference), 1, 0, true),
            (Some(TestDrive::Carrier), 1, 0, false),
            (Some(TestDrive::Verify), 1, 1, true),
            (None, 0, 0, false),
        ] {
            callbacks.drive.stop();
            let now = callbacks.now();
            callbacks.drive.refresh_site(now, true);
            if let Some(drive) = drive {
                assert_eq!(callbacks.drive.arm(now, drive, TEST_MS), Ok(()));
            }
            let mut output = [8.0; 48];
            let (mut actual_keyed, mut actual_signaling) = (8, 8);
            // SAFETY: the fixture lends complete local output and result spans.
            let status = unsafe {
                transmit(
                    context,
                    output.as_mut_ptr(),
                    output.len() as u32,
                    &mut actual_keyed,
                    &mut actual_signaling,
                )
            };
            assert_eq!(status, 0);
            assert_eq!((actual_keyed, actual_signaling), (keyed, signaling));
            assert_eq!(
                output,
                if reference {
                    callbacks.reference
                } else {
                    [0.0; 48]
                }
            );
        }
    }

    #[test]
    fn commissioning_ctcss_reference_flattens_programme_and_retains_tone_routes() {
        let id = crate::fixture::station::LOCAL;
        let configuration = crate::fixture::station::prepare(&[(id, "radio", json!({}))], &[]);
        let baseline = configuration
            .runtime()
            .radio
            .port(id.parse().unwrap())
            .unwrap();
        use OutputRoute::*;
        for (channels, routes) in [
            (2, [Composite, Disabled]),
            (2, [Disabled, Composite]),
            (2, [Tone, Voice]),
            (2, [Voice, Tone]),
            (1, [Composite, Composite]),
        ] {
            let mut profile = baseline.clone();
            let p = &mut profile.settings;
            p.interface.audio.output_device_channels = channels;
            p.tx_audio.routes = routes;
            p.tx_audio.preemphasis.enabled = true;
            p.signals.tx.ctcss.enabled = true;
            p.signals.tx.ctcss.level_dbfs = 0.0;
            p.signals.tx.dcs.enabled = false;
            let original = profile.clone();
            tune_transmit(&mut profile, TestDrive::CtcssReference);
            let p = &profile.settings;
            assert!(!p.tx_audio.preemphasis.enabled);
            assert!(p.signals.tx.ctcss.enabled);
            assert_eq!(p.tx_audio.routes, routes);
            assert_eq!(
                p.signals.tx.ctcss.level_dbfs,
                if routes.contains(&Composite) {
                    -3.1
                } else {
                    0.0
                }
            );
            assert_eq!(original.settings.signals.tx.ctcss.level_dbfs, 0.0);
        }
    }

    #[test]
    fn commissioning_stereo_reference_keeps_voice_on_its_assigned_lane() {
        use OutputRoute::*;

        let id = crate::fixture::station::LOCAL;
        let configuration = crate::fixture::station::prepare(&[(id, "radio", json!({}))], &[]);
        let baseline = configuration
            .runtime()
            .radio
            .port(id.parse().unwrap())
            .unwrap();
        for (routes, expected) in [
            ([Tone, Voice], [Disabled, Voice]),
            ([Disabled, Composite], [Disabled, Voice]),
            ([Voice, Tone], [Voice, Disabled]),
        ] {
            let mut profile = baseline.clone();
            profile.settings.interface.audio.output_device_channels = 2;
            profile.settings.tx_audio.routes = routes;
            profile.settings.signals.tx.ctcss.enabled = true;
            tune_transmit(&mut profile, TestDrive::Reference);
            assert_eq!(profile.settings.tx_audio.routes, expected);
            assert!(!profile.settings.signals.tx.ctcss.enabled);
        }
    }

    #[test]
    fn commissioning_prepared_restore_never_reinstates_transmit_tails() {
        let id = crate::fixture::station::LOCAL;
        let configuration = crate::fixture::station::prepare(&[(id, "radio", json!({}))], &[]);
        let mut baseline = configuration
            .runtime()
            .radio
            .port(id.parse().unwrap())
            .unwrap()
            .clone();
        let tx = &mut baseline.settings.signals.tx;
        tx.off_delay_ms = 80;
        tx.off_delay_blocks = 4;
        tx.ctcss.turnoff = TurnoffMode::PhaseShift;
        tx.dcs.turnoff_enabled = true;

        let provisional = provisional_native_profile(&baseline);
        let tx = &provisional.settings.signals.tx;
        assert_eq!(tx.off_delay_ms, 0);
        assert_eq!(tx.off_delay_blocks, 0);
        assert_eq!(tx.ctcss.turnoff, TurnoffMode::None);
        assert!(!tx.dcs.turnoff_enabled);
        let tx = &baseline.settings.signals.tx;
        assert_eq!(tx.off_delay_ms, 80);
        assert_eq!(tx.off_delay_blocks, 4);
        assert_eq!(tx.ctcss.turnoff, TurnoffMode::PhaseShift);
        assert!(tx.dcs.turnoff_enabled);
    }

    #[test]
    fn commissioning_requires_fresh_protection_and_a_bounded_explicit_test() {
        let inhibited = Arc::new(AtomicBool::new(false));
        let drive = Drive::new(inhibited.clone());
        assert_eq!(
            drive.arm(0, TestDrive::Carrier, 1_000),
            Err(RuntimeError::Busy)
        );
        drive.refresh_site(10, true);
        assert_eq!(drive.arm(10, TestDrive::Carrier, 1_000), Ok(()));
        assert_eq!(drive.active(259), Some(TestDrive::Carrier));
        assert_eq!(drive.active(260), None);
        drive.refresh_site(261, true);
        assert_eq!(drive.active(261), None);
        assert_eq!(drive.arm(261, TestDrive::Dcs, 1_000), Ok(()));
        inhibited.store(true, Ordering::Release);
        assert_eq!(drive.active(262), None);
        inhibited.store(false, Ordering::Release);
        drive.refresh_site(280, true);
        assert_eq!(drive.arm(280, TestDrive::Verify, 30), Ok(()));
        drive.keepalive(285);
        assert_eq!(drive.active(309), Some(TestDrive::Verify));
        assert_eq!(drive.active(310), None);
        assert_eq!(drive.arm(310, TestDrive::Carrier, 200), Ok(()));
        drive.refresh_site(311, false);
        assert_eq!(drive.active(311), None);
    }

    #[test]
    fn commissioning_drive_refuses_overlapping_tests_and_expired_leases() {
        let drive = Drive::new(Arc::new(AtomicBool::new(false)));
        drive.refresh_site(0, true);
        assert_eq!(drive.arm(0, TestDrive::Reference, TEST_MS), Ok(()));
        assert_eq!(
            drive.arm(1, TestDrive::Carrier, TEST_MS),
            Err(RuntimeError::Busy)
        );
        assert_eq!(drive.active(1), Some(TestDrive::Reference));

        drive.refresh_site(LEASE_MS, true);
        assert_eq!(
            drive.arm(LEASE_MS, TestDrive::Carrier, TEST_MS),
            Err(RuntimeError::Busy)
        );
        assert_eq!(drive.active(LEASE_MS), None);
    }

    #[test]
    fn commissioning_feedback_ignores_an_unbound_callback_context() {
        // A missing lease must reject the callback before reading feedback data.
        unsafe { feedback(ptr::null_mut(), ptr::null()) };
    }

    #[test]
    fn commissioning_reference_and_signaling_hold_under_fresh_authority() {
        for signal in [
            TestDrive::Reference,
            TestDrive::CtcssReference,
            TestDrive::Dcs,
        ] {
            assert_renewable_drive(signal);
        }
    }

    fn assert_renewable_drive(signal: TestDrive) {
        let gate = Arc::new(AtomicBool::new(false));
        let drive = Drive::new(Arc::clone(&gate));
        drive.refresh_site(0, true);
        assert_eq!(drive.arm(0, signal, TEST_MS), Ok(()));
        let after_old_limit = TEST_MS + 1_000;
        for now in (100..=after_old_limit).step_by(100) {
            drive.refresh_site(now, true);
            if now % 2_000 == 0 {
                drive.keepalive(now);
            }
            assert_eq!(drive.active(now), Some(signal));
        }
        for now in (after_old_limit + 100..18_000).step_by(100) {
            drive.refresh_site(now, true);
            assert_eq!(drive.active(now), Some(signal));
        }
        drive.refresh_site(18_000, true);
        drive.keepalive(18_000);
        assert_eq!(drive.active(18_000), None);

        assert_eq!(drive.arm(18_000, signal, TEST_MS), Ok(()));
        drive.stop();
        drive.keepalive(18_010);
        assert_eq!(drive.active(18_010), None);
        assert_eq!(drive.arm(18_020, signal, TEST_MS), Ok(()));
        // The control loop missed the site heartbeat while no audio callback ran.
        drive.refresh_site(18_251, true);
        drive.keepalive(18_251);
        assert_eq!(drive.active(18_251), None);
        assert_eq!(drive.arm(18_251, signal, TEST_MS), Ok(()));
        gate.store(true, Ordering::Release);
        drive.keepalive(18_252);
        gate.store(false, Ordering::Release);
        assert_eq!(drive.active(18_253), None);
    }
}
