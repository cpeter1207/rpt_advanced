//! Non-owning physical audio discovery through the same ALSA/HID providers as native radio.
use crate::{abi, site::backends};
use rpt_advanced_core::runtime::RuntimeError;
use serde::Serialize;
use std::{
    ffi::{CStr, CString, c_char},
    fs::{self, OpenOptions},
    io::Read,
    mem::{offset_of, size_of, size_of_val},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

const AUDIO_ABI: u32 = 2;
const VOLUME: u32 = 1; // RPTADV_AUDIO_CM119_MIXER_PATH_VOLUME
const DEFAULT_CHANNELS: u32 = 1;
const MAX_USB_ATTRIBUTE_BYTES: usize = 256;

/// Resolved physical endpoints for the requested channel layout. Indexes are
/// observational and are resolved again before acquiring the radio.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AudioPair {
    /// ALSA card providing the exact pair.
    pub alsa_card_index: u32,
    /// Host PortAudio capture device index.
    pub capture_index: u32,
    /// Host PortAudio playback device index.
    pub playback_index: u32,
    /// Physical channels requested for capture.
    pub input_channels: u32,
    /// Physical channels requested for playback.
    pub output_channels: u32,
}

/// Writable semantic mixer paths the selected CM119 actually exposes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MixerCapabilities {
    /// The capture ADC path has a volume control.
    pub adc_gain: bool,
    /// The first playback path has a volume control.
    pub dac_a_gain: bool,
    /// The second playback path has a volume control.
    pub dac_b_gain: bool,
}

/// Descriptors reported by the USB device behind the verified ALSA card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UsbIdentity {
    /// USB vendor ID, as reported by the device.
    pub vendor_id: u16,
    /// USB product ID, as reported by the device.
    pub product_id: u16,
    /// Optional, bounded USB manufacturer descriptor.
    pub manufacturer: Option<String>,
    /// Optional, bounded USB product descriptor.
    pub product: Option<String>,
}

/// One audio pair verified against the discovered CM119 HID topology.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AudioInterface {
    /// Exact native device selector on this node, independent of volatile ALSA indexes.
    pub device_identifier: String,
    /// Canonical USB audio interface component from the selected card.
    pub usb_interface_path: String,
    /// USB serial when provided by the physical device.
    pub serial: Option<String>,
    /// Passive USB identity evidence for this exact ALSA device.
    pub identity: Option<UsbIdentity>,
    /// Verified capture and playback pair.
    pub audio: AudioPair,
    /// Mixer capabilities reported for the same USB interface.
    pub mixers: MixerCapabilities,
}

type AudioProvider = backends::Provider<abi::rptadv_audio_adapter_descriptor>;

fn audio_provider() -> Result<AudioProvider, RuntimeError> {
    // SAFETY: Load only this fixed installed provider and copy its published
    // descriptor prefix through the exact-ALSA resolver.
    let provider: AudioProvider = unsafe {
        backends::Provider::open_sized(
            Path::new("librptadv_portaudio_alsa_adapter.so.2"),
            b"rptadv_portaudio_alsa_adapter_descriptor",
            offset_of!(
                abi::rptadv_audio_adapter_descriptor,
                stream_create_with_output_timing
            ),
        )?
    };
    let table = &provider.table;
    if table.abi_version != AUDIO_ABI || table.capability_name.is_null() {
        return Err(RuntimeError::Unavailable);
    }
    // SAFETY: The loaded adapter retains its static, terminated ABI name.
    if unsafe { CStr::from_ptr(table.capability_name) } != c"rptadv.portaudio-alsa-audio" {
        return Err(RuntimeError::Unavailable);
    }
    Ok(provider)
}

fn pair(
    value: &abi::rptadv_audio_usb_device_selection,
    input_channels: u32,
    output_channels: u32,
) -> Option<AudioPair> {
    if value.abi_version != AUDIO_ABI || value.struct_size as usize != size_of_val(value) {
        return None;
    }
    Some(AudioPair {
        alsa_card_index: value.alsa_card_index,
        capture_index: value.input_device_index.try_into().ok()?,
        playback_index: value.output_device_index.try_into().ok()?,
        input_channels,
        output_channels,
    })
}

fn component<const N: usize>(field: &[c_char; N]) -> Option<String> {
    let bytes = field.map(|element| element.to_ne_bytes()[0]);
    Some(
        CStr::from_bytes_until_nul(&bytes)
            .ok()?
            .to_str()
            .ok()?
            .to_owned(),
    )
}

fn usb_interface_device(name: &str) -> Option<&str> {
    let (device, interface) = name.split_once(':')?;
    let (bus, route) = device.split_once('-')?;
    let (configuration, number) = interface.split_once('.')?;
    let digits = |value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    (digits(bus) && route.split('.').all(digits) && digits(configuration) && digits(number))
        .then_some(device)
}

fn usb_attribute(device: &Path, name: &str) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(device.join(name))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut value = String::new();
    file.take((MAX_USB_ATTRIBUTE_BYTES + 1) as u64)
        .read_to_string(&mut value)
        .ok()?;
    if value.len() > MAX_USB_ATTRIBUTE_BYTES {
        return None;
    }
    let text = value.trim_end_matches(['\r', '\n']).trim_matches(' ');
    (!text.is_empty()
        && !text.chars().any(|character| {
            character.is_control()
                || matches!(character, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }))
    .then(|| text.to_owned())
}

fn usb_identity(
    sysfs: &Path,
    topology: &str,
    usb_interface: &str,
    card: u32,
) -> Option<UsbIdentity> {
    if usb_interface_device(usb_interface)? != topology {
        return None;
    }
    let bus = sysfs.join("bus/usb/devices");
    let device = fs::canonicalize(bus.join(topology)).ok()?;
    let interface = fs::canonicalize(bus.join(usb_interface)).ok()?;
    let sound = fs::canonicalize(sysfs.join(format!("class/sound/card{card}/device"))).ok()?;
    let nearest_interface = sound.ancestors().find(|path| {
        path.file_name()
            .and_then(|name| usb_interface_device(name.to_str()?))
            .is_some()
    })?;
    // Bind descriptors to the direct parent of the card's nearest USB interface.
    // Never borrow identity from an upstream hub, sibling interface, or a reused card number.
    if device.file_name()?.to_str()? != topology
        || interface.file_name()?.to_str()? != usb_interface
        || interface.parent()? != device
        || nearest_interface != interface
        || !device.starts_with(fs::canonicalize(sysfs.join("devices")).ok()?)
    {
        return None;
    }
    let id = |name| {
        let text = usb_attribute(&device, name)?;
        if text.len() != 4 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        u16::from_str_radix(&text, 16).ok()
    };
    Some(UsbIdentity {
        vendor_id: id("idVendor")?,
        product_id: id("idProduct")?,
        manufacturer: usb_attribute(&device, "manufacturer"),
        product: usb_attribute(&device, "product"),
    })
}

fn usb_match(
    topology: &str,
    value: &abi::rptadv_audio_usb_device_match,
    playback_channels: u32,
) -> Option<AudioInterface> {
    if value.abi_version != AUDIO_ABI || value.struct_size as usize != size_of_val(value) {
        return None;
    }
    let path = component(&value.usb_interface_path)?;
    if usb_interface_device(&path)? != topology {
        return None;
    }
    Some(AudioInterface {
        device_identifier: topology.to_owned(),
        usb_interface_path: path,
        serial: component(&value.usb_serial).filter(|serial| !serial.is_empty()),
        identity: None,
        audio: pair(&value.selection, DEFAULT_CHANNELS, playback_channels)?,
        mixers: MixerCapabilities::default(),
    })
}

fn mixer_paths(value: &abi::rptadv_audio_cm119_mixer_paths) -> MixerCapabilities {
    if value.abi_version != AUDIO_ABI || value.struct_size as usize != size_of_val(value) {
        return MixerCapabilities::default();
    }
    let Some(receive) = value
        .rx_capture_paths
        .get(..value.rx_capture_path_count as usize)
    else {
        return MixerCapabilities::default();
    };
    let Some(playback) = value
        .tx_playback_paths
        .get(..value.tx_playback_path_count as usize)
    else {
        return MixerCapabilities::default();
    };
    let volume = |path: &abi::rptadv_audio_cm119_mixer_path| path.capabilities & VOLUME != 0;
    // The native CM119 owner admits its mixer bank only with both TX paths and
    // an openable RX bank. An incomplete bank cannot service individual controls.
    let complete = !receive.is_empty()
        && receive.iter().all(volume)
        && playback.len() == 2
        && playback.iter().all(volume);
    MixerCapabilities {
        adc_gain: complete,
        dac_a_gain: complete,
        dac_b_gain: complete,
    }
}

/// Probe discovered CM119 HID interfaces for exact capture/playback pairs
/// with their available mixer controls. No stream or PTT line is acquired.
pub fn inventory() -> Result<Vec<AudioInterface>, RuntimeError> {
    let provider = audio_provider()?;
    let select = provider
        .table
        .usb_device_select
        .ok_or(RuntimeError::Unavailable)?;
    let mixers = provider.table.cm119_mixer_paths_resolve;
    Ok(backends::sound_chip_devices()
        .into_iter()
        .filter_map(|topology| {
            let selector = CString::new(topology.as_str()).ok()?;
            let mut request = abi::rptadv_audio_usb_device_selector {
                struct_size: size_of::<abi::rptadv_audio_usb_device_selector>() as u32,
                selection_policy: 0, // exact
                device_identifier: selector.as_ptr(),
                usb_serial: std::ptr::null(),
                input_device_channels: DEFAULT_CHANNELS,
                output_device_channels: 2,
            };
            // SAFETY: Initialized caller-sized POD is lent only for this query.
            let mut matched: abi::rptadv_audio_usb_device_match = unsafe { std::mem::zeroed() };
            matched.struct_size = size_of_val(&matched) as u32;
            if unsafe { select(&request, &mut matched) } != 0 {
                request.output_device_channels = DEFAULT_CHANNELS;
                matched.struct_size = size_of_val(&matched) as u32;
                if unsafe { select(&request, &mut matched) } != 0 {
                    return None;
                }
            }
            let mut interface = usb_match(&topology, &matched, request.output_device_channels)?;
            interface.identity = usb_identity(
                Path::new("/sys"),
                &interface.device_identifier,
                &interface.usb_interface_path,
                interface.audio.alsa_card_index,
            );
            if let Some(probe) = mixers {
                let native_path = CString::new(interface.usb_interface_path.as_str()).ok()?;
                // SAFETY: Initialized caller-sized POD and the borrowed selector
                // remain available for the duration of this read-only call.
                let mut paths: abi::rptadv_audio_cm119_mixer_paths = unsafe { std::mem::zeroed() };
                paths.struct_size = size_of_val(&paths) as u32;
                if unsafe { probe(native_path.as_ptr(), &mut paths) } == 0 {
                    interface.mixers = mixer_paths(&paths);
                }
            }
            Some(interface)
        })
        .collect())
}

/// Resolve one explicit native ALSA selector and channel layout. Capability is
/// restricted to audio; additional signaling requires its own configured provider.
pub fn resolve_manual(
    identifier: &str,
    input_channels: u32,
    output_channels: u32,
) -> Result<AudioPair, RuntimeError> {
    let provider = audio_provider()?;
    let resolve = provider
        .table
        .alsa_device_resolve
        .ok_or(RuntimeError::Unavailable)?;
    let name = CString::new(identifier).map_err(|_| RuntimeError::Rejected)?;
    // SAFETY: The provider borrows the complete strings and writable POD only
    // for the synchronous exact endpoint lookup.
    let mut value: abi::rptadv_audio_usb_device_selection = unsafe { std::mem::zeroed() };
    value.struct_size = size_of_val(&value) as u32;
    if unsafe { resolve(name.as_ptr(), input_channels, output_channels, &mut value) } != 0 {
        return Err(RuntimeError::Unavailable);
    }
    pair(&value, input_channels, output_channels).ok_or(RuntimeError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink, path::PathBuf, process::Command};

    struct Sysfs(PathBuf);

    impl Sysfs {
        fn fixture() -> Self {
            let directory = Command::new("mktemp").arg("-d").output().unwrap();
            assert!(directory.status.success());
            let root = PathBuf::from(String::from_utf8(directory.stdout).unwrap().trim());
            for directory in [
                "bus/usb/devices",
                "class/sound/card2",
                "devices/usb1/1-2/1-2:1.0/sound",
                "devices/usb1/1-3/1-3:1.0",
            ] {
                fs::create_dir_all(root.join(directory)).unwrap();
            }
            for (symlink_name, target) in [
                ("bus/usb/devices/1-2", "devices/usb1/1-2"),
                ("bus/usb/devices/1-2:1.0", "devices/usb1/1-2/1-2:1.0"),
                ("class/sound/card2/device", "devices/usb1/1-2/1-2:1.0/sound"),
            ] {
                symlink(root.join(target), root.join(symlink_name)).unwrap();
            }
            let fixture = Self(root);
            fixture.write("idVendor", b"0d8c\n");
            fixture.write("idProduct", b"0013\n");
            fixture
        }

        fn write(&self, name: &str, value: &[u8]) {
            fs::write(self.0.join("devices/usb1/1-2").join(name), value).unwrap();
        }
    }

    impl Drop for Sysfs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn audio_provider_rejects_an_incompatible_abi_or_capability() {
        const CHILD: &str = "RPTADV_TEST_AUDIO_DESCRIPTOR_CHILD";
        const MODE: &str = "RPTADV_TEST_COMMISSIONING_AUDIO";
        if std::env::var_os(CHILD).is_some() {
            let expected = if std::env::var(MODE).as_deref() == Ok("old-abi") {
                RuntimeError::Preparation
            } else {
                RuntimeError::Unavailable
            };
            assert!(matches!(audio_provider(), Err(error) if error == expected));
            return;
        }

        let scratch = Sysfs::fixture();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/managed_station_fixture/audio.c");
        let library = scratch.0.join("librptadv_portaudio_alsa_adapter.so.2");
        let compiled = Command::new("cc")
            .args([
                "-std=c11", "-shared", "-fPIC", "-pthread", "-Wall", "-Wextra", "-Werror",
            ])
            .arg(source)
            .arg("-o")
            .arg(library)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let previous = std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
        let library_path =
            std::env::join_paths(std::iter::once(scratch.0.clone()).chain(
                std::env::split_paths(&previous).filter(|path| !path.as_os_str().is_empty()),
            ))
            .unwrap();
        for mode in [
            "old-abi",
            "wrong-abi",
            "missing-capability",
            "wrong-capability",
        ] {
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "commissioning_hardware::tests::audio_provider_rejects_an_incompatible_abi_or_capability"])
                .env(CHILD, "1")
                .env(MODE, mode)
                .env("LD_LIBRARY_PATH", &library_path)
                .status()
                .unwrap();
            assert!(status.success(), "audio ABI variant {mode}");
        }
    }

    #[test]
    fn usb_identity_preserves_generic_and_branded_descriptors_as_evidence() {
        let sysfs = Sysfs::fixture();
        sysfs.write("manufacturer", b"C-Media Electronics Inc.\n");
        sysfs.write("product", b"USB Audio Device\n");
        let generic = usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2).unwrap();
        assert_eq!((generic.vendor_id, generic.product_id), (0x0d8c, 0x0013));
        assert_eq!(
            generic.manufacturer.as_deref(),
            Some("C-Media Electronics Inc.")
        );
        assert_eq!(generic.product.as_deref(), Some("USB Audio Device"));

        sysfs.write("manufacturer", b"Masters Communications\n");
        sysfs.write("product", b"RA-35\n");
        let branded = usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2).unwrap();
        assert_eq!(
            (branded.vendor_id, branded.product_id),
            (generic.vendor_id, generic.product_id)
        );
        assert_eq!(
            branded.manufacturer.as_deref(),
            Some("Masters Communications")
        );
        assert_eq!(branded.product.as_deref(), Some("RA-35"));
    }

    #[test]
    fn usb_identity_requires_the_same_audio_interface_and_bounds_optional_strings() {
        let sysfs = Sysfs::fixture();
        assert!(usb_identity(&sysfs.0, "1-3", "1-2:1.0", 2).is_none());
        assert!(usb_identity(&sysfs.0, "1-2", "../1-2:1.0", 2).is_none());
        assert!(usb_identity(&sysfs.0, "1-2", "1-2:1.0", 3).is_none());
        let card = sysfs.0.join("class/sound/card2/device");
        fs::remove_file(&card).unwrap();
        symlink(sysfs.0.join("devices/usb1/1-3/1-3:1.0"), &card).unwrap();
        assert!(usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2).is_none());
        fs::remove_file(&card).unwrap();
        symlink(sysfs.0.join("devices/usb1/1-2/1-2:1.0"), &card).unwrap();
        sysfs.write("manufacturer", b"one\ntwo\n");
        sysfs.write("product", &[b'x'; 1024]);
        let safe = usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2).unwrap();
        assert_eq!(safe.manufacturer, None);
        assert_eq!(safe.product, None);
        sysfs.write("idProduct", b"+013\n");
        assert!(usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2).is_none());
    }

    #[test]
    fn usb_identity_requires_regular_attributes_without_following_symlinks() {
        let sysfs = Sysfs::fixture();
        let device = sysfs.0.join("devices/usb1/1-2");
        fs::create_dir(device.join("product")).unwrap();
        symlink(device.join("idVendor"), device.join("manufacturer")).unwrap();

        let identity = usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2).unwrap();
        assert_eq!((identity.vendor_id, identity.product_id), (0x0d8c, 0x0013));
        assert_eq!((identity.manufacturer, identity.product), (None, None));

        fs::remove_file(device.join("idProduct")).unwrap();
        symlink(device.join("idVendor"), device.join("idProduct")).unwrap();
        assert!(usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2).is_none());
    }

    #[test]
    fn usb_identity_rejects_aliased_topology_components_and_external_device_paths() {
        for (device, interface) in [
            ("devices/usb1/unrelated", "devices/usb1/unrelated/1-2:1.0"),
            ("devices/usb1/1-2", "devices/usb1/1-2/1-2:1.1"),
            ("devices/usb1/1-2", "devices/usb1/1-3/1-2:1.0"),
            ("legacy/usb1/1-2", "legacy/usb1/1-2/1-2:1.0"),
        ] {
            let sysfs = Sysfs::fixture();
            fs::create_dir_all(sysfs.0.join(interface)).unwrap();
            fs::create_dir_all(sysfs.0.join(device)).unwrap();
            fs::write(sysfs.0.join(device).join("idVendor"), b"0d8c\n").unwrap();
            fs::write(sysfs.0.join(device).join("idProduct"), b"0013\n").unwrap();
            for (name, target) in [
                ("bus/usb/devices/1-2", device),
                ("bus/usb/devices/1-2:1.0", interface),
                ("class/sound/card2/device", interface),
            ] {
                let path = sysfs.0.join(name);
                fs::remove_file(&path).unwrap();
                symlink(sysfs.0.join(target), path).unwrap();
            }
            assert!(
                usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2).is_none(),
                "{interface}"
            );
        }
    }

    #[test]
    fn usb_discovery_accepts_only_numbered_topology_components_and_bounded_attributes() {
        assert_eq!(usb_interface_device("1-2.3:1.0"), Some("1-2.3"));
        for invalid in ["-2:1.0", "1-2.:1.0", "1-2:x.0", "1-2:1.x"] {
            assert_eq!(usb_interface_device(invalid), None, "{invalid}");
        }
        let sysfs = Sysfs::fixture();
        sysfs.write("manufacturer", b" \n");
        assert_eq!(
            usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2)
                .unwrap()
                .manufacturer,
            None
        );
        sysfs.write("idProduct", b"013\n");
        assert!(usb_identity(&sysfs.0, "1-2", "1-2:1.0", 2).is_none());
    }

    #[test]
    fn usb_pair_requires_both_native_directions_and_the_selected_hid_topology() {
        let mut matched: abi::rptadv_audio_usb_device_match = unsafe { std::mem::zeroed() };
        matched.struct_size = size_of_val(&matched) as u32;
        matched.abi_version = 2;
        for (target, byte) in matched.usb_interface_path.iter_mut().zip(b"1-2:1.0") {
            *target = *byte as std::ffi::c_char;
        }
        for (target, byte) in matched.usb_serial.iter_mut().zip(b"example") {
            *target = *byte as std::ffi::c_char;
        }
        matched.selection = abi::rptadv_audio_usb_device_selection {
            struct_size: size_of::<abi::rptadv_audio_usb_device_selection>() as u32,
            abi_version: 2,
            alsa_card_index: 2,
            input_device_index: 6,
            output_device_index: 7,
        };

        let identified = usb_match("1-2", &matched, 2).unwrap();
        assert_eq!(identified.usb_interface_path, "1-2:1.0");
        assert_eq!(identified.serial.as_deref(), Some("example"));
        assert_eq!(
            identified.audio,
            AudioPair {
                alsa_card_index: 2,
                capture_index: 6,
                playback_index: 7,
                input_channels: 1,
                output_channels: 2,
            }
        );
        assert!(usb_match("1-3", &matched, 2).is_none());
        matched.selection.output_device_index = -1;
        assert!(usb_match("1-2", &matched, 2).is_none());
        matched.selection.output_device_index = 7;
        matched.selection.input_device_index = -1;
        assert!(usb_match("1-2", &matched, 2).is_none());
        matched.selection.input_device_index = 6;
        matched.usb_serial.fill(0);
        let mono = usb_match("1-2", &matched, 1).unwrap();
        assert_eq!(mono.audio.output_channels, 1);
        assert_eq!(mono.serial, None);

        matched.selection.struct_size -= 1;
        assert!(usb_match("1-2", &matched, 1).is_none());
        matched.selection.struct_size += 1;
        matched.selection.abi_version -= 1;
        assert!(usb_match("1-2", &matched, 1).is_none());
        matched.selection.abi_version += 1;
        matched.struct_size -= 1;
        assert!(usb_match("1-2", &matched, 1).is_none());
        matched.struct_size += 1;
        matched.abi_version -= 1;
        assert!(usb_match("1-2", &matched, 1).is_none());
    }

    #[test]
    fn mixer_capability_follows_the_exact_available_volume_paths() {
        let mut paths: abi::rptadv_audio_cm119_mixer_paths = unsafe { std::mem::zeroed() };
        paths.struct_size = size_of_val(&paths) as u32;
        paths.abi_version = 2;
        paths.rx_capture_path_count = 1;
        paths.rx_capture_paths[0].capabilities = VOLUME;
        paths.tx_playback_path_count = 1;
        paths.tx_playback_paths[0].capabilities = VOLUME;
        paths.tx_playback_paths[1].capabilities = VOLUME;
        assert_eq!(mixer_paths(&paths), MixerCapabilities::default());
        paths.tx_playback_path_count = 2;
        assert_eq!(
            mixer_paths(&paths),
            MixerCapabilities {
                adc_gain: true,
                dac_a_gain: true,
                dac_b_gain: true
            }
        );
        paths.rx_capture_path_count = 0;
        assert_eq!(mixer_paths(&paths), MixerCapabilities::default());
        paths.rx_capture_path_count = u32::MAX;
        assert_eq!(mixer_paths(&paths), MixerCapabilities::default());
        paths.rx_capture_path_count = 1;
        paths.rx_capture_paths[0].capabilities = 0;
        assert_eq!(mixer_paths(&paths), MixerCapabilities::default());
        paths.rx_capture_paths[0].capabilities = VOLUME;
        paths.tx_playback_paths[0].capabilities = 0;
        assert!(!mixer_paths(&paths).dac_a_gain);
        paths.tx_playback_path_count = u32::MAX;
        assert_eq!(mixer_paths(&paths), MixerCapabilities::default());
        paths.tx_playback_path_count = 2;
        paths.tx_playback_paths[0].capabilities = VOLUME;
        paths.struct_size -= 1;
        assert_eq!(mixer_paths(&paths), MixerCapabilities::default());
        paths.struct_size += 1;
        paths.abi_version -= 1;
        assert_eq!(mixer_paths(&paths), MixerCapabilities::default());
    }
}
