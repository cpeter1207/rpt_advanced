//! Non-owning inventory for the shared equipment editor.
use super::rig_control_options::{parallel_devices, serial_devices};
use libloading::Library;
use rpt_advanced_core::config::{
    ResolvedSiteSettings, SiteBackend,
    resources::{
        candidate::ResourceScope,
        profiles::{
            devices::{EquipmentDevice, EquipmentDevices},
            radio::WiringProfile,
        },
    },
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
};

#[derive(Serialize)]
struct Device {
    r#type: &'static str,
    device: String,
    name: String,
    available: bool,
    pins: Vec<Pin>,
}

#[derive(Serialize)]
struct Pin {
    pin: String,
    directions: &'static [&'static str],
}

const INPUT: &[&str] = &["input"];
const OUTPUT: &[&str] = &["output"];
const DIGITAL: &[&str] = &["input", "output"];

fn pin(number: impl ToString, directions: &'static [&'static str]) -> Pin {
    Pin {
        pin: number.to_string(),
        directions,
    }
}

fn device(kind: &'static str, selector: String, pins: Vec<Pin>) -> Device {
    let name = Path::new(&selector)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&selector)
        .to_owned();
    Device {
        r#type: kind,
        device: selector,
        name,
        available: true,
        pins,
    }
}

/// Project enumerated adapters and their known aliases for the equipment editor.
fn direct_devices(
    parallel: Vec<String>,
    mut serial: Vec<String>,
    configured: Option<&EquipmentDevices>,
    identify: impl Fn(&str) -> Option<u64>,
) -> impl Iterator<Item = Device> {
    let present: BTreeSet<_> = serial.iter().filter_map(|path| identify(path)).collect();
    if let Some(configured) = configured {
        for (backend, path) in configured.keys() {
            if *backend == SiteBackend::Serial
                && !serial.contains(path)
                && identify(path).is_some_and(|number| present.contains(&number))
            {
                serial.push(path.clone());
            }
        }
    }
    parallel
        .into_iter()
        .map(|selector| {
            let pins = (2..=9)
                .map(|n| pin(n, OUTPUT))
                .chain([10, 12, 13, 15].into_iter().map(|n| pin(n, INPUT)))
                .collect();
            device("parallel", selector, pins)
        })
        .chain(serial.into_iter().map(|selector| {
            let pins = ["CTS", "DSR", "DCD", "RI"]
                .into_iter()
                .map(|n| pin(n, INPUT))
                .chain(["RTS", "DTR"].into_iter().map(|n| pin(n, OUTPUT)))
                .collect();
            device("serial", selector, pins)
        }))
}

/// The legacy x86 device can be listed without opening it or touching I/O ports.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn raw_parallel_port(path: &Path) -> Option<String> {
    fs::metadata(path)
        .ok()?
        .file_type()
        .is_char_device()
        .then(|| path.to_string_lossy().into_owned())
}

fn radio_interface_gpio(selector: String, configured: Option<&EquipmentDevices>) -> Device {
    let (wiring, led) = match configured
        .and_then(|settings| settings.get(&(SiteBackend::Cm119, selector.clone())))
    {
        Some(EquipmentDevice::SoundChipGpio {
            wiring_profile,
            clip_led_pin,
        }) => (wiring_profile.as_deref(), *clip_led_pin),
        _ => (None, None),
    };
    let wiring = [
        WiringProfile::DudeUsb,
        WiringProfile::SphUsb,
        WiringProfile::Nhrc,
        WiringProfile::Custom,
    ]
    .into_iter()
    .find(|profile| Some(profile.as_str()) == wiring)
    .unwrap_or(WiringProfile::DudeUsb);
    let pins = (1..=8)
        .filter(|n| wiring.ordinary_pin(*n) && led != Some(*n))
        .map(|n| pin(n, DIGITAL))
        .collect();
    device("sound_chip_gpio", selector, pins)
}

/// Read product-supported device identities without requesting or driving lines.
pub(super) fn inventory(configured: Option<&EquipmentDevices>) -> serde_json::Value {
    let parallel = parallel_devices();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let parallel = parallel
        .into_iter()
        .chain(raw_parallel_port(Path::new("/dev/port")))
        .collect();
    let mut devices: Vec<_> =
        direct_devices(parallel, serial_devices(), configured, device_number).collect();
    devices.extend(gpio_chips(Path::new("/dev"), "libgpiod.so.3"));
    devices.extend(
        crate::site::backends::sound_chip_devices()
            .into_iter()
            .map(|selector| radio_interface_gpio(selector, configured)),
    );
    serde_json::json!(devices)
}

/// Compare device identity without following a configured port into hardware operations.
pub(super) fn device_number(path: &str) -> Option<u64> {
    let metadata = fs::metadata(path).ok()?;
    metadata
        .file_type()
        .is_char_device()
        .then(|| metadata.rdev())
}

/// Match configured locators to the same physical character device.
pub(super) fn same_device(a: &str, b: &str) -> bool {
    a == b
        || device_number(a)
            .zip(device_number(b))
            .is_some_and(|(a, b)| a == b)
}

/// Alias paths to the same character device use one worker. Explicit settings win
/// over auto-selected paths without replacing the operator's authoring value.
pub(super) fn coalesce_aliases(
    settings: &mut BTreeMap<ResourceScope, ResolvedSiteSettings>,
    configured: &EquipmentDevices,
    identify: impl Fn(&str) -> Option<u64>,
) -> Result<(), super::Fault> {
    let mut names: BTreeMap<_, String> = BTreeMap::new();
    for ((backend, path), options) in configured {
        if let Some(id) = identify(path) {
            if let Some(existing) = names.get(&(*backend, id)) {
                if configured.get(&(*backend, existing.clone())) != Some(options) {
                    return Err(super::Fault::Conflict);
                }
            } else {
                names.insert((*backend, id), path.clone());
            }
        }
    }
    let mut inputs = BTreeSet::new();
    let mut outputs = BTreeSet::new();
    for scope in settings.values_mut() {
        for (output, endpoint) in scope
            .inputs
            .iter_mut()
            .filter(|pin| pin.enabled)
            .filter_map(|pin| pin.endpoint.as_mut().map(|endpoint| (false, endpoint)))
            .chain(
                scope
                    .outputs
                    .iter_mut()
                    .filter(|pin| pin.enabled)
                    .filter_map(|pin| pin.endpoint.as_mut().map(|endpoint| (true, endpoint))),
            )
        {
            if let Some(id) = identify(&endpoint.device) {
                endpoint.device = names
                    .entry((endpoint.backend, id))
                    .or_insert_with(|| endpoint.device.clone())
                    .clone();
            }
            if output {
                if !outputs.insert(endpoint.clone()) {
                    return Err(super::Fault::Conflict);
                }
            } else {
                inputs.insert(endpoint.clone());
            }
        }
    }
    if inputs
        .intersection(&outputs)
        .any(|pin| matches!(pin.backend, SiteBackend::Cm119 | SiteBackend::Gpiod))
    {
        return Err(super::Fault::Conflict);
    }
    Ok(())
}

type Handle = *mut c_void;

struct ChipQuery<'a> {
    open: unsafe extern "C" fn(*const c_char) -> Handle,
    close: unsafe extern "C" fn(Handle),
    info: unsafe extern "C" fn(Handle) -> Handle,
    count: unsafe extern "C" fn(Handle) -> usize,
    free: unsafe extern "C" fn(Handle),
    _library: std::marker::PhantomData<&'a Library>,
}

impl<'a> ChipQuery<'a> {
    fn load(library: &'a Library) -> Result<Self, libloading::Error> {
        // SAFETY: these names and signatures are the fixed public libgpiod 2 API.
        unsafe {
            Ok(Self {
                open: *library.get(b"gpiod_chip_open")?,
                close: *library.get(b"gpiod_chip_close")?,
                info: *library.get(b"gpiod_chip_get_info")?,
                count: *library.get(b"gpiod_chip_info_get_num_lines")?,
                free: *library.get(b"gpiod_chip_info_free")?,
                _library: std::marker::PhantomData,
            })
        }
    }

    fn lines(&self, path: &CStr) -> Option<usize> {
        // SAFETY: the path is terminated. A successful open owns one chip handle.
        let chip = unsafe { (self.open)(path.as_ptr()) };
        let chip = std::ptr::NonNull::new(chip)?;
        // SAFETY: the chip remains open until the query and owned info are finished.
        let count = unsafe {
            let info = (self.info)(chip.as_ptr());
            let count = std::ptr::NonNull::new(info).map_or(0, |info| {
                let count = (self.count)(info.as_ptr());
                (self.free)(info.as_ptr());
                count
            });
            (self.close)(chip.as_ptr());
            count
        };
        Some(count)
    }
}

fn is_gpio_chip(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix("gpiochip"))
        .is_some_and(|index| !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()))
}

fn gpio_chip_candidate(
    name: &OsStr,
    file_type: impl FnOnce() -> std::io::Result<fs::FileType>,
) -> bool {
    is_gpio_chip(name) && file_type().is_ok_and(|kind| kind.is_char_device())
}

fn gpio_device(path: &Path, probe: impl FnOnce(&CStr) -> Option<usize>) -> Option<Device> {
    let selector = path.to_str()?;
    let c_path = CString::new(selector).ok()?;
    let pins = (0..probe(&c_path)?)
        .map(|line| pin(line, DIGITAL))
        .collect();
    Some(device("gpiod", selector.to_owned(), pins))
}

// Only query the chip information. Line reservations remain with the worker.
fn gpio_chips(root: &Path, library_name: &str) -> Vec<Device> {
    // SAFETY: the installed Debian provider supplies the query symbols in production.
    let Ok(library) = (unsafe { Library::new(library_name) }) else {
        return Vec::new();
    };
    let Ok(query) = ChipQuery::load(&library) else {
        return Vec::new();
    };
    let mut chips: Vec<_> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| gpio_chip_candidate(&entry.file_name(), || entry.file_type()))
        .map(|entry| entry.path())
        .collect();
    chips.sort_unstable();
    chips
        .into_iter()
        .filter_map(|path| gpio_device(&path, |path| query.lines(path)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpt_advanced_core::config::{InputSettings, OutputSettings, SiteEndpoint};

    #[test]
    fn direct_inventory_keeps_present_serial_aliases_and_describes_pin_directions() {
        use rpt_advanced_core::config::resources::profiles::devices::SerialParity;
        use serde_json::json;

        let preferred = "/dev/serial/by-id/USB-Monitor";
        let configured_alias = "/dev/ttyUSB0";
        let settings = EquipmentDevice::Serial {
            baud: 9600,
            data_bits: 8,
            parity: SerialParity::None,
            stop_half_bits: 2,
        };
        let configured = EquipmentDevices::from([
            ((SiteBackend::Serial, preferred.into()), settings.clone()),
            (
                (SiteBackend::Serial, configured_alias.into()),
                settings.clone(),
            ),
            (
                (SiteBackend::Serial, "/dev/ttyUSB1".into()),
                settings.clone(),
            ),
            ((SiteBackend::Serial, "/dev/ttyUSB9".into()), settings),
            (
                (SiteBackend::Parallel, "/dev/parport0".into()),
                EquipmentDevice::Parallel { base_address: None },
            ),
        ]);
        let identify = |candidate: &str| match candidate {
            path if path == preferred || path == configured_alias => Some(1),
            "/dev/ttyUSB1" => Some(2),
            _ => None,
        };
        let detected =
            direct_devices(Vec::new(), vec![preferred.into()], None, identify).collect::<Vec<_>>();
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].device, preferred);

        let devices = direct_devices(
            vec!["/dev/parport0".into()],
            vec![preferred.into()],
            Some(&configured),
            identify,
        )
        .collect::<Vec<_>>();
        let document = serde_json::to_value(devices).unwrap();
        let rows = document.as_array().unwrap();
        assert_eq!(rows.len(), 3);

        let render_pins = |pins: &[(&str, &str)]| {
            pins.iter()
                .map(|(pin, direction)| json!({"pin":pin,"directions":[direction]}))
                .collect::<Vec<_>>()
        };
        let parallel_pins = render_pins(&[
            ("2", "output"),
            ("3", "output"),
            ("4", "output"),
            ("5", "output"),
            ("6", "output"),
            ("7", "output"),
            ("8", "output"),
            ("9", "output"),
            ("10", "input"),
            ("12", "input"),
            ("13", "input"),
            ("15", "input"),
        ]);
        assert_eq!(
            rows[0],
            json!({"type":"parallel","device":"/dev/parport0",
            "name":"parport0","available":true,"pins":parallel_pins})
        );
        let serial_pins = render_pins(&[
            ("CTS", "input"),
            ("DSR", "input"),
            ("DCD", "input"),
            ("RI", "input"),
            ("RTS", "output"),
            ("DTR", "output"),
        ]);
        for (row, path, name) in [
            (&rows[1], preferred, "USB-Monitor"),
            (&rows[2], configured_alias, "ttyUSB0"),
        ] {
            assert_eq!(
                row,
                &json!({"type":"serial","device":path,
                "name":name,"available":true,"pins":serial_pins})
            );
        }
    }
    const SITE_ID: &str = "00000000-0000-4000-8000-000000000001";
    const PORT_ID: &str = "00000000-0000-4000-8000-000000000002";

    #[test]
    fn hardware_inventory_keeps_interface_pin_roles_and_ignores_unavailable_providers() {
        let interface = "usb-panel";
        let pin_names = |device: Device| {
            assert_eq!(device.device, interface);
            assert_eq!(device.r#type, "sound_chip_gpio");
            assert!(device.pins.iter().all(|pin| pin.directions == DIGITAL));
            device
                .pins
                .into_iter()
                .map(|pin| pin.pin)
                .collect::<Vec<_>>()
        };
        let defaults = pin_names(radio_interface_gpio(interface.into(), None));
        assert_eq!(defaults, ["1", "2", "4", "5", "6", "7", "8"]);
        for (profile, clip_led, expected) in [
            (WiringProfile::SphUsb, Some(1), &[][..]),
            (WiringProfile::Nhrc, None, &[][..]),
            (WiringProfile::Custom, None, &["1"][..]),
        ] {
            let configured = EquipmentDevices::from([(
                (SiteBackend::Cm119, interface.into()),
                EquipmentDevice::SoundChipGpio {
                    wiring_profile: Some(profile.as_str().to_owned()),
                    clip_led_pin: clip_led,
                },
            )]);
            let actual = pin_names(radio_interface_gpio(interface.into(), Some(&configured)));
            assert!(
                actual
                    .iter()
                    .map(String::as_str)
                    .eq(expected.iter().copied())
            );
        }
        assert!(same_device("/dev/null", "/dev/null"));
        assert!(same_device("/dev/null", "/dev/./null"));
        assert!(!same_device("/dev/null", "/dev/zero"));
        assert!(!same_device("/dev/null", "/dev"));
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        for (path, expected) in [
            ("/dev/null", Some("/dev/null")),
            ("/dev", None),
            ("/dev/null/missing", None),
        ] {
            assert_eq!(raw_parallel_port(Path::new(path)).as_deref(), expected);
        }
        assert!(gpio_chips(Path::new("/dev"), "/dev/null/missing").is_empty());
        assert!(gpio_chips(Path::new("/dev"), "libc.so.6").is_empty());
        assert!(gpio_chips(Path::new("/dev/null"), "libgpiod.so.3").is_empty());
    }

    #[test]
    fn gpio_inventory_releases_every_open_chip_and_describes_only_valid_devices() {
        use std::{
            os::unix::ffi::OsStrExt,
            ptr,
            sync::atomic::{AtomicUsize, Ordering},
        };

        static CLOSED: AtomicUsize = AtomicUsize::new(0);
        static FREED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn open(path: *const c_char) -> Handle {
            // SAFETY: ChipQuery passes an owned, terminated path, borrowed by this call.
            let path = unsafe { CStr::from_ptr(path) }.to_bytes();
            let lines = match path {
                b"/devices/gpiochip1" => 3_usize,
                b"/devices/gpiochip2" => 0,
                _ => return ptr::null_mut(),
            };
            Box::into_raw(Box::new(lines)).cast()
        }
        unsafe extern "C" fn info(chip: Handle) -> Handle {
            // SAFETY: the fixture allocated the live chip in open and retains it until close.
            let lines = unsafe { *chip.cast::<usize>() };
            if lines == 0 {
                ptr::null_mut()
            } else {
                Box::into_raw(Box::new(lines)).cast()
            }
        }
        unsafe extern "C" fn count(info: Handle) -> usize {
            // SAFETY: the fixture allocated this live info object in info.
            unsafe { *info.cast::<usize>() }
        }
        unsafe extern "C" fn free(info: Handle) {
            // SAFETY: the non-null info object transfers back to this table exactly once.
            drop(unsafe { Box::from_raw(info.cast::<usize>()) });
            FREED.fetch_add(1, Ordering::Relaxed);
        }
        unsafe extern "C" fn close(chip: Handle) {
            // SAFETY: the non-null chip transfers back to this table exactly once.
            drop(unsafe { Box::from_raw(chip.cast::<usize>()) });
            CLOSED.fetch_add(1, Ordering::Relaxed);
        }

        let query = ChipQuery {
            open,
            close,
            info,
            count,
            free,
            _library: std::marker::PhantomData,
        };
        for (name, expected) in [
            ("gpiochip1", true),
            ("gpiochip", false),
            ("gpiochipA", false),
            ("serial0", false),
        ] {
            assert_eq!(is_gpio_chip(OsStr::new(name)), expected);
        }
        let non_utf8 = OsStr::from_bytes(b"gpiochip\xff");
        assert!(!is_gpio_chip(non_utf8));
        let gpio_name = OsStr::new("gpiochip1");
        assert!(gpio_chip_candidate(gpio_name, || {
            fs::metadata("/dev/null").map(|info| info.file_type())
        }));
        assert!(!gpio_chip_candidate(gpio_name, || {
            fs::metadata("/dev").map(|info| info.file_type())
        }));
        assert!(!gpio_chip_candidate(gpio_name, || {
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        }));
        assert!(!gpio_chip_candidate(OsStr::new("tty0"), || {
            panic!("don't inspect file types for unrelated names")
        }));
        for (path, expected) in [
            (Path::new("/devices/gpiochip1"), Some(&["0", "1", "2"][..])),
            (Path::new("/devices/gpiochip2"), Some(&[][..])),
            (Path::new("/devices/gpiochip3"), None),
            (Path::new(non_utf8), None),
        ] {
            let found = gpio_device(path, |path| query.lines(path));
            assert_eq!(
                found
                    .as_ref()
                    .map(|d| d.pins.iter().map(|p| p.pin.as_str()).collect::<Vec<_>>())
                    .as_deref(),
                expected
            );
        }
        assert_eq!(CLOSED.load(Ordering::Relaxed), 2);
        assert_eq!(FREED.load(Ordering::Relaxed), 1);
    }

    fn output(name: &str, endpoint: SiteEndpoint) -> OutputSettings {
        OutputSettings {
            name: name.into(),
            enabled: true,
            endpoint: Some(endpoint),
            interface: None,
            active_high: true,
            startup_on: false,
            safe_on: false,
            pulse_ms: 100,
        }
    }

    #[test]
    fn device_aliases_keep_one_owner_without_allowing_two_names_to_drive_the_same_bit() {
        let scope = ResourceScope::Site(SITE_ID.parse().unwrap());
        let endpoint = |device: &str, channel: &str| SiteEndpoint {
            backend: SiteBackend::Parallel,
            device: device.into(),
            channel: channel.into(),
        };
        let by_id = "/dev/parallel/by-path/panel";
        let canonical = "/dev/parport3";
        let config = BTreeMap::from([(
            (SiteBackend::Parallel, by_id.into()),
            EquipmentDevice::Parallel { base_address: None },
        )]);
        let alias = |path: &str| [by_id, canonical].contains(&path).then_some(17);
        let mut settings = BTreeMap::from([(
            scope,
            ResolvedSiteSettings {
                outputs: vec![
                    output("Aux", endpoint(canonical, "4")),
                    output("Light", endpoint(by_id, "5")),
                ],
                ..Default::default()
            },
        )]);
        coalesce_aliases(&mut settings, &config, alias).unwrap();
        for output in &settings[&scope].outputs {
            assert_eq!(output.endpoint.as_ref().unwrap().device, by_id);
        }

        settings
            .get_mut(&scope)
            .unwrap()
            .outputs
            .push(output("Other", endpoint(canonical, "4")));
        assert!(matches!(
            coalesce_aliases(&mut settings, &config, alias),
            Err(super::super::Fault::Conflict)
        ));
    }

    #[test]
    fn shared_input_aliases_conflict_only_with_a_writer_on_the_same_gpio_line() {
        let site = ResourceScope::Site(SITE_ID.parse().unwrap());
        let port = ResourceScope::Port(PORT_ID.parse().unwrap());
        let configured = "/dev/gpiochip2";
        let alternate = "/dev/panel/gpio";
        let identify = |device: &str| [configured, alternate].contains(&device).then_some(18);
        let endpoint = |device: &str, channel: &str| SiteEndpoint {
            backend: SiteBackend::Gpiod,
            device: device.into(),
            channel: channel.into(),
        };
        let input = |name: &str, device: &str| InputSettings {
            name: name.into(),
            enabled: true,
            endpoint: Some(endpoint(device, "5")),
            interface: None,
            active_high: true,
            debounce_ms: 20,
            dtmf_id: None,
            on_active: Vec::new(),
            on_inactive: Vec::new(),
        };
        let mut settings = BTreeMap::from([
            (
                site,
                ResolvedSiteSettings {
                    inputs: vec![input("Front switch", configured)],
                    ..Default::default()
                },
            ),
            (
                port,
                ResolvedSiteSettings {
                    inputs: vec![input("Remote switch", alternate)],
                    outputs: vec![output("Lamp", endpoint(alternate, "6"))],
                    ..Default::default()
                },
            ),
        ]);
        let config = BTreeMap::from([
            (
                (SiteBackend::Gpiod, configured.into()),
                EquipmentDevice::Gpiod,
            ),
            (
                (SiteBackend::Gpiod, alternate.into()),
                EquipmentDevice::Gpiod,
            ),
        ]);

        coalesce_aliases(&mut settings, &config, identify).unwrap();
        let port_settings = settings.get_mut(&port).unwrap();
        assert_eq!(
            port_settings.inputs[0].endpoint.as_ref().unwrap(),
            &endpoint(configured, "5")
        );
        assert_eq!(
            port_settings.outputs[0].endpoint.as_ref().unwrap(),
            &endpoint(configured, "6")
        );
        port_settings
            .outputs
            .push(output("Overlapping lamp", endpoint(alternate, "5")));
        assert!(matches!(
            coalesce_aliases(&mut settings, &config, identify),
            Err(super::super::Fault::Conflict)
        ));
    }

    #[test]
    fn different_settings_for_aliases_of_a_parallel_port_conflict_before_binding() {
        let config = BTreeMap::from([
            (
                (SiteBackend::Parallel, "/dev/parport0".into()),
                EquipmentDevice::Parallel {
                    base_address: Some(0x378),
                },
            ),
            (
                (SiteBackend::Parallel, "/dev/parallel/by-path/panel".into()),
                EquipmentDevice::Parallel {
                    base_address: Some(0x278),
                },
            ),
        ]);

        assert!(matches!(
            coalesce_aliases(&mut BTreeMap::new(), &config, |_| Some(19)),
            Err(super::super::Fault::Conflict)
        ));
    }
}
