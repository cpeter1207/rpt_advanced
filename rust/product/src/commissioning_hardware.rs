//! Non-owning physical audio discovery through the same ALSA/HID providers as native radio.
use crate::{abi, site::backends};
use rpt_advanced_core::runtime::RuntimeError;
use serde::Serialize;
use std::{
    ffi::{CStr, CString, c_char},
    mem::{offset_of, size_of, size_of_val},
    path::Path,
};

const AUDIO_ABI: u32 = 2;
const VOLUME: u32 = 1; // RPTADV_AUDIO_CM119_MIXER_PATH_VOLUME
const DEFAULT_CHANNELS: u32 = 1;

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

/// One audio pair verified against the discovered CM119 HID topology.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AudioInterface {
    /// Exact native device selector on this node, independent of volatile ALSA indexes.
    pub device_identifier: String,
    /// Canonical USB audio interface component from the selected card.
    pub usb_interface_path: String,
    /// USB serial when provided by the physical device.
    pub serial: Option<String>,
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

fn usb_match(
    topology: &str,
    value: &abi::rptadv_audio_usb_device_match,
    playback_channels: u32,
) -> Option<AudioInterface> {
    if value.abi_version != AUDIO_ABI || value.struct_size as usize != size_of_val(value) {
        return None;
    }
    let path = component(&value.usb_interface_path)?;
    let (device, _) = path.split_once(':')?;
    if topology != device {
        return None;
    }
    Some(AudioInterface {
        device_identifier: topology.to_owned(),
        usb_interface_path: path,
        serial: component(&value.usb_serial).filter(|serial| !serial.is_empty()),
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
        paths.tx_playback_path_count = 2;
        assert!(mixer_paths(&paths).dac_b_gain);
        paths.tx_playback_paths[0].capabilities = 0;
        assert!(!mixer_paths(&paths).dac_a_gain);
        paths.tx_playback_path_count = u32::MAX;
        assert_eq!(mixer_paths(&paths), MixerCapabilities::default());
    }
}
