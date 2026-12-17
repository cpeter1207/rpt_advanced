//! Read-only rig editor choices from the installed model catalog and local device nodes.
use libloading::Library;
use rpt_advanced_core::config::resources::profiles::radio::RemoteParallelModel;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, c_char},
    fs,
    mem::size_of,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    ptr,
};

/// Published prefix of rptadv_hamlib_api from the optional ABI-1 adapter.
#[repr(C)]
struct Catalog {
    struct_size: usize,
    abi_version: u32,
    reserved: u32,
    name: *const c_char,
    model_count: Option<extern "C" fn() -> usize>,
    model_name: Option<ReadName>,
}

type ReadName = unsafe extern "C" fn(usize, *mut ModelName) -> i32;
type UsesSerial = extern "C" fn(usize) -> i32;
type ReadSerialOptions = unsafe extern "C" fn(usize, *mut ModelSerialOptions) -> i32;
type ReadControls = unsafe extern "C" fn(usize, *mut ModelControls) -> i32;

#[repr(C)]
#[derive(Default)]
struct ModelControls {
    modes: u64,
    flags: u64,
}

const MODE_NAMES: &[&str] = &[
    "FM", "AM", "USB", "LSB", "CW", "CWR", "RTTY", "RTTYR", "WFM", "PKTFM", "PKTUSB", "PKTLSB",
];
const CONTROLS: &[&str] = &[
    "frequency",
    "mode",
    "offset",
    "ctcss_encode",
    "ctcss_decode",
    "dcs_encode",
    "dcs_decode",
    "power",
    "channel",
    "signal_strength",
    "scan",
    "ptt",
];

fn controls_value(modes: u64, flags: u64) -> Value {
    let mut features = serde_json::Map::new();
    features.insert(
        "modes".into(),
        json!(
            MODE_NAMES
                .iter()
                .enumerate()
                .filter_map(|(index, mode)| (modes & (1 << (index + 1)) != 0).then_some(*mode))
                .collect::<Vec<_>>()
        ),
    );
    for (index, feature) in CONTROLS.iter().enumerate() {
        features.insert((*feature).into(), json!(flags & (1 << index) != 0));
    }
    Value::Object(features)
}

pub(super) fn controls_schema(model_names: Value) -> Value {
    let mut properties = serde_json::Map::new();
    properties.insert(
        "modes".into(),
        json!({"type":"array","uniqueItems":true,"items":{"enum":MODE_NAMES}}),
    );
    for feature in CONTROLS {
        properties.insert((*feature).into(), json!({"type":"boolean"}));
    }
    let required: Vec<_> = properties.keys().cloned().collect();
    json!({
        "type":"object","propertyNames":model_names,
        "additionalProperties":{
            "type":"object","additionalProperties":false,
            "required":required,"properties":properties
        }
    })
}

fn parallel_model_controls(model: RemoteParallelModel) -> Value {
    let features = match model {
        RemoteParallelModel::Channel16 => 1 << 8,
        RemoteParallelModel::Rbi1 => 1 << 0 | 1 << 2 | 1 << 3 | 1 << 4 | 1 << 7 | 1 << 10,
        RemoteParallelModel::Rtx => 1 << 0 | 1 << 2 | 1 << 10,
    };
    controls_value(1 << 1, features)
}

/// Optional versioned serial-options result published by the Hamlib adapter.
#[repr(C)]
#[derive(Default)]
struct ModelSerialOptions {
    minimum_baud: u32,
    maximum_baud: u32,
    flags: u32,
    default_baud: u32,
    data_bits: u32,
    stop_bits: u32,
    parity: u32,
    handshake: u32,
}

#[derive(Serialize)]
struct SerialSettings {
    baud_rates: Vec<u32>,
    framing: bool,
    xcat: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    sa818: bool,
    defaults: BTreeMap<&'static str, String>,
}

// Rates accepted by Hamlib 4.6.2's Linux termios implementation.
const HAMLIB_BAUD_RATES: &[u32] = &[
    150, 300, 600, 1200, 2400, 4800, 9600, 19200, 38400, 57600, 115200, 230400, 460800, 500000,
    576000, 921600, 1000000, 1152000, 1500000, 2000000, 2500000, 3000000, 3500000, 4000000,
];
const FIXED_FRAMING_BAUD_RATES: &[u32] = &[2400, 4800, 9600, 19200, 38400, 57600, 115200];
const EDITABLE_FRAMING: u32 = 1;
const XCAT_OPTIONS: u32 = 2;
const SA818_OPTIONS: u32 = 4;

#[derive(Default)]
struct Models {
    names: BTreeSet<String>,
    serial: BTreeSet<String>,
    labels: BTreeMap<String, String>,
    serial_settings: BTreeMap<String, SerialSettings>,
    controls: BTreeMap<String, Value>,
}

#[repr(C)]
struct ModelName {
    data: *const u8,
    size: usize,
}

pub(super) fn inventory() -> Value {
    let models = models();
    let devices = serial_devices();
    let parallel_ports = parallel_devices();
    json!({
        "models": &models.names,
        "devices": &devices,
        "backends": {
            "hamlib": {
                "models": models.names,
                "devices": devices,
                "serial_models": models.serial,
                "model_labels": models.labels,
                "serial_settings": models.serial_settings,
                "model_capabilities": models.controls,
            },
            "parallel": {
                "models": RemoteParallelModel::ALL.map(RemoteParallelModel::as_str),
                "devices": parallel_ports,
                "model_capabilities": RemoteParallelModel::ALL.into_iter()
                    .map(|model| (model.as_str(), parallel_model_controls(model)))
                    .collect::<BTreeMap<_, _>>(),
            },
        },
    })
}

fn models() -> Models {
    read_models(Path::new("librptadv_hamlib_adapter.so.1")).unwrap_or_default()
}

fn read_models(library: &Path) -> Option<Models> {
    // SAFETY: the fixed SONAME resolves a trusted dependency just as the rig owner does.
    let library = unsafe { Library::new(library) }.ok()?;
    // SAFETY: the versioned symbol has the published getter signature and the library
    // remains loaded while the descriptor and its returned model names are borrowed.
    let catalog =
        unsafe { library.get::<extern "C" fn() -> *const Catalog>(b"rptadv_hamlib_api_v1\0") }
            .ok()?();
    // SAFETY: the published getter borrows an immutable descriptor starting with a size.
    let catalog = unsafe { admit_catalog(catalog) }?;
    // SAFETY: each optional symbol retains its published type and the DSO stays loaded.
    let uses_serial = unsafe { library.get::<UsesSerial>(b"rptadv_hamlib_model_uses_serial_v1\0") }
        .ok()
        .map(|read| *read);
    let display_name = unsafe { library.get::<ReadName>(b"rptadv_hamlib_model_display_name_v1\0") }
        .ok()
        .map(|read| *read);
    let serial_options =
        unsafe { library.get::<ReadSerialOptions>(b"rptadv_hamlib_model_serial_options_v1\0") }
            .ok()
            .map(|read| *read);
    let controls = unsafe { library.get::<ReadControls>(b"rptadv_hamlib_model_controls_v1\0") }
        .ok()
        .map(|read| *read);
    catalog_models(catalog, uses_serial, display_name, serial_options, controls)
}

unsafe fn admit_catalog<'a>(catalog: *const Catalog) -> Option<&'a Catalog> {
    if catalog.is_null()
        || !catalog.is_aligned()
        || unsafe { catalog.cast::<usize>().read() } < size_of::<Catalog>()
    {
        return None;
    }
    // SAFETY: the provider supplies a C prefix at least as large as Catalog.
    let catalog = unsafe { &*catalog };
    (catalog.abi_version == 1
        && catalog.reserved == 0
        && !catalog.name.is_null()
        && unsafe { CStr::from_ptr(catalog.name) } == c"rptadv.hamlib")
        .then_some(catalog)
}

fn catalog_models(
    catalog: &Catalog,
    uses_serial: Option<UsesSerial>,
    display_name: Option<ReadName>,
    serial_options: Option<ReadSerialOptions>,
    controls: Option<ReadControls>,
) -> Option<Models> {
    let count = catalog.model_count?;
    let read = catalog.model_name?;
    let mut models = Models::default();
    for index in 0..count() {
        let name = read_model_name(read, index)?;
        if name.strip_prefix("RIG_MODEL_").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|character| character.is_ascii_alphanumeric() || character == b'_')
        }) {
            match uses_serial.map(|read| read(index)) {
                Some(1) => {
                    models.serial.insert(name.clone());
                    if let Some(settings) =
                        serial_options.and_then(|read| read_serial_settings(read, index))
                    {
                        models.serial_settings.insert(name.clone(), settings);
                    }
                }
                Some(0) | None => {}
                Some(_) => continue,
            }
            let label = display_name.and_then(|read| read_model_name(read, index));
            if let Some(label) = label.filter(|name| !name.trim().is_empty()) {
                models.labels.insert(name.clone(), label);
            }
            if let Some(read) = controls {
                let mut features = ModelControls::default();
                // SAFETY: the ABI copies capabilities for this catalog index.
                if unsafe { read(index, &mut features) } == 0 {
                    // The controller can scan programmable memories using the port carrier signal.
                    let scan = u64::from(features.flags & 1 != 0) << 10;
                    models.controls.insert(
                        name.clone(),
                        controls_value(features.modes, features.flags | scan),
                    );
                }
            }
            models.names.insert(name);
        }
    }
    Some(models)
}

/// Project opt-in provider metadata without creating or opening a rig.
fn read_serial_settings(read: ReadSerialOptions, index: usize) -> Option<SerialSettings> {
    let mut options = ModelSerialOptions::default();
    // SAFETY: the provider receives its published writable record and a valid catalog index.
    if unsafe { read(index, &mut options) } != 0 {
        return None;
    }
    let framing = options.flags & EDITABLE_FRAMING != 0;
    let candidates = if framing {
        HAMLIB_BAUD_RATES
    } else {
        FIXED_FRAMING_BAUD_RATES
    };
    let baud_rates: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|rate| (options.minimum_baud..=options.maximum_baud).contains(rate))
        .collect();
    let defaults = [
        (
            "serial_speed",
            baud_rates
                .contains(&options.default_baud)
                .then(|| options.default_baud.to_string()),
        ),
        (
            "data_bits",
            matches!(options.data_bits, 7 | 8).then(|| options.data_bits.to_string()),
        ),
        (
            "stop_bits",
            matches!(options.stop_bits, 1 | 2).then(|| options.stop_bits.to_string()),
        ),
        (
            "serial_parity",
            ["None", "Odd", "Even", "Mark", "Space"]
                .get(options.parity as usize)
                .map(|value| (*value).to_owned()),
        ),
        (
            "serial_handshake",
            ["None", "XONXOFF", "Hardware"]
                .get(options.handshake as usize)
                .map(|value| (*value).to_owned()),
        ),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.map(|value| (key, value)))
    .collect();
    Some(SerialSettings {
        baud_rates,
        framing,
        xcat: options.flags & XCAT_OPTIONS != 0,
        sa818: options.flags & SA818_OPTIONS != 0,
        defaults,
    })
}

/// Copy the provider's borrowed UTF-8 name while its DSO is retained.
fn read_model_name(read: ReadName, index: usize) -> Option<String> {
    let mut name = ModelName {
        data: ptr::null(),
        size: 0,
    };
    // SAFETY: the enumerated index is in range and the ABI gets a writable output.
    if unsafe { read(index, &mut name) } != 0
        || name.data.is_null()
        || name.size > isize::MAX as usize
    {
        return None;
    }
    // SAFETY: the copied provider string is valid while its library is loaded.
    std::str::from_utf8(unsafe { std::slice::from_raw_parts(name.data, name.size) })
        .ok()
        .map(str::to_owned)
}

pub(super) fn parallel_devices() -> Vec<String> {
    parallel_devices_at(Path::new("/dev"))
}

fn parallel_devices_at(root: &Path) -> Vec<String> {
    parallel_choices(root, |path| {
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_char_device())
    })
}

pub(super) fn serial_devices() -> Vec<String> {
    serial_devices_at(Path::new("/dev"))
}

fn serial_devices_at(root: &Path) -> Vec<String> {
    serial_choices(root, |candidate| {
        let target = candidate.canonicalize().ok()?;
        (target.parent() == Some(root)
            && numbered_device(&target, SERIAL_PORTS)
            && fs::metadata(&target).ok()?.file_type().is_char_device())
        .then_some(target)
    })
}

const SERIAL_PORTS: &[&str] = &[
    "ttyUSB", "ttyACM", "ttyAMA", "ttyS", "ttyTHS", "ttyXRUSB", "rfcomm",
];

fn numbered_device(device: &Path, bases: &[&str]) -> bool {
    let Some(name) = device.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    bases.iter().any(|base| {
        name.strip_prefix(base)
            .is_some_and(|number| !number.is_empty() && number.bytes().all(|c| c.is_ascii_digit()))
    })
}

fn entries(path: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort_unstable();
    paths
}

fn parallel_choices(root: &Path, is_character_device: impl Fn(&Path) -> bool) -> Vec<String> {
    entries(root)
        .into_iter()
        .filter(|path| numbered_device(path, &["parport"]) && is_character_device(path))
        .filter_map(|path| path.to_str().map(str::to_owned))
        .collect()
}

fn serial_choices(root: &Path, endpoint: impl Fn(&Path) -> Option<PathBuf>) -> Vec<String> {
    let mut used = BTreeSet::new();
    entries(&root.join("serial/by-id"))
        .into_iter()
        .chain(entries(&root.join("serial/by-path")))
        .chain(entries(root).into_iter().filter(|candidate| {
            numbered_device(candidate, &["serial"]) || numbered_device(candidate, SERIAL_PORTS)
        }))
        .filter_map(|candidate| {
            let path = candidate.to_str()?;
            used.insert(endpoint(&candidate)?).then(|| path.to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::{Observed, representation::Api};
    use serde_json::json;

    #[test]
    fn rig_control_options_hal_advertises_typed_read_only_inventory() {
        let api = Api::new("/api/v1").unwrap();
        let read = |path| {
            let target = format!("/api/v1{path}");
            let (route, parameters) = api.lookup(&target).unwrap();
            use rptadv_peer_support::https::{PublicRead, ReadBody};
            if matches!(path, "/" | "/openapi.json") {
                let body = if path == "/" {
                    ReadBody::Root(None)
                } else {
                    ReadBody::OpenApi
                };
                let mut response = api.project("", body).unwrap();
                let read = response.extensions_mut().remove::<PublicRead>().unwrap();
                let response =
                    crate::management::stage::present(target.parse().unwrap(), read).unwrap();
                return serde_json::from_slice(response.body()).unwrap();
            }
            api.read(route, parameters, path, None, &Observed::default(), None)
                .unwrap()
        };
        let root = read("/");
        assert_eq!(
            root["_links"]["rpt:rig-control-options"]["href"],
            "/api/v1/rig-control/options/"
        );
        let result = read("/rig-control/options/");
        assert!(result["models"].is_array());
        assert!(result["devices"].is_array());
        assert_eq!(result["backends"]["hamlib"]["models"], result["models"]);
        assert_eq!(result["backends"]["hamlib"]["devices"], result["devices"]);
        let hamlib = &result["backends"]["hamlib"];
        assert!(hamlib["serial_models"].is_array());
        assert!(hamlib["model_labels"].is_object());
        assert!(hamlib["serial_settings"].is_object());
        assert!(hamlib["model_capabilities"].is_object());
        let parallel = &result["backends"]["parallel"];
        assert_eq!(parallel["models"], json!(["rbi-1", "rtx", "16-channel"]));
        assert!(
            parallel["devices"]
                .as_array()
                .unwrap()
                .iter()
                .all(|choice| {
                    choice
                        .as_str()
                        .is_some_and(|path| path.starts_with("/dev/parport"))
                })
        );
        assert_eq!(
            result["_links"]["self"]["href"],
            "/api/v1/rig-control/options/"
        );
        assert_eq!(result["_links"]["up"]["href"], "/api/v1/");
        let schema = read("/schemas/rig-control-options-response/");
        assert_eq!(
            schema["required"],
            json!(["_links", "models", "devices", "backends"])
        );
        let settings = &schema["properties"]["backends"]["properties"]["hamlib"]["properties"]["serial_settings"];
        assert_eq!(
            settings["propertyNames"]["pattern"],
            "^RIG_MODEL_[A-Za-z0-9_]+$"
        );
        assert_eq!(
            settings["additionalProperties"]["required"],
            json!(["baud_rates", "framing", "xcat", "defaults"])
        );
        assert_eq!(
            settings["additionalProperties"]["properties"]["sa818"]["type"],
            "boolean"
        );
        let capabilities = &schema["properties"]["backends"]["properties"]["parallel"]["properties"]
            ["model_capabilities"]["additionalProperties"]["properties"];
        assert_eq!(capabilities["mode"]["type"], "boolean");
        assert_eq!(capabilities["modes"]["items"]["enum"][0], "FM");
        let openapi = read("/openapi.json");
        let route = openapi["paths"]["/rig-control/options/"]
            .as_object()
            .unwrap();
        assert_eq!(route.keys().collect::<Vec<_>>(), ["get"]);
    }

    #[test]
    fn rig_control_options_uses_exact_provider_names_and_optional_loading() {
        extern "C" fn count() -> usize {
            5
        }
        unsafe extern "C" fn read(index: usize, name: *mut ModelName) -> i32 {
            let text = [
                "RIG_MODEL_TM_V71",
                "RIG_MODEL_IC7300",
                "RIG_MODEL_",
                "RIG_MODEL_UNAVAILABLE",
                "RIG_MODEL_SA818",
            ][index];
            unsafe {
                name.write(ModelName {
                    data: text.as_ptr(),
                    size: text.len(),
                })
            };
            0
        }
        extern "C" fn uses_serial(index: usize) -> i32 {
            if index == 3 {
                -1001
            } else {
                i32::from(matches!(index, 0 | 4))
            }
        }
        unsafe extern "C" fn label(index: usize, name: *mut ModelName) -> i32 {
            let text = ["Kenwood TM-V71", "Icom IC-7300", "Ignored", "", " "][index];
            unsafe {
                name.write(ModelName {
                    data: text.as_ptr(),
                    size: text.len(),
                })
            };
            0
        }
        unsafe extern "C" fn read_options(index: usize, options: *mut ModelSerialOptions) -> i32 {
            let result = match index {
                0 => ModelSerialOptions {
                    minimum_baud: 4800,
                    maximum_baud: 19200,
                    flags: EDITABLE_FRAMING,
                    default_baud: 19200,
                    data_bits: 7,
                    stop_bits: 2,
                    parity: 2,
                    handshake: 1,
                },
                1 => ModelSerialOptions {
                    minimum_baud: 300,
                    maximum_baud: 230400,
                    flags: XCAT_OPTIONS,
                    default_baud: 19200,
                    data_bits: 8,
                    stop_bits: 1,
                    parity: 0,
                    handshake: 0,
                },
                2 => ModelSerialOptions {
                    minimum_baud: 115200,
                    maximum_baud: 115200,
                    flags: EDITABLE_FRAMING,
                    default_baud: 0,
                    data_bits: u32::MAX,
                    stop_bits: u32::MAX,
                    parity: u32::MAX,
                    handshake: u32::MAX,
                },
                3 => return 1,
                _ => return -1,
            };
            unsafe { options.write(result) };
            0
        }
        unsafe extern "C" fn read_controls(index: usize, controls: *mut ModelControls) -> i32 {
            let result = match index {
                0 => ModelControls {
                    modes: 1 << 1,
                    flags: 1 | 1 << 2,
                },
                1 => ModelControls {
                    modes: 1 << 1 | 1 << 2 | 1 << 3 | 1 << 4,
                    flags: 1 | 1 << 1,
                },
                _ => return -1,
            };
            unsafe { controls.write(result) };
            0
        }
        assert_eq!(size_of::<ModelSerialOptions>(), 8 * 4);
        let mut descriptor = Catalog {
            struct_size: size_of::<Catalog>(),
            abi_version: 1,
            reserved: 0,
            name: c"rptadv.hamlib".as_ptr(),
            model_count: Some(count),
            model_name: Some(read),
        };
        let present = unsafe { admit_catalog(&descriptor) }.unwrap();
        let models = catalog_models(
            present,
            Some(uses_serial),
            Some(label),
            Some(read_options),
            Some(read_controls),
        )
        .unwrap();
        assert_eq!(
            models.names.into_iter().collect::<Vec<_>>(),
            ["RIG_MODEL_IC7300", "RIG_MODEL_SA818", "RIG_MODEL_TM_V71"]
        );
        assert_eq!(
            models.serial.into_iter().collect::<Vec<_>>(),
            ["RIG_MODEL_SA818", "RIG_MODEL_TM_V71"]
        );
        assert_eq!(models.labels["RIG_MODEL_IC7300"], "Icom IC-7300");
        assert!(!models.labels.contains_key("RIG_MODEL_SA818"));
        assert!(!models.controls.contains_key("RIG_MODEL_SA818"));
        assert_eq!(models.controls["RIG_MODEL_TM_V71"]["modes"], json!(["FM"]));
        assert_eq!(models.controls["RIG_MODEL_TM_V71"]["mode"], false);
        assert_eq!(models.controls["RIG_MODEL_TM_V71"]["scan"], true);
        assert_eq!(
            models.controls["RIG_MODEL_IC7300"]["modes"],
            json!(["FM", "AM", "USB", "LSB"])
        );
        assert_eq!(models.controls["RIG_MODEL_IC7300"]["mode"], true);
        let parallel = parallel_model_controls(RemoteParallelModel::Channel16);
        assert_eq!(parallel["channel"], true);
        assert_eq!(parallel["frequency"], false);
        assert_eq!(
            json!(models.serial_settings),
            json!({"RIG_MODEL_TM_V71":{
                "baud_rates":[4800,9600,19200], "framing":true, "xcat":false,
                "defaults":{"serial_speed":"19200","data_bits":"7","stop_bits":"2",
                    "serial_parity":"Even","serial_handshake":"XONXOFF"}
            }})
        );
        assert_eq!(
            json!(read_serial_settings(read_options, 1).unwrap()),
            json!({
                "baud_rates":[2400,4800,9600,19200,38400,57600,115200],
                "framing":false, "xcat":true,
                "defaults":{"serial_speed":"19200","data_bits":"8","stop_bits":"1",
                    "serial_parity":"None","serial_handshake":"None"}
            })
        );
        assert_eq!(
            json!(read_serial_settings(read_options, 2).unwrap()),
            json!({"baud_rates":[115200],"framing":true,"xcat":false,"defaults":{}})
        );
        assert!(read_serial_settings(read_options, 3).is_none());
        assert!(read_serial_settings(read_options, 4).is_none());
        let legacy = catalog_models(present, None, None, None, None).unwrap();
        assert_eq!(legacy.names.len(), 4);
        assert!(
            legacy.labels.is_empty()
                && legacy.serial.is_empty()
                && legacy.serial_settings.is_empty()
        );
        descriptor.struct_size -= 1;
        assert!(unsafe { admit_catalog(&descriptor) }.is_none());
        descriptor.struct_size = size_of::<Catalog>();
        descriptor.abi_version = 2;
        assert!(unsafe { admit_catalog(&descriptor) }.is_none());
        descriptor.abi_version = 1;
        descriptor.reserved = 1;
        assert!(unsafe { admit_catalog(&descriptor) }.is_none());
        descriptor.reserved = 0;
        descriptor.name = ptr::null();
        assert!(unsafe { admit_catalog(&descriptor) }.is_none());
        assert!(unsafe { admit_catalog(ptr::null()) }.is_none());
        let misaligned = ptr::from_ref(&descriptor)
            .cast::<u8>()
            .wrapping_add(1)
            .cast::<Catalog>();
        assert!(!misaligned.is_aligned());
        // SAFETY: admission rejects the unaligned pointer before dereferencing it.
        assert!(unsafe { admit_catalog(misaligned) }.is_none());
        assert!(read_models(Path::new("/missing/librptadv_hamlib_adapter.so.1")).is_none());
    }

    #[test]
    fn rig_control_options_handles_unusable_provider_names() {
        unsafe extern "C" fn read(index: usize, name: *mut ModelName) -> i32 {
            match index {
                0 => 1,
                1 => 0,
                _ => {
                    // SAFETY: the controller lends a writable result record.
                    unsafe {
                        name.write(ModelName {
                            data: b"Kenwood TM-V71".as_ptr(),
                            size: usize::MAX,
                        });
                    }
                    0
                }
            }
        }

        assert_eq!(read_model_name(read, 0), None);
        assert_eq!(read_model_name(read, 1), None);
        assert_eq!(read_model_name(read, 2), None);
    }

    #[test]
    fn rig_control_options_prefers_serial_aliases_and_lists_parallel_ports() {
        struct TemporaryDirectory(PathBuf);
        impl Drop for TemporaryDirectory {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let temporary = std::process::Command::new("mktemp")
            .arg("-d")
            .output()
            .unwrap();
        assert!(temporary.status.success());
        let temporary =
            TemporaryDirectory(String::from_utf8(temporary.stdout).unwrap().trim().into());
        let root = temporary.0.as_path();
        for directory in ["serial/by-id", "serial/by-path"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        for candidate in [
            "ttyUSB0",
            "ttyACM0",
            "ttyAMA0",
            "ttyS0",
            "serial0",
            "tty999",
            "parport0",
            "parport1",
            "parport2",
            "lp0",
            "parport-aux",
            "serial/by-id/USB-Serial",
            "serial/by-id/missing",
            "serial/by-path/usb-port0",
            "serial/by-path/usb-port1",
        ] {
            fs::write(root.join(candidate), []).unwrap();
        }
        // A Unix inventory can also contain names that cannot be exported as JSON strings.
        use std::os::unix::ffi::OsStrExt;
        fs::write(root.join(std::ffi::OsStr::from_bytes(b"ttyUSB\xff")), []).unwrap();
        let result = serial_choices(root, |candidate| {
            let leaf = candidate.strip_prefix(root).unwrap().to_str().unwrap();
            let target = match leaf {
                "serial/by-id/USB-Serial" | "serial/by-path/usb-port0" => "ttyUSB0",
                "serial/by-path/usb-port1" => "ttyACM0",
                "serial0" => "ttyAMA0",
                "serial/by-id/missing" | "tty999" => return None,
                target => target,
            };
            Some(root.join(target))
        });
        assert_eq!(
            result,
            [
                "serial/by-id/USB-Serial",
                "serial/by-path/usb-port1",
                "serial0",
                "ttyS0"
            ]
            .map(|path| root.join(path).to_str().unwrap().to_owned())
        );
        let result = parallel_choices(root, |candidate| !candidate.ends_with("parport1"));
        assert_eq!(
            result,
            ["parport0", "parport2"].map(|path| root.join(path).to_str().unwrap().to_owned())
        );
        // Exercise the same filesystem checks that qualify installed device nodes.
        let root = root.canonicalize().unwrap();
        fs::create_dir(root.join("pts")).unwrap();
        fs::write(root.join("pts/0"), []).unwrap();
        for (alias, target) in [
            ("serial/by-id/removed", "ttyUSB9"),
            ("serial/by-id/numbered", "ttyUSB0"),
            ("serial/by-path/unnumbered", "tty999"),
            ("serial/by-path/nested", "pts/0"),
            ("parport3", "parport0"),
        ] {
            std::os::unix::fs::symlink(root.join(target), root.join(alias)).unwrap();
        }
        assert!(serial_devices_at(&root).is_empty());
        assert!(parallel_devices_at(&root).is_empty());
    }
}
