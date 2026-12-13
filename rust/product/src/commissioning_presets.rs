//! Documented defaults for radios with a verified USB audio and GPIO pair.
use crate::{
    commissioning::{CosSource, CtcssSource, Settings, ToneOutput},
    commissioning_hardware::UsbIdentity,
};
use serde::{Deserialize, Serialize};

/// A selectable wiring preset. It describes the interface, not the attached radio cable.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetId {
    /// Standard CM1xx radio interface wiring with DSP discovery.
    StandardUsb,
    /// Shared SHARI, HotSpotRadio Pi HAT, and ClearNode audio wiring.
    #[serde(alias = "clear_node")]
    Shari,
    /// HotSpotRadio USB with a separate programming mode.
    #[serde(alias = "hot_spot_radio")]
    HotSpotRadioUsb,
    /// TORUN DigiGate SA818 with operator-verified USB wiring.
    DigiGate,
    /// DMK USB Radio Interface family.
    DmkUri,
    /// Repeater Builder USB RIM family.
    RepeaterBuilderRim,
    /// Masters Communications RA and DRA boards.
    MastersRaDra,
    /// A keyed microphone and speaker on an AllScan radio-less interface.
    AllScanRadioless,
    /// ClearRLS microphone and speaker with operator-verified input polarity.
    ClearRls,
    /// Dingotel or SphUSB wiring.
    DingotelSph,
    /// N1KDO / NHRC wiring without ordinary GPIO.
    Nhrc,
    /// AIOC recognized on a provider-verified compatible HID endpoint.
    Aioc,
}

/// A choice shown before the controller acquires the physical station.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct InterfacePreset {
    /// Stable selection identifier.
    pub id: PresetId,
    /// Name shown by the setup wizard.
    pub name: &'static str,
    /// Wiring information the operator can verify at the radio.
    pub description: &'static str,
    /// Run hardware carrier verification before offering DSP as an alternative.
    pub prefer_hardware_cos: bool,
    /// Setup may offer serial channel programming to this radio family.
    pub sa818: bool,
    /// The radio must be programmed separately before opening the audio device.
    pub external_channel_programming: bool,
    /// The input and output serve a local microphone and speaker.
    pub radioless: bool,
    /// The operator must verify undocumented wiring or polarity.
    pub provisional: bool,
}

impl PresetId {
    pub(crate) const ALL: [Self; 12] = [
        Self::Shari,
        Self::HotSpotRadioUsb,
        Self::DigiGate,
        Self::DmkUri,
        Self::RepeaterBuilderRim,
        Self::MastersRaDra,
        Self::DingotelSph,
        Self::Nhrc,
        Self::Aioc,
        Self::AllScanRadioless,
        Self::ClearRls,
        Self::StandardUsb,
    ];

    pub(crate) fn describe(self) -> InterfacePreset {
        use PresetId::*;
        let (name, hardware, description) = match self {
            StandardUsb => (
                "Generic C-Media USB radio wiring",
                false,
                "Default GPIO 3 PTT, dedicated USB COS and CTCSS inputs, voice on output A.",
            ),
            Shari => (
                "SHARI / HotSpotRadio Pi HAT / ClearNode (SA818)",
                true,
                "Ground-key PTT, active-low dedicated USB COS and voice on output A. Verify ClearNode wiring with the live checks. Pi HAT programming requires the GPIO UART to be enabled.",
            ),
            HotSpotRadioUsb => (
                "HotSpotRadio USB",
                true,
                "Ground-key PTT, active-low USB COS and voice on output A. Program the radio separately, then reconnect in audio mode. Program both channel groups on a Duplex unit.",
            ),
            DigiGate => (
                "TORUN DigiGate v2 (SA818)",
                false,
                "The board uses a CM108B and SA818. Start with common C-Media wiring and verify the carrier input, transmit keying and audio on your unit.",
            ),
            DmkUri => (
                "DMK URI / URIx",
                true,
                "Dedicated PTT, COR and CTCSS. Voice starts on output A. Use output B for tones only when your cable connects it to a separate tone input.",
            ),
            RepeaterBuilderRim => (
                "Repeater Builder RIM",
                true,
                "Dedicated PTT, COS and CTCSS. Confirm the input polarity and main or auxiliary audio against your RIM model and cable.",
            ),
            MastersRaDra => (
                "Masters Communications RA / DRA",
                true,
                "GPIO 3 PTT and voice on output A. Check the board and cable for separate COS, CTCSS and auxiliary audio.",
            ),
            AllScanRadioless => (
                "AllScan UCI / ANR100 (radio-less)",
                true,
                "Use with an AllScan UCI in microphone and speaker mode. The talk button uses the active-low USB input.",
            ),
            ClearRls => (
                "ClearRLS (radio-less)",
                true,
                "Use the built-in USB microphone and speaker on the local controller host. Check talk-button polarity on your unit.",
            ),
            DingotelSph => (
                "Dingotel / SphUSB",
                true,
                "GPIO 4 PTT, GPIO 3 COS, GPIO 2 CTCSS. Voice starts on output A.",
            ),
            Nhrc => (
                "NHRC / N1KDO",
                true,
                "Dedicated USB COS and CTCSS with GPIO 3 PTT. Voice starts on output A.",
            ),
            Aioc => (
                "AIOC",
                false,
                "CM108-style HID PTT and mono voice. Verify carrier detection with the radio or the firmware's virtual COS configuration.",
            ),
        };
        InterfacePreset {
            id: self,
            name,
            description,
            prefer_hardware_cos: hardware,
            sa818: self.sa818(),
            external_channel_programming: self == HotSpotRadioUsb,
            radioless: self.radioless(),
            provisional: matches!(self, ClearRls | DigiGate),
        }
    }

    pub(crate) fn wiring(self) -> &'static str {
        match self {
            Self::DingotelSph => "sphusb",
            Self::Nhrc => "nhrc",
            _ => "dudeusb",
        }
    }

    pub(crate) fn sa818(self) -> bool {
        matches!(self, Self::Shari | Self::DigiGate)
    }

    pub(crate) fn radioless(self) -> bool {
        matches!(self, Self::AllScanRadioless | Self::ClearRls)
    }

    pub(crate) fn dedicated_ctcss(self) -> bool {
        !self.sa818() && !self.radioless() && !matches!(self, Self::Aioc | Self::HotSpotRadioUsb)
    }

    pub(crate) fn seed(self, settings: &mut Settings) {
        settings.ptt_pin = None;
        settings.ptt_inverted = false;
        settings.cos_pin = None;
        // Start with voice on the primary output. A second DAC does not prove
        // the operator connected it to a separate transmit tone input.
        settings.tone_output = ToneOutput::Shared;
        if self.describe().prefer_hardware_cos {
            settings.cos_source = CosSource::Hardware;
            settings.cos_inverted = matches!(
                self,
                Self::Shari | Self::HotSpotRadioUsb | Self::AllScanRadioless
            );
            if self.dedicated_ctcss() {
                // The choice is available; the operator must still enable CTCSS
                // and verify its independent input before relying on it.
                settings.rx_ctcss_source = CtcssSource::External;
            }
        }
    }
}

fn named(identity: &UsbIdentity, candidates: &[&str]) -> bool {
    identity.product.as_deref().is_some_and(|value| {
        candidates
            .iter()
            .any(|name| value.trim().eq_ignore_ascii_case(name))
    })
}

/// Product name evidence is useful only after the native provider resolves the exact pair.
pub(crate) fn recommend(identity: &UsbIdentity) -> Option<PresetId> {
    use PresetId::*;
    if (identity.vendor_id, identity.product_id) == (0x1209, 0x7388)
        || (identity.vendor_id == 0x0d8c && named(identity, &["AIOC", "All-In-One-Cable"]))
    {
        return Some(Aioc);
    }
    if identity.vendor_id != 0x0d8c {
        return None;
    }
    [
        (
            Shari,
            &[
                "SHARI",
                "SHARI PiHat",
                "SHARI PiXX",
                "HotSpotRadio PiHat",
                "HotSpotRadio Pi HAT",
                "ClearNode",
            ][..],
        ),
        (
            HotSpotRadioUsb,
            &[
                "HotSpotRadio USB",
                "HotSpotRadio-USB",
                "HotSpotRadio USB Duplex",
            ],
        ),
        (DigiGate, &["DigiGate v2", "TORUN DigiGate v2"]),
        (ClearRls, &["ClearRLS"]),
        (
            AllScanRadioless,
            &[
                "AllScan UCI80",
                "AllScan UCI80M",
                "AllScan UCI90",
                "AllScan UCI120",
                "AllScan UCI145",
                "AllScan UCI150",
                "AllScan ANR100",
            ],
        ),
        (
            DmkUri,
            &["DMK URI", "DMK URIx", "DMK URIxB", "URIx", "URIxB"],
        ),
        (RepeaterBuilderRim, &["RB-USB-RIM", "RB-USB-RIM Lite"]),
        (
            MastersRaDra,
            &[
                "Masters Communications RA-42",
                "Masters Communications DRA-50",
            ],
        ),
    ]
    .into_iter()
    .find_map(|(preset, names)| named(identity, names).then_some(preset))
}

pub(crate) fn separate_control(identity: &UsbIdentity) -> Option<&'static str> {
    if named(identity, &["SignaLink USB"]) {
        Some(
            "SignaLink keys the radio when it receives transmit audio. Use a configuration that supports audio-triggered PTT.",
        )
    } else if named(identity, &["Digirig", "Digirig Mobile"]) {
        Some(
            "Digirig Mobile uses RTS PTT on its serial interface. Configure the audio and serial controls together in full settings.",
        )
    } else if named(identity, &["RIGblaster Advantage"]) {
        Some(
            "RIGblaster Advantage uses serial RTS PTT. Configure the audio and serial controls together in full settings.",
        )
    } else {
        None
    }
}

pub(crate) fn choices(recommended: Option<PresetId>) -> Vec<InterfacePreset> {
    use PresetId::*;
    if recommended == Some(Aioc) {
        return vec![Aioc.describe(), StandardUsb.describe()];
    }
    PresetId::ALL
        .into_iter()
        .filter(|preset| *preset != Aioc)
        .map(PresetId::describe)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cm119(product: &str) -> UsbIdentity {
        UsbIdentity {
            vendor_id: 0x0d8c,
            product_id: 0x0013,
            product: Some(product.into()),
            manufacturer: Some("C-Media Electronics Inc.".into()),
        }
    }

    #[test]
    fn shared_cm119_identity_never_implies_a_board_or_cable() {
        assert_eq!(recommend(&cm119("USB Audio Device")), None);
        assert_eq!(recommend(&cm119("not SHARI PiHat")), None);
        assert_eq!(recommend(&cm119("SHARI PiHat")), Some(PresetId::Shari));
        assert!(separate_control(&cm119("Digirig Mobile")).is_some());
        assert!(
            !choices(None)
                .iter()
                .any(|preset| preset.id == PresetId::Aioc)
        );
    }

    #[test]
    fn aioc_choices_require_compatible_usb_identity() {
        let mut identity = cm119("  All-in-One-Cable  ");
        assert_eq!(recommend(&identity), Some(PresetId::Aioc));
        identity.vendor_id = 0x1209;
        identity.product_id = 0x7388;
        identity.product = None;
        assert_eq!(recommend(&identity), Some(PresetId::Aioc));
        let applicable = choices(Some(PresetId::Aioc));
        assert_eq!(
            applicable
                .iter()
                .map(|preset| preset.id)
                .collect::<Vec<_>>(),
            [PresetId::Aioc, PresetId::StandardUsb]
        );
        assert!(!applicable[0].prefer_hardware_cos);
        identity.product_id = 0x7389;
        identity.product = Some("SHARI".into());
        assert_eq!(recommend(&identity), None);
    }

    #[test]
    fn wiring_hints_keep_audio_and_serial_keying_distinct() {
        for (product, instruction) in [
            ("SignaLink USB", "audio-triggered PTT"),
            ("RIGblaster Advantage", "serial RTS PTT"),
        ] {
            let identity = cm119(product);
            assert_eq!(recommend(&identity), None);
            assert!(separate_control(&identity).unwrap().contains(instruction));
        }
        assert_eq!(separate_control(&cm119("Unknown")), None);
        assert_eq!(PresetId::Nhrc.wiring(), "nhrc");
    }

    #[test]
    fn documented_defaults_do_not_enable_optional_hardware_qualification() {
        let mut generic = Settings::default();
        PresetId::StandardUsb.seed(&mut generic);
        assert_eq!(generic.cos_source, CosSource::Dsp);
        assert!(!generic.rx_tone_enabled);

        let mut shari = Settings::default();
        PresetId::Shari.seed(&mut shari);
        assert_eq!(shari.cos_source, CosSource::Hardware);
        assert!(shari.cos_inverted);
        assert!(!PresetId::Shari.dedicated_ctcss());
        assert!(!shari.rx_tone_enabled);
        assert!(!shari.ptt_inverted);
        assert_eq!(PresetId::DingotelSph.wiring(), "sphusb");
        let mut uri = Settings::default();
        PresetId::DmkUri.seed(&mut uri);
        assert_eq!(uri.rx_ctcss_source, CtcssSource::External);
        assert!(!uri.rx_tone_enabled);
    }

    #[test]
    fn assisted_presets_distinguish_local_microphones_from_sa818_radios() {
        let shared = PresetId::Shari;
        assert_eq!(recommend(&cm119("HotSpotRadio PiHat")), Some(shared));
        assert!(shared.describe().sa818);
        assert!(!shared.describe().radioless);

        let clear_node: PresetId = serde_json::from_str(r#""clear_node""#).unwrap();
        assert_eq!(clear_node, shared);
        assert_eq!(recommend(&cm119("ClearNode")), Some(shared));
        assert_eq!(recommend(&cm119("ClearRLS")), Some(PresetId::ClearRls));
        assert_eq!(
            recommend(&cm119("AllScan UCI120")),
            Some(PresetId::AllScanRadioless)
        );
        assert_eq!(recommend(&cm119("AllScan UCI200")), None);
        assert_eq!(
            choices(None)
                .iter()
                .filter(|preset| preset.sa818)
                .map(|preset| preset.id)
                .collect::<Vec<_>>(),
            [PresetId::Shari, PresetId::DigiGate]
        );
        assert!(PresetId::DigiGate.describe().provisional);
        let mut cleared = Settings::default();
        clear_node.seed(&mut cleared);
        assert_eq!(cleared.cos_source, CosSource::Hardware);
        assert!(cleared.cos_inverted);
        assert!(!cleared.ptt_inverted);
        let all_scan = PresetId::AllScanRadioless.describe();
        assert!(all_scan.radioless && !all_scan.sa818 && !all_scan.provisional);
        let mut keyed_microphone = Settings::default();
        all_scan.id.seed(&mut keyed_microphone);
        assert_eq!(keyed_microphone.cos_source, CosSource::Hardware);
        assert!(keyed_microphone.cos_inverted);
        assert!(!all_scan.id.dedicated_ctcss());
        let clear_rls = PresetId::ClearRls.describe();
        assert!(clear_rls.radioless && clear_rls.provisional && !clear_rls.sa818);
        assert_eq!(choices(None).last().unwrap().id, PresetId::StandardUsb);
    }

    #[test]
    fn hotspotradio_usb_uses_shared_wiring_after_separate_programming() {
        let usb: PresetId = serde_json::from_str(r#""hot_spot_radio""#).unwrap();
        assert_eq!(usb, PresetId::HotSpotRadioUsb);
        assert_eq!(recommend(&cm119("HotSpotRadio USB Duplex")), Some(usb));
        assert_eq!(recommend(&cm119("HotSpotRadio")), None);
        assert_eq!(usb.wiring(), PresetId::Shari.wiring());
        assert!(usb.describe().external_channel_programming);
        assert!(!usb.describe().sa818);
        assert!(!usb.dedicated_ctcss());
        let mut settings = Settings::default();
        usb.seed(&mut settings);
        assert_eq!(settings.cos_source, CosSource::Hardware);
        assert!(settings.cos_inverted);
        assert!(!settings.ptt_inverted);
        assert_eq!(settings.tone_output, ToneOutput::Shared);
    }
}
