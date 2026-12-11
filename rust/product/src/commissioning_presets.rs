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
    /// Factory SHARI wiring and a ground-key PTT.
    Shari,
    /// DMK USB Radio Interface family.
    DmkUri,
    /// Repeater Builder USB RIM family.
    RepeaterBuilderRim,
    /// Masters Communications RA and DRA boards.
    MastersRaDra,
    /// HotSpotRadio factory wiring.
    HotSpotRadio,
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
}

impl PresetId {
    pub(crate) const ALL: [Self; 9] = [
        Self::StandardUsb,
        Self::Shari,
        Self::DmkUri,
        Self::RepeaterBuilderRim,
        Self::MastersRaDra,
        Self::HotSpotRadio,
        Self::DingotelSph,
        Self::Nhrc,
        Self::Aioc,
    ];

    pub(crate) fn describe(self) -> InterfacePreset {
        use PresetId::*;
        let (name, hardware, description) = match self {
            StandardUsb => (
                "Standard C-Media USB radio wiring",
                false,
                "Default GPIO 3 PTT, dedicated USB COS and CTCSS inputs, voice on output A.",
            ),
            Shari => (
                "SHARI / SA818",
                true,
                "Ground-key PTT, active-low dedicated USB COS, voice on output A. The module qualifies its tones internally.",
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
            HotSpotRadio => (
                "HotSpotRadio",
                true,
                "Default PTT, active-low USB COS and voice on output A. Receive signaling is combined with COS.",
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
        }
    }

    pub(crate) fn wiring(self) -> &'static str {
        match self {
            Self::DingotelSph => "sphusb",
            Self::Nhrc => "nhrc",
            _ => "dudeusb",
        }
    }

    pub(crate) fn dedicated_ctcss(self) -> bool {
        !matches!(self, Self::Shari | Self::HotSpotRadio | Self::Aioc)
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
            settings.cos_inverted = matches!(self, Self::Shari | Self::HotSpotRadio);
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
        (Shari, &["SHARI", "SHARI PiHat", "SHARI PiXX"][..]),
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
        (HotSpotRadio, &["HotSpotRadio", "HotSpotRadio USB"]),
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
    fn documented_defaults_do_not_enable_optional_hardware_qualification() {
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
}
