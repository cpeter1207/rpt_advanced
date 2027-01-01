//! Shared wire and native types for an isolated radio setup session.

pub use crate::commissioning_presets::{InterfacePreset, PresetId};
use crate::{commissioning_hardware::UsbIdentity, management::Fault};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Time since the last explicit renewal before the controller closes a draft.
pub const LEASE_SECONDS: u64 = 60;

/// Fallback maximum duration of a carrier or final verification test.
pub const TEST_SECONDS: u64 = 12;

/// Maximum gap between authorized renewals of reference or signaling transmission.
pub const REFERENCE_HEARTBEAT_SECONDS: u64 = 6;

/// Decoder-only gain available to CTCSS calibration and commissioning settings.
pub(crate) const CTCSS_GAIN_DB_RANGE: std::ops::RangeInclusive<f64> = -30.0..=42.0;

const DEFAULT_TX_SIGNALING_LEVEL_DBFS: f64 = -24.0;
// Scale the −10.5 dBFS reference by the deviation ratio of 600 Hz to 3,000 Hz.
const CTCSS_TX_START_LEVEL_DBFS: f64 = -24.5;

/// Capabilities the host can verify for the selected test interface.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Capabilities {
    /// Capture mixer can be adjusted automatically.
    pub capture_gain: bool,
    /// Output A DAC mixer can be adjusted.
    pub tx_a_gain: bool,
    /// Output B DAC mixer can be adjusted.
    pub tx_b_gain: bool,
    /// A native COS signal can be sampled.
    pub cos: bool,
    /// A dedicated hardware CTCSS input can be selected independently of COS.
    pub external_ctcss: bool,
    /// The test owner can request bounded, interlocked PTT.
    pub ptt: bool,
    /// The receive path can evaluate DSP carrier squelch.
    pub dsp_squelch: bool,
    /// The receive path can decode CTCSS in software.
    pub dsp_ctcss: bool,
    /// The interface can route the DCS encoder and decoder.
    pub dcs: bool,
}

/// Verified audio pairing. Indexes describe the current inventory snapshot only.
#[derive(Clone, Debug, Serialize)]
pub struct AudioPair {
    /// ALSA card index, which can change across device enumeration.
    pub alsa_card: u32,
    /// Provider capture index.
    pub capture_index: i32,
    /// Provider playback index.
    pub playback_index: i32,
    /// Available capture channels.
    pub capture_channels: u32,
    /// Available playback channels.
    pub playback_channels: u32,
}

/// A compatible radio interface advertised by a native provider.
#[derive(Clone, Debug, Serialize)]
pub struct Interface {
    /// Opaque inventory identity accepted by discovery-based selection.
    pub id: String,
    /// Operator-facing name.
    pub label: String,
    /// The current inventory found no existing claim.
    pub available: bool,
    /// Exact persistent ALSA or USB selector used to open this interface.
    pub device_identifier: String,
    /// Optional USB serial number.
    pub serial: Option<String>,
    /// Optional stable-through-enumeration USB topology path.
    pub location: Option<String>,
    /// Capture and playback pairing as observed by the provider.
    pub audio: Option<AudioPair>,
    /// Control features of this interface and host.
    pub capabilities: Capabilities,
    /// Numbered COS inputs supported by the selected wiring, if any.
    pub control_pins: Vec<String>,
    /// Identity read from the same USB device as the verified pair.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usb_identity: Option<UsbIdentity>,
    /// Wiring choices the selected provider can actually apply.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<InterfacePreset>,
    /// Product-specific suggestion, when the device reports a recognizable identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_preset: Option<PresetId>,
    /// Wiring selected before opening this provisional radio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_preset: Option<PresetId>,
    /// Guidance for a recognized interface whose actuator is outside this USB provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_note: Option<&'static str>,
}

/// Explicit selector when a user cannot identify their device in inventory.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualSelection {
    /// Native backend family.
    pub backend: Backend,
    /// Exact supported selector.
    pub device_identifier: String,
}

/// Backends with a stable manual selector.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// Manually identified ALSA PCM pair.
    Alsa,
    /// USB audio and GPIO identified together through USB topology.
    Usb,
}

/// Request to claim one discovered device or open one explicitly chosen pair.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Selection {
    /// Retest and update the interface already assigned to this port.
    Existing {
        /// Stable identity of the saved port being configured.
        #[serde(deserialize_with = "deserialize_port_id")]
        existing_port: rpt_advanced_core::config::resources::candidate::ResourceId,
    },
    /// Use an identity from the controller inventory.
    Discovered {
        /// Exact advertised identifier.
        interface_id: String,
        /// Optional wiring choice advertised for this exact interface.
        preset: Option<PresetId>,
    },
    /// Bind an explicit audio selector.
    Manual {
        /// Backend and device selector.
        manual: ManualSelection,
    },
}

fn deserialize_port_id<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> Result<rpt_advanced_core::config::resources::candidate::ResourceId, D::Error> {
    let id = String::deserialize(value)?;
    id.parse().map_err(serde::de::Error::custom)
}

impl Selection {
    pub(crate) fn valid(&self) -> bool {
        let selector = match self {
            Self::Existing { .. } => return true,
            Self::Discovered { interface_id, .. } => interface_id,
            Self::Manual { manual } => &manual.device_identifier,
        };
        if selector.is_empty()
            || selector.len() > 128
            || selector.bytes().any(|byte| byte.is_ascii_control())
        {
            return false;
        }
        if let Self::Manual { manual } = self
            && manual.backend == Backend::Alsa
        {
            return selector.strip_prefix("hw:").is_some_and(|value| {
                let mut parts = value.split(',');
                let index = |part: &str| {
                    !part.is_empty()
                        && part.bytes().all(|digit| digit.is_ascii_digit())
                        && part.parse::<u32>().is_ok()
                };
                parts.next().is_some_and(index)
                    && parts.next().is_none_or(index)
                    && parts.next().is_none()
            });
        }
        true
    }
}

/// Station mode selected independently of the site port count.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Half-duplex radio.
    #[default]
    Simplex,
    /// Half-duplex radio with local playback when disconnected.
    SimplexRepeater,
    /// Full-duplex repeater.
    Repeater,
}

/// Receive qualification under test.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CosSource {
    /// Native controller noise squelch.
    #[default]
    Dsp,
    /// Receiver COS input on the interface.
    Hardware,
    /// An external CTCSS decoder qualifies the received carrier.
    ExternalCtcss,
}

/// Mutually exclusive signaling family for one direction.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToneFamily {
    /// Carrier only.
    #[default]
    None,
    /// Continuous tone-coded squelch.
    Ctcss,
    /// Digital coded squelch.
    Dcs,
}

/// Ownership of the optional receive CTCSS decoder.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CtcssSource {
    /// Use the controller's DSP detector.
    #[default]
    Dsp,
    /// Read the external decoder input.
    External,
}

/// Routing for the configured transmit signaling.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToneOutput {
    /// Send on the voice output.
    #[default]
    Shared,
    /// Send voice and signaling together on stereo output B only.
    SharedB,
    /// Send on a separate output A.
    A,
    /// Send on a separate output B.
    B,
}

/// Volatile values being prepared for one port.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Friendly port name.
    pub name: String,
    /// Station callsign.
    pub callsign: String,
    /// Repeater or simplex operation.
    pub mode: Mode,
    /// Site port-count choice for the first port only.
    pub multiport: bool,
    /// Apply receiver de-emphasis.
    pub deemphasis: bool,
    /// Apply transmit pre-emphasis to voice.
    pub tx_preemphasis: bool,
    /// Active receiver qualifier.
    pub cos_source: CosSource,
    /// DSP noise squelch level confirmed at the receiver.
    pub squelch_level: u16,
    /// Optional radio interface input pin.
    pub cos_pin: Option<String>,
    /// Invert the receiver signal input.
    pub cos_inverted: bool,
    /// Optional radio interface PTT output pin.
    pub ptt_pin: Option<String>,
    /// Invert the PTT output.
    pub ptt_inverted: bool,
    /// Analog capture mixer value.
    pub capture_gain: Option<u16>,
    /// Analog Output A mixer value.
    pub tx_a_gain: Option<u16>,
    /// Analog Output B mixer value.
    pub tx_b_gain: Option<u16>,
    /// Receive voice gain in dB.
    pub rx_gain_db: f64,
    /// RF DTMF detector-only gain in dB.
    pub dtmf_gain_db: f64,
    /// DSP CTCSS detector-only gain in dB.
    pub ctcss_gain_db: f64,
    /// Peak transmit signaling level relative to PCM full scale.
    pub tx_signaling_level_dbfs: f64,
    /// Receive signaling family.
    pub rx_tone_family: ToneFamily,
    /// Transmit signaling family.
    pub tx_tone_family: ToneFamily,
    /// Shared-family selection accepted from earlier setup clients.
    pub tone_family: ToneFamily,
    /// Require the chosen family on receive.
    pub rx_tone_enabled: bool,
    /// Generate the chosen family on transmit.
    pub tx_tone_enabled: bool,
    /// Receive tone frequency in hertz.
    pub rx_ctcss_hz: f64,
    /// Transmit tone frequency in hertz.
    pub tx_ctcss_hz: f64,
    /// Receive code as three octal digits and N/I polarity.
    pub rx_dcs_code: String,
    /// Transmit code as three octal digits and N/I polarity.
    pub tx_dcs_code: String,
    /// Receive CTCSS decoder implementation.
    pub rx_ctcss_source: CtcssSource,
    /// Invert the dedicated external CTCSS input independently of COS.
    pub rx_ctcss_inverted: bool,
    /// Route of the transmit signaling audio.
    pub tone_output: ToneOutput,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: String::new(),
            callsign: String::new(),
            mode: Mode::Simplex,
            multiport: false,
            deemphasis: false,
            tx_preemphasis: false,
            cos_source: CosSource::Dsp,
            squelch_level: 500,
            cos_pin: None,
            cos_inverted: false,
            ptt_pin: None,
            ptt_inverted: false,
            capture_gain: None,
            tx_a_gain: None,
            tx_b_gain: None,
            rx_gain_db: 0.0,
            dtmf_gain_db: 0.0,
            ctcss_gain_db: 0.0,
            tx_signaling_level_dbfs: DEFAULT_TX_SIGNALING_LEVEL_DBFS,
            rx_tone_family: ToneFamily::None,
            tx_tone_family: ToneFamily::None,
            tone_family: ToneFamily::None,
            rx_tone_enabled: false,
            tx_tone_enabled: false,
            rx_ctcss_hz: 100.0,
            tx_ctcss_hz: 100.0,
            rx_dcs_code: "023N".into(),
            tx_dcs_code: "023N".into(),
            rx_ctcss_source: CtcssSource::Dsp,
            rx_ctcss_inverted: false,
            tone_output: ToneOutput::Shared,
        }
    }
}

impl Settings {
    pub(crate) fn receive_tone_family(&self) -> ToneFamily {
        if self.rx_tone_family == ToneFamily::None && self.rx_tone_enabled {
            self.tone_family
        } else {
            self.rx_tone_family
        }
    }

    pub(crate) fn transmit_tone_family(&self) -> ToneFamily {
        if self.tx_tone_family == ToneFamily::None && self.tx_tone_enabled {
            self.tone_family
        } else {
            self.tx_tone_family
        }
    }

    pub(crate) fn set_tone_families(&mut self, rx: ToneFamily, tx: ToneFamily) {
        self.rx_tone_family = rx;
        self.tx_tone_family = tx;
        self.rx_tone_enabled = rx != ToneFamily::None;
        self.tx_tone_enabled = tx != ToneFamily::None;
        self.tone_family = if tx == ToneFamily::None { rx } else { tx };
    }

    pub(crate) fn same_except_output_gains(&self, next: &Self) -> bool {
        let mut expected = self.clone();
        expected.tx_a_gain = next.tx_a_gain;
        expected.tx_b_gain = next.tx_b_gain;
        expected == *next
    }

    pub(crate) fn update(&self, changes: Map<String, Value>) -> Result<Self, Fault> {
        let combined = changes.contains_key("tone_family");
        let rx = changes.contains_key("rx_tone_family");
        let tx = changes.contains_key("tx_tone_family");
        let rx_enabled = changes.contains_key("rx_tone_enabled");
        let tx_enabled = changes.contains_key("tx_tone_enabled");
        let mut prior = serde_json::to_value(self).map_err(|_| Fault::Invalid)?;
        prior.as_object_mut().ok_or(Fault::Invalid)?.extend(changes);
        let mut next: Self = serde_json::from_value(prior).map_err(|_| Fault::Invalid)?;
        let legacy = next.tone_family;
        let family = |explicit, enable_edit, selected, remembered, enabled: bool| {
            if explicit {
                selected
            } else if combined || enable_edit {
                if !enabled {
                    ToneFamily::None
                } else if combined || remembered == ToneFamily::None {
                    legacy
                } else {
                    remembered
                }
            } else {
                remembered
            }
        };
        next.set_tone_families(
            family(
                rx,
                rx_enabled,
                next.rx_tone_family,
                self.receive_tone_family(),
                next.rx_tone_enabled,
            ),
            family(
                tx,
                tx_enabled,
                next.tx_tone_family,
                self.transmit_tone_family(),
                next.tx_tone_enabled,
            ),
        );
        if !rx && !tx {
            next.tone_family = legacy;
        }
        next.valid().then_some(next).ok_or(Fault::Invalid)
    }

    pub(crate) fn update_with_tx_start(
        &self,
        changes: Map<String, Value>,
        level_explicit: bool,
    ) -> Result<(Self, bool), Fault> {
        let level_explicit = level_explicit || changes.contains_key("tx_signaling_level_dbfs");
        let legacy_family_edit =
            changes.contains_key("tone_family") && !changes.contains_key("tx_tone_family");
        let mut next = self.update(changes)?;
        let previous_family = if legacy_family_edit {
            self.tone_family
        } else {
            self.transmit_tone_family()
        };
        let next_family = if legacy_family_edit {
            next.tone_family
        } else {
            next.transmit_tone_family()
        };
        if !level_explicit && next_family != previous_family {
            next.tx_signaling_level_dbfs = match next_family {
                ToneFamily::Ctcss => CTCSS_TX_START_LEVEL_DBFS,
                ToneFamily::Dcs | ToneFamily::None => DEFAULT_TX_SIGNALING_LEVEL_DBFS,
            };
        }
        Ok((next, level_explicit))
    }

    fn valid(&self) -> bool {
        let code = |text: &str| {
            let bytes = text.as_bytes();
            bytes.len() == 4
                && bytes[..3].iter().all(|digit| matches!(digit, b'0'..=b'7'))
                && matches!(bytes[3], b'N' | b'I')
        };
        self.name.len() <= 100
            && self.callsign.len() <= 16
            && self.squelch_level <= 999
            && [self.name.as_str(), self.callsign.as_str()]
                .into_iter()
                .all(|value| !value.chars().any(char::is_control))
            && [&self.cos_pin, &self.ptt_pin]
                .into_iter()
                .flatten()
                .all(|pin| !pin.is_empty() && pin.len() <= 16 && !pin.chars().any(char::is_control))
            && [self.capture_gain, self.tx_a_gain, self.tx_b_gain]
                .into_iter()
                .flatten()
                .all(|value| (16..=999).contains(&value))
            && [self.rx_gain_db, self.dtmf_gain_db]
                .into_iter()
                .all(|value| (-30.0..=30.0).contains(&value))
            && CTCSS_GAIN_DB_RANGE.contains(&self.ctcss_gain_db)
            && (-90.0..=0.0).contains(&self.tx_signaling_level_dbfs)
            && [self.rx_ctcss_hz, self.tx_ctcss_hz]
                .into_iter()
                .all(|value| (50.0..=300.0).contains(&value))
            && code(&self.rx_dcs_code)
            && code(&self.tx_dcs_code)
    }
}

/// Runtime-only action, approved by the management session owner.
pub enum Input {
    /// Apply the latest validated settings to this owner.
    Settings(Settings),
    /// Start a bounded receive measurement.
    Measure(Measurement),
    /// Start a receive measurement using an acknowledged SA818 channel as its baseline.
    Sa818Measure(Measurement, crate::commissioning_sa818::Channel),
    /// Start one native TX test under the commissioning interlocks.
    Test(TestSignal),
    /// Deassert test PTT and clear test signals first.
    Stop,
    /// Extend the draft lease and an already active reference or signaling test.
    Keepalive,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    Settings {
        settings: Map<String, Value>,
    },
    Measure {
        kind: Measurement,
    },
    Test {
        signal: TestSignal,
    },
    ReadSa818 {
        device: String,
    },
    UseSa818 {
        device: String,
    },
    ProgramSa818 {
        channel: crate::commissioning_sa818::Channel,
    },
    Stop {},
    Keepalive {},
    Save {},
}

/// Bounded sample or state transition to observe on the native receiver.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Measurement {
    /// Measure uncapped unsquelched noise capacity.
    Noise,
    /// Observe COS while the operator opens and closes receiver squelch.
    Cos,
    /// Verify DSP carrier open, closed, and release transitions.
    Squelch,
    /// Record and normalize a speech sample.
    Voice,
    /// Fit the RF DTMF gain against 1, A, D, and *.
    Dtmf,
    /// Verify the complete DTMF keypad.
    DtmfFull,
    /// Fit the DSP CTCSS decoder gain.
    Ctcss,
    /// Verify the normally configured receive path.
    Receive,
}

/// Isolated commissioning transmit signal.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TestSignal {
    /// Carrier only.
    Carrier,
    /// Fixed 1 kHz DAC reference.
    Reference,
    /// Configured CTCSS or DCS with program audio silent.
    Signaling,
    /// Check the normal audio and signaling routes.
    Verify,
}

/// Current meter readings and feedback, never guessed when unavailable.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Observations {
    /// Logical receiver COS if available.
    pub cos: Option<bool>,
    /// DSP squelch indication.
    pub squelch_open: Option<bool>,
    /// Closed, open, and closed transitions verified through native DSP.
    pub dsp_squelch_verified: bool,
    /// Closed, open, and closed transitions verified on the physical COS input.
    pub hardware_cos_verified: bool,
    /// Learned hardware COS polarity, including when the selected source is DSP.
    pub hardware_cos_inverted: Option<bool>,
    /// Explicit logical TX demand.
    pub ptt_requested: Option<bool>,
    /// Independently reported physical TX indication.
    pub physical_ptt: Option<bool>,
    /// Raw input peak relative to full scale.
    pub raw_peak_dbfs: Option<f64>,
    /// Post-de-emphasis peak before squelch and limiting.
    pub deemphasized_peak_dbfs: Option<f64>,
    /// Speech sample peak.
    pub voice_peak_dbfs: Option<f64>,
    /// Speech sample RMS.
    pub voice_rms_dbfs: Option<f64>,
    /// Integrated speech loudness.
    pub voice_lufs: Option<f64>,
    /// Physical output PCM peak.
    pub tx_peak_dbfs: Option<f64>,
    /// At least one ADC rail hit in the observed interval.
    pub adc_clipped: Option<bool>,
    /// Estimated receiver noise shape before software de-emphasis.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receiver_noise: Option<ReceiverNoise>,
    /// Receive de-emphasis selected using both frequencies in each DTMF pair.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dtmf_deemphasis: Option<DtmfDeemphasis>,
    /// The selected de-emphasis differs from the preceding voice calibration.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dtmf_deemphasis_changed: bool,
    /// The selected tone is detected.
    pub ctcss_detected: Option<bool>,
    /// Peak level at the CTCSS detector expressed in PCM codes.
    pub ctcss_decoder_peak_codes: Option<f64>,
}

/// Conservative classification of a sustained unmodulated noise sample.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiverNoise {
    /// Too little signal for the noise comparison.
    Silence,
    /// Sustained noise retains sufficient upper-band energy.
    Broadband,
    /// Upper-band energy is suppressed relative to the lower band.
    Filtered,
}

/// Outcome of comparing a DTMF sample with software de-emphasis on and off.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DtmfDeemphasis {
    /// One software de-emphasis stage improves the tone balance.
    Enabled,
    /// The tone balance favors using receiver audio as supplied.
    AlreadyDeemphasized,
    /// Tone evidence was insufficient to justify an emphasis change.
    Inconclusive,
}

/// State of the current receive observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementState {
    /// Awaiting the requested signal or transition.
    Waiting,
    /// Currently collecting observations.
    Running,
    /// The input met the check.
    Passed,
    /// The observation was inconclusive or failed to reach the target.
    NeedsVerification,
    /// The input was identified as unsuitable for this check.
    NotApplicable,
}

/// The next operator action, based on a fresh receiver observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementPrompt {
    /// Keep the test radio unkeyed while establishing the idle state.
    WaitForIdle,
    /// Key the test radio with the stimulus specified by the measurement.
    KeyRadio,
    /// Release the test radio's PTT.
    UnkeyRadio,
    /// Open the receiving radio's squelch.
    OpenSquelch,
    /// Restore the receiving radio's squelch.
    CloseSquelch,
    /// The controller is taking an unsquelched noise sample.
    MeasureNoise,
    /// Speak normally while the controller samples the keyed receiver.
    RecordVoice,
    /// The current receive gain is in range so the operator may release or continue speaking.
    ConfirmVoice,
    /// Send the DTMF digits specified by the measurement.
    SendDigits,
    /// Hold the carrier steady while the decoder settles.
    HoldCarrier,
}

/// Status of the latest active measurement.
#[derive(Clone, Debug, Serialize)]
pub struct ResultStatus {
    /// Check being reported.
    pub kind: Measurement,
    /// Current measurement state.
    pub state: MeasurementState,
    /// The operator's next action while the check is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<MeasurementPrompt>,
    /// Observed keypad sequence for DTMF checks.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub received: Vec<String>,
}

/// Latest immutable state of one reserved native interface.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Reading {
    /// Settings confirmed by the active test owner.
    pub settings: Settings,
    /// Latest native observations.
    pub observations: Observations,
    /// Latest measurement state.
    pub result: Option<ResultStatus>,
}

/// Exact controller interface fields provided by the native device owner.
#[derive(Clone)]
pub struct PortHardware {
    /// Verified physical interface held by this setup.
    pub selected: Interface,
    /// Sparse normalized interface configuration suitable for the normal station graph.
    pub interface: Map<String, Value>,
    /// Original channel for a verified DSP setup that opens hardware squelch on save.
    pub(crate) sa818_restore: Option<crate::commissioning_sa818::Channel>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn commissioning_accepts_only_typed_settings_within_hardware_bounds() {
        let initial = Settings::default();
        let changed = initial
            .update(
                json!({"capture_gain":775,"tone_family":"ctcss",
            "rx_tone_enabled":true,"rx_ctcss_hz":100.0})
                .as_object()
                .unwrap()
                .clone(),
            )
            .unwrap();
        assert_eq!(changed.capture_gain, Some(775));
        assert_eq!(changed.rx_ctcss_hz, 100.0);
        assert_eq!(changed.mode, Mode::Simplex);
        for invalid in [
            json!({"capture_gain":1000}),
            json!({"tx_a_gain":15}),
            json!({"rx_gain_db":31}),
            json!({"rx_dcs_code":"823I"}),
            json!({"tx_dcs_code":"23N"}),
            json!({"name":"x".repeat(101)}),
            json!({"callsign":"x".repeat(17)}),
            json!({"squelch_level":1000}),
            json!({"name":"another\nport"}),
            json!({"callsign":"N0\u{7}ACT"}),
            json!({"cos_pin":""}),
            json!({"ptt_pin":"x".repeat(17)}),
            json!({"cos_pin":"3\n"}),
            json!({"tx_signaling_level_dbfs":0.1}),
            json!({"tx_ctcss_hz":301.0}),
            json!({"service_monitor_deviation":3.0}),
        ] {
            assert!(
                initial
                    .update(invalid.as_object().unwrap().clone())
                    .is_err(),
                "{invalid}"
            );
        }
        let valid = initial
            .update(
                json!({"cos_pin":"3","ptt_pin":"2","tx_dcs_code":"023I"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        assert_eq!(valid.cos_pin.as_deref(), Some("3"));
        assert_eq!(valid.ptt_pin.as_deref(), Some("2"));
        assert_eq!(valid.tx_dcs_code, "023I");
    }

    #[test]
    fn independent_receiver_and_transmitter_families_and_legacy_settings_normalize() {
        let fields = |value: Value| value.as_object().unwrap().clone();
        let initial = Settings::default();
        let (mixed, _) = initial
            .update_with_tx_start(
                fields(json!({"mode":"simplex_repeater","rx_tone_family":"dcs","tx_tone_family":"ctcss"})),
                false,
            )
            .unwrap();
        assert_eq!(mixed.mode, Mode::SimplexRepeater);
        assert_eq!(mixed.receive_tone_family(), ToneFamily::Dcs);
        assert_eq!(mixed.transmit_tone_family(), ToneFamily::Ctcss);
        assert_eq!(mixed.tx_signaling_level_dbfs, CTCSS_TX_START_LEVEL_DBFS);
        assert!(mixed.rx_tone_enabled && mixed.tx_tone_enabled);
        let (receive_off, _) = mixed
            .update_with_tx_start(fields(json!({"rx_tone_family":"none"})), false)
            .unwrap();
        assert_eq!(receive_off.receive_tone_family(), ToneFamily::None);
        assert_eq!(receive_off.transmit_tone_family(), ToneFamily::Ctcss);
        assert_eq!(
            receive_off.tx_signaling_level_dbfs,
            CTCSS_TX_START_LEVEL_DBFS
        );
        let legacy = initial
            .update(fields(
                json!({"tone_family":"ctcss","rx_tone_enabled":true}),
            ))
            .unwrap();
        assert_eq!(legacy.rx_tone_family, ToneFamily::Ctcss);
        assert_eq!(legacy.tx_tone_family, ToneFamily::None);
        assert!(!legacy.tx_tone_enabled);
    }

    #[test]
    fn legacy_enable_uses_the_remembered_direction_or_selected_family() {
        let fields = |value: Value| value.as_object().unwrap().clone();
        let (tx_only, _) = Settings::default()
            .update_with_tx_start(fields(json!({"tx_tone_family":"ctcss"})), false)
            .unwrap();
        assert_eq!(tx_only.receive_tone_family(), ToneFamily::None);
        assert_eq!(tx_only.transmit_tone_family(), ToneFamily::Ctcss);
        let enable_rx = || fields(json!({"rx_tone_enabled":true}));
        let enabled = tx_only.update(enable_rx()).unwrap();
        assert_eq!(enabled.receive_tone_family(), ToneFamily::Ctcss);
        let mixed = enabled
            .update(fields(json!({"rx_tone_family":"dcs"})))
            .unwrap();
        let reaffirmed = mixed.update(enable_rx()).unwrap();
        assert_eq!(reaffirmed.receive_tone_family(), ToneFamily::Dcs);
        assert_eq!(reaffirmed.transmit_tone_family(), ToneFamily::Ctcss);
        let transmit_off = reaffirmed
            .update(fields(json!({"tx_tone_enabled":false})))
            .unwrap();
        assert_eq!(transmit_off.receive_tone_family(), ToneFamily::Dcs);
        assert_eq!(transmit_off.transmit_tone_family(), ToneFamily::None);
        let restored = transmit_off
            .update(fields(json!({"tx_tone_enabled":true})))
            .unwrap();
        assert_eq!(restored.receive_tone_family(), ToneFamily::Dcs);
        assert_eq!(restored.transmit_tone_family(), ToneFamily::Ctcss);
    }

    #[test]
    fn commissioning_rejects_ambiguous_and_malformed_interface_selection() {
        let selection =
            serde_json::from_value::<Selection>(json!({"interface_id":"usb-1"})).unwrap();
        assert!(selection.valid());
        let fallback = serde_json::from_value::<Selection>(
            json!({"manual":{"backend":"alsa","device_identifier":"hw:1,0"}}),
        )
        .unwrap();
        assert!(fallback.valid());
        let unsupported = serde_json::from_value::<Selection>(
            json!({"manual":{"backend":"alsa","device_identifier":"pipewire"}}),
        )
        .unwrap();
        assert!(!unsupported.valid());
        assert!(
            serde_json::from_value::<Selection>(json!({"interface_id":"usb-1",
            "manual":{"backend":"alsa","device_identifier":"hw:1,0"}}))
            .is_err()
        );
    }

    #[test]
    fn commissioning_validates_manual_backend_selectors_and_saved_ids() {
        let selection = |value| serde_json::from_value::<Selection>(value).unwrap();
        for id in [String::new(), "x".repeat(129), "usb-1\n".into()] {
            assert!(!selection(json!({"interface_id":id})).valid());
        }
        assert!(selection(json!({"manual":{"backend":"usb","device_identifier":"1-1.3"}})).valid());
        let alsa = |id| selection(json!({"manual":{"backend":"alsa","device_identifier":id}}));
        assert!(alsa("hw:0").valid());
        for id in ["hw:", "hw:CARD", "hw:4294967296", "hw:1,", "hw:1,0,2"] {
            assert!(!alsa(id).valid(), "{id}");
        }
        let saved = selection(json!({"existing_port":"5c9bc062-0a2f-4aec-b769-669d05dacc84"}));
        assert!(saved.valid());
        assert!(serde_json::from_value::<Selection>(json!({"existing_port":"local"})).is_err());
    }

    #[test]
    fn commissioning_command_rejects_extra_fields() {
        assert!(
            serde_json::from_value::<Command>(json!({"action":"test","signal":"reference"}))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<Command>(
                json!({"action":"test","signal":"reference","hold_seconds":99})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<Command>(json!({"action":"save","name":"unvalidated"}))
                .is_err()
        );
    }
}
