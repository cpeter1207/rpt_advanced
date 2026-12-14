//! Project physical connector selections onto the provider's one-owner pin map.
use super::{
    Interface, Parallel, ParallelInput, ParallelOutput, RadioProfileError, RadioSignals,
    RemoteParallelModel, RemotePolicy, ResourceBinding, SignalSource,
};

const RTX_PTT_PIN: u8 = 5;

pub(super) fn rig_pin(model: RemoteParallelModel, pin: u8) -> Option<ParallelOutput> {
    match (model, pin) {
        (RemoteParallelModel::Rbi1, 2 | 3) => Some(ParallelOutput::Low),
        (RemoteParallelModel::Rtx, RTX_PTT_PIN) => Some(ParallelOutput::PushToTalk),
        (RemoteParallelModel::Rtx, 2..=6) => Some(ParallelOutput::Low),
        (RemoteParallelModel::Channel16, 6..=9) => Some(ParallelOutput::High),
        _ => None,
    }
}

/// Both rig control and connector pins share one physical transport.
pub(super) fn select_parallel_device(
    parallel: &mut Parallel,
    model: RemoteParallelModel,
    device: &str,
    has_distinct_interface_device: bool,
    owner: ResourceBinding,
) -> Result<(), RadioProfileError> {
    let other_assigned_outputs = (2..=9).zip(parallel.outputs).any(|(pin, assignment)| {
        assignment != ParallelOutput::Unassigned && rig_pin(model, pin) != Some(assignment)
    });
    if has_distinct_interface_device
        && (other_assigned_outputs || parallel.inputs != [ParallelInput::Unassigned; 4])
    {
        return Err(RadioProfileError {
            resource: owner,
            conflicting: None,
            field: "parallel_device",
        });
    }
    parallel.device = device.to_owned();
    // A selected ppdev node must not fall back to a different x86 parallel port.
    parallel.base_address = u32::from(u16::MAX);
    Ok(())
}

/// Claim each protocol data line at its idle level before admitting signal bindings.
pub(super) fn prepare_parallel_rig(
    parallel: &mut Parallel,
    model: RemoteParallelModel,
    owner: ResourceBinding,
) -> Result<(), RadioProfileError> {
    for (pin, assignment) in (2..=9).zip(&mut parallel.outputs) {
        if let Some(expected) = rig_pin(model, pin) {
            if !matches!(*assignment, ParallelOutput::Unassigned) && *assignment != expected {
                return Err(RadioProfileError {
                    resource: owner,
                    conflicting: None,
                    field: "pin",
                });
            }
            *assignment = expected;
        }
    }
    Ok(())
}

pub(super) fn apply(
    interface: &mut Interface,
    s: &RadioSignals,
    remote: Option<RemoteParallelModel>,
    distinct_parallel_device: bool,
    owner: ResourceBinding,
) -> Result<(), RadioProfileError> {
    let conflict = || RadioProfileError {
        resource: owner,
        conflicting: None,
        field: "pin",
    };
    let rx = &s.rx;
    let selections = [
        (
            rx.squelch.enabled,
            &rx.squelch.binding,
            ParallelInput::Carrier,
        ),
        (rx.ctcss.enabled, &rx.ctcss.binding, ParallelInput::Ctcss),
    ];
    if distinct_parallel_device
        && (selections
            .iter()
            .any(|(enabled, binding, _)| *enabled && binding.source == SignalSource::Parallel)
            || (remote != Some(RemoteParallelModel::Rtx)
                && s.tx.ptt.source == SignalSource::Parallel))
    {
        return Err(RadioProfileError {
            field: "parallel_device",
            ..conflict()
        });
    }
    // A selected role owns exactly its resolved pins. Resolve both roles before reassigning
    // so a connector can move from carrier to tone (or vice versa) in one candidate.
    for (enabled, b, role) in selections {
        if enabled && b.source == SignalSource::Parallel {
            for (pin, slot) in [10, 12, 13, 15]
                .into_iter()
                .zip(&mut interface.parallel.inputs)
            {
                if *slot == role && !b.pins.contains(&pin) {
                    *slot = ParallelInput::Unassigned;
                }
            }
        }
    }
    for (enabled, b, assignment) in selections {
        if enabled && b.source == SignalSource::Parallel {
            for n in &b.pins {
                let index = [10, 12, 13, 15]
                    .iter()
                    .position(|pin| pin == n)
                    .ok_or_else(conflict)?;
                let slot = &mut interface.parallel.inputs[index];
                if !matches!(slot, ParallelInput::Unassigned | ParallelInput::Input)
                    && *slot != assignment
                {
                    return Err(conflict());
                }
                *slot = assignment;
            }
        }
    }
    if remote == Some(RemoteParallelModel::Rtx)
        && (s.tx.ptt.source != SignalSource::Parallel
            || s.tx.ptt.pins != [RTX_PTT_PIN]
            || s.tx.ptt.inverted)
    {
        return Err(conflict());
    }
    if s.tx.ptt.source == SignalSource::Parallel {
        for (pin, slot) in (2..=9).zip(&mut interface.parallel.outputs) {
            if *slot == ParallelOutput::PushToTalk && !s.tx.ptt.pins.contains(&pin) {
                *slot = ParallelOutput::Unassigned;
            }
        }
        for &pin in &s.tx.ptt.pins {
            let slot = &mut interface.parallel.outputs[usize::from(pin - 2)];
            if !matches!(
                slot,
                ParallelOutput::Unassigned | ParallelOutput::PushToTalk
            ) {
                return Err(conflict());
            }
            *slot = ParallelOutput::PushToTalk;
        }
    }
    // The provider has one output interlock per active remote encoder.
    for binding in s.tx.external_outputs() {
        if binding.source == SignalSource::Serial {
            if binding.pins.is_empty()
                || s.tx.ptt.source == SignalSource::Serial
                    && binding.pins.iter().any(|pin| s.tx.ptt.pins.contains(pin))
            {
                return Err(conflict());
            }
            continue;
        }
        let &[pin] = binding.pins.as_slice() else {
            return Err(conflict());
        };
        match binding.source {
            SignalSource::Parallel => {
                if distinct_parallel_device {
                    return Err(RadioProfileError {
                        field: "parallel_device",
                        ..conflict()
                    });
                }
                if remote.is_some_and(|model| rig_pin(model, pin).is_some()) {
                    return Err(conflict());
                }
                let slot = &mut interface.parallel.outputs[usize::from(pin - 2)];
                let idle = if binding.inverted {
                    ParallelOutput::High
                } else {
                    ParallelOutput::Low
                };
                if *slot != ParallelOutput::Unassigned && *slot != idle {
                    return Err(conflict());
                }
                *slot = idle;
            }
            SignalSource::SoundChipGpio => {
                if interface.gpio.clip_led_pin == Some(pin) {
                    return Err(conflict());
                }
                let slot = &mut interface.gpio.pins[usize::from(pin - 1)];
                let idle = if binding.inverted {
                    super::GpioMode::High
                } else {
                    super::GpioMode::Low
                };
                if *slot != super::GpioMode::Input && *slot != idle {
                    return Err(conflict());
                }
                *slot = idle;
            }
            _ => return Err(conflict()),
        }
    }
    Ok(())
}

/// Active owners open the whole parallel endpoint or rig even when their individual pin sets differ.
pub(super) fn reserve(
    claims: &mut std::collections::BTreeMap<(&'static str, String), ResourceBinding>,
    interface: &Interface,
    signals: &RadioSignals,
    remote: &RemotePolicy,
    owner: ResourceBinding,
) -> Result<(), RadioProfileError> {
    if interface.audio.backend == super::AudioBackend::NetworkHub {
        return Ok(());
    }
    let mut claim = |field, selector: &str| {
        if !selector.is_empty() {
            let device_class = if field == "hamlib_device" {
                "serial_device"
            } else {
                field
            };
            if let Some(previous) = claims.insert((device_class, selector.to_owned()), owner) {
                return Err(RadioProfileError {
                    resource: owner,
                    conflicting: Some(previous),
                    field,
                });
            }
        }
        Ok(())
    };
    if interface.audio.selection == super::DeviceSelection::Exact {
        claim("device_identifier", &interface.audio.device_identifier)?;
        claim("usb_serial", &interface.audio.usb_serial)?;
    }
    let port = &interface.parallel;
    let parallel_rf = remote.active_parallel_model().is_some();
    let active_output = port.outputs.iter().any(|output| match output {
        ParallelOutput::Unassigned => false,
        ParallelOutput::PushToTalk => signals.tx.ptt.source == SignalSource::Parallel,
        ParallelOutput::High | ParallelOutput::Low => true,
    });
    if parallel_rf
        || active_output
        || port
            .inputs
            .iter()
            .any(|pin| *pin != ParallelInput::Unassigned)
    {
        claim("parallel_device", &port.device)?;
        // AUTO tries ppdev first and then the configured x86 I/O base. An empty pathname is raw-only.
        if cfg!(all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64")
        )) && (1..u32::from(u16::MAX)).contains(&port.base_address)
        {
            claim("parallel_base_address", &port.base_address.to_string())?;
        }
    }
    let encoder_serial = signals
        .tx
        .external_outputs()
        .any(|binding| binding.source == SignalSource::Serial);
    let serial = encoder_serial
        || signals.tx.ptt.source == SignalSource::Serial
        || signals.rx.squelch.enabled && signals.rx.squelch.binding.source == SignalSource::Serial
        || signals.rx.ctcss.enabled && signals.rx.ctcss.binding.source == SignalSource::Serial;
    // Rig, DCD and PTT pathnames can designate the same port within a single
    // CAT owner. A separately selected modem or another active radio cannot.
    if remote.enabled && remote.backend == Some(super::RemoteBackend::Hamlib)
        || signals.tx.ptt.source == SignalSource::Hamlib
    {
        let paths: std::collections::BTreeSet<_> = remote
            .hamlib_options
            .iter()
            .filter(|(name, _)| {
                matches!(
                    name.as_str(),
                    "rig_pathname" | "ptt_pathname" | "dcd_pathname"
                )
            })
            .map(|(_, value)| value.as_str())
            .collect();
        for path in paths {
            claim("hamlib_device", path)?;
        }
    }
    if serial && let Some(path) = &interface.serial.device {
        claim("serial_device", path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::resources::candidate::{ResourceKind, ResourceScope},
        station_fixture::{PORT, configuration},
    };

    #[test]
    fn standalone_hamlib_ptt_cannot_share_serial_endpoint() {
        use crate::{capture::Fixture, station_fixture::SECOND};
        use serde_json::json;

        let path = "/dev/serial/by-id/shared";
        let fixture = Fixture::new(
            &[(PORT, "first"), (SECOND, "second")],
            &[
                (
                    PORT,
                    ResourceKind::Interface,
                    "",
                    json!({"serial":{"device":path}}),
                ),
                (
                    PORT,
                    ResourceKind::TxSignaling,
                    "",
                    json!({"ptt":{"source":"serial","pin":["RTS"]}}),
                ),
                (
                    SECOND,
                    ResourceKind::Control,
                    "",
                    json!({
                        "enabled":false,
                        "backend":"hamlib",
                        "hamlib":{"model":"RIG_MODEL_DUMMY","options":{"ptt_pathname":path}}
                    }),
                ),
                (
                    SECOND,
                    ResourceKind::TxSignaling,
                    "",
                    json!({"ptt":{"source":"hamlib"}}),
                ),
            ],
        );
        let error = fixture.candidate().resolve_radio_profiles().unwrap_err();
        assert_eq!(error.resource.id, SECOND.parse().unwrap());
        assert_eq!(error.conflicting.unwrap().id, PORT.parse().unwrap());
        assert_eq!(error.field, "hamlib_device");
    }

    #[test]
    fn incomplete_typed_signal_bindings_cannot_claim_a_connector_or_drive_an_encoder() {
        let config = configuration(&[(PORT, "radio")], &[]);
        let id = PORT.parse().unwrap();
        let mut radio = config.radio.port(id).unwrap().settings.clone();
        let owner = ResourceBinding {
            id,
            scope: ResourceScope::Port(id),
            kind: ResourceKind::Metadata,
        };
        radio.signals.tx.ptt.source = SignalSource::Serial;
        let mut routes = std::collections::BTreeMap::new();
        reserve(
            &mut routes,
            &radio.interface,
            &radio.signals,
            &radio.remote,
            owner,
        )
        .unwrap();
        assert!(!routes.keys().any(|(class, _)| *class == "serial_device"));
        radio.interface.serial.device = Some("/dev/serial/by-id/radio".to_owned());
        routes.clear();
        reserve(
            &mut routes,
            &radio.interface,
            &radio.signals,
            &radio.remote,
            owner,
        )
        .unwrap();
        assert_eq!(
            routes.get(&("serial_device", "/dev/serial/by-id/radio".to_owned())),
            Some(&owner)
        );

        radio.signals.tx.ctcss.enabled = true;
        radio.signals.tx.ctcss.source = SignalSource::External;
        radio.signals.tx.ctcss.output = Some(super::super::SignalBinding {
            source: SignalSource::Dsp,
            pins: vec![1],
            scancode: None,
            inverted: false,
        });
        let interface = radio.interface.clone();
        let rejected = apply(&mut radio.interface, &radio.signals, None, false, owner).unwrap_err();
        assert_eq!(rejected.field, "pin");
        assert_eq!(radio.interface, interface);
    }
}
