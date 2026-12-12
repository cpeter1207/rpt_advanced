//! Translate resolved modular controls to the released USBRadioPlus and radio SDKs.
use super::{PreparationError, Result, abi};
use rpt_advanced_core::config::resources::profiles::radio::*;
use serde_json::json;
use std::{mem::size_of, ptr};

fn gain(db: f64) -> f32 {
    10.0f32.powf(db as f32 / 20.0)
}
fn route(r: OutputRoute) -> u32 {
    match r {
        OutputRoute::Disabled => 0,
        OutputRoute::Voice => 1,
        OutputRoute::Tone => 2,
        OutputRoute::Composite => 3,
        OutputRoute::AuxiliaryVoice => 4,
    }
}
fn rejected(field: &'static str) -> PreparationError {
    PreparationError::Unsupported(field)
}
pub(super) fn radio(p: &RadioPortProfile) -> Result<abi::rptadv_radio_session_config> {
    // SAFETY: this C record contains only integer and IEEE floating-point scalars and arrays.
    let mut r: abi::rptadv_radio_session_config = unsafe { std::mem::zeroed() };
    r.struct_size = size_of::<abi::rptadv_radio_session_config>() as u32;
    r.abi_version = 5;
    // The lifecycle replaces generation and frame limits with its admitted arguments.
    r.native_sample_rate_hz = 48000;
    r.interleaved_channels = 2;
    r.publication_interval_ms = p.general.status_snapshot_interval_ms;
    r.receive_input_gain = if p.rx_audio.enabled {
        gain(p.rx_audio.input_gain_db)
    } else {
        0.0
    };
    let rx = &p.signals.rx;
    let tx = &p.signals.tx;
    r.tx_settle_grace_ms = u64::from(tx.settle_grace_ms);
    let sq = &rx.squelch;
    r.receive.noise_filter_profile = u32::from(sq.noise_filter == NoiseFilter::Alternate);
    r.receive.squelch_open_level = (999 - sq.level) * 32767 / 1000;
    r.receive.squelch_hysteresis = sq.hysteresis;
    r.receive.ctcss_decoder_gain = gain(rx.ctcss.gain_db);
    r.receive.vad_mode = if !rx.vad_enabled {
        0
    } else {
        match rx.vad_mode {
            VadMode::Kerchunk => 1,
            VadMode::Continuous => 2,
        }
    };
    r.receive.vad_hang_ms = rx.vad_hang_ms;
    r.receive.vad_external_delay = 1;
    r.qualification.carrier_source = if !sq.enabled {
        8
    } else {
        match (sq.binding.source, sq.binding.inverted) {
            (SignalSource::Dsp, false) => 1,
            (SignalSource::SoundChipGpio, false) => 3,
            (SignalSource::SoundChipGpio, true) => 4,
            (SignalSource::Parallel, _) => 5,
            (SignalSource::Serial | SignalSource::KeyDown, _) => 7,
            _ => return Err(rejected("carrier_source")),
        }
    };
    r.qualification.advanced_transport = 1;
    r.qualification.radio_duplex = u32::from(p.general.full_duplex());
    r.qualification.rx_on_delay_blocks = rx.on_delay_blocks;
    r.qualification.tx_off_delay_blocks = tx.off_delay_blocks;
    let tone = &rx.ctcss;
    r.qualification.subaudible_override = u32::from(tone.override_enabled);
    if tone.enabled {
        r.qualification.subaudible_source = match (tone.binding.source, tone.binding.inverted) {
            (SignalSource::Dsp, false) => 3,
            (SignalSource::SoundChipGpio, false) => 1,
            (SignalSource::SoundChipGpio, true) => 2,
            (SignalSource::Parallel, _) => 4,
            (SignalSource::Serial, _) => 6,
            _ => return Err(rejected("receive_source")),
        };
        if tone.binding.source == SignalSource::Dsp {
            r.receive.ctcss_enabled = 1;
            r.receive.ctcss_relax = u32::from(tone.relaxed);
            for &hz in &tone.tones.ordered {
                r.receive.ctcss_tone_mask |=
                    1 << Tones::native_index(hz).ok_or_else(|| rejected("tones_hz"))?;
            }
        }
    } else if rx.dcs.enabled {
        if rx.dcs.source != SignalSource::Dsp {
            return Err(rejected("receive_source"));
        }
        r.qualification.subaudible_source = 3;
        r.receive.dcs_enabled = 1;
        r.receive.dcs_code = i32::from(rx.dcs.code.code);
        r.receive.dcs_inverted = u32::from(rx.dcs.code.inverted);
    }
    let t = &mut r.transmit;
    t.tx_settle_time_ms = tx.settle_ms as i32;
    t.receiver_blanking_ms = tx.rx_blanking_ms as i32;
    t.output_a_route = route(p.tx_audio.routes[0]);
    t.output_b_route = route(p.tx_audio.routes[1]);
    t.output_a_tone_gain = 1.0;
    t.output_b_tone_gain = 1.0;
    t.tone_off_mode = match tx.ctcss.turnoff {
        TurnoffMode::None => 0,
        TurnoffMode::PhaseShift => 1,
        TurnoffMode::ToneRemove => 2,
        TurnoffMode::TailTone => 3,
    };
    let tone = &tx.ctcss;
    if tone.enabled && tone.source == SignalSource::Dsp {
        t.ctcss_transmit_enabled = 1;
        t.default_ctcss_frequency_tenths_hz = i32::from(tone.tones.frequency);
        t.ctcss_peak = gain(tone.level_dbfs);
        t.ctcss_turnoff_duration_ms = tone.duration_ms as i32;
        t.ctcss_turnoff_phase_shift_degrees = tone.phase_shift_degrees;
        t.ctcss_turnoff_tail_tone_hz = tone.tail_tone_hz;
        for (&rx, &tx) in rx.ctcss.tones.ordered.iter().zip(&tone.tones.ordered) {
            t.mapped_ctcss_frequency_tenths_hz
                [Tones::native_index(rx).ok_or_else(|| rejected("tones_hz"))?] = i32::from(tx);
        }
    } else if tx.dcs.enabled && tx.dcs.source == SignalSource::Dsp {
        t.dcs_transmit_enabled = 1;
        t.dcs_code = i32::from(tx.dcs.code.code);
        t.dcs_inverted = u32::from(tx.dcs.code.inverted);
        t.dcs_peak = gain(tx.dcs.level_dbfs);
        t.dcs_turnoff_enabled = u32::from(tx.dcs.turnoff_enabled);
        t.dcs_turnoff_duration_ms = tx.dcs.duration_ms as i32;
    }
    Ok(r)
}
/// Construct the borrowed ABI record and consume all spans synchronously in the callback.
pub(super) fn with_request<T>(
    p: &RadioPortProfile,
    prefix: &str,
    call: impl FnOnce(&abi::UrpTypedPreparation) -> Result<T>,
) -> Result<T> {
    if p.remote.enabled && p.signals.tx.ptt.source == SignalSource::NoActuator {
        return Err(rejected("ptt_source"));
    }
    if !p.remote.enabled
        && ((p.signals.tx.ctcss.enabled
            && !matches!(
                p.signals.tx.ctcss.source,
                SignalSource::Dsp | SignalSource::External
            ))
            || (p.signals.tx.dcs.enabled
                && !matches!(
                    p.signals.tx.dcs.source,
                    SignalSource::Dsp | SignalSource::External
                )))
    {
        return Err(PreparationError::Unsupported("encode_source"));
    }
    let radio = radio(p)?;
    let a = &p.interface.audio;
    let g = &p.interface.gpio;
    // SAFETY: all-zero is valid for the C integer, float and pointer fields. Optional graph,
    // processing selector and unselected gain spans remain empty by ABI contract.
    let mut s: abi::UrpNativeStationConfig = unsafe { std::mem::zeroed() };
    s.struct_size = size_of::<abi::UrpNativeStationConfig>() as u32;
    s.abi_version = abi::URP_NATIVE_CONFIG_ABI_VERSION;
    s.radio = &radio;
    s.device_selection = u32::from(a.selection == DeviceSelection::Automatic);
    let span = |text: &str| -> Result<(*const u8, u32)> {
        Ok((
            if text.is_empty() {
                ptr::null()
            } else {
                text.as_ptr()
            },
            u32::try_from(text.len()).map_err(|_| PreparationError::Limit)?,
        ))
    };
    (s.device_identifier, s.device_identifier_length) = span(&a.device_identifier)?;
    (s.usb_serial, s.usb_serial_length) = span(&a.usb_serial)?;
    s.input_device_channels = a.input_device_channels;
    s.output_device_channels = a.output_device_channels;
    s.input_extra_buffer_ms = a.input_extra_buffer_ms;
    s.output_extra_buffer_ms = a.output_extra_buffer_ms;
    s.cm119_profile = match g.wiring_profile {
        WiringProfile::DudeUsb => 0,
        WiringProfile::SphUsb => 1,
        WiringProfile::Nhrc => 2,
        WiringProfile::Custom => 3,
    };
    s.ptt_inverted =
        u32::from(p.signals.tx.ptt.source != SignalSource::NoActuator && p.signals.tx.ptt.inverted);
    for (i, mode) in g.pins.iter().enumerate() {
        if *mode != GpioMode::Input {
            s.gpio_output_enable_mask |= 1 << i
        }
        if *mode == GpioMode::High {
            s.gpio_output_initial_mask |= 1 << i
        }
    }
    s.clip_led_mask = g.clip_led_pin.map_or(0, |n| 1 << (n - 1));
    s.hardware_gain_mask = u32::from(a.input_gain_db.is_some())
        | u32::from(a.output_a_gain_db.is_some()) << 1
        | u32::from(a.output_b_gain_db.is_some()) << 2;
    s.hardware_input_gain_db = a.input_gain_db.unwrap_or(0.0);
    s.hardware_output_a_gain_db = a.output_a_gain_db.unwrap_or(0.0);
    s.hardware_output_b_gain_db = a.output_b_gain_db.unwrap_or(0.0);
    s.receive_deemphasis = u32::from(p.rx_audio.deemphasis.enabled);
    s.receive_deemphasis_corner_hz = p.rx_audio.deemphasis.corner_hz;
    s.receive_output_gain_db = p.rx_audio.output_gain_db as i32;
    s.transmit_preemphasis = u32::from(p.tx_audio.preemphasis.enabled);
    s.transmit_preemphasis_corner_hz = p.tx_audio.preemphasis.corner_hz;
    let settings = settings(p, prefix)?;
    let req = abi::UrpTypedPreparation {
        struct_size: size_of::<abi::UrpTypedPreparation>() as u32,
        abi_version: abi::URP_NATIVE_PHYSICAL_PREPARATION_ABI_VERSION,
        station: &s,
        settings: settings.as_ptr(),
        settings_length: settings.len() as u32,
    };
    call(&req)
}
fn settings(p: &RadioPortProfile, prefix: &str) -> Result<Vec<u8>> {
    let rx = &p.signals.rx;
    let tx = &p.signals.tx;
    let par = &p.interface.parallel;
    let output = par.outputs.map(|o| match o {
        ParallelOutput::Unassigned => None,
        ParallelOutput::High => Some("high"),
        ParallelOutput::Low => Some("low"),
        ParallelOutput::PushToTalk if p.signals.tx.ptt.source == SignalSource::Parallel => {
            Some("push_to_talk")
        }
        ParallelOutput::PushToTalk => None,
    });
    let input = par.inputs.map(|i| match i {
        ParallelInput::Unassigned => None,
        ParallelInput::Carrier => Some("carrier"),
        ParallelInput::Ctcss => Some("ctcss"),
        ParallelInput::Input => Some("input"),
    });
    let code =
        |c: DigitalCode| json!({"value":c.code,"polarity":if c.inverted{"inverted"}else{"normal"}});
    let mut root = serde_json::to_value(&p.processing).map_err(|_| PreparationError::Limit)?;
    if p.tx_audio.preemphasis.enabled && p.processing.voice_telemetry.is_none() {
        // The fixed TX preemphasis stage runs in the typed voice graph. Keep
        // the rest of that graph neutral when no processing role was authored.
        root["voice_telemetry"] = json!({
            "enabled": false,
            "input_gain_db": 0.0,
            "output_gain_db": 0.0,
            "peak_limiter": {"enabled": false},
            "transmit_tail": {"bandpass_enabled": false}
        });
    }
    root["station"] = json!({
        "channel_enabled":p.metadata.enabled,"eeprom_enabled":p.interface.audio.eeprom_enabled,
        "parallel_port":{"device":par.device,"base_address":par.base_address,"output_assignments":output,"input_assignments":input},
        "receive":{"squelch_delay_ms":rx.squelch_delay_ms},
        "ctcss":{"receive_frequencies":rx.ctcss.tones.ordered,"transmit_frequencies":tx.ctcss.tones.ordered,
            "receive_relax":u32::from(rx.ctcss.relaxed),"transmit_default":tx.ctcss.tones.frequency,
            "transmit_peak_dbfs":tx.ctcss.level_dbfs,"phase_shift_degrees":tx.ctcss.phase_shift_degrees,
            "tail_duration_ms":tx.ctcss.duration_ms,"tail_frequency_hz":tx.ctcss.tail_tone_hz},
        "dcs":{"receive_code":code(rx.dcs.code),"transmit_code":code(tx.dcs.code),"turnoff_code_enabled":tx.dcs.turnoff_enabled,
            "turnoff_duration_ms":tx.dcs.duration_ms,"peak_dbfs":tx.dcs.level_dbfs},
        "diagnostics":{"status_publication_interval_ms":p.general.status_snapshot_interval_ms}
    });
    let invert_parallel = |enabled: bool, binding: &SignalBinding| {
        enabled && binding.source == SignalSource::Parallel && binding.inverted
    };
    root["physical"] = json!({
        "parallel_carrier_inverted": invert_parallel(rx.squelch.enabled, &rx.squelch.binding),
        "parallel_ctcss_inverted": invert_parallel(rx.ctcss.enabled, &rx.ctcss.binding),
    });
    if !p.remote.enabled {
        root["physical"]["ordinary"] = json!({
            "audio_source": if p.interface.audio.backend == AudioBackend::Alsa { "alsa" } else { "cm119" },
        });
        let actuator = match tx.ptt.source {
            SignalSource::SoundChipGpio => Some("usb"),
            SignalSource::Parallel => Some("parallel"),
            SignalSource::Serial => Some("serial"),
            SignalSource::Hamlib => Some("hamlib"),
            SignalSource::NoActuator => None,
            _ => return Err(rejected("ptt_source")),
        };
        if let Some(source) = actuator {
            root["physical"]["ordinary"]["ptt_source"] = json!(source);
        }
    }
    if !p.remote.enabled && tx.ptt.source == SignalSource::Hamlib {
        let control = &p.remote;
        root["physical"]["hamlib"] = json!({
            "model": control.hamlib_model.as_deref().ok_or_else(|| rejected("hamlib_model"))?,
            "options": control.hamlib_options, "timeout_ms": control.timeout_ms,
            "retries": control.retries, "timeout_retries": control.timeout_retries, "poll_interval_ms": control.poll_interval_ms,
        });
    }
    let mask = |enabled: bool, binding: &SignalBinding| {
        if !enabled || binding.source != SignalSource::Serial {
            return 0u32;
        }
        // Native masks indexed by DB-9 pin. DCD=4, DTR/DSR=2, RTS/CTS=1, RI=8.
        const MODEM_BITS_BY_PIN: [u32; 10] = [0, 4, 0, 0, 2, 0, 2, 1, 1, 8];
        binding
            .pins
            .iter()
            .filter_map(|pin| MODEM_BITS_BY_PIN.get(usize::from(*pin)))
            .fold(0, |bits, line| bits | *line)
    };
    let carrier = mask(rx.squelch.enabled, &rx.squelch.binding);
    let tone = mask(rx.ctcss.enabled, &rx.ctcss.binding);
    let encoder = if tx.ctcss.enabled && tx.ctcss.source == SignalSource::External {
        Some(&tx.ctcss.output)
    } else if tx.dcs.enabled && tx.dcs.source == SignalSource::External {
        Some(&tx.dcs.output)
    } else {
        None
    }
    .map(|output| {
        output
            .as_ref()
            .ok_or_else(|| rejected("external_encode_output"))
    })
    .transpose()?;
    let encoder_mask = encoder.map_or(0, |b| mask(true, b));
    if !p.remote.enabled
        && let Some(binding) = encoder
    {
        let value = match (binding.source, binding.pins.as_slice()) {
            (SignalSource::SoundChipGpio, [n]) => json!({"usb":n}),
            (SignalSource::Parallel, [n]) => json!({"parallel":n}),
            (SignalSource::Serial, _) if encoder_mask != 0 => json!({"serial":encoder_mask}),
            _ => return Err(rejected("external_encode_output")),
        };
        root["physical"]["ordinary"]["external_encode_output"] = value;
        root["physical"]["ordinary"]["external_encode_inverted"] = json!(binding.inverted);
    }
    let ptt = mask(true, &tx.ptt);
    let outputs = ptt | encoder_mask;
    if carrier | tone | outputs != 0 {
        let serial = &p.interface.serial;
        root["physical"]["serial"] = json!({
            "path": serial.device.as_deref().ok_or_else(|| rejected("serial_device"))?,
            "baud": serial.baud_rate, "data_bits": serial.data_bits,
            "stop_half_bits": (serial.stop_bits * 2.0) as u32,
            "parity": match serial.parity {
                SerialParity::None => 0, SerialParity::Odd => 1, SerialParity::Even => 2,
                SerialParity::Mark => 3, SerialParity::Space => 4,
            },
            "outputs": outputs, "encoder": encoder_mask,
            "idle": (if tx.ptt.inverted {ptt} else {0}) | (if encoder.is_some_and(|b|b.inverted) {encoder_mask} else {0}),
            "carrier": carrier, "tone": tone,
            "carrier_inverted": carrier != 0 && rx.squelch.binding.inverted,
            "tone_inverted": tone != 0 && rx.ctcss.binding.inverted,
        });
    }
    if rx.squelch.enabled && rx.squelch.binding.source == SignalSource::KeyDown {
        root["physical"]["keyboard"] = json!({
            "device":p.interface.keyboard_device.as_deref().ok_or_else(||rejected("keyboard_device"))?,
            "carrier":rx.squelch.binding.scancode.ok_or_else(||rejected("scancode"))?,
            "carrier_inverted":rx.squelch.binding.inverted,
        });
    }
    if let Some(remote) = p.remote_settings(prefix) {
        root["remote"] = serde_json::to_value(remote).map_err(|_| PreparationError::Limit)?;
    }
    super::settings_bytes(&root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::station;
    use rpt_advanced_core::config::resources::candidate::ResourceKind;

    fn profile() -> RadioPortProfile {
        station::prepare(&[(station::LOCAL, "selected", json!({}))], &[])
            .runtime()
            .radio
            .port(station::LOCAL.parse().unwrap())
            .unwrap()
            .clone()
    }

    #[test]
    fn typed_station_rejects_roles_outside_the_native_signal_contract() {
        let mut station = profile();
        station.settings.signals.rx.squelch.enabled = true;
        station.settings.signals.rx.squelch.binding.source = SignalSource::Hamlib;
        assert!(matches!(
            radio(&station),
            Err(PreparationError::Unsupported("carrier_source"))
        ));

        station.settings.signals.rx.squelch.enabled = false;
        station.settings.signals.rx.ctcss.enabled = true;
        station.settings.signals.rx.ctcss.binding.source = SignalSource::KeyDown;
        assert!(matches!(
            radio(&station),
            Err(PreparationError::Unsupported("receive_source"))
        ));

        station.settings.signals.rx.ctcss.enabled = false;
        station.settings.remote.enabled = true;
        station.settings.signals.tx.ptt.source = SignalSource::NoActuator;
        assert_eq!(
            with_request(&station, "6", |_| Ok(())),
            Err(PreparationError::Unsupported("ptt_source"))
        );

        station.settings.remote.enabled = false;
        station.settings.signals.tx.ptt.source = SignalSource::Dsp;
        assert_eq!(
            with_request(&station, "6", |_| Ok(())),
            Err(PreparationError::Unsupported("ptt_source"))
        );

        station.settings.signals.tx.ptt.source = SignalSource::NoActuator;
        station.settings.signals.tx.ctcss.enabled = true;
        station.settings.signals.tx.ctcss.source = SignalSource::External;
        station.settings.signals.tx.ctcss.output = Some(SignalBinding {
            source: SignalSource::KeyDown,
            pins: Vec::new(),
            scancode: None,
            inverted: false,
        });
        assert_eq!(
            with_request(&station, "6", |_| Ok(())),
            Err(PreparationError::Unsupported("external_encode_output"))
        );
    }

    #[test]
    fn native_dcs_and_vad_preserve_independent_radio_direction_settings() {
        let mut profile = profile();
        let (rx, tx) = (
            &mut profile.settings.signals.rx,
            &mut profile.settings.signals.tx,
        );
        rx.squelch.enabled = false;
        rx.vad_enabled = true;
        rx.ctcss.enabled = false;
        rx.dcs.enabled = true;
        rx.dcs.source = SignalSource::Dsp;
        rx.dcs.code = DigitalCode {
            code: 0o23,
            inverted: true,
        };
        tx.ctcss.enabled = false;
        tx.dcs.enabled = true;
        tx.dcs.source = SignalSource::Dsp;
        tx.dcs.code = DigitalCode {
            code: 0o25,
            inverted: false,
        };
        tx.dcs.turnoff_enabled = true;
        tx.dcs.duration_ms = 180;
        tx.dcs.level_dbfs = -20.0;
        profile.settings.tx_audio.routes = [OutputRoute::Composite, OutputRoute::AuxiliaryVoice];
        for (mode, code) in [(VadMode::Kerchunk, 1), (VadMode::Continuous, 2)] {
            profile.settings.signals.rx.vad_mode = mode;
            let native = radio(&profile).unwrap();
            assert_eq!(
                (
                    native.qualification.carrier_source,
                    native.qualification.subaudible_source
                ),
                (8, 3)
            );
            assert_eq!(native.receive.vad_mode, code);
            assert_eq!(
                (
                    native.receive.dcs_enabled,
                    native.receive.dcs_code,
                    native.receive.dcs_inverted
                ),
                (1, 0o23, 1)
            );
            let tx = native.transmit;
            assert_eq!(
                (tx.dcs_transmit_enabled, tx.dcs_code, tx.dcs_inverted),
                (1, 0o25, 0)
            );
            assert_eq!(
                (tx.dcs_turnoff_enabled, tx.dcs_turnoff_duration_ms),
                (1, 180)
            );
            assert!((tx.dcs_peak - 0.1).abs() < 1e-6);
            assert_eq!((tx.output_a_route, tx.output_b_route), (3, 4));
        }
        profile.settings.signals.rx.dcs.source = SignalSource::External;
        assert!(matches!(
            radio(&profile),
            Err(PreparationError::Unsupported("receive_source"))
        ));
    }

    #[test]
    fn external_encoders_share_validation_and_keep_serial_ptt_independent() {
        let mut profile = profile();
        let (rx, tx) = (
            &mut profile.settings.signals.rx,
            &mut profile.settings.signals.tx,
        );
        rx.squelch.enabled = true;
        rx.squelch.binding = SignalBinding {
            source: SignalSource::Serial,
            pins: vec![1, 8, 9],
            scancode: None,
            inverted: true,
        };
        rx.ctcss.enabled = true;
        rx.ctcss.binding = SignalBinding {
            source: SignalSource::Serial,
            pins: vec![6],
            scancode: None,
            inverted: false,
        };
        tx.ptt = SignalBinding {
            source: SignalSource::Serial,
            pins: vec![7],
            scancode: None,
            inverted: false,
        };
        tx.ctcss.source = SignalSource::External;
        tx.dcs.source = SignalSource::External;
        let binding = SignalBinding {
            source: SignalSource::Serial,
            pins: vec![4],
            scancode: None,
            inverted: true,
        };
        tx.ctcss.output = Some(binding.clone());
        tx.dcs.output = Some(binding);
        profile.settings.interface.serial.device = Some("/dev/ttyS0".into());
        profile.settings.interface.serial.stop_bits = 1.5;
        for (parity, value) in [
            (SerialParity::None, 0),
            (SerialParity::Odd, 1),
            (SerialParity::Even, 2),
            (SerialParity::Mark, 3),
            (SerialParity::Space, 4),
        ] {
            profile.settings.interface.serial.parity = parity;
            for ctcss in [true, false] {
                profile.settings.signals.tx.ctcss.enabled = ctcss;
                profile.settings.signals.tx.dcs.enabled = !ctcss;
                with_request(&profile, "6", |request| {
                    // SAFETY: with_request retains this complete JSON span throughout the call.
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            request.settings,
                            request.settings_length as usize,
                        )
                    };
                    let body: serde_json::Value = serde_json::from_slice(bytes).unwrap();
                    let physical = &body["physical"];
                    let serial = &physical["serial"];
                    assert_eq!(serial["path"], "/dev/ttyS0");
                    assert_eq!(
                        (serial["parity"].as_u64(), serial["stop_half_bits"].as_u64()),
                        (Some(value), Some(3))
                    );
                    assert_eq!(serial["carrier"], 13);
                    assert_eq!(serial["tone"], 2);
                    assert_eq!(serial["outputs"], 3);
                    assert_eq!(serial["idle"], 2);
                    assert_eq!(serial["carrier_inverted"], true);
                    assert_eq!(serial["tone_inverted"], false);
                    assert_eq!(
                        physical["ordinary"]["external_encode_output"],
                        json!({"serial":2})
                    );
                    Ok(())
                })
                .unwrap();
            }
        }
        profile
            .settings
            .signals
            .tx
            .dcs
            .output
            .as_mut()
            .unwrap()
            .pins
            .clear();
        assert_eq!(
            with_request(&profile, "6", |_| Ok(())),
            Err(PreparationError::Unsupported("external_encode_output"))
        );
        profile.settings.signals.tx.dcs.output = None;
        assert_eq!(
            with_request(&profile, "6", |_| Ok(())),
            Err(PreparationError::Unsupported("external_encode_output"))
        );
        profile.settings.signals.tx.dcs.enabled = false;
        profile.settings.interface.serial.device = None;
        assert_eq!(
            with_request(&profile, "6", |_| Ok(())),
            Err(PreparationError::Unsupported("serial_device"))
        );
    }

    #[test]
    fn invalid_serial_carrier_pin_keeps_the_inherited_native_mask() {
        use crate::management::Diagnostic;
        use rpt_advanced_core::config::resources::ResourceWarning;

        let configuration = station::prepare(
            &[(station::LOCAL, "selected", json!({}))],
            &[
                (
                    station::SITE,
                    ResourceKind::Interface,
                    "",
                    json!({"serial":{"device":"/dev/ttyS0"}}),
                ),
                (
                    station::SITE,
                    ResourceKind::RxSignaling,
                    "",
                    json!({"squelch":{"enabled":true,"source":"serial","pin":["DCD","CTS","RI"],"inverted":true}}),
                ),
                (
                    station::LOCAL,
                    ResourceKind::RxSignaling,
                    "",
                    json!({"squelch":{"source":"serial","pin":["RTS"]}}),
                ),
            ],
        );
        assert!(configuration.diagnostics().iter().any(|diagnostic| matches!(
            diagnostic,
            Diagnostic::Resource(warning) if warning.warning == ResourceWarning::InvalidValue("pin")
        )));
        let profile = configuration
            .runtime()
            .radio
            .port(station::LOCAL.parse().unwrap())
            .unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(&settings(profile, "6").unwrap()).unwrap();
        let serial = &body["physical"]["serial"];
        assert_eq!(serial["carrier"], 13);
        assert_eq!(serial["carrier_inverted"], true);
    }

    #[test]
    fn key_down_carrier_and_external_encoder_are_independent_of_physical_ptt() {
        let mut profile = profile();
        let keyboard = "/dev/input/by-path/operator";
        profile.settings.interface.audio.backend = AudioBackend::Alsa;
        profile.settings.interface.keyboard_device = Some(keyboard.into());
        let (rx, tx) = (
            &mut profile.settings.signals.rx,
            &mut profile.settings.signals.tx,
        );
        rx.squelch.enabled = true;
        rx.squelch.binding = SignalBinding {
            source: SignalSource::KeyDown,
            pins: Vec::new(),
            scancode: Some(57),
            inverted: true,
        };
        tx.ptt.source = SignalSource::NoActuator;
        tx.ptt.inverted = true;
        tx.ctcss.enabled = true;
        tx.ctcss.source = SignalSource::External;
        tx.dcs.enabled = false;
        for (source, pin, field) in [
            (SignalSource::SoundChipGpio, 1, "usb"),
            (SignalSource::Parallel, 6, "parallel"),
        ] {
            profile.settings.signals.tx.ctcss.output = Some(SignalBinding {
                source,
                pins: vec![pin],
                scancode: None,
                inverted: false,
            });
            with_request(&profile, "6", |request| {
                // SAFETY: with_request owns the record and JSON until this callback returns.
                let (station, radio, bytes) = unsafe {
                    let station = &*request.station;
                    (
                        station,
                        &*station.radio,
                        std::slice::from_raw_parts(
                            request.settings,
                            request.settings_length as usize,
                        ),
                    )
                };
                let payload: serde_json::Value = serde_json::from_slice(bytes).unwrap();
                let physical = &payload["physical"];
                assert_eq!(radio.qualification.carrier_source, 7);
                assert_eq!(station.ptt_inverted, 0);
                assert_eq!(physical["ordinary"]["audio_source"], "alsa");
                assert!(physical["ordinary"].get("ptt_source").is_none());
                assert_eq!(
                    physical["ordinary"]["external_encode_output"],
                    json!({(field):pin})
                );
                assert_eq!(physical["ordinary"]["external_encode_inverted"], false);
                assert_eq!(
                    physical["keyboard"],
                    json!({"device":keyboard,"carrier":57,"carrier_inverted":true})
                );
                assert!(physical.get("serial").is_none());
                Ok(())
            })
            .unwrap();
        }
        profile.settings.signals.rx.squelch.binding.scancode = None;
        assert_eq!(
            with_request(&profile, "6", |_| Ok(())),
            Err(PreparationError::Unsupported("scancode"))
        );
        profile.settings.interface.keyboard_device = None;
        assert_eq!(
            with_request(&profile, "6", |_| Ok(())),
            Err(PreparationError::Unsupported("keyboard_device"))
        );
    }

    #[test]
    fn typed_station_preserves_authored_wiring_outputs_and_dsp_tone_release() {
        for (wiring, profile_id, pins, output_mask, initial_mask, (turnoff, tone_off)) in [
            ("sphusb", 1, json!({"1":"out1"}), 1, 1, ("none", 0)),
            ("nhrc", 2, json!({}), 0, 0, ("tone_remove", 2)),
            ("custom", 3, json!({"1":"out0"}), 1, 0, ("tail_tone", 3)),
        ] {
            let prepared = station::prepare(
                &[(station::LOCAL, "selected", json!({}))],
                &[
                    (
                        station::LOCAL,
                        ResourceKind::Interface,
                        "",
                        json!({
                            "audio":{"device_identifier":"fixture-radio","usb_serial":"USB#1"},
                            "gpio":{"wiring_profile":wiring,"pins":pins},
                            "parallel":{"device":"/dev/parport7","outputs":{"2":"out0"}}
                        }),
                    ),
                    (
                        station::LOCAL,
                        ResourceKind::TxAudio,
                        "",
                        json!({"output_a_assignment":"disabled","output_b_assignment":"tone"}),
                    ),
                    (
                        station::LOCAL,
                        ResourceKind::TxSignaling,
                        "",
                        json!({"ctcss":{
                            "enabled":true,"source":"dsp","frequency_hz":100,
                            "turnoff":{"mode":turnoff,"timing":{"duration_ms":75}}
                        }}),
                    ),
                ],
            );
            let profile = prepared
                .runtime()
                .radio
                .port(station::LOCAL.parse().unwrap())
                .unwrap();
            with_request(profile, "6", |request| {
                // SAFETY: the station, radio configuration and settings belong to this callback.
                let (native, radio, settings) = unsafe {
                    let native = &*request.station;
                    (
                        native,
                        &*native.radio,
                        std::slice::from_raw_parts(
                            request.settings,
                            request.settings_length as usize,
                        ),
                    )
                };
                let span = |pointer: *const u8, len: u32| {
                    assert!(!pointer.is_null());
                    // SAFETY: the selected native string spans stay borrowed throughout the callback.
                    unsafe { std::slice::from_raw_parts(pointer, len as usize) }
                };
                assert_eq!(
                    span(native.device_identifier, native.device_identifier_length),
                    b"fixture-radio"
                );
                assert_eq!(span(native.usb_serial, native.usb_serial_length), b"USB#1");
                assert_eq!(native.cm119_profile, profile_id);
                assert_eq!(native.gpio_output_enable_mask, output_mask);
                assert_eq!(native.gpio_output_initial_mask, initial_mask);
                assert_eq!(radio.transmit.output_a_route, 0);
                assert_eq!(radio.transmit.output_b_route, 2);
                assert_eq!(radio.transmit.ctcss_transmit_enabled, 1);
                assert_eq!(radio.transmit.default_ctcss_frequency_tenths_hz, 1_000);
                assert_eq!(radio.transmit.tone_off_mode, tone_off);
                assert_eq!(radio.transmit.ctcss_turnoff_duration_ms, 75);
                let document: serde_json::Value = serde_json::from_slice(settings).unwrap();
                assert_eq!(
                    document["station"]["parallel_port"]["output_assignments"][0],
                    "low"
                );
                Ok(())
            })
            .unwrap();
        }
    }

    #[test]
    fn typed_station_preparation_retains_preemphasis_without_optional_voice_processing() {
        for (enabled, authored) in [
            (false, None),
            (true, None),
            (
                true,
                Some(json!({
                    "enabled":false,
                    "input_gain_db":2.0,
                    "bandpass":{"enabled":true,"highpass_hz":200.0,"lowpass_hz":5000.0}
                })),
            ),
        ] {
            let mut fields = json!({"preemphasis":{"enabled":enabled,"corner_hz":1.0}});
            if let Some(processing) = authored {
                fields["processing"] = processing;
            }
            let prepared = station::prepare(
                &[(station::LOCAL, "selected", json!({}))],
                &[(station::LOCAL, ResourceKind::TxAudio, "", fields)],
            );
            let profile = prepared
                .runtime()
                .radio
                .port(station::LOCAL.parse().unwrap())
                .unwrap();
            let expected = profile
                .processing
                .voice_telemetry
                .as_ref()
                .map(|role| serde_json::to_value(role).unwrap())
                .or_else(|| {
                    enabled.then(|| {
                        json!({
                            "enabled":false,
                            "input_gain_db":0.0,
                            "output_gain_db":0.0,
                            "peak_limiter":{"enabled":false},
                            "transmit_tail":{"bandpass_enabled":false}
                        })
                    })
                });
            with_request(profile, "6", |request| {
                // SAFETY: with_request keeps the complete template and settings span live through this call.
                let (native, settings) = unsafe {
                    (
                        &*request.station,
                        std::slice::from_raw_parts(
                            request.settings,
                            request.settings_length as usize,
                        ),
                    )
                };
                let payload: serde_json::Value = serde_json::from_slice(settings).unwrap();
                assert_eq!(native.transmit_preemphasis, u32::from(enabled));
                assert_eq!(native.transmit_preemphasis_corner_hz, 1.0);
                assert_eq!(payload.get("voice_telemetry"), expected.as_ref());
                Ok(())
            })
            .unwrap();
        }
    }
}
