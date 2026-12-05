//! Normalize site device options once for all I/O consumers.
use super::{
    CandidateWarning, ModularCandidate, ResourceBinding, ResourceKind,
    normalize::{Fields, Rule, normalize_fields, warn},
};
use crate::config::site::SiteBackend;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub use super::radio::SerialParity;

/// Site-wide configuration for an identified physical device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EquipmentDevice {
    /// Parallel port with optional x86 raw I/O fallback.
    Parallel {
        /// Raw I/O base in decimal bytes.
        base_address: Option<u16>,
    },
    /// Shared modem-line transport settings.
    Serial {
        /// Serial speed in bits per second.
        baud: u32,
        /// Bits in each data word.
        data_bits: u8,
        /// Selected parity.
        parity: SerialParity,
        /// Stop bits in half-bit units.
        stop_half_bits: u8,
    },
    /// Kernel GPIO chip. Line-specific settings belong to the endpoints.
    Gpiod,
    /// GPIO provided by a sound interface.
    SoundChipGpio {
        /// Optional provider wiring profile.
        wiring_profile: Option<String>,
        /// Optional one-based clipping indicator output for the owning radio.
        clip_led_pin: Option<u8>,
    },
}

/// Shared settings indexed by backend and stable selector.
pub type EquipmentDevices = BTreeMap<(SiteBackend, String), EquipmentDevice>;

/// One validated device map and its normalized authoring projection.
pub struct DeviceProfile {
    /// Settings for acquisition and radio preparation.
    pub devices: EquipmentDevices,
    /// Canonical sparse declarations using the site binding.
    pub declarations: Vec<(ResourceBinding, Map<String, Value>)>,
    /// Recoverable normalization warnings without supplied values.
    pub warnings: Vec<CandidateWarning>,
}

fn selector(value: &Value) -> Option<Value> {
    let text = value.as_str()?;
    (!text.is_empty() && text.len() <= 255 && !text.chars().any(char::is_control))
        .then(|| value.clone())
}

const IDENTITY: Fields = &[
    (
        "type",
        Rule::Choice(&["parallel", "serial", "gpiod", "sound_chip_gpio"]),
    ),
    ("device", Rule::Value(selector)),
];
const SERIAL_OPTIONS: Fields = &[
    ("baud", Rule::Unsigned(1, u32::MAX as u64)),
    ("data_bits", Rule::Unsigned(5, 8)),
    (
        "parity",
        Rule::Choice(&["none", "even", "odd", "mark", "space"]),
    ),
    ("stop_half_bits", Rule::Unsigned(2, 4)),
];
const PARALLEL_OPTIONS: Fields = &[("base_address", Rule::Unsigned(1, u16::MAX as u64 - 1))];
const SOUND_CHIP_OPTIONS: Fields = &[
    ("clip_led_pin", Rule::Unsigned(1, 8)),
    (
        "wiring_profile",
        Rule::Choice(&["dudeusb", "sphusb", "nhrc", "custom"]),
    ),
];

impl ModularCandidate<'_> {
    /// Resolve equipment devices once. Duplicate device settings have no safe precedence.
    pub fn equipment_devices(&self) -> Result<DeviceProfile, ResourceBinding> {
        let mut result = DeviceProfile {
            devices: BTreeMap::new(),
            declarations: Vec::new(),
            warnings: Vec::new(),
        };
        for (binding, _) in self.registry().members() {
            if binding.kind != ResourceKind::Device {
                continue;
            }
            let fields = self.member_fields(binding.id).ok_or(*binding)?;
            let fields_by_type = match fields.get("type").and_then(Value::as_str) {
                Some("parallel") => PARALLEL_OPTIONS,
                Some("serial") => SERIAL_OPTIONS,
                Some("gpiod") => &[],
                Some("sound_chip_gpio") => SOUND_CHIP_OPTIONS,
                _ => return Err(*binding),
            };
            let is_identity = |name: &str| matches!(name, "type" | "device");
            let mut identity = normalize_fields(
                *binding,
                fields.iter().filter(|(name, _)| is_identity(name)),
                IDENTITY,
                &mut result.warnings,
            );
            let kind = identity
                .get("type")
                .and_then(Value::as_str)
                .ok_or(*binding)?;
            let device = identity
                .get("device")
                .and_then(Value::as_str)
                .ok_or(*binding)?
                .to_owned();
            let mut options = normalize_fields(
                *binding,
                fields.iter().filter(|(name, _)| !is_identity(name)),
                fields_by_type,
                &mut result.warnings,
            );
            let (backend, settings) = match kind {
                "parallel" => (
                    SiteBackend::Parallel,
                    EquipmentDevice::Parallel {
                        base_address: options
                            .get("base_address")
                            .and_then(Value::as_u64)
                            .map(|n| n as u16),
                    },
                ),
                "serial" => {
                    let data_bits = options
                        .get("data_bits")
                        .and_then(Value::as_u64)
                        .unwrap_or(8) as u8;
                    let mut stop_half_bits = options
                        .get("stop_half_bits")
                        .and_then(Value::as_u64)
                        .unwrap_or(2) as u8;
                    if !matches!((data_bits, stop_half_bits), (_, 2) | (5, 3) | (6..=8, 4)) {
                        warn(&mut result.warnings, *binding, "stop_half_bits");
                        options.remove("stop_half_bits");
                        stop_half_bits = 2;
                    }
                    let parity = match options.get("parity").and_then(Value::as_str) {
                        Some("even") => SerialParity::Even,
                        Some("odd") => SerialParity::Odd,
                        Some("mark") => SerialParity::Mark,
                        Some("space") => SerialParity::Space,
                        _ => SerialParity::None,
                    };
                    (
                        SiteBackend::Serial,
                        EquipmentDevice::Serial {
                            baud: options.get("baud").and_then(Value::as_u64).unwrap_or(9600)
                                as u32,
                            data_bits,
                            parity,
                            stop_half_bits,
                        },
                    )
                }
                "gpiod" => (SiteBackend::Gpiod, EquipmentDevice::Gpiod),
                "sound_chip_gpio" => (
                    SiteBackend::Cm119,
                    EquipmentDevice::SoundChipGpio {
                        wiring_profile: options
                            .get("wiring_profile")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        clip_led_pin: options
                            .get("clip_led_pin")
                            .and_then(Value::as_u64)
                            .map(|n| n as u8),
                    },
                ),
                _ => return Err(*binding),
            };
            if result.devices.insert((backend, device), settings).is_some() {
                return Err(*binding);
            }
            identity.append(&mut options);
            result.declarations.push((*binding, identity));
        }
        Ok(result)
    }
}

/// Normalize a digital pin and reject direction or connector mismatches.
pub(super) fn canonical_pin(kind: &str, resource: ResourceKind, pin: &str) -> Option<String> {
    let input = resource == ResourceKind::Input;
    if kind == "serial" {
        let name = pin.to_ascii_uppercase();
        let pins: &[&str] = if input {
            &["CTS", "DSR", "DCD", "RI"]
        } else {
            &["RTS", "DTR"]
        };
        return pins.contains(&name.as_str()).then_some(name);
    }
    let number = pin.parse::<u32>().ok()?;
    let allowed = match kind {
        "gpiod" => true,
        "sound_chip_gpio" => (1..=8).contains(&number),
        "parallel" if input => matches!(number, 10 | 12 | 13 | 15),
        "parallel" => (2..=9).contains(&number),
        _ => false,
    };
    allowed.then(|| number.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_selectors_validate_direction_and_normalize_aliases() {
        for (kind, resource, selector, expected) in [
            ("gpiod", ResourceKind::Input, "002", Some("2")),
            ("parallel", ResourceKind::Input, "10", Some("10")),
            ("parallel", ResourceKind::Output, "10", None),
            ("sound_chip_gpio", ResourceKind::Output, "9", None),
            ("serial", ResourceKind::Input, "cts", Some("CTS")),
            ("serial", ResourceKind::Input, "RTS", None),
            ("serial", ResourceKind::Output, "rts", Some("RTS")),
        ] {
            assert_eq!(canonical_pin(kind, resource, selector).as_deref(), expected);
        }
    }
}
