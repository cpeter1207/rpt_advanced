//! One non-audio hardware handle for the complete direct digital I/O bank.

use super::{
    backends::{
        SiteBackends,
        endpoint::{Direction, Sample},
    },
    radio,
    worker::Outcome,
};
use crate::abi;
use rpt_advanced_core::{
    config::{
        SiteBackend, SiteEndpoint,
        resources::profiles::devices::{EquipmentDevice, SerialParity},
    },
    site::ReadingQuality,
};
use std::{
    ffi::CString,
    mem::{size_of, zeroed},
    ptr,
};

type Result<T> = std::result::Result<T, ReadingQuality>;
type Binding = (SiteEndpoint, Direction);

fn result(code: i32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(ReadingQuality::Fault)
    }
}

fn pin(endpoint: &SiteEndpoint, output: bool) -> Result<u32> {
    if endpoint.backend == SiteBackend::Serial {
        let names: &[&str] = if output {
            &["RTS", "DTR"]
        } else {
            &["CTS", "DSR", "DCD", "RI"]
        };
        return names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(&endpoint.channel))
            .map(|index| 1 << index)
            .ok_or(ReadingQuality::Unavailable);
    }
    let (_, bit) = radio::pin(endpoint.backend, &endpoint.channel, output)?;
    // The radio ABI places the raw status register above the output byte.
    Ok(if endpoint.backend == SiteBackend::Parallel && !output {
        bit >> 8
    } else {
        bit
    })
}

#[derive(Clone, Copy, Default)]
struct Layout {
    outputs: u32,
    startup: u32,
    safe: u32,
}
impl Layout {
    fn build(bindings: &[Binding], available: u32) -> Result<Self> {
        let mut layout = Self::default();
        let mut inputs = 0;
        for (endpoint, direction) in bindings {
            let bit = pin(endpoint, direction.output())?;
            if available & bit == 0 {
                return Err(ReadingQuality::Unavailable);
            }
            if direction.output() {
                if layout.outputs & bit != 0 {
                    return Err(ReadingQuality::Fault);
                }
                layout.outputs |= bit;
                let (startup, safe) = direction.levels();
                if startup == direction.active_high() {
                    layout.startup |= bit;
                }
                if safe == direction.active_high() {
                    layout.safe |= bit;
                }
            } else {
                inputs |= bit;
            }
        }
        if bindings
            .first()
            .is_some_and(|(e, _)| e.backend == SiteBackend::Cm119)
            && inputs & layout.outputs != 0
        {
            return Err(ReadingQuality::Fault);
        }
        Ok(layout)
    }
}

enum Driver {
    Sound(
        abi::rptadv_gpio_adapter_descriptor,
        *mut abi::rptadv_gpio_device,
    ),
    Parallel(
        abi::rptadv_gpio_adapter_descriptor,
        *mut abi::rptadv_gpio_parallel_device,
    ),
    Serial(
        abi::rptadv_gpio_serial_api,
        *mut abi::rptadv_gpio_serial_device,
        u32,
    ),
}

/// Shared physical output byte and typed provider ownership on the single device worker.
pub(super) struct Bank {
    driver: Driver,
    layout: Layout,
    levels: u32,
}

fn set_pin(levels: u32, bit: u32, high: bool) -> u32 {
    (levels & !bit) | if high { bit } else { 0 }
}

impl Bank {
    /// The destination is resolved by the configuration before hardware acquisition.
    pub(super) fn open(
        backends: &SiteBackends,
        bindings: &[Binding],
        configured: Option<&EquipmentDevice>,
    ) -> Result<Self> {
        let (first, _) = bindings.first().ok_or(ReadingQuality::Unavailable)?;
        let device = CString::new(first.device.as_str()).map_err(|_| ReadingQuality::Fault)?;
        let (driver, layout) = match first.backend {
            SiteBackend::Cm119 => {
                let api = backends.gpio().ok_or(ReadingQuality::Unavailable)?;
                let profile = match configured {
                    Some(EquipmentDevice::SoundChipGpio { wiring_profile, .. }) => {
                        wiring_profile.as_deref()
                    }
                    _ => None,
                };
                let (profile, available) = match profile {
                    None | Some("dudeusb") => (0, 0xfb),
                    Some("sphusb") => (1, 0x01),
                    Some("nhrc") => (2, 0),
                    Some("custom") => (3, 0x01),
                    _ => return Err(ReadingQuality::Unavailable),
                };
                let layout = Layout::build(bindings, available)?;
                let config = abi::rptadv_gpio_device_config {
                    struct_size: size_of::<abi::rptadv_gpio_device_config>() as u32,
                    abi_version: 1,
                    usb_port_path: device.as_ptr(),
                    vendor_id: 0,
                    product_id: 0,
                    profile,
                    ptt_inverted: 0,
                    gpio_output_enable_mask: layout.outputs,
                    gpio_output_initial_mask: layout.startup,
                };
                let mut handle = ptr::null_mut();
                // SAFETY: this worker is the sole selected direct owner of the HID device.
                result(unsafe { api.device_open_without_ptt.unwrap()(&config, &mut handle) })?;
                (Driver::Sound(api, handle), layout)
            }
            SiteBackend::Parallel => {
                let api = backends.gpio().ok_or(ReadingQuality::Unavailable)?;
                let layout = Layout::build(bindings, u32::MAX)?;
                let raw = first.device == "/dev/port";
                let base = match configured {
                    Some(EquipmentDevice::Parallel { base_address }) => *base_address,
                    _ => None,
                };
                if raw && base.is_none() {
                    return Err(ReadingQuality::Unavailable);
                }
                let config = abi::rptadv_gpio_parallel_config {
                    struct_size: size_of::<abi::rptadv_gpio_parallel_config>() as u32,
                    abi_version: 1,
                    // A busy or inaccessible ppdev owner must never be bypassed via raw I/O.
                    transport: if raw { 2 } else { 1 },
                    ppdev_path: if raw { ptr::null() } else { device.as_ptr() },
                    raw_io_base: base.map_or(0, u32::from),
                    output_enable_mask: layout.outputs,
                    output_initial_mask: layout.startup,
                };
                let mut handle = ptr::null_mut();
                // SAFETY: provider owns the exclusive ppdev handle or the configured raw owner.
                result(unsafe { api.parallel_open.unwrap()(&config, &mut handle) })?;
                (Driver::Parallel(api, handle), layout)
            }
            SiteBackend::Serial => {
                let api = backends.serial().ok_or(ReadingQuality::Unavailable)?;
                let layout = Layout::build(bindings, u32::MAX)?;
                let (baud, data_bits, stop_half_bits, parity) = match configured {
                    Some(EquipmentDevice::Serial {
                        baud,
                        data_bits,
                        stop_half_bits,
                        parity,
                    }) => (
                        *baud,
                        u32::from(*data_bits),
                        u32::from(*stop_half_bits),
                        *parity,
                    ),
                    _ => (9600, 8, 2, SerialParity::None),
                };
                let config = abi::rptadv_gpio_serial_config {
                    struct_size: size_of::<abi::rptadv_gpio_serial_config>() as u32,
                    abi_version: 1,
                    path: device.as_ptr(),
                    baud,
                    data_bits,
                    stop_half_bits,
                    parity: match parity {
                        SerialParity::None => 0,
                        SerialParity::Odd => 1,
                        SerialParity::Even => 2,
                        SerialParity::Mark => 3,
                        SerialParity::Space => 4,
                    },
                    outputs: layout.outputs,
                    // The adapter always restores this verified physical mask on close.
                    idle: layout.safe,
                };
                let mut handle = ptr::null_mut();
                // SAFETY: the retired handle on failure is either null or transfers ownership.
                let code = unsafe { api.open_retiring.unwrap()(&config, &mut handle) };
                if code != 0 && !handle.is_null() {
                    unsafe { api.quarantine.unwrap()(handle) };
                }
                result(code)?;
                (Driver::Serial(api, handle, layout.safe), layout)
            }
            _ => return Err(ReadingQuality::Unavailable),
        };
        Ok(Self {
            driver,
            layout,
            levels: layout.startup,
        })
    }

    /// One masked mutation on the only full-bank writer or a non-destructive input sample.
    pub(super) fn perform(&mut self, binding: &Binding, demand: Option<f64>) -> Result<Outcome> {
        let (endpoint, direction) = binding;
        let mask = pin(endpoint, direction.output())?;
        if let Some(demand) = demand {
            if !direction.output() || (demand != 0.0 && demand != 1.0) {
                return Err(ReadingQuality::Unavailable);
            }
            let next = set_pin(
                self.levels,
                mask,
                (demand == 1.0) == direction.active_high(),
            );
            self.service(next)?;
            self.levels = next;
            Ok(Outcome::Submitted { pwm: false })
        } else {
            let input = self.service(self.levels)?;
            Ok(Outcome::Reading(Sample::Digital(
                (input & mask != 0) == direction.active_high(),
            )))
        }
    }

    /// Force a confirmed safe state before releasing ownership or reopening a changed bank.
    pub(super) fn close(&mut self) -> Result<()> {
        self.service(self.layout.safe)?;
        self.levels = self.layout.safe;
        // SAFETY: each matching handle is quiescent and consumed only on success.
        unsafe {
            match &mut self.driver {
                Driver::Sound(api, handle) => {
                    api.device_close.unwrap()(*handle);
                    *handle = ptr::null_mut();
                }
                Driver::Parallel(api, handle) => {
                    result(api.parallel_close_outputs.unwrap()(
                        *handle,
                        self.layout.safe,
                    ))?;
                    *handle = ptr::null_mut();
                }
                Driver::Serial(api, handle, _) => {
                    result(api.close.unwrap()(*handle))?;
                    *handle = ptr::null_mut();
                }
            }
        }
        Ok(())
    }

    fn service(&mut self, levels: u32) -> Result<u32> {
        // SAFETY: all provider I/O uses the worker's sole handle and stack-owned ABI records.
        unsafe {
            match &self.driver {
                Driver::Sound(api, handle) => {
                    let request = abi::rptadv_gpio_output_action {
                        struct_size: size_of::<abi::rptadv_gpio_output_action>() as u32,
                        abi_version: 1,
                        ptt_asserted: 0,
                        gpio_output_mask: levels,
                    };
                    result(api.device_publish_outputs.unwrap()(*handle, &request))?;
                    result(api.device_service.unwrap()(*handle))?;
                    let mut sample: abi::rptadv_gpio_input_snapshot = zeroed();
                    sample.struct_size = size_of::<abi::rptadv_gpio_input_snapshot>() as u32;
                    result(api.device_get_inputs.unwrap()(*handle, &mut sample))?;
                    if sample.online == 0 {
                        return Err(ReadingQuality::Unavailable);
                    }
                    Ok(sample.gpio_input_mask)
                }
                Driver::Parallel(api, handle) => {
                    let request = abi::rptadv_gpio_parallel_output_action {
                        struct_size: size_of::<abi::rptadv_gpio_parallel_output_action>() as u32,
                        abi_version: 1,
                        output_mask: levels,
                        pulse_mask: 0,
                        pulse_duration_milliseconds: 0,
                        cancel_pulse: 0,
                    };
                    result(api.parallel_publish_outputs.unwrap()(*handle, &request))?;
                    result(api.parallel_service.unwrap()(*handle))?;
                    let mut sample: abi::rptadv_gpio_parallel_input_snapshot = zeroed();
                    sample.struct_size =
                        size_of::<abi::rptadv_gpio_parallel_input_snapshot>() as u32;
                    result(api.parallel_get_inputs.unwrap()(*handle, &mut sample))?;
                    if sample.online == 0 {
                        return Err(ReadingQuality::Unavailable);
                    }
                    Ok(sample.status_mask)
                }
                Driver::Serial(api, handle, idle) => {
                    let (mut inputs, mut outputs) = (0, 0);
                    result(api.service_outputs.unwrap()(
                        *handle,
                        levels ^ idle,
                        &mut inputs,
                        &mut outputs,
                    ))?;
                    if outputs != levels {
                        return Err(ReadingQuality::Fault);
                    }
                    Ok(inputs)
                }
            }
        }
    }
}

impl Drop for Bank {
    fn drop(&mut self) {
        // Normal ownership transfer uses close() and surfaces any fault first.
        // SAFETY: any non-null handle here remains owned by this worker.
        unsafe {
            match self.driver {
                Driver::Sound(api, handle) if !handle.is_null() => {
                    api.device_close.unwrap()(handle)
                }
                Driver::Parallel(api, handle) if !handle.is_null() => {
                    api.parallel_close.unwrap()(handle)
                }
                Driver::Serial(api, handle, _) if !handle.is_null() => {
                    if api.close.unwrap()(handle) != 0 {
                        api.quarantine.unwrap()(handle);
                    }
                }
                _ => (),
            }
        }
    }
}

#[cfg(test)]
#[path = "digital_bank_tests.rs"]
mod tests;
