//! Immutable worker measurements attached to an authorized route inventory.
use super::{Attachments, Route, WebRtcObservation};
use crate::status_meter::{Measurement, NATIVE_RATE, Quality, SignalState};
use rptadv_peer_support::webrtc::{
    channel::{Coordinate, Reference},
    quality::ReceiverQuality,
    reports::SenderRate,
};
use serde::Deserialize;

// Keep the native callback types independent of serde.
#[derive(Deserialize)]
#[serde(remote = "Quality", rename_all = "snake_case")]
enum MeterQuality {
    Warming,
    Valid,
    Fault,
    Unavailable,
}

#[derive(Deserialize)]
#[serde(remote = "SignalState", rename_all = "snake_case")]
enum MeterSignal {
    Unknown,
    Present,
    Silence,
}

#[derive(Deserialize)]
#[serde(remote = "Measurement", deny_unknown_fields)]
struct NativeMeter {
    graph_generation: u64,
    measurement_epoch: u64,
    source_generation: u64,
    end_sample: u64,
    monotonic_ms: u64,
    valid_samples: u64,
    clipped_samples: u64,
    dropped_snapshots: u64,
    peak_dbfs: Option<f64>,
    rms_dbfs: Option<f64>,
    lufs: Option<f64>,
    peak_hold_dbfs: Option<f64>,
    #[serde(with = "MeterQuality")]
    quality: Quality,
    #[serde(with = "MeterSignal")]
    signal_state: SignalState,
}

#[derive(Deserialize)]
struct Meter(#[serde(with = "NativeMeter")] Measurement);

#[derive(Deserialize)]
#[serde(remote = "SenderRate", deny_unknown_fields)]
struct SenderClock {
    ssrc: u32,
    rtp_ticks: Coordinate,
    sender_elapsed_ns: Coordinate,
    receiver_elapsed_ns: Coordinate,
}

#[derive(Deserialize)]
struct Rate(#[serde(with = "SenderClock")] SenderRate);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    graph_generation: u64,
    anchor: Option<Reference>,
    codec_input: Option<Meter>,
    decoded: Option<Meter>,
    sender_rate: Option<Rate>,
    receiver_quality: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::management::webrtc_session::gateway) struct Report {
    #[serde(flatten)]
    pub(in crate::management::webrtc_session::gateway) route: Route,
    observation: Option<Box<Observation>>,
}

impl Observation {
    fn publish(self, view: &mut WebRtcObservation, origin_ms: u64) {
        let binding = view.binding.to_string();
        let generation = view.graph_generation;
        let reading = |Meter(mut value): Meter| {
            value.monotonic_ms = value.monotonic_ms.saturating_sub(origin_ms);
            (value.graph_generation == generation).then_some(value)
        };
        view.anchor = self.anchor.filter(|a| a.binding == binding);
        view.codec_input = self.codec_input.and_then(reading);
        // The host adds the native ingress taps from its own graph. Only
        // decoder and reporting stages come from a transceive worker.
        if view.transceive {
            view.decoded = self.decoded.and_then(reading);
            view.sender_rate = self.sender_rate.map(|rate| rate.0);
            view.receiver_quality = self
                .receiver_quality
                .into_iter()
                .take(3)
                // Match the channel decoder. The arbitrary_precision feature
                // represents fractions inside tagged enums as maps until
                // serde_json has decoded the enclosing value.
                .filter_map(|value| serde_json::from_value::<ReceiverQuality>(value).ok())
                .filter(|record| {
                    record.matches_source(
                        &binding,
                        record.epoch,
                        Coordinate(view.connection_generation),
                        record.epoch,
                    ) && record.rate_hz == NATIVE_RATE
                        && record.encode().is_some()
                })
                .collect();
        }
    }
}

impl Attachments {
    pub(in crate::management::webrtc_session::gateway) fn observe(&self, reports: Vec<Report>) {
        for report in reports {
            self.publish(report);
        }
    }

    fn publish(&self, report: Report) -> Option<()> {
        let data = report.observation?;
        let owner = self.0.get(&report.route.key.session)?;
        let installed = owner.installed.as_ref()?;
        let expected = Route {
            endpoint: Some(installed.grant.endpoint),
            ..owner.route
        };
        // Synchronization may have revoked or redirected this exact session
        // after the worker took the snapshot and before we got its reply.
        if (report.route, data.graph_generation) != (expected, installed.grant.generation)
            || !installed.pump.active()
        {
            return None;
        }
        let mut view = owner.observation.try_lock().ok()?;
        data.publish(&mut view, installed.origin_ms);
        Some(())
    }
}
