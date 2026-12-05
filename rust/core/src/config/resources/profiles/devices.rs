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

fn selector(value: &Value) -> Option<&str> {
    let text = value.as_str()?;
    (!text.is_empty() && text.len() <= 255 && !text.chars().any(char::is_control)).then_some(text)
}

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
            let kind = fields.get("type").and_then(Value::as_str).ok_or(*binding)?;
            let device = fields.get("device").and_then(selector).ok_or(*binding)?;
            let mut normalize_options = |schema| {
                normalize_fields(
                    *binding,
                    fields
                        .iter()
                        .filter(|(name, _)| !matches!(name.as_str(), "type" | "device")),
                    schema,
                    &mut result.warnings,
                )
            };
            let (backend, settings, mut authoring) = match kind {
                "parallel" => {
                    let options = normalize_options(PARALLEL_OPTIONS);
                    let settings = EquipmentDevice::Parallel {
                        base_address: options
                            .get("base_address")
                            .and_then(Value::as_u64)
                            .map(|n| n as u16),
                    };
                    (SiteBackend::Parallel, settings, options)
                }
                "serial" => {
                    let mut options = normalize_options(SERIAL_OPTIONS);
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
                        options,
                    )
                }
                "gpiod" => (
                    SiteBackend::Gpiod,
                    EquipmentDevice::Gpiod,
                    normalize_options(&[]),
                ),
                "sound_chip_gpio" => {
                    let options = normalize_options(SOUND_CHIP_OPTIONS);
                    let settings = EquipmentDevice::SoundChipGpio {
                        wiring_profile: options
                            .get("wiring_profile")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        clip_led_pin: options
                            .get("clip_led_pin")
                            .and_then(Value::as_u64)
                            .map(|n| n as u8),
                    };
                    (SiteBackend::Cm119, settings, options)
                }
                _ => return Err(*binding),
            };
            if result
                .devices
                .insert((backend, device.to_owned()), settings)
                .is_some()
            {
                return Err(*binding);
            }
            authoring.insert("type".to_owned(), Value::from(kind));
            authoring.insert("device".to_owned(), Value::from(device));
            result.declarations.push((*binding, authoring));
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
        "radio_interface_gpio" | "sound_chip_gpio" => (1..=8).contains(&number),
        "parallel" if input => matches!(number, 10 | 12 | 13 | 15),
        "parallel" => (2..=9).contains(&number),
        _ => false,
    };
    allowed.then(|| number.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::resources::{
        PortKey,
        candidate::{CapturedResource, ResourceId, ResourceRegistry, ResourceScope},
    };
    use serde_json::json;

    fn id(sequence: usize) -> ResourceId {
        format!("929e52be-6854-4c46-85f2-{sequence:012}")
            .parse()
            .unwrap()
    }

    fn resolve(bodies: &[Option<Value>]) -> Result<DeviceProfile, ResourceBinding> {
        let scope = ResourceScope::Site(id(1));
        let metadata = ResourceBinding {
            id: id(1),
            scope,
            kind: ResourceKind::Metadata,
        };
        let mut members: Vec<_> = bodies
            .iter()
            .enumerate()
            .map(|(index, _)| {
                (
                    ResourceBinding {
                        id: id(index + 2),
                        scope,
                        kind: ResourceKind::Device,
                    },
                    PortKey::new(format!("device-{index}")),
                )
            })
            .collect();
        members.push((
            ResourceBinding {
                id: id(1000),
                scope,
                kind: ResourceKind::Input,
            },
            PortKey::new("unrelated-input"),
        ));
        let registry = ResourceRegistry::with_members(id(1), &[], &[], &members).unwrap();
        let site = serde_json::to_vec(&json!({
            "id": metadata.id.to_string(), "kind": metadata.kind.as_str(),
            "configuration": {"name": "Test site", "inherit_from": null}
        }))
        .unwrap();
        let docs: Vec<_> = members
            .iter()
            .zip(bodies)
            .filter_map(|((binding, key), body)| {
                body.as_ref().map(|body| {
                    let doc = json!({
                        "id": binding.id.to_string(), "kind": binding.kind.as_str(),
                        "key": key.as_str(), "configuration": body
                    });
                    (*binding, serde_json::to_vec(&doc).unwrap())
                })
            })
            .collect();
        let captures: Vec<_> = [CapturedResource {
            binding: metadata,
            json: &site,
        }]
        .into_iter()
        .chain(docs.iter().map(|(binding, json)| CapturedResource {
            binding: *binding,
            json,
        }))
        .collect();
        ModularCandidate::assemble(&registry, &captures)
            .unwrap()
            .equipment_devices()
    }

    #[test]
    fn pin_selectors_validate_direction_and_normalize_aliases() {
        for (kind, resource, selector, expected) in [
            ("gpiod", ResourceKind::Input, "002", Some("2")),
            ("parallel", ResourceKind::Input, "10", Some("10")),
            ("parallel", ResourceKind::Output, "10", None),
            ("parallel", ResourceKind::Output, "03", Some("3")),
            ("sound_chip_gpio", ResourceKind::Output, "9", None),
            ("gpiod", ResourceKind::Output, "invalid", None),
            ("unknown", ResourceKind::Input, "1", None),
            ("serial", ResourceKind::Input, "cts", Some("CTS")),
            ("serial", ResourceKind::Input, "RTS", None),
            ("serial", ResourceKind::Output, "rts", Some("RTS")),
        ] {
            assert_eq!(canonical_pin(kind, resource, selector).as_deref(), expected);
        }
    }

    #[test]
    fn device_settings_share_typed_defaults_and_sparse_authoring() {
        let mut bodies = vec![
            Some(json!({"type":"parallel", "device":"shared", "base_address":888})),
            Some(json!({"type":"gpiod", "device":"shared", "base_address":888})),
            Some(
                json!({"type":"sound_chip_gpio", "device":"audio", "wiring_profile":"nhrc", "clip_led_pin":8}),
            ),
            Some(json!({"type":"serial", "device":"default"})),
        ];
        let parity = [
            ("even", SerialParity::Even, 5, 3),
            ("odd", SerialParity::Odd, 7, 4),
            ("mark", SerialParity::Mark, 5, 4),
            ("space", SerialParity::Space, 8, 2),
        ];
        for (name, _, data_bits, stop_half_bits) in parity {
            bodies.push(Some(json!({
                "type":"serial", "device":name, "baud":19200,
                "data_bits":data_bits, "parity":name, "stop_half_bits":stop_half_bits
            })));
        }
        let result = resolve(&bodies).unwrap();
        assert_eq!(result.devices.len(), bodies.len());
        let setting = |kind, name: &str| &result.devices[&(kind, name.to_owned())];
        assert_eq!(
            setting(SiteBackend::Parallel, "shared"),
            &EquipmentDevice::Parallel {
                base_address: Some(888)
            }
        );
        assert_eq!(
            setting(SiteBackend::Gpiod, "shared"),
            &EquipmentDevice::Gpiod
        );
        assert_eq!(
            setting(SiteBackend::Cm119, "audio"),
            &EquipmentDevice::SoundChipGpio {
                wiring_profile: Some("nhrc".to_owned()),
                clip_led_pin: Some(8),
            }
        );
        assert_eq!(
            setting(SiteBackend::Serial, "default"),
            &EquipmentDevice::Serial {
                baud: 9600,
                data_bits: 8,
                parity: SerialParity::None,
                stop_half_bits: 2,
            }
        );
        for (name, parity, data_bits, stop_half_bits) in parity {
            let effective_stop = if name == "mark" { 2 } else { stop_half_bits };
            assert_eq!(
                setting(SiteBackend::Serial, name),
                &EquipmentDevice::Serial {
                    baud: 19200,
                    data_bits,
                    parity,
                    stop_half_bits: effective_stop,
                }
            );
        }
        assert_eq!(
            result
                .warnings
                .iter()
                .map(|warning| warning.resource.id)
                .collect::<Vec<_>>(),
            [id(3), id(8)]
        );
        assert!(!result.declarations[1].1.contains_key("base_address"));
        assert!(!result.declarations[6].1.contains_key("stop_half_bits"));
        assert!(!result.declarations[3].1.contains_key("baud"));
    }

    #[test]
    fn invalid_device_identity_names_the_conflicting_binding() {
        let valid = Some(json!({"type":"serial", "device":"port"}));
        for invalid in [
            None,
            Some(json!({"type":"serial"})),
            Some(json!({"type":"serial","device":42})),
            Some(json!({"type":"serial","device":""})),
            Some(json!({"type":"serial","device":"\n"})),
            Some(json!({"type":"serial","device":"a".repeat(256)})),
            Some(json!({"type":"hwmon","device":"port"})),
            valid.clone(),
        ] {
            let Err(binding) = resolve(&[valid.clone(), invalid]) else {
                panic!("invalid or duplicate device settings were accepted");
            };
            assert_eq!(binding.id, id(3));
        }
    }
}
