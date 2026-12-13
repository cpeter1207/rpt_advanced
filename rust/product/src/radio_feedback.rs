//! Validate released radio observations without inferring electrical PTT from output intent.
use crate::abi;
use std::{mem::offset_of, ptr};

pub(crate) const FRESH_MS: u64 = 500;

/// Distinct software render intent, completed output service and independent readback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PhysicalTransmit {
    pub(crate) at_ms: u64,
    pub(crate) rendered: Option<bool>,
    pub(crate) serviced: Option<bool>,
    pub(crate) observed: Option<bool>,
}

/// Decode a native flag that can report an unavailable value.
pub(crate) fn bit(value: u32) -> Option<bool> {
    match value {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

impl PhysicalTransmit {
    pub(crate) fn word(self) -> u64 {
        fn state(value: Option<bool>) -> u64 {
            value.map_or(0, |enabled| 1 + u64::from(enabled))
        }
        self.at_ms.min(u64::MAX >> 6) << 6
            | state(self.rendered)
            | state(self.serviced) << 2
            | state(self.observed) << 4
    }

    pub(crate) fn from_word(word: u64, now_ms: u64) -> Option<Self> {
        let at_ms = word >> 6;
        if word & 63 == 0 || now_ms.saturating_sub(at_ms) > FRESH_MS {
            return None;
        }
        let decode = |shift: u32| match (word >> shift) & 3 {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        };
        Some(Self {
            at_ms,
            rendered: decode(0),
            serviced: decode(2),
            observed: decode(4),
        })
    }

    /// Copy only the released physical prefix, never the optional programme tail.
    ///
    /// # Safety
    /// A non-null pointer lends a readable SDK size/version and its advertised storage.
    pub(crate) unsafe fn read(message: *const abi::UrpRadioFeedback, at_ms: u64) -> Option<Self> {
        // SAFETY: the caller lends the complete advertised wire prefix.
        let feedback = unsafe { physical_prefix(message) }?;
        Some(Self::from_feedback(&feedback, at_ms))
    }

    /// Check whether commissioning can begin a new explicitly requested test.
    ///
    /// CM119 reports completed GPIO service without a request ID. It qualifies
    /// idle admission only with a fresh, idle software request and render, and
    /// it is never exposed as request-correlated service or electrical readback.
    ///
    /// # Safety
    /// A non-null pointer lends a readable SDK size/version and its advertised storage.
    pub(crate) unsafe fn read_commissioning(
        message: *const abi::UrpRadioFeedback,
        at_ms: u64,
        allow_cached_gpio: bool,
    ) -> (Option<Self>, bool) {
        // SAFETY: the caller lends the complete advertised wire prefix.
        let Some(feedback) = (unsafe { physical_prefix(message) }) else {
            return (None, false);
        };
        let observation = Self::from_feedback(&feedback, at_ms);
        let cached_gpio_idle = allow_cached_gpio
            && feedback.flags & abi::URP_RADIO_FEEDBACK_SERVICE_VALID != 0
            && feedback.service_generation == feedback.generation_id
            && feedback.service_request_id == 0
            && feedback.serviced_ptt == 0;
        let ready = feedback.requested_ptt == 0
            && observation.rendered == Some(false)
            && observation.observed != Some(true)
            && (observation.serviced == Some(false) || cached_gpio_idle);
        (Some(observation), ready)
    }

    fn from_feedback(feedback: &abi::UrpRadioFeedback, at_ms: u64) -> Self {
        let active = |flag: u32| feedback.flags & flag != 0;
        let valid_request =
            active(abi::URP_RADIO_FEEDBACK_REQUEST_VALID) && feedback.request_id != 0;
        let rendered = valid_request.then(|| bit(feedback.rendered_ptt)).flatten();
        let serviced = (valid_request
            && active(abi::URP_RADIO_FEEDBACK_SERVICE_VALID)
            && feedback.service_generation == feedback.generation_id
            && feedback.service_request_id == feedback.request_id)
            .then(|| bit(feedback.serviced_ptt))
            .flatten();
        let observed = (valid_request
            && active(abi::URP_RADIO_FEEDBACK_READBACK_VALID)
            && active(abi::URP_RADIO_FEEDBACK_ACQUISITION_VALID)
            && feedback.readback_generation == feedback.generation_id
            && feedback.readback_request_id == feedback.request_id
            && feedback.acquisition_age_frames <= 48 * FRESH_MS
            && feedback
                .sample_index
                .checked_sub(feedback.acquired_sample_index)
                == Some(feedback.acquisition_age_frames))
        .then(|| bit(feedback.observed_ptt))
        .flatten();
        Self {
            at_ms,
            rendered,
            serviced,
            observed,
        }
    }
}

/// SAFETY: a non-null pointer lends the advertised record prefix.
unsafe fn physical_prefix(message: *const abi::UrpRadioFeedback) -> Option<abi::UrpRadioFeedback> {
    const PHYSICAL: usize = offset_of!(abi::UrpRadioFeedback, programme_buffering);
    if message.is_null() {
        return None;
    }
    // SAFETY: a conforming provider lends the size and ABI version on each callback.
    let [size, version] = unsafe { message.cast::<[u32; 2]>().read_unaligned() };
    if (size as usize) < PHYSICAL || version != abi::URP_RADIO_FEEDBACK_ABI_VERSION {
        return None;
    }
    // SAFETY: the flat SDK record is scalar-only. Read exactly the verified prefix.
    let mut feedback: abi::UrpRadioFeedback = unsafe { std::mem::zeroed() };
    unsafe {
        ptr::copy_nonoverlapping(
            message.cast::<u8>(),
            ptr::from_mut(&mut feedback).cast(),
            PHYSICAL,
        );
    }
    (feedback.generation_id != 0).then_some(feedback)
}

/// Latest normalized peak and RMS copied from the physical provider's audio block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Level {
    pub(crate) peak: f32,
    pub(crate) rms: f32,
}

impl Level {
    fn measured(peak: f32, rms: f32) -> Option<Self> {
        (peak.is_finite() && peak >= 0.0 && rms.is_finite() && rms >= 0.0)
            .then_some(Self { peak, rms })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ReceiveLevels {
    pub(crate) input: Option<Level>,
    pub(crate) output: Option<Level>,
    pub(crate) input_rails: u64,
    pub(crate) output_rails: u64,
    pub(crate) device_clips: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct TransmitLevels {
    pub(crate) program: Option<Level>,
    pub(crate) output: Option<Level>,
    pub(crate) device_clips: u64,
}

/// Physical control read shared by signaling and latest-block level observations.
/// Neither the snapshot clock nor these values imply a sample position or a meter window.
#[derive(Clone, Copy)]
pub(crate) struct PhysicalStatus {
    pub(crate) at_ms: u64,
    pub(crate) receiver: Option<PhysicalReceive>,
    pub(crate) rx: Option<ReceiveLevels>,
    pub(crate) tx: Option<TransmitLevels>,
}

impl PhysicalStatus {
    pub(crate) fn from_status(s: &abi::UrpNativePhysicalStatus, at_ms: u64) -> Option<Self> {
        (s.running == 1).then(|| Self {
            at_ms,
            receiver: PhysicalReceive::from_running_status(s, at_ms),
            rx: Some(ReceiveLevels {
                input: Level::measured(s.receive_input_peak, s.receive_input_rms),
                output: Level::measured(s.receive_output_peak, s.receive_output_rms),
                input_rails: s.receive_input_rail_samples,
                output_rails: s.receive_output_rail_samples,
                device_clips: s.input_clip_sample_count,
            }),
            tx: Some(TransmitLevels {
                program: Level::measured(s.transmit_program_peak, s.transmit_program_rms),
                output: Level::measured(s.transmit_output_peak, s.transmit_output_rms),
                device_clips: s.output_clip_sample_count,
            }),
        })
    }

    pub(crate) fn with_callbacks(mut self, rx: bool, tx: bool) -> Option<Self> {
        if !rx {
            self.receiver = None;
            self.rx = None;
        }
        if !tx {
            self.tx = None;
        }
        (self.rx.is_some() || self.tx.is_some()).then_some(self)
    }
}

/// Settings-independent receive facts from the current native provider.
#[derive(Clone, Copy)]
pub(crate) struct PhysicalReceive {
    /// Time this cached provider snapshot was copied on the serialized observer.
    pub(crate) at_ms: u64,
    pub(crate) carrier_detected: bool,
    pub(crate) subaudible_detected: bool,
    pub(crate) qualified: bool,
    pub(crate) ctcss_decode_index: Option<u32>,
    pub(crate) dcs_valid: bool,
}

impl PhysicalReceive {
    fn from_running_status(status: &abi::UrpNativePhysicalStatus, at_ms: u64) -> Option<Self> {
        if status.ctcss_decode_index < -1 {
            return None;
        }
        Some(Self {
            at_ms,
            carrier_detected: bit(status.carrier_active)?,
            subaudible_detected: bit(status.subaudible_active)?,
            qualified: bit(status.receiver_keyed)?,
            ctcss_decode_index: u32::try_from(status.ctcss_decode_index).ok(),
            dcs_valid: bit(status.dcs_valid)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transmit_feedback() -> abi::UrpRadioFeedback {
        let mut wire: abi::UrpRadioFeedback = unsafe { std::mem::zeroed() };
        wire.struct_size = offset_of!(abi::UrpRadioFeedback, programme_buffering) as u32;
        wire.abi_version = abi::URP_RADIO_FEEDBACK_ABI_VERSION;
        wire.generation_id = 5;
        wire.request_id = 9;
        wire.service_generation = 5;
        wire.service_request_id = 9;
        wire.readback_generation = 5;
        wire.readback_request_id = 9;
        wire.flags = abi::URP_RADIO_FEEDBACK_REQUEST_VALID
            | abi::URP_RADIO_FEEDBACK_SERVICE_VALID
            | abi::URP_RADIO_FEEDBACK_READBACK_VALID
            | abi::URP_RADIO_FEEDBACK_ACQUISITION_VALID;
        wire.rendered_ptt = 1;
        wire.serviced_ptt = 1;
        wire
    }

    #[test]
    fn commissioning_admits_completed_idle_cm119_service_without_claiming_readback() {
        let mut wire = transmit_feedback();
        wire.flags &=
            !(abi::URP_RADIO_FEEDBACK_READBACK_VALID | abi::URP_RADIO_FEEDBACK_ACQUISITION_VALID);
        wire.service_request_id = 0;
        wire.rendered_ptt = 0;
        wire.serviced_ptt = 0;
        let read = |wire: &abi::UrpRadioFeedback, allow_cached_gpio| {
            // SAFETY: the initialized fixture lends a complete released prefix.
            unsafe { PhysicalTransmit::read_commissioning(wire, 20, allow_cached_gpio) }
        };
        // SAFETY: the provider can report that no feedback record is available yet.
        assert_eq!(
            unsafe { PhysicalTransmit::read_commissioning(ptr::null(), 20, true) },
            (None, false)
        );
        wire.flags &= !abi::URP_RADIO_FEEDBACK_SERVICE_VALID;
        let (rendered_only, idle) = read(&wire, true);
        assert_eq!(rendered_only.unwrap().rendered, Some(false));
        assert!(
            !idle,
            "an idle render does not confirm completed GPIO service"
        );
        wire.flags |= abi::URP_RADIO_FEEDBACK_SERVICE_VALID;
        let (observed, idle) = read(&wire, true);
        assert!(idle);
        assert_eq!(observed.unwrap().serviced, None);
        assert_eq!(observed.unwrap().observed, None);
        assert!(!read(&wire, false).1);
        wire.requested_ptt = 1;
        assert!(!read(&wire, true).1);
        wire.requested_ptt = 0;
        wire.rendered_ptt = 1;
        assert!(!read(&wire, true).1);
        wire.rendered_ptt = 0;
        wire.serviced_ptt = 1;
        assert!(!read(&wire, true).1);
        wire.serviced_ptt = 0;
        wire.service_generation -= 1;
        assert!(!read(&wire, true).1);
        wire.service_generation += 1;
        wire.service_request_id = wire.request_id - 1;
        assert!(!read(&wire, true).1);
        wire.service_request_id = wire.request_id;
        assert!(read(&wire, false).1);
        wire.flags |=
            abi::URP_RADIO_FEEDBACK_READBACK_VALID | abi::URP_RADIO_FEEDBACK_ACQUISITION_VALID;
        wire.observed_ptt = 1;
        assert!(!read(&wire, true).1);
    }

    #[test]
    fn electrical_ptt_disagrees_from_successful_service_and_expires() {
        let mut wire = transmit_feedback();
        let read =
            |wire: &abi::UrpRadioFeedback| unsafe { PhysicalTransmit::read(wire, 20).unwrap() };
        let first = read(&wire);
        assert_eq!(first.rendered, Some(true));
        assert_eq!(first.serviced, Some(true));
        assert_eq!(first.observed, Some(false));
        assert_eq!(PhysicalTransmit::from_word(first.word(), 520), Some(first));
        assert_eq!(PhysicalTransmit::from_word(first.word(), 521), None);

        wire.readback_request_id = 8;
        assert_eq!(read(&wire).observed, None);
        wire.readback_request_id = 9;
        wire.acquisition_age_frames = 24_001;
        assert_eq!(read(&wire).observed, None);
        wire.acquisition_age_frames = 0;
        wire.sample_index = 1;
        assert_eq!(read(&wire).observed, None);
        wire.sample_index = 0;
        wire.flags &= !abi::URP_RADIO_FEEDBACK_READBACK_VALID;
        assert_eq!(read(&wire).observed, None);
        wire.struct_size -= 1;
        assert!(unsafe { PhysicalTransmit::read(&wire, 20) }.is_none());
    }

    #[test]
    fn transmit_observation_preserves_valid_stages_when_one_provider_fact_is_missing() {
        let mut wire = transmit_feedback();
        // SAFETY: the callback may have no feedback record or lend this initialized SDK record.
        assert!(unsafe { PhysicalTransmit::read(ptr::null(), 20) }.is_none());
        wire.abi_version += 1;
        assert!(unsafe { PhysicalTransmit::read(&wire, 20) }.is_none());
        wire.abi_version = abi::URP_RADIO_FEEDBACK_ABI_VERSION;
        wire.generation_id = 0;
        assert!(unsafe { PhysicalTransmit::read(&wire, 20) }.is_none());
        wire.generation_id = 5;

        let read =
            |wire: &abi::UrpRadioFeedback| unsafe { PhysicalTransmit::read(wire, 20).unwrap() };
        let unavailable = PhysicalTransmit {
            at_ms: 20,
            rendered: None,
            serviced: None,
            observed: None,
        };
        assert_eq!(PhysicalTransmit::from_word(unavailable.word(), 20), None);
        wire.request_id = 0;
        assert_eq!(read(&wire), unavailable);
        wire.request_id = 9;
        wire.flags &= !abi::URP_RADIO_FEEDBACK_REQUEST_VALID;
        assert_eq!(read(&wire), unavailable);
        wire.flags |= abi::URP_RADIO_FEEDBACK_REQUEST_VALID;

        wire.flags &= !abi::URP_RADIO_FEEDBACK_SERVICE_VALID;
        let feedback = read(&wire);
        assert_eq!(feedback.rendered, Some(true));
        assert_eq!(feedback.serviced, None);
        assert_eq!(feedback.observed, Some(false));
        assert_eq!(
            PhysicalTransmit::from_word(feedback.word(), 20),
            Some(feedback)
        );
        wire.flags |= abi::URP_RADIO_FEEDBACK_SERVICE_VALID;
        wire.service_generation = 4;
        let feedback = read(&wire);
        assert_eq!(feedback.rendered, Some(true));
        assert_eq!(feedback.serviced, None);
        assert_eq!(feedback.observed, Some(false));
        wire.service_generation = 5;
        wire.service_request_id = 8;
        assert_eq!(read(&wire).serviced, None);
        wire.service_request_id = 9;

        wire.flags &= !abi::URP_RADIO_FEEDBACK_ACQUISITION_VALID;
        let feedback = read(&wire);
        assert_eq!(feedback.serviced, Some(true));
        assert_eq!(feedback.observed, None);
        wire.flags |= abi::URP_RADIO_FEEDBACK_ACQUISITION_VALID;
        wire.readback_generation = 4;
        assert_eq!(read(&wire).observed, None);
        wire.readback_generation = 5;
        wire.observed_ptt = 2;
        assert_eq!(read(&wire).observed, None);
    }

    #[test]
    fn native_audio_exposes_each_measured_stage_and_expires_directions_independently() {
        // SAFETY: the scalar physical status record admits a fully initialized zero value.
        let mut wire: abi::UrpNativePhysicalStatus = unsafe { std::mem::zeroed() };
        assert!(PhysicalStatus::from_status(&wire, 99).is_none());
        wire.running = 1;
        wire.receive_input_peak = 0.75;
        wire.receive_input_rms = 0.5;
        wire.receive_output_peak = 0.375;
        wire.receive_output_rms = 0.25;
        wire.receive_input_rail_samples = 3;
        wire.receive_output_rail_samples = 1;
        wire.transmit_program_peak = 0.25;
        wire.transmit_program_rms = 0.125;
        wire.transmit_output_peak = 0.625;
        wire.transmit_output_rms = 0.3125;
        wire.input_clip_sample_count = 21;
        wire.output_clip_sample_count = 34;
        let observed = PhysicalStatus::from_status(&wire, 99).unwrap();
        let rx = observed.rx.unwrap();
        let tx = observed.tx.unwrap();
        assert_eq!(observed.at_ms, 99);
        assert_eq!(
            rx.input.unwrap(),
            Level {
                peak: 0.75,
                rms: 0.5
            }
        );
        assert_eq!(
            rx.output.unwrap(),
            Level {
                peak: 0.375,
                rms: 0.25
            }
        );
        assert_eq!(
            (rx.input_rails, rx.output_rails, rx.device_clips),
            (3, 1, 21)
        );
        assert_eq!(
            tx.program.unwrap(),
            Level {
                peak: 0.25,
                rms: 0.125
            }
        );
        assert_eq!(
            tx.output.unwrap(),
            Level {
                peak: 0.625,
                rms: 0.3125
            }
        );
        assert_eq!(tx.device_clips, 34);
        let tx_only = observed.with_callbacks(false, true).unwrap();
        assert!(tx_only.receiver.is_none() && tx_only.rx.is_none() && tx_only.tx.is_some());
        assert!(tx_only.with_callbacks(true, false).is_none());
        assert!(observed.with_callbacks(true, false).unwrap().tx.is_none());
        wire.receive_input_rms = f32::NAN;
        wire.transmit_output_peak = -1.0;
        wire.transmit_program_rms = 0.0;
        wire.transmit_program_peak = 0.0;
        let invalid = PhysicalStatus::from_status(&wire, 100).unwrap();
        assert!(invalid.rx.unwrap().input.is_none());
        assert!(invalid.tx.unwrap().output.is_none());
        assert_eq!(
            invalid.tx.unwrap().program.unwrap(),
            Level {
                peak: 0.0,
                rms: 0.0
            }
        );
        wire.receive_input_peak = f32::NAN;
        wire.receive_input_rms = 0.0;
        assert!(
            PhysicalStatus::from_status(&wire, 101)
                .unwrap()
                .rx
                .unwrap()
                .input
                .is_none()
        );
    }

    #[test]
    fn native_signal_status_never_treats_a_stopped_station_as_off() {
        let mut wire: abi::UrpNativePhysicalStatus = unsafe { std::mem::zeroed() };
        assert!(PhysicalStatus::from_status(&wire, 50).is_none());
        wire.running = 1;
        wire.carrier_active = 1;
        wire.subaudible_active = 1;
        wire.ctcss_decode_index = 13;
        let sampled = PhysicalStatus::from_status(&wire, 50)
            .unwrap()
            .receiver
            .unwrap();
        assert_eq!(sampled.at_ms, 50);
        assert!(sampled.carrier_detected && sampled.subaudible_detected);
        assert_eq!(sampled.ctcss_decode_index, Some(13));
        assert!(!sampled.qualified && !sampled.dcs_valid);
        wire.ctcss_decode_index = -2;
        assert!(
            PhysicalStatus::from_status(&wire, 51)
                .unwrap()
                .receiver
                .is_none()
        );
    }
}
