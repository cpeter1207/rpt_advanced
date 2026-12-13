//! Selected site providers are retained outside all audio and device callbacks.
use crate::abi::{
    rptadv_gpio_adapter_descriptor, rptadv_gpio_device_list, rptadv_gpio_serial_api,
    rptadv_gpiod_descriptor_v1, rptadv_hwmon_descriptor_v1,
};
use libloading::Library;
use rpt_advanced_core::{
    config::{ResolvedSiteSettings, SiteBackend, resources::profiles::devices::EquipmentDevices},
    runtime::RuntimeError,
};
use std::{collections::BTreeSet, ffi::CStr, mem::size_of, path::Path};

#[path = "endpoint.rs"]
pub mod endpoint;

/// Complete immutable function table plus the executable code it borrows.
pub(crate) struct Provider<T> {
    pub(crate) table: T,
    _library: Library,
}

impl<T: Copy> Provider<T> {
    /// Load a trusted, fixed ABI symbol and inspect size before reading its tail.
    unsafe fn open(directory: &Path, name: &str) -> Result<Self, RuntimeError> {
        unsafe {
            Self::open_symbol(
                &directory.join(format!("librptadv_{name}_adapter.so.1")),
                format!("rptadv_{name}_adapter_descriptor_v1").as_bytes(),
            )
        }
    }

    unsafe fn open_symbol(path: &Path, name: &[u8]) -> Result<Self, RuntimeError> {
        unsafe { Self::open_descriptor(path, name, size_of::<T>(), true) }
    }

    /// Admit only one complete required descriptor prefix; additive tails are harmless.
    pub(crate) unsafe fn open_sized(
        path: &Path,
        name: &[u8],
        minimum: usize,
    ) -> Result<Self, RuntimeError> {
        unsafe { Self::open_descriptor(path, name, minimum, false) }
    }

    unsafe fn open_descriptor(
        path: &Path,
        name: &[u8],
        minimum: usize,
        exact: bool,
    ) -> Result<Self, RuntimeError> {
        let library = unsafe { Library::new(path) }.map_err(|_| RuntimeError::Preparation)?;
        let symbol = unsafe { library.get::<unsafe extern "C" fn() -> *const T>(name) }
            .map_err(|_| RuntimeError::Preparation)?;
        let pointer = unsafe { symbol() };
        // Both selected descriptors start with a readable u32 size. Do not
        // dereference any later field until the complete record is available.
        if pointer.is_null() || !pointer.is_aligned() {
            return Err(RuntimeError::Preparation);
        }
        let size = unsafe { pointer.cast::<u32>().read() } as usize;
        if minimum > size_of::<T>() || size < minimum || exact && size != minimum {
            return Err(RuntimeError::Preparation);
        }
        // SAFETY: the admitted ABI records have integer fields and nullable function pointers.
        // The caller identifies a required prefix. Unpublished optional tail fields stay zero.
        let mut table = unsafe { std::mem::zeroed::<T>() };
        unsafe {
            std::ptr::copy_nonoverlapping(
                pointer.cast::<u8>(),
                std::ptr::from_mut(&mut table).cast::<u8>(),
                minimum,
            );
        }
        Ok(Self {
            table,
            _library: library,
        })
    }
}

/// Both capability contracts require their entire table, not a usable subset.
macro_rules! complete {
    ($table:expr, $name:literal) => {{
        let table = &$table;
        table.abi_version == 1
            && table.capability == *$name
            && table.open.is_some()
            && table.read.is_some()
            && table.write.is_some()
            && table.capabilities.is_some()
            && table.destroy.is_some()
            && table.set_safe.is_some()
    }};
}

/// Site capability composition, retained until every endpoint has retired.
#[derive(Default)]
pub struct SiteBackends {
    /// Direct native banks are selected only for the modular configuration.
    pub(super) direct: bool,
    pub(super) devices: EquipmentDevices,
    gpio: Option<Provider<rptadv_gpio_adapter_descriptor>>,
    serial: Option<Provider<rptadv_gpio_serial_api>>,
    gpiod: Option<Provider<rptadv_gpiod_descriptor_v1>>,
    hwmon: Option<Provider<rptadv_hwmon_descriptor_v1>>,
}

// SAFETY: the only raw pointer fields reference immutable descriptor names retained by their
// loaded libraries. Workers invoke I/O with their own exclusive device handles.
unsafe impl Send for SiteBackends {}
unsafe impl Sync for SiteBackends {}

#[cfg(test)]
thread_local! {
    static FIXTURE_MODULAR_DIRECTORY: std::cell::Cell<Option<&'static Path>> = const {
        std::cell::Cell::new(None)
    };
}

impl SiteBackends {
    /// Supply the installed-provider directory for the next modular load on this test caller.
    #[cfg(test)]
    pub(crate) fn fixture_modular_directory(directory: &'static Path) {
        FIXTURE_MODULAR_DIRECTORY.set(Some(directory));
    }

    /// Load the existing synthetic GPIO provider without discovering host devices.
    #[cfg(test)]
    pub(super) fn with_gpio_fixture(path: &Path) -> Result<Self, RuntimeError> {
        let gpio = unsafe { Provider::open_symbol(path, b"rptadv_gpio_adapter_descriptor")? };
        let serial = unsafe { Provider::open_symbol(path, b"rptadv_gpio_serial_descriptor")? };
        let backends = Self {
            direct: true,
            gpio: Some(gpio),
            serial: Some(serial),
            ..Default::default()
        };
        backends.validate_required(BTreeSet::from([
            SiteBackend::Cm119,
            SiteBackend::Parallel,
            SiteBackend::Serial,
        ]))?;
        Ok(backends)
    }

    #[cfg(test)]
    pub(crate) fn load_scopes<'a>(
        scopes: impl IntoIterator<Item = &'a ResolvedSiteSettings>,
    ) -> Result<Self, RuntimeError> {
        Self::load_scopes_at(scopes, Path::new(env!("RPT_ADVANCED_LIBDIR")))
    }
    #[cfg(test)]
    fn load_scopes_at<'a>(
        scopes: impl IntoIterator<Item = &'a ResolvedSiteSettings>,
        directory: &Path,
    ) -> Result<Self, RuntimeError> {
        Self::load(scopes, directory, None)
    }

    /// Use direct banks only when the modular plan has resolved radio-owned lines separately.
    pub(crate) fn load_modular<'a>(
        scopes: impl IntoIterator<Item = &'a ResolvedSiteSettings>,
        devices: EquipmentDevices,
    ) -> Result<Self, RuntimeError> {
        let directory = Path::new(env!("RPT_ADVANCED_LIBDIR"));
        #[cfg(test)]
        let directory = FIXTURE_MODULAR_DIRECTORY.take().unwrap_or(directory);
        Self::load(scopes, directory, Some(devices))
    }

    fn load<'a>(
        scopes: impl IntoIterator<Item = &'a ResolvedSiteSettings>,
        directory: &Path,
        devices: Option<EquipmentDevices>,
    ) -> Result<Self, RuntimeError> {
        let selected = required(scopes);
        let direct = devices.is_some();
        let gpio_path = Path::new("librptadv_gpio_adapter.so.1");
        let providers = Self {
            direct,
            devices: devices.unwrap_or_default(),
            gpio: if direct
                && selected
                    .iter()
                    .any(|key| matches!(key, SiteBackend::Cm119 | SiteBackend::Parallel))
            {
                Some(unsafe {
                    let minimum = if selected.contains(&SiteBackend::Cm119) {
                        std::mem::offset_of!(rptadv_gpio_adapter_descriptor, serial_descriptor)
                    } else {
                        std::mem::offset_of!(
                            rptadv_gpio_adapter_descriptor,
                            device_open_without_ptt
                        )
                    };
                    Provider::open_sized(gpio_path, b"rptadv_gpio_adapter_descriptor", minimum)?
                })
            } else {
                None
            },
            serial: if direct && selected.contains(&SiteBackend::Serial) {
                Some(unsafe { Provider::open_symbol(gpio_path, b"rptadv_gpio_serial_descriptor")? })
            } else {
                None
            },
            gpiod: if selected.contains(&SiteBackend::Gpiod) {
                Some(unsafe { Provider::open(directory, "gpiod")? })
            } else {
                None
            },
            hwmon: if selected.contains(&SiteBackend::Hwmon) {
                Some(unsafe { Provider::open(directory, "hwmon")? })
            } else {
                None
            },
        };
        providers.validate_required(selected)?;
        Ok(providers)
    }
    fn validate_required(&self, selected: BTreeSet<SiteBackend>) -> Result<(), RuntimeError> {
        for backend in selected {
            let valid = match backend {
                SiteBackend::Gpiod => self
                    .gpiod
                    .as_ref()
                    .is_some_and(|provider| complete!(provider.table, b"rptadv.gpiod\0\0\0\0")),
                SiteBackend::Hwmon => self
                    .hwmon
                    .as_ref()
                    .is_some_and(|provider| complete!(provider.table, b"rptadv.hwmon\0\0\0\0")),
                SiteBackend::Cm119 if self.direct => self.gpio().is_some_and(|table| {
                    table.device_open_without_ptt.is_some()
                        && table.device_publish_outputs.is_some()
                        && table.device_service.is_some()
                        && table.device_get_inputs.is_some()
                        && table.device_close.is_some()
                }),
                SiteBackend::Parallel if self.direct => self.gpio().is_some_and(|table| {
                    table.parallel_open.is_some()
                        && table.parallel_publish_outputs.is_some()
                        && table.parallel_service.is_some()
                        && table.parallel_get_inputs.is_some()
                        && table.parallel_close.is_some()
                        && table.parallel_close_outputs.is_some()
                }),
                SiteBackend::Serial => self.serial().is_some_and(|table| {
                    !table.capability_name.is_null()
                        // SAFETY: the loaded descriptor owns this immutable terminated name.
                        && unsafe { CStr::from_ptr(table.capability_name) } == c"rptadv.serial-modem1"
                        && table.open.is_some()
                        && table.open_retiring.is_some()
                        && table.service_outputs.is_some()
                        && table.close.is_some()
                        && table.quarantine.is_some()
                }),
                // IIO uses filesystem I/O. Legacy CM119/parallel borrow the retained radio owner.
                _ => true,
            };
            if !valid {
                return Err(RuntimeError::Preparation);
            }
        }
        Ok(())
    }

    pub(super) fn gpio(&self) -> Option<rptadv_gpio_adapter_descriptor> {
        let table = self.gpio.as_ref()?.table;
        valid_gpio(&table).then_some(table)
    }

    pub(super) fn serial(&self) -> Option<rptadv_gpio_serial_api> {
        let table = self.serial.as_ref()?.table;
        (table.abi_version == 1).then_some(table)
    }
}

fn valid_gpio(table: &rptadv_gpio_adapter_descriptor) -> bool {
    table.abi_version == 1 && !table.capability_name.is_null()
        // SAFETY: the loaded descriptor owns this immutable terminated name.
        && unsafe { CStr::from_ptr(table.capability_name) } == c"rptadv.cm119-hid-gpio"
}

/// Enumerate stable USB topology keys without taking possession of a HID endpoint.
pub(crate) fn sound_chip_devices() -> Vec<String> {
    sound_chip_devices_at(Path::new("librptadv_gpio_adapter.so.1"))
}

fn sound_chip_devices_at(path: &Path) -> Vec<String> {
    // SAFETY: the installed provider or test fixture supplies the immutable GPIO ABI.
    let Ok(provider) = (unsafe {
        Provider::<rptadv_gpio_adapter_descriptor>::open_sized(
            path,
            b"rptadv_gpio_adapter_descriptor",
            std::mem::offset_of!(rptadv_gpio_adapter_descriptor, device_read_eeprom),
        )
    }) else {
        return Vec::new();
    };
    if !valid_gpio(&provider.table) {
        return Vec::new();
    }
    let Some(discover) = provider.table.device_discover else {
        return Vec::new();
    };
    // SAFETY: zero is a valid initial value for the complete plain-C result record.
    let mut list: rptadv_gpio_device_list = unsafe { std::mem::zeroed() };
    list.struct_size = size_of::<rptadv_gpio_device_list>() as u32;
    // SAFETY: discover only writes the caller-owned, sized result.
    if unsafe { discover(&mut list) } != 0 || list.abi_version != 1 {
        return Vec::new();
    }
    let count = (list.returned_device_count as usize).min(list.devices.len());
    list.devices[..count]
        .iter()
        .filter_map(|device| {
            if device.present == 0 || device.abi_version != 1 || device.usb_bus == 0 {
                return None;
            }
            let chain = device
                .usb_port_numbers
                .get(..device.usb_port_number_count as usize)?;
            if chain.is_empty() || chain.contains(&0) {
                return None;
            }
            let chain = chain
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(".");
            Some(format!("{}-{chain}", device.usb_bus))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Defaults do not instantiate devices, and disabled nodes select no providers.
fn required<'a>(
    scopes: impl IntoIterator<Item = &'a ResolvedSiteSettings>,
) -> BTreeSet<SiteBackend> {
    let mut selected = BTreeSet::new();
    for settings in scopes {
        for endpoint in settings
            .sensors
            .iter()
            .filter(|v| v.enabled)
            .filter_map(|v| v.endpoint.as_ref())
            .chain(
                settings
                    .inputs
                    .iter()
                    .filter(|v| v.enabled)
                    .filter_map(|v| v.endpoint.as_ref()),
            )
            .chain(
                settings
                    .outputs
                    .iter()
                    .filter(|v| v.enabled)
                    .filter_map(|v| v.endpoint.as_ref()),
            )
        {
            selected.insert(endpoint.backend);
        }
    }
    selected
}

#[cfg(test)]
#[path = "backend_tests.rs"]
mod tests;
