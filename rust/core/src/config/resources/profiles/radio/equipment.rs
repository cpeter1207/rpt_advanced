//! Reuse an active radio's physical bank for site equipment on that device.
use super::{
    AudioBackend, GpioMode, ParallelInput, ParallelOutput, ResolvedRadioProfiles, SignalBinding,
    SignalSource, claims,
};
use crate::config::{
    ResolvedSiteSettings, SiteBackend, SiteEndpoint,
    resources::{
        candidate::{ResourceBinding, ResourceId, ResourceKind, ResourceScope},
        profiles::{
            devices::{EquipmentDevice, EquipmentDevices},
            equipment::BoundInterface,
        },
    },
};
use std::collections::{BTreeMap, BTreeSet};

/// A direct equipment endpoint conflicts with an already-owned RF or equipment role.
#[derive(Debug)]
pub struct EquipmentPinConflict;

impl ResolvedRadioProfiles {
    /// Convert shared equipment on active radio hardware into a borrowed native-bank lease.
    ///
    /// Device matching can account for host character-device aliases without opening devices.
    pub fn borrow_equipment_pins(
        &mut self,
        scopes: &mut BTreeMap<ResourceScope, ResolvedSiteSettings>,
        devices: &EquipmentDevices,
        same_device: impl Fn(&str, &str) -> bool,
    ) -> Result<(), EquipmentPinConflict> {
        let mut owners = BTreeMap::new();
        for (id, profile) in self.ports.iter().filter(|(_, p)| p.metadata.enabled) {
            let mut claims = BTreeMap::new();
            let binding = ResourceBinding {
                id: *id,
                scope: ResourceScope::Port(*id),
                kind: ResourceKind::Metadata,
            };
            claims::reserve(
                &mut claims,
                &profile.interface,
                &profile.signals,
                &profile.remote,
                binding,
            )
            .map_err(|_| EquipmentPinConflict)?;
            owners.extend(claims.into_keys().map(|claim| (claim, *id)));
        }
        let mut written = BTreeSet::new();
        for scope in scopes.values_mut() {
            for input in scope.inputs.iter_mut().filter(|pin| pin.enabled) {
                if let Some(endpoint) = &input.endpoint
                    && let Some(interface) =
                        self.borrow_pin(endpoint, None, devices, &owners, &same_device)?
                {
                    input.endpoint = None;
                    input.interface = Some(interface);
                }
            }
            for output in scope.outputs.iter_mut().filter(|pin| pin.enabled) {
                if let Some(endpoint) = &output.endpoint
                    && let Some(interface) = self.borrow_pin(
                        endpoint,
                        Some(output.startup_on == output.active_high),
                        devices,
                        &owners,
                        &same_device,
                    )?
                {
                    if !written.insert((interface.port, interface.property.clone())) {
                        return Err(EquipmentPinConflict);
                    }
                    output.endpoint = None;
                    output.interface = Some(interface);
                } else if let Some(interface) = &output.interface
                    && !written.insert((interface.port, interface.property.clone()))
                {
                    return Err(EquipmentPinConflict);
                }
            }
        }
        Ok(())
    }

    fn borrow_pin(
        &mut self,
        endpoint: &SiteEndpoint,
        level: Option<bool>,
        devices: &EquipmentDevices,
        owners: &BTreeMap<(&'static str, String), ResourceId>,
        same_device: &impl Fn(&str, &str) -> bool,
    ) -> Result<Option<BoundInterface>, EquipmentPinConflict> {
        let selected = owners.iter().find_map(|((kind, path), id)| {
            let borrowed = match endpoint.backend {
                SiteBackend::Parallel if *kind == "parallel_device" => {
                    same_device(path, &endpoint.device)
                }
                SiteBackend::Parallel
                    if *kind == "parallel_base_address" && endpoint.device == "/dev/port" =>
                {
                    matches!(devices.get(&(SiteBackend::Parallel, endpoint.device.clone())),
                        Some(EquipmentDevice::Parallel { base_address: Some(base) })
                            if path.parse::<u16>() == Ok(*base))
                }
                SiteBackend::Cm119 if matches!(*kind, "device_identifier" | "usb_serial") => {
                    path == &endpoint.device
                }
                SiteBackend::Serial if *kind == "serial_device" => {
                    same_device(path, &endpoint.device)
                }
                _ => false,
            };
            borrowed.then_some(id)
        });
        let Some(selected) = selected else {
            return Ok(None);
        };
        let profile = self.ports.get_mut(selected).expect("registered radio");
        let index = endpoint
            .channel
            .parse::<u8>()
            .map_err(|_| EquipmentPinConflict)?;
        let section = match endpoint.backend {
            SiteBackend::Cm119 => {
                let gpio = &mut profile.settings.interface.gpio;
                let rx = &profile.settings.signals.rx;
                let tx = &profile.settings.signals.tx;
                let uses = |b: &SignalBinding| {
                    b.source == SignalSource::SoundChipGpio && b.pins.contains(&index)
                };
                if profile.settings.interface.audio.backend != AudioBackend::SoundChip {
                    return Ok(None);
                }
                if !gpio.wiring_profile.ordinary_pin(index)
                    || gpio.clip_led_pin == Some(index)
                    || rx.squelch.enabled && uses(&rx.squelch.binding)
                    || rx.ctcss.enabled && uses(&rx.ctcss.binding)
                    || uses(&tx.ptt)
                    || tx.ctcss.enabled
                        && tx.ctcss.source == SignalSource::External
                        && tx.ctcss.output.as_ref().is_some_and(uses)
                    || tx.dcs.enabled
                        && tx.dcs.source == SignalSource::External
                        && tx.dcs.output.as_ref().is_some_and(uses)
                {
                    return Err(EquipmentPinConflict);
                }
                let slot = &mut gpio.pins[usize::from(index - 1)];
                if let Some(high) = level {
                    *slot = if high { GpioMode::High } else { GpioMode::Low };
                } else if *slot != GpioMode::Input {
                    return Err(EquipmentPinConflict);
                }
                "gpio"
            }
            SiteBackend::Parallel => {
                let model = profile.settings.remote.active_parallel_model();
                let parallel = &mut profile.settings.interface.parallel;
                if let Some(high) = level {
                    let slot = parallel
                        .outputs
                        .get_mut(usize::from(index.saturating_sub(2)))
                        .ok_or(EquipmentPinConflict)?;
                    if model.is_some_and(|model| claims::rig_pin(model, index).is_some())
                        || *slot == ParallelOutput::PushToTalk
                    {
                        return Err(EquipmentPinConflict);
                    }
                    let tx = &profile.settings.signals.tx;
                    let uses = |b: &SignalBinding| {
                        b.source == SignalSource::Parallel && b.pins.contains(&index)
                    };
                    if tx.ctcss.enabled
                        && tx.ctcss.source == SignalSource::External
                        && tx.ctcss.output.as_ref().is_some_and(uses)
                        || tx.dcs.enabled
                            && tx.dcs.source == SignalSource::External
                            && tx.dcs.output.as_ref().is_some_and(uses)
                    {
                        return Err(EquipmentPinConflict);
                    }
                    *slot = if high {
                        ParallelOutput::High
                    } else {
                        ParallelOutput::Low
                    };
                } else {
                    let index = [10, 12, 13, 15]
                        .iter()
                        .position(|pin| *pin == index)
                        .ok_or(EquipmentPinConflict)?;
                    let slot = &mut parallel.inputs[index];
                    if !matches!(*slot, ParallelInput::Unassigned | ParallelInput::Input) {
                        return Err(EquipmentPinConflict);
                    }
                    *slot = ParallelInput::Input;
                }
                "parallel"
            }
            _ => return Err(EquipmentPinConflict),
        };
        Ok(Some(BoundInterface {
            port: *selected,
            key: profile.key.clone(),
            property: format!("/{section}/pins/{index}"),
        }))
    }
}
