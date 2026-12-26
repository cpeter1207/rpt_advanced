//! Source signal policy and tests over the safe crosspoint provider client.

use crate::link::AdmissionError;
pub(super) use rptadv_crosspoint_client::{PeerSum, Provider};

impl From<rptadv_crosspoint_client::Invalid> for AdmissionError {
    fn from(_: rptadv_crosspoint_client::Invalid) -> Self {
        Self::Invalid
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn eligible_rows_use_exact_original_add_order_and_clear_on_removal() {
        let mut matrix = super::PeerSum::prepare(3).unwrap();
        let in_a = [1.0e20];
        let in_b = [-1.0e20];
        let in_c = [1.0];
        let mut output = [-9.0];
        matrix
            .render(
                [
                    Some(in_a.as_slice()),
                    Some(in_b.as_slice()),
                    Some(in_c.as_slice()),
                ]
                .into_iter(),
                &mut output,
            )
            .unwrap();
        assert_eq!(output, [1.0]);
        matrix
            .render([None, None, None].into_iter(), &mut output)
            .unwrap();
        assert_eq!(output, [0.0]);
    }
}

/// Independently available observations belonging to exactly one receive source.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SourceSignalLevels {
    /// Resolved physical carrier; absent on a source that cannot observe COS.
    pub cos: Option<bool>,
    /// CTCSS, never a generic DCS or combined admission bit.
    pub ctcss: Option<bool>,
    /// The source's own measured voice activity.
    pub vad: Option<bool>,
}

/// One original receive span, not the later time of a buffered playback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceSignalSpan {
    /// Original admitted source's generation, stream and sample position.
    pub source: super::SourcePosition,
    /// Number of source samples to which these observations belong.
    pub frames: u32,
    /// Routed observations, retaining each signal's independent availability.
    pub levels: SourceSignalLevels,
}

/// Prepared signal-only path for a port's own existing receiver.
pub struct RadioInputSignalRoute(PeerSum);

impl RadioInputSignalRoute {
    /// Prepare the one current receiver row on the control owner.
    pub fn prepare() -> Result<Self, AdmissionError> {
        Ok(Self(PeerSum::prepare(1)?))
    }

    /// A receiver observation must never request transmitter ownership.
    fn receive_levels((levels, ptt): (u8, bool)) -> Result<u8, AdmissionError> {
        if ptt {
            return Err(AdmissionError::Invalid);
        }
        Ok(levels)
    }

    /// Carry current source observations without turning any level into PTT
    /// or associating it with a different PCM span.
    pub fn observe(
        &self,
        source: super::SourcePosition,
        frames: u32,
        levels: SourceSignalLevels,
    ) -> Result<SourceSignalSpan, AdmissionError> {
        if frames == 0 || source.sample.checked_add(u64::from(frames)).is_none() {
            return Err(AdmissionError::Invalid);
        }
        let signals = u8::from(levels.cos.unwrap_or(false))
            | (u8::from(levels.ctcss.unwrap_or(false)) << 1)
            | (u8::from(levels.vad.unwrap_or(false)) << 2);
        let routed = Self::receive_levels(self.0.route_signals(signals)?)?;
        Ok(SourceSignalSpan {
            source,
            frames,
            levels: SourceSignalLevels {
                cos: levels.cos.map(|_| routed & 1 != 0),
                ctcss: levels.ctcss.map(|_| routed & 2 != 0),
                vad: levels.vad.map(|_| routed & 4 != 0),
            },
        })
    }
}

#[cfg(test)]
#[test]
fn outbound_program_masks_after_sum_without_reordering_sources() {
    let mut matrix = PeerSum::prepare(3).unwrap();
    let station = [1.0e20, 0.25];
    let link = [-1.0e20, 0.5];
    let phone = [1.0, 0.25];
    let mut output = [-9.0; 2];
    matrix
        .render_masked(
            [
                Some(station.as_slice()),
                Some(link.as_slice()),
                Some(phone.as_slice()),
            ]
            .into_iter(),
            [false, true].into_iter(),
            &mut output,
        )
        .unwrap();
    assert_eq!(output, [1.0, 0.0]);
}

#[cfg(test)]
#[test]
fn routed_transmit_request_releases_without_pcm_or_retained_key_state() {
    let matrix = PeerSum::prepare(1).unwrap();
    assert!(matrix.transmit_key(true).unwrap());
    assert!(!matrix.transmit_key(false).unwrap());
}

#[cfg(test)]
#[test]
fn source_timed_signal_route_keeps_unavailable_distinct_from_inactive() {
    let route = RadioInputSignalRoute::prepare().unwrap();
    let source = super::SourcePosition {
        generation: 4,
        sample: 900,
        stream: 8,
        born_ns: None,
    };
    let levels = SourceSignalLevels {
        cos: Some(true),
        ctcss: None,
        vad: Some(false),
    };
    let got = route.observe(source, 16, levels).unwrap();
    assert_eq!(
        (got.source.generation, got.source.sample, got.source.stream),
        (4, 900, 8)
    );
    assert_eq!(
        (got.source.born_ns, got.frames, got.levels),
        (None, 16, levels)
    );
    assert!(route.observe(source, 0, levels).is_err());
    assert!(
        route
            .observe(
                super::SourcePosition {
                    sample: u64::MAX,
                    ..source
                },
                16,
                levels
            )
            .is_err()
    );
}

#[cfg(test)]
#[test]
fn transmit_signal_is_not_a_receive_observation() {
    let plan = PeerSum::prepare(1).unwrap();
    let tx = plan.route_signals(8).unwrap();
    assert_eq!(
        RadioInputSignalRoute::receive_levels(tx),
        Err(AdmissionError::Invalid)
    );
}
