//! Resolve source-dependent controls together after inherited fields are available.
use super::{CandidateWarning, Inputs, SignalSource, WiringProfile, warn};
use serde_json::Value;

/// Resolved signal observation or actuator and its polarity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalBinding {
    /// Selected signal owner.
    pub source: SignalSource,
    /// Physical connector pin numbers including DTE DB-9 pins for serial. Empty selects a dedicated provider signal.
    pub pins: Vec<u8>,
    /// Selected Linux evdev EV_KEY code for a held-key observation.
    pub scancode: Option<u32>,
    /// Applied independently to each raw observation or driven output.
    pub inverted: bool,
}
const SERIAL_PINS: [(u8, &str); 6] = [
    (1, "DCD"),
    (4, "DTR"),
    (6, "DSR"),
    (7, "RTS"),
    (8, "CTS"),
    (9, "RI"),
];

impl SignalBinding {
    /// Authored order of the selected serial modem line names.
    pub fn serial_pins(&self) -> impl Iterator<Item = &'static str> + '_ {
        let pins = if self.source == SignalSource::Serial {
            self.pins.as_slice()
        } else {
            &[]
        };
        pins.iter().filter_map(|pin| {
            SERIAL_PINS
                .iter()
                .find(|(number, _)| number == pin)
                .map(|(_, name)| *name)
        })
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Use {
    Squelch,
    Ptt,
    Decode,
    Encoder,
}
impl Use {
    fn output(self) -> bool {
        matches!(self, Self::Ptt | Self::Encoder)
    }
    pub(super) fn serial_pins(self, raw: &Value) -> Option<Vec<u8>> {
        let pins = raw
            .as_array()?
            .iter()
            .map(|v| {
                let name = v.as_str()?;
                SERIAL_PINS
                    .iter()
                    .find(|(number, line)| {
                        *line == name
                            && if self.output() {
                                matches!(number, 4 | 7)
                            } else {
                                matches!(number, 1 | 6 | 8 | 9)
                            }
                    })
                    .map(|(number, _)| *number)
            })
            .collect::<Option<Vec<_>>>()?;
        (!pins.is_empty()).then_some(pins)
    }
    fn pins(self, source: SignalSource, raw: &Value, wiring: WiringProfile) -> Option<Vec<u8>> {
        match source {
            SignalSource::Serial => self.serial_pins(raw),
            SignalSource::Parallel => {
                let pins = raw
                    .as_array()?
                    .iter()
                    .map(|v| u8::try_from(v.as_u64()?).ok())
                    .collect::<Option<Vec<_>>>()?;
                let valid = pins.iter().all(|n| {
                    if self.output() {
                        (2..=9).contains(n)
                    } else {
                        [10, 12, 13, 15].contains(n)
                    }
                }) && (self != Self::Encoder || pins.len() == 1);
                valid.then_some(pins)
            }
            SignalSource::SoundChipGpio => {
                let pins = raw
                    .as_array()?
                    .iter()
                    .map(|v| {
                        v.as_u64()
                            .and_then(|n| u8::try_from(n).ok())
                            .or_else(|| v.as_str()?.parse().ok())
                    })
                    .collect::<Option<Vec<_>>>()?;
                // These are the GPIO bits of the selected CM119 wiring profile.
                // The standard COR and tone indications are HID buttons, without GPIO numbers.
                let sph = wiring == WiringProfile::SphUsb;
                let valid = match (self, pins.as_slice()) {
                    (Self::Ptt, [n]) => *n == if sph { 4 } else { 3 },
                    (Self::Squelch, [3]) => sph,
                    (Self::Decode, [2]) => sph || wiring == WiringProfile::Custom,
                    (Self::Encoder, [n @ 1..=8]) => wiring.ordinary_mask() & (1 << (*n - 1)) != 0,
                    _ => false,
                };
                valid.then_some(pins)
            }
            // A sparse override can still carry pins for an inherited non-pin source.
            _ => Some(Vec::new()),
        }
    }
}
pub(super) fn resolve(
    v: &Inputs<'_>,
    path: &[&str],
    usage: Use,
    default: Option<SignalSource>,
    interface: &super::super::Interface,
    w: &mut Vec<CandidateWarning>,
    site: &mut super::super::SitePrerequisites,
) -> Option<SignalBinding> {
    let mut selected = default.map(|source| SignalBinding {
        source,
        // Only Push-to-Talk can start with a parallel default.
        pins: if source == SignalSource::Parallel {
            parallel_ptt(interface)
        } else {
            Vec::new()
        },
        scancode: None,
        inverted: false,
    });
    if interface.audio.backend == super::AudioBackend::NetworkHub {
        return selected;
    }
    for (object, owner) in v.values(path).collect::<Vec<_>>().into_iter().rev() {
        let src = object
            .get("source")
            .and_then(Value::as_str)
            .map(SignalSource::read);
        let old = selected.as_ref();
        let Some(source) = src.or_else(|| old.map(|b| b.source)) else {
            continue;
        };
        if source == SignalSource::Serial
            && interface.serial.device.is_none()
            && !site.defer(owner, "device")
        {
            warn(w, owner, "source");
            continue;
        }
        let same = old.filter(|b| b.source == source);
        let scancode = if source == SignalSource::KeyDown {
            if interface.keyboard_device.is_none() && !site.defer(owner, "device") {
                warn(w, owner, "source");
                continue;
            }
            // Normalization already rejected codes outside the supported range.
            let code = object
                .get("scancode")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .or_else(|| same.and_then(|b| b.scancode));
            if code.is_none() && !site.defer(owner, "scancode") {
                warn(w, owner, "scancode");
                continue;
            }
            code
        } else {
            None
        };
        let mut pins = if let Some(pin) = object.get("pin") {
            if let Some(pins) = usage.pins(source, pin, interface.gpio.wiring_profile) {
                pins
            } else {
                warn(w, owner, "pin");
                let Some(previous) = same else { continue };
                previous.pins.clone()
            }
        } else {
            same.map_or_else(Vec::new, |b| b.pins.clone())
        };
        if source == SignalSource::Parallel && pins.is_empty() {
            use super::super::ParallelInput;
            pins = match usage {
                Use::Ptt => parallel_ptt(interface),
                Use::Squelch | Use::Decode => [10, 12, 13, 15]
                    .into_iter()
                    .zip(interface.parallel.inputs)
                    .filter_map(|(n, m)| {
                        (m == if usage == Use::Squelch {
                            ParallelInput::Carrier
                        } else {
                            ParallelInput::Ctcss
                        })
                        .then_some(n)
                    })
                    .collect(),
                Use::Encoder => Vec::new(),
            };
        }
        if (usage == Use::Encoder
            || matches!(source, SignalSource::Parallel | SignalSource::Serial))
            && pins.is_empty()
            && !site.defer(owner, "pin")
        {
            warn(w, owner, "pin");
            continue;
        }
        let inverted = object
            .get("inverted")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| old.is_some_and(|b| b.inverted));
        // The current radio ABI can invert external inputs but has no inverted DSP input.
        let inverted = if source == SignalSource::Dsp && inverted {
            warn(w, owner, "inverted");
            false
        } else {
            inverted
        };
        selected = Some(SignalBinding {
            source,
            pins,
            scancode,
            inverted,
        });
    }
    selected
}

fn parallel_ptt(interface: &super::super::Interface) -> Vec<u8> {
    interface
        .parallel
        .outputs
        .iter()
        .enumerate()
        .filter_map(|(i, mode)| {
            (*mode == super::super::ParallelOutput::PushToTalk).then_some(i as u8 + 2)
        })
        .collect()
}
