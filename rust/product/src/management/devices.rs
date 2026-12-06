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
    ffi::{CString, c_char, c_void},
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

/// Read product-supported device identities without requesting or driving lines.
pub(super) fn inventory(configured: Option<&EquipmentDevices>) -> serde_json::Value {
    let mut parallel = parallel_devices();
    if cfg!(any(target_arch = "x86", target_arch = "x86_64"))
        && fs::metadata("/dev/port").is_ok_and(|m| m.file_type().is_char_device())
    {
        parallel.push("/dev/port".into());
    }
    let mut devices: Vec<_> =
        direct_devices(parallel, serial_devices(), configured, device_number).collect();
    devices.extend(gpio_chips(Path::new("/dev")));
    devices.extend(
        crate::site::backends::sound_chip_devices()
            .into_iter()
            .map(|selector| {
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
            }),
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

// Only query the chip information. Line reservations remain with the worker.
fn gpio_chips(root: &Path) -> Vec<Device> {
    // SAFETY: libgpiod.so.3 is the installed Debian GPIO provider dependency.
    let Ok(library) = (unsafe { Library::new("libgpiod.so.3") }) else {
        return Vec::new();
    };
    type Handle = *mut c_void;
    type Open = unsafe extern "C" fn(*const c_char) -> Handle;
    type Close = unsafe extern "C" fn(Handle);
    type Info = unsafe extern "C" fn(Handle) -> Handle;
    type Count = unsafe extern "C" fn(Handle) -> usize;
    // SAFETY: fixed public libgpiod 2 symbols, used while the library is retained.
    let symbols = unsafe {
        (
            library.get::<Open>(b"gpiod_chip_open"),
            library.get::<Close>(b"gpiod_chip_close"),
            library.get::<Info>(b"gpiod_chip_get_info"),
            library.get::<Count>(b"gpiod_chip_info_get_num_lines"),
            library.get::<Close>(b"gpiod_chip_info_free"),
        )
    };
    let (Ok(open), Ok(close), Ok(info), Ok(count), Ok(free)) = symbols else {
        return Vec::new();
    };
    let mut chips: Vec<_> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("gpiochip"))
                .is_some_and(|index| !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()))
                && entry.file_type().is_ok_and(|ty| ty.is_char_device())
        })
        .map(|entry| entry.path())
        .collect();
    chips.sort_unstable();
    chips
        .into_iter()
        .filter_map(|path| {
            let selector = path.to_str()?;
            let c_path = CString::new(selector).ok()?;
            // SAFETY: the path is terminated, and each non-null handle/info is released once.
            let pins = unsafe {
                let chip = open(c_path.as_ptr());
                if chip.is_null() {
                    return None;
                }
                let details = info(chip);
                let lines = if details.is_null() {
                    0
                } else {
                    let line_count = count(details);
                    free(details);
                    line_count
                };
                close(chip);
                (0..lines).map(|n| pin(n, DIGITAL)).collect()
            };
            Some(device("gpiod", selector.to_owned(), pins))
        })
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
