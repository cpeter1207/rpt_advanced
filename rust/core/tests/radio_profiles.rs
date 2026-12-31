//! Behavior of radio settings assembled from identified modular resources.
use rpt_advanced_core::config::resources::{
    PortKey,
    candidate::{
        CapturedResource, ModularCandidate, ResourceBinding, ResourceId, ResourceKind as Kind,
        ResourceRegistry, ResourceScope,
    },
};
use serde_json::{Value, json};

fn id(n: u32) -> ResourceId {
    format!("00000000-0000-4000-8000-{n:012x}").parse().unwrap()
}

fn with_port(rows: &[(bool, Kind, Option<Value>)], verify: impl FnOnce(ModularCandidate<'_>)) {
    with_scopes(true, rows, verify);
}
fn with_scopes(
    registered: bool,
    rows: &[(bool, Kind, Option<Value>)],
    verify: impl FnOnce(ModularCandidate<'_>),
) {
    let port = id(2);
    let site = id(1);
    let bindings: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(idx, (local, kind, _))| ResourceBinding {
            id: id(3 + idx as u32),
            scope: if *local {
                ResourceScope::Port(port)
            } else {
                ResourceScope::Site(site)
            },
            kind: *kind,
        })
        .collect();
    let ports = registered.then(|| (port, PortKey::new("Écho ; #")));
    let registry = ResourceRegistry::new(site, ports.as_slice(), &bindings).unwrap();
    let bodies: Vec<_> = registry
        .bindings()
        .filter_map(|b| {
            let mut body = json!({"id":b.id.to_string(),"kind":b.kind.as_str()});
            body["configuration"] = if b.id == site {
                json!({"name":"site","inherit_from":null})
            } else if b.id == port {
                body["key"] = json!("Écho ; #");
                json!({"name":"port","inherit_from":"site"})
            } else {
                rows[(bindings.iter().position(|binding| binding.id == b.id))?]
                    .2
                    .clone()?
            };
            Some((b, serde_json::to_vec(&body).unwrap()))
        })
        .collect();
    let captures = bodies
        .iter()
        .map(|(binding, bytes)| CapturedResource {
            binding: *binding,
            json: bytes,
        })
        .collect::<Vec<_>>();
    verify(ModularCandidate::assemble(&registry, &captures).unwrap())
}

#[test]
fn network_hub_ignores_inherited_radio_hardware_and_keeps_port_timing() {
    use rpt_advanced_core::config::resources::profiles::radio::SignalSource;

    let mut site_interface = json!({
        "audio":{"device_identifier":"radio","usb_serial":"USB-RADIO"},
        "parallel":{"outputs":{"2":"out1"}},
        "serial":{"device":"/dev/ttyS0"},
        "keyboard":{"device":"/dev/input/event0"}
    });
    for (site_backend, site_device, port_interface) in [
        (
            "radio_interface",
            "radio",
            Some(json!({"audio":{"backend":"network_hub"}})),
        ),
        ("network_hub", "", None),
    ] {
        site_interface["audio"]["backend"] = json!(site_backend);
        let rows = [
            (false, Kind::Interface, Some(site_interface.clone())),
            (
                false,
                Kind::Control,
                Some(json!({
                    "enabled":true,"backend":"hamlib",
                    "hamlib":{"model":"RIG_MODEL_DUMMY","device":"/dev/ttyS1"}
                })),
            ),
            (
                false,
                Kind::RxSignaling,
                Some(json!({
                    "squelch":{"enabled":true,"source":"serial","pin":["CTS"]},
                    "ctcss":{"enabled":true,"source":"serial","pin":["DCD"]},
                    "vad":{"enabled":true}
                })),
            ),
            (
                false,
                Kind::TxSignaling,
                Some(json!({
                    "ptt":{"source":"serial","pin":["RTS"],"timing":{"hang_ms":250}},
                    "ctcss":{"enabled":true,"source":"external","output":{"source":"serial","pin":["DTR"]}}
                })),
            ),
            (true, Kind::Interface, port_interface),
        ];
        with_port(&rows, |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let hub = profiles.port(id(2)).unwrap();
            assert_eq!(hub.interface.audio.backend.as_str(), "network_hub");
            let site_audio = &profiles.site().interface.audio;
            assert_eq!(site_audio.backend.as_str(), site_backend);
            assert_eq!(site_audio.device_identifier, site_device);
            assert!(hub.interface.audio.device_identifier.is_empty());
            assert!(hub.interface.audio.usb_serial.is_empty());
            assert!(hub.interface.serial.device.is_none());
            assert!(hub.interface.keyboard_device.is_none());
            assert!(!hub.remote.enabled);
            assert!(hub.remote_settings("376").is_none());
            assert!(!hub.signals.rx.squelch.enabled);
            assert!(!hub.signals.rx.ctcss.enabled);
            assert!(!hub.signals.rx.vad_enabled);
            assert_eq!(hub.signals.tx.ptt.source, SignalSource::NoActuator);
            assert_eq!(hub.signals.tx.hang_ms, 250);
            assert!(!hub.signals.tx.ctcss.enabled);
            assert!(hub.signals.tx.ctcss.output.is_none());
        });
    }
}

#[test]
fn memories_are_one_based_and_decimal_exact_while_absent_empty_and_invalid_overrides_differ() {
    let one = json!({"frequency":146.940001,"offset":{"enabled":true,"direction":"minus","frequency":0.600001},
        "rx_ctcss":{"enabled":false,"frequency":100.0},"tx_ctcss":{"enabled":true,"frequency":114.8},"mode":"FM"});
    let invalid = json!({"entries":[{"frequency":1}]});
    let mut unsupported_mode = one.clone();
    unsupported_mode["mode"] = json!("NFM");
    for (local, count, warned) in [
        (None, 1, false),
        (Some(json!({})), 1, false),
        (Some(json!({"entries":[]})), 0, false),
        (Some(invalid), 1, true),
        (Some(json!({"entries":[unsupported_mode]})), 1, true),
    ] {
        with_port(
            &[
                (
                    false,
                    Kind::Memories,
                    Some(json!({"entries":[one.clone()]})),
                ),
                (true, Kind::Memories, local),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let memories = &profiles.port(id(2)).unwrap().memories;
                assert_eq!(memories.len(), count);
                if let Some(m) = memories.first() {
                    assert_eq!(
                        (m.selector, m.receive_hz, m.transmit_hz),
                        (1, 146_940_001, 146_340_000)
                    );
                    assert!(!m.rx_ctcss.enabled);
                    assert_eq!((m.tx_ctcss.enabled, m.tx_ctcss.tenths_hz), (true, 1148));
                }
                assert_eq!(
                    profiles.warnings().iter().any(|w| w.resource.id == id(4)),
                    warned
                );
            },
        )
    }
}

#[test]
fn unusable_port_memory_row_preserves_the_whole_site_bank() {
    use rpt_advanced_core::config::resources::ResourceWarning;
    let site = json!({"frequency":146.52,"mode":"FM",
        "offset":{"enabled":false,"direction":"plus","frequency":0},
        "rx_ctcss":{"enabled":false,"frequency":100},"tx_ctcss":{"enabled":false,"frequency":100}});
    let mut repeater = site.clone();
    repeater["frequency"] = json!(147.12);
    repeater["offset"] = json!({"enabled":true,"direction":"plus","frequency":0.6});
    let mut unusable = repeater.clone();
    unusable["offset"]["frequency"] = json!(0);
    with_port(
        &[
            (false, Kind::Memories, Some(json!({"entries":[site]}))),
            (
                true,
                Kind::Memories,
                Some(json!({"entries":[repeater,unusable],"startup_memory":2})),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let memories = &profiles.port(id(2)).unwrap().memories;
            assert_eq!(memories, &profiles.site().memories);
            assert_eq!(memories.len(), 1);
            assert_eq!(
                (memories[0].selector, memories[0].transmit_hz),
                (1, 146_520_000)
            );
            assert!(profiles.local(id(4)).unwrap().configuration.is_empty());
            for expected in [
                ResourceWarning::InvalidValue("entries"),
                ResourceWarning::UnknownField,
            ] {
                assert!(
                    profiles
                        .warnings()
                        .iter()
                        .any(|w| w.resource.id == id(4) && w.warning == expected)
                );
            }
        },
    );
}

#[test]
fn named_scans_inherit_members_and_keep_priority_and_dwell_with_their_owner() {
    let memory = json!({"frequency":146.52,"offset":{"enabled":false,"direction":"plus","frequency":0},
        "rx_ctcss":{"enabled":false,"frequency":100},"tx_ctcss":{"enabled":false,"frequency":100},"mode":"FM"});
    with_port(
        &[
            (
                false,
                Kind::Memories,
                Some(json!({"entries":[memory.clone(),memory]})),
            ),
            (
                false,
                Kind::ScanLists,
                Some(
                    json!({"local":{"selector":7,"members":[2,1],"priority":2,"timing":{"dwell_ms":610}}}),
                ),
            ),
            (
                true,
                Kind::ScanLists,
                Some(json!({"local":{"timing":{"settle_ms":19}}})),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let scans = &profiles.port(id(2)).unwrap().scan_lists;
            let scan = &scans["local"];
            assert_eq!(scan.members, [2, 1]);
            assert_eq!(
                (
                    scan.selector,
                    scan.priority,
                    scan.dwell_ms,
                    scan.settle_ms,
                    scan.resume_delay_ms
                ),
                (7, Some(2), 610, 19, 2000)
            );
            assert!(profiles.warnings().is_empty());
        },
    );
}

#[test]
fn invalid_scan_members_and_names_leave_the_inherited_scan_available() {
    use rpt_advanced_core::config::resources::ResourceWarning;

    let memory = json!({"frequency":146.52,"mode":"FM",
        "offset":{"enabled":false,"direction":"plus","frequency":0},
        "rx_ctcss":{"enabled":false,"frequency":100},"tx_ctcss":{"enabled":false,"frequency":100}});
    let longest_name = "é".repeat(63);
    let overlong_name = format!("{longest_name}é");
    for members in [
        json!([]),
        json!([0]),
        json!([u64::from(u32::MAX) + 1]),
        json!("one"),
    ] {
        let local = json!({
            "primary":{"members":members},
            "":{"selector":8,"members":[1]},
            "bad:name":{"selector":9,"members":[1]},
            "two words":{"selector":10,"members":[1]},
            (longest_name.as_str()):{"selector":11,"members":[1]},
            (overlong_name.as_str()):{"selector":12,"members":[1]},
        });
        with_port(
            &[
                (
                    false,
                    Kind::Memories,
                    Some(json!({"entries":[memory.clone()]})),
                ),
                (
                    false,
                    Kind::ScanLists,
                    Some(json!({"primary":{"selector":7,"members":[1]}})),
                ),
                (true, Kind::ScanLists, Some(local)),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let scans = &profiles.port(id(2)).unwrap().scan_lists;
                assert_eq!(scans.len(), 2);
                assert_eq!(scans[&longest_name].selector, 11);
                assert!(!scans.contains_key(&overlong_name));
                assert_eq!(scans["primary"].selector, 7);
                assert_eq!(scans["primary"].members, [1]);
                assert!(profiles.warnings().iter().any(|w| w.resource.id == id(5)
                    && w.warning == ResourceWarning::InvalidValue("members")));
                assert_eq!(
                    profiles
                        .warnings()
                        .iter()
                        .filter(|w| w.resource.id == id(5)
                            && w.warning == ResourceWarning::InvalidValue("scan_lists"))
                        .count(),
                    4
                );
            },
        );
    }
}

#[test]
fn a_port_scan_cannot_repeat_an_inherited_scan_selector() {
    let memory = json!({"frequency":146.52,"mode":"FM",
        "offset":{"enabled":false,"direction":"plus","frequency":0},
        "rx_ctcss":{"enabled":false,"frequency":100},"tx_ctcss":{"enabled":false,"frequency":100}});
    for selector in [7, 8] {
        with_port(
            &[
                (
                    false,
                    Kind::Memories,
                    Some(json!({"entries":[memory.clone()]})),
                ),
                (
                    false,
                    Kind::ScanLists,
                    Some(json!({"a":{"selector":7,"members":[1]}})),
                ),
                (
                    true,
                    Kind::ScanLists,
                    Some(json!({"b":{"selector":selector,"members":[1]}})),
                ),
            ],
            |candidate| {
                let resolved = candidate.resolve_radio_profiles();
                if selector == 7 {
                    let failure = resolved.unwrap_err();
                    assert_eq!((failure.resource.id, failure.field), (id(5), "selector"));
                } else {
                    let profiles = resolved.unwrap();
                    let scans = &profiles.port(id(2)).unwrap().scan_lists;
                    assert_eq!((scans["a"].selector, scans["b"].selector), (7, 8));
                }
            },
        );
    }
}

#[test]
fn port_scan_members_resolve_the_site_priority_after_an_invalid_override() {
    use rpt_advanced_core::config::resources::ResourceWarning;
    let memory = json!({"frequency":146.52,"mode":"FM",
        "offset":{"enabled":false,"direction":"plus","frequency":0},
        "rx_ctcss":{"enabled":false,"frequency":100},"tx_ctcss":{"enabled":false,"frequency":100}});
    let mut second = memory.clone();
    second["frequency"] = json!(147.0);
    with_port(
        &[
            (
                false,
                Kind::Memories,
                Some(json!({"entries":[memory,second]})),
            ),
            (
                false,
                Kind::ScanLists,
                Some(json!({"north":{"selector":7,"priority":2}})),
            ),
            (
                true,
                Kind::ScanLists,
                Some(json!({"north":{"members":[2,1],"priority":3}})),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let site = &profiles.partial_site_scans()["north"];
            assert_eq!(
                (site.selector, site.members.as_deref(), site.priority),
                (Some(7), None, Some(2))
            );
            for field in ["members", "priority"] {
                assert!(
                    profiles
                        .site_diagnostics()
                        .iter()
                        .any(|d| d.resource.id == id(4) && d.field == field)
                );
            }
            let scan = &profiles.port(id(2)).unwrap().scan_lists["north"];
            assert_eq!(
                (scan.selector, scan.members.as_slice(), scan.priority),
                (7, [2, 1].as_slice(), Some(2))
            );
            assert!(profiles.warnings().iter().any(|w| w.resource.id == id(5)
                && w.warning == ResourceWarning::InvalidValue("priority")));
        },
    );
}

#[test]
fn changing_memory_order_revalidates_inherited_scan_references() {
    let memory = json!({"frequency":146.52,"offset":{"enabled":false,"direction":"minus","frequency":0.6},
        "rx_ctcss":{"enabled":false,"frequency":100},"tx_ctcss":{"enabled":false,"frequency":100},"mode":"FM"});
    with_port(
        &[
            (
                false,
                Kind::Memories,
                Some(json!({"entries":[memory.clone(),memory.clone()]})),
            ),
            (
                false,
                Kind::ScanLists,
                Some(json!({"net":{"selector":1,"members":[2,1]}})),
            ),
            (true, Kind::Memories, Some(json!({"entries":[memory]}))),
        ],
        |candidate| {
            let failure = candidate.resolve_radio_profiles().unwrap_err();
            assert_eq!((failure.resource.id, failure.field), (id(4), "members"));
        },
    );
}

#[test]
fn peer_audio_is_independent_and_distinguishes_neutral_shipped_and_disabled_roles() {
    for (local, present, enabled) in [
        (None, false, true),
        (Some(json!({})), true, true),
        (Some(json!({"enabled":false})), true, false),
    ] {
        with_port(&[(true, Kind::PeerAudio, local)], |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let port = profiles.port(id(2)).unwrap();
            assert_eq!(port.processing.link.is_some(), present);
            if let Some(role) = &port.processing.link {
                assert_eq!(role.enabled, enabled)
            }
            assert!(port.processing.local.is_none() && port.processing.voice_telemetry.is_none());
        })
    }
}

#[test]
fn effective_processing_readback_retains_inherited_and_role_specific_controls() {
    let inherited = json!({
        "stage_order": ["deesser", "equalizer", "expander", "agc"],
        "equalizer": {
            "enabled": true,
            "low": {"gain_db": 3.0, "frequency_hz": 420.0, "slope": 0.8},
            "mid": {"gain_db": -2.0, "frequency_hz": 1100.0, "width_octaves": 1.5},
            "high": {"gain_db": -3.0, "frequency_hz": 2400.0, "slope": 0.6}
        },
        "agc": {
            "enabled": true, "target_lufs": -21.0, "max_gain_db": 8.0,
            "max_attenuation_db": 12.0, "activity_threshold_dbfs": -48.0,
            "activity_hysteresis_db": 4.0, "deadband_db": 1.5,
            "timing": {"loudness_window_ms": 800.0, "gain_increase_db_per_second": 3.0,
                "gain_decrease_db_per_second": 9.0, "hold_ms": 600.0}
        },
        "expander": {
            "enabled": true, "threshold_dbfs": -52.0, "ratio": 2.0,
            "max_attenuation_db": 13.0, "timing": {"attack_ms": 12.0, "release_ms": 180.0},
            "sidechain": {"highpass_hz": 600.0, "lowpass_hz": 1800.0}
        },
        "deesser": {
            "enabled": true, "frequency_hz": 4400.0, "width_octaves": 1.2,
            "threshold_dbfs": -20.0, "ratio": 4.0, "max_reduction_db": 6.0,
            "timing": {"attack_ms": 3.0, "release_ms": 75.0}
        },
        "peak_limiter": {
            "enabled": true, "ceiling_dbfs": -2.0, "oversample": 2,
            "timing": {"lookahead_ms": 6.0, "attack_ms": 1.5, "release_ms": 120.0}
        }
    });
    let rx_bandpass = json!({"enabled":true,"highpass_hz":300.0,"lowpass_hz":3000.0});
    let tx_bandpass = json!({"enabled":true,"highpass_hz":250.0,"lowpass_hz":2600.0});
    with_port(
        &[
            (false, Kind::PeerAudio, Some(inherited.clone())),
            (
                true,
                Kind::PeerAudio,
                Some(
                    json!({"equalizer":{"mid":{"gain_db":-4.0}},"agc":{"timing":{"hold_ms":750.0}},
                    "expander":{"sidechain":{"lowpass_hz":2100.0}},"peak_limiter":{"ceiling_dbfs":-3.0}}),
                ),
            ),
            (
                true,
                Kind::RxAudio,
                Some(
                    json!({"processing":{"bandpass":rx_bandpass,"rnnoise":{"enabled":true},
                    "ctcss_filter":{"mode":"notch","notch_width_hz":10.0}}}),
                ),
            ),
            (
                true,
                Kind::TxAudio,
                Some(json!({"processing":{"bandpass":tx_bandpass}})),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            assert!(profiles.warnings().is_empty());
            let site = profiles
                .site()
                .processing
                .link
                .as_ref()
                .unwrap()
                .public_fields();
            let roles = &profiles.port(id(2)).unwrap().processing;
            let link = roles.link.as_ref().unwrap().public_fields();
            let mut expected = inherited.clone();
            for (section, values) in inherited.as_object().unwrap() {
                assert_eq!(&site[section], values, "site {section}");
            }
            expected["equalizer"]["mid"]["gain_db"] = json!(-4.0);
            expected["agc"]["timing"]["hold_ms"] = json!(750.0);
            expected["expander"]["sidechain"]["lowpass_hz"] = json!(2100.0);
            expected["peak_limiter"]["ceiling_dbfs"] = json!(-3.0);
            for (section, values) in expected.as_object().unwrap() {
                assert_eq!(&link[section], values, "port {section}");
            }

            let rx = roles.local.as_ref().unwrap().public_fields();
            let tx = roles.voice_telemetry.as_ref().unwrap().public_fields();
            assert_eq!(rx["bandpass"], rx_bandpass);
            assert_eq!(tx["bandpass"], tx_bandpass);
            assert_eq!(rx["ctcss_filter"]["mode"], "notch");
            assert_eq!(rx["ctcss_filter"]["notch_width_hz"], 10.0);
            assert_eq!(rx["rnnoise"]["enabled"], true);
            assert!(link.get("bandpass").is_none());
            for readback in [&link, &tx] {
                assert!(readback.get("rnnoise").is_none());
                assert!(readback.get("ctcss_filter").is_none());
            }
        },
    );
}

#[test]
fn enabling_an_inherited_stage_falls_back_from_an_incomplete_order() {
    use rpt_advanced_core::config::resources::ResourceWarning;

    let site_order = json!(["multiband_limiter", "equalizer"]);
    let fallback = json!([
        "equalizer",
        "expander",
        "agc",
        "deesser",
        "compressor",
        "multiband_limiter"
    ]);
    let corrected = json!(["multiband_limiter", "agc", "equalizer"]);
    for (local_order, expected, warning_sources) in [
        (None, &fallback, &[3][..]),
        // Peak limiting stays after the reorderable stages. A multiband limiter may move.
        (
            Some(json!(["peak_limiter", "agc", "equalizer"])),
            &fallback,
            &[3, 4][..],
        ),
        (
            Some(json!(["multiband_limiter", "agc", "agc", "equalizer"])),
            &fallback,
            &[3, 4][..],
        ),
        (Some(corrected.clone()), &corrected, &[][..]),
    ] {
        let mut local = json!({"agc":{"enabled":true}});
        if let Some(order) = local_order {
            local["stage_order"] = order;
        }
        with_port(
            &[
                (
                    false,
                    Kind::PeerAudio,
                    Some(json!({"stage_order":site_order,"multiband_limiter":{"enabled":true}})),
                ),
                (true, Kind::PeerAudio, Some(local)),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let site = profiles
                    .site()
                    .processing
                    .link
                    .as_ref()
                    .unwrap()
                    .public_fields();
                assert_eq!(site["stage_order"], site_order);
                assert_eq!(site["agc"]["enabled"], false);

                let port = profiles.port(id(2)).unwrap();
                let link = port.processing.link.as_ref().unwrap().public_fields();
                assert_eq!(&link["stage_order"], expected);
                assert_eq!(link["agc"]["enabled"], true);
                assert_eq!(link["multiband_limiter"]["enabled"], true);
                let mut sources = profiles
                    .warnings()
                    .iter()
                    .map(|warning| {
                        assert_eq!(
                            warning.warning,
                            ResourceWarning::InvalidValue("stage_order")
                        );
                        warning.resource.id
                    })
                    .collect::<Vec<_>>();
                sources.sort_unstable();
                assert_eq!(
                    sources,
                    warning_sources.iter().copied().map(id).collect::<Vec<_>>()
                );
            },
        );
    }
}

#[test]
fn stage_fields_inherit_individually_and_provider_projection_preserves_roles_and_three_bands() {
    with_port(
        &[
            (
                false,
                Kind::PeerAudio,
                Some(
                    json!({"enabled":true,"input_gain_db":2,"equalizer":{"mid":{"gain_db":3}},"compressor":{"low":{"ratio":3.5}}}),
                ),
            ),
            (
                true,
                Kind::PeerAudio,
                Some(
                    json!({"input_gain_db":999,"equalizer":{"high":{"gain_db":-2}},"compressor":{"enabled":true},
            "stage_order":["equalizer","compressor"],"processing":{"legacy":1}}),
                ),
            ),
            (true, Kind::RxAudio, Some(json!({"processing":{}}))),
            (
                true,
                Kind::TxAudio,
                Some(json!({"processing":{"enabled":false,"bandpass":{"enabled":true}}})),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let roles = &profiles.port(id(2)).unwrap().processing;
            let link = roles.link.as_ref().unwrap();
            let dto = serde_json::to_value(link).unwrap();
            assert_eq!(dto["input_gain_db"], 2.0);
            assert_eq!(dto["equalizer"]["mid_gain_db"], 3.0);
            assert_eq!(dto["equalizer"]["high_gain_db"], -2.0);
            assert_eq!(dto["compressor"]["layout"], "three_band");
            assert_eq!(dto["compressor"]["low"]["ratio"], 3.5);
            assert_eq!(dto["stage_order"], json!(["equalizer", "compressor"]));
            assert!(roles.local.as_ref().unwrap().enabled);
            assert!(!roles.voice_telemetry.as_ref().unwrap().enabled);
            let local = &profiles.local(id(4)).unwrap().configuration;
            assert!(!local.contains_key("processing") && !local.contains_key("input_gain_db"));
            assert_eq!(profiles.warnings().len(), 2);
        },
    )
}

#[test]
fn extra_audio_buffer_defaults_and_explicit_zero() {
    for (timing, expected) in [
        (json!({}), (60, 60)),
        (json!({"input_extra_buffer_ms": 0}), (0, 60)),
        (json!({"output_extra_buffer_ms": 0}), (60, 0)),
    ] {
        with_port(
            &[(
                true,
                Kind::Interface,
                Some(json!({"audio": {"timing": timing}})),
            )],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let audio = &profiles.port(id(2)).unwrap().interface.audio;
                assert_eq!(
                    (audio.input_extra_buffer_ms, audio.output_extra_buffer_ms),
                    expected
                );
            },
        );
    }
}

#[test]
fn exact_device_spans_mixer_intention_and_audio_enables_survive_resource_inheritance() {
    with_port(
        &[
            (
                false,
                Kind::Interface,
                Some(
                    json!({"audio":{"device_identifier":"  #device ;  ","usb_serial":" s#1; ","input_gain_db":0.0,"output_device_channels":2},"parallel":{"outputs":{"2":"ptt"},"inputs":{"10":"cor"}}}),
                ),
            ),
            (
                true,
                Kind::Interface,
                Some(
                    json!({"audio":{"timing":{"input_extra_buffer_ms":501,"output_extra_buffer_ms":12}}}),
                ),
            ),
            (
                true,
                Kind::Radio,
                Some(json!({"duplex_mode":"full","full_duplex":true})),
            ),
            (
                true,
                Kind::RxAudio,
                Some(json!({"enabled":false,"deemphasis":{"enabled":true,"corner_hz":250}})),
            ),
            (
                true,
                Kind::TxAudio,
                Some(json!({"enabled":true,"preemphasis":{"enabled":true,"corner_hz":290}})),
            ),
        ],
        |candidate| {
            let p = candidate.resolve_radio_profiles().unwrap();
            let radio = p.port(id(2)).unwrap();
            assert_eq!(radio.interface.audio.device_identifier, "  #device ;  ");
            assert_eq!(radio.interface.audio.usb_serial, " s#1; ");
            assert_eq!(radio.interface.audio.input_gain_db, Some(0.0));
            assert_eq!(radio.interface.audio.output_a_gain_db, None);
            assert_eq!(radio.interface.audio.input_extra_buffer_ms, 60);
            assert_eq!(radio.interface.audio.output_extra_buffer_ms, 12);
            assert!(!radio.rx_audio.enabled && radio.tx_audio.enabled);
            assert_eq!(radio.rx_audio.deemphasis.corner_hz, 250.0);
            assert_eq!(radio.tx_audio.preemphasis.corner_hz, 290.0);
            assert!(radio.general.full_duplex());
            assert_eq!(p.warnings().len(), 2);
        },
    );
}

#[test]
fn receiver_kerchunk_vad_requires_an_independent_closing_qualifier() {
    use rpt_advanced_core::config::resources::{ResourceWarning, profiles::radio::VadMode};

    for (enabled, qualifier, expected) in [
        (true, None, VadMode::Continuous),
        (true, Some("squelch"), VadMode::Kerchunk),
        (true, Some("ctcss"), VadMode::Kerchunk),
        (true, Some("dcs"), VadMode::Kerchunk),
        (false, None, VadMode::Kerchunk),
    ] {
        let mut port = json!({"vad":{"enabled":enabled,"mode":"kerchunk"}});
        if let Some(qualifier) = qualifier {
            port[qualifier] = json!({"enabled":true});
        }
        with_port(
            &[
                (
                    false,
                    Kind::RxSignaling,
                    Some(json!({
                        "squelch":{"enabled":false},"vad":{"mode":"continuous","timing":{"hang_ms":340}}
                    })),
                ),
                (true, Kind::RxSignaling, Some(port)),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let rx = &profiles.port(id(2)).unwrap().signals.rx;
                assert_eq!(
                    (rx.vad_enabled, rx.vad_mode, rx.vad_hang_ms),
                    (enabled, expected, 340)
                );
                if expected == VadMode::Continuous {
                    let [warning] = profiles.warnings() else {
                        panic!("expected one VAD warning")
                    };
                    assert_eq!(warning.resource.id, id(4));
                    assert_eq!(warning.warning, ResourceWarning::InvalidValue("mode"));
                } else {
                    assert!(profiles.warnings().is_empty());
                }
            },
        );
    }
}

#[test]
fn receiver_ctcss_frequency_fallback_depends_on_the_selected_decoder() {
    use rpt_advanced_core::config::resources::{ResourceWarning, profiles::radio::SignalSource};

    for (source, expected, frequency) in [
        ("dsp", SignalSource::Dsp, 1230),
        ("external", SignalSource::External, 1012),
    ] {
        with_port(
            &[
                (
                    false,
                    Kind::RxSignaling,
                    Some(json!({"ctcss":{"enabled":true,"frequency_hz":123.0}})),
                ),
                (
                    true,
                    Kind::RxSignaling,
                    Some(json!({"ctcss":{"source":source,"frequency_hz":101.2}})),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let decoder = &profiles.port(id(2)).unwrap().signals.rx.ctcss;
                assert_eq!(decoder.binding.source, expected);
                assert_eq!(decoder.tones.frequency, frequency);
                if expected == SignalSource::Dsp {
                    assert_eq!(decoder.tones.ordered, [frequency]);
                    let [warning] = profiles.warnings() else {
                        panic!("expected one decoder warning")
                    };
                    assert_eq!(warning.resource.id, id(4));
                    assert_eq!(
                        warning.warning,
                        ResourceWarning::InvalidValue("frequency_hz")
                    );
                } else {
                    assert!(profiles.warnings().is_empty());
                }
            },
        );
    }
}

#[test]
fn invalid_port_carrier_pin_lists_preserve_the_site_binding_and_port_threshold() {
    use rpt_advanced_core::config::resources::{ResourceWarning, profiles::radio::SignalSource};

    for pins in [
        json!([]),
        json!([""]),
        json!([10, 10]),
        json!([2, 3, 4, 5, 6, 7, 8, 9, 10]),
    ] {
        with_port(
            &[
                (
                    false,
                    Kind::RxSignaling,
                    Some(json!({"squelch":{"source":"parallel","pin":[10,12],"inverted":true}})),
                ),
                (
                    true,
                    Kind::RxSignaling,
                    Some(json!({"squelch":{"pin":pins,"level":700,"future_threshold":800}})),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let carrier = &profiles.port(id(2)).unwrap().signals.rx.squelch;
                assert_eq!(carrier.binding.source, SignalSource::Parallel);
                assert_eq!(carrier.binding.pins, [10, 12]);
                assert!(carrier.binding.inverted);
                assert_eq!(carrier.level, 700);
                let warnings = profiles.warnings();
                assert_eq!(warnings.len(), 2);
                for expected in [
                    ResourceWarning::UnknownField,
                    ResourceWarning::InvalidValue("pin"),
                ] {
                    assert!(
                        warnings
                            .iter()
                            .any(|w| w.resource.id == id(4) && w.warning == expected)
                    );
                }
            },
        );
    }
}

#[test]
fn unavailable_serial_acquisition_falls_back_to_domain_correct_inherited_squelch() {
    with_port(
        &[
            (
                false,
                Kind::RxSignaling,
                Some(
                    json!({"squelch":{"source":"parallel","pin":[10,12],"inverted":true,"level":600},
             "vad":{"enabled":true,"mode":"continuous"},"timing":{"on_delay_ms":21}}),
                ),
            ),
            (
                true,
                Kind::RxSignaling,
                Some(json!({"squelch":{"source":"serial","pin":["CTS"],"level":700}})),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ptt":{"source":"key_down","scancode":33,"timing":{"settle_ms":77}}})),
            ),
        ],
        |candidate| {
            let p = candidate.resolve_radio_profiles().unwrap();
            let radio = p.port(id(2)).unwrap();
            assert_eq!(radio.signals.rx.squelch.level, 700);
            assert!(radio.signals.rx.squelch.binding.inverted);
            assert_eq!(radio.signals.rx.squelch.binding.pins, [10, 12]);
            assert_eq!(radio.signals.rx.on_delay_blocks, 2);
            assert_eq!(radio.signals.tx.settle_ms, 77);
            assert!(p.warnings().iter().any(|w| w.resource.id == id(4)));
            assert!(p.warnings().iter().any(|w| {
                w.resource.id == id(5)
                    && w.warning
                        == rpt_advanced_core::config::resources::ResourceWarning::InvalidValue(
                            "source",
                        )
            }));
        },
    );
}

#[test]
fn tx_settle_grace_defaults_inherits_overrides_and_warns_on_invalid_values() {
    use rpt_advanced_core::config::resources::ResourceWarning;

    for (site, local, expected, authored, invalid) in [
        (None, None, 10000, Value::Null, false),
        (Some(12000), None, 12000, Value::Null, false),
        (Some(12000), Some(json!(0)), 0, json!(0), false),
        (
            Some(12000),
            Some(json!(2147483647)),
            2147483647,
            json!(2147483647),
            false,
        ),
        (Some(12000), Some(json!(-1)), 12000, Value::Null, true),
        (None, Some(json!(2147483648_u32)), 10000, Value::Null, true),
    ] {
        let mut timing = json!({"settle_ms":750});
        if let Some(grace) = local {
            timing["settle_grace_ms"] = grace;
        }
        with_port(
            &[
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({"ptt":{"timing":timing}})),
                ),
                (
                    false,
                    Kind::TxSignaling,
                    site.map(|grace| json!({"ptt":{"timing":{"settle_grace_ms":grace}}})),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let effective = &profiles.port(id(2)).unwrap().signals.tx;
                assert_eq!(effective.settle_grace_ms, expected);
                assert_eq!(effective.settle_ms, 750);
                let configuration = &profiles.local(id(3)).unwrap().configuration;
                assert_eq!(configuration["ptt"]["timing"]["settle_grace_ms"], authored);
                assert_eq!(
                    profiles.warnings().first().map(|w| &w.warning),
                    invalid.then_some(&ResourceWarning::InvalidValue("settle_grace_ms"))
                );
            },
        );
    }
}

#[test]
fn emphasis_accepts_the_maximum_corner_and_inherits_after_an_invalid_override() {
    use rpt_advanced_core::config::resources::ResourceWarning;

    for (corner, accepted) in [(500.0, true), (501.0, false), (0.0, false)] {
        with_port(
            &[
                (
                    false,
                    Kind::RxAudio,
                    Some(json!({"deemphasis":{"corner_hz":250.0}})),
                ),
                (
                    false,
                    Kind::TxAudio,
                    Some(json!({"preemphasis":{"corner_hz":290.0}})),
                ),
                (
                    true,
                    Kind::RxAudio,
                    Some(json!({"deemphasis":{"enabled":true,"corner_hz":corner}})),
                ),
                (
                    true,
                    Kind::TxAudio,
                    Some(json!({"preemphasis":{"enabled":true,"corner_hz":corner}})),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let radio = profiles.port(id(2)).unwrap();
                assert!(radio.rx_audio.deemphasis.enabled);
                assert!(radio.tx_audio.preemphasis.enabled);
                assert_eq!(
                    radio.rx_audio.deemphasis.corner_hz,
                    if accepted { corner } else { 250.0 }
                );
                assert_eq!(
                    radio.tx_audio.preemphasis.corner_hz,
                    if accepted { corner } else { 290.0 }
                );
                let affected = profiles
                    .warnings()
                    .iter()
                    .map(|warning| {
                        assert_eq!(warning.warning, ResourceWarning::InvalidValue("corner_hz"));
                        warning.resource.id
                    })
                    .collect::<Vec<_>>();
                assert_eq!(affected, if accepted { vec![] } else { vec![id(5), id(6)] });
            },
        );
    }
}

#[test]
fn keyboard_squelch_resolves_inherited_scancodes_with_a_known_device() {
    use rpt_advanced_core::config::resources::{ResourceWarning, profiles::radio::SignalSource};

    let keyboard = Some("/dev/input/by-id/fixture-cos-event-kbd");
    for (device, inherited, authored, expected, warning) in [
        (keyboard, Some(33), None, Some(33), None),
        (keyboard, Some(33), Some(0x2ff), Some(0x2ff), None),
        (
            keyboard,
            Some(33),
            Some(0x300),
            Some(33),
            Some((5, "scancode")),
        ),
        (None, Some(33), None, None, Some((4, "source"))),
        (keyboard, None, None, None, Some((4, "scancode"))),
    ] {
        let mut site = json!({"squelch":{"source":"key_down"}});
        if let Some(code) = inherited {
            site["squelch"]["scancode"] = json!(code);
        }
        let mut local = json!({"squelch":{"level":640}});
        if let Some(code) = authored {
            local["squelch"]["scancode"] = json!(code);
        }
        with_port(
            &[
                (
                    true,
                    Kind::Interface,
                    device.map(|device| json!({"keyboard":{"device":device}})),
                ),
                (false, Kind::RxSignaling, Some(site)),
                (true, Kind::RxSignaling, Some(local)),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let radio = profiles.port(id(2)).unwrap();
                assert_eq!(radio.interface.keyboard_device.as_deref(), device);
                let carrier = &radio.signals.rx.squelch;
                assert_eq!(carrier.level, 640);
                assert_eq!(carrier.binding.scancode, expected);
                assert!(carrier.binding.pins.is_empty());
                assert_eq!(
                    carrier.binding.source,
                    if expected.is_some() {
                        SignalSource::KeyDown
                    } else {
                        SignalSource::Dsp
                    }
                );
                let warnings = profiles
                    .warnings()
                    .iter()
                    .map(|warning| (warning.resource.id, warning.warning))
                    .collect::<Vec<_>>();
                let expected_warnings = warning
                    .into_iter()
                    .map(|(owner, field)| (id(owner), ResourceWarning::InvalidValue(field)))
                    .collect::<Vec<_>>();
                assert_eq!(warnings, expected_warnings);
            },
        );
    }
}

#[test]
fn sphusb_retains_reserved_signal_pins_after_invalid_port_overrides() {
    use rpt_advanced_core::config::resources::{
        ResourceWarning,
        profiles::radio::{GpioMode, SignalSource},
    };

    with_port(
        &[
            (
                false,
                Kind::Interface,
                Some(json!({"gpio":{"wiring_profile":"sphusb"}})),
            ),
            (
                false,
                Kind::RxSignaling,
                Some(json!({
                    "squelch":{"source":"radio_interface_gpio","pin":[3]},
                    "ctcss":{"source":"radio_interface_gpio","pin":[2],"enabled":true}
                })),
            ),
            (
                false,
                Kind::TxSignaling,
                Some(json!({
                    "ptt":{"source":"radio_interface_gpio","pin":["4"]},
                    "ctcss":{"enabled":true,"source":"external","output":{"source":"radio_interface_gpio","pin":[1],"inverted":true}}
                })),
            ),
            (
                true,
                Kind::RxSignaling,
                Some(json!({"squelch":{"source":"parallel","pin":[1]},"ctcss":{"pin":[6]}})),
            ),
            (true, Kind::TxSignaling, Some(json!({"ptt":{"pin":[3]}}))),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let radio = profiles.port(id(2)).unwrap();
            let encoder = radio.signals.tx.ctcss.output.as_ref().unwrap();
            for (binding, pin) in [
                (&radio.signals.rx.squelch.binding, 3),
                (&radio.signals.rx.ctcss.binding, 2),
                (&radio.signals.tx.ptt, 4),
                (encoder, 1),
            ] {
                assert_eq!(binding.source, SignalSource::SoundChipGpio);
                assert_eq!(binding.pins, [pin]);
                assert!(binding.serial_pins().next().is_none());
            }
            assert_eq!(radio.interface.gpio.pins[0], GpioMode::High);
            let invalid = profiles
                .warnings()
                .iter()
                .map(|warning| {
                    assert_eq!(warning.warning, ResourceWarning::InvalidValue("pin"));
                    warning.resource.id
                })
                .collect::<Vec<_>>();
            assert_eq!(invalid, [id(6), id(6), id(7)]);
        },
    );
}

#[test]
fn signal_bindings_ignore_unneeded_input_pins_and_require_owned_encoder_outputs() {
    use rpt_advanced_core::config::resources::{ResourceWarning, profiles::radio::SignalSource};

    with_port(
        &[
            (
                false,
                Kind::RxSignaling,
                Some(json!({"ctcss":{"source":"external","enabled":true}})),
            ),
            (true, Kind::RxSignaling, Some(json!({"ctcss":{"pin":[2]}}))),
            (
                true,
                Kind::TxSignaling,
                Some(json!({
                    "ctcss":{"source":"external","output":{"source":"parallel"}},
                    "dcs":{"output":{"inverted":true}}
                })),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let radio = profiles.port(id(2)).unwrap();
            assert!(radio.signals.rx.ctcss.enabled);
            let decoder = &radio.signals.rx.ctcss.binding;
            assert_eq!(decoder.source, SignalSource::External);
            assert!(decoder.pins.is_empty());
            assert!(radio.signals.tx.ctcss.output.is_none());
            assert!(radio.signals.tx.dcs.output.is_none());
            let [warning] = profiles.warnings() else {
                panic!("only the incomplete parallel output should warn");
            };
            assert_eq!(warning.resource.id, id(5));
            assert_eq!(warning.warning, ResourceWarning::InvalidValue("pin"));
        },
    );
}

#[test]
fn site_external_ctcss_requires_a_pin_that_the_port_can_supply() {
    use rpt_advanced_core::config::resources::profiles::radio::{ParallelOutput, SignalSource};

    let device = "/dev/ttyUSB0";
    for (source, pin) in [
        (SignalSource::Serial, json!(["DTR"])),
        (SignalSource::Parallel, json!([4])),
    ] {
        with_port(
            &[
                (
                    false,
                    Kind::TxSignaling,
                    Some(json!({
                        "ctcss":{"enabled":true,"source":"external","output":{"source":source.as_str()}}
                    })),
                ),
                (
                    true,
                    Kind::Interface,
                    (source == SignalSource::Serial).then(|| json!({"serial":{"device":device}})),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({"ctcss":{"output":{"source":source.as_str(),"pin":pin}}})),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let site = &profiles.site().signals.tx.ctcss;
                assert!(site.enabled);
                let incomplete = site.output.as_ref().unwrap();
                assert_eq!(incomplete.source, source);
                assert!(incomplete.pins.is_empty());
                for resource in [id(3), id(1)] {
                    assert!(profiles.site_diagnostics().iter().any(|diagnostic| {
                        diagnostic.resource.id == resource && diagnostic.field == "pin"
                    }));
                }

                let port = profiles.port(id(2)).unwrap();
                let tone = &port.signals.tx.ctcss;
                assert!(tone.enabled);
                let output = tone.output.as_ref().unwrap();
                assert_eq!(output.source, source);
                assert_eq!(output.pins, [4]);
                if source == SignalSource::Serial {
                    assert_eq!(port.interface.serial.device.as_deref(), Some(device));
                    assert_eq!(output.serial_pins().collect::<Vec<_>>(), ["DTR"]);
                } else {
                    assert_eq!(port.interface.parallel.outputs[2], ParallelOutput::Low);
                }
            },
        );
    }
}

#[test]
fn external_ctcss_encoder_cannot_share_the_serial_ptt_line() {
    for (encoder_pin, compatible) in [("DTR", true), ("RTS", false)] {
        with_port(
            &[
                (
                    true,
                    Kind::Interface,
                    Some(json!({"serial":{"device":"/dev/serial/by-id/fixture"}})),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({
                        "ptt":{"source":"serial","pin":["RTS"]},
                        "ctcss":{"enabled":true,"source":"external",
                            "output":{"source":"serial","pin":[encoder_pin]}}
                    })),
                ),
            ],
            |candidate| {
                let result = candidate.resolve_radio_profiles();
                if compatible {
                    let profiles = result.unwrap();
                    assert!(profiles.warnings().is_empty());
                    let tx = &profiles.port(id(2)).unwrap().signals.tx;
                    assert!(tx.ctcss.enabled);
                    assert_eq!(tx.ptt.serial_pins().collect::<Vec<_>>(), ["RTS"]);
                    assert_eq!(
                        tx.ctcss
                            .output
                            .as_ref()
                            .unwrap()
                            .serial_pins()
                            .collect::<Vec<_>>(),
                        ["DTR"]
                    );
                } else {
                    assert_eq!(result.unwrap_err().field, "pin");
                }
            },
        );
    }
}

#[test]
fn external_ctcss_encoder_respects_parallel_output_idle_polarity() {
    use rpt_advanced_core::config::resources::profiles::radio::ParallelOutput;

    for (outputs, compatible) in [
        (json!({}), true),
        (json!({"5":"out1"}), true),
        (json!({"5":"out0"}), false),
    ] {
        with_port(
            &[
                (
                    true,
                    Kind::Interface,
                    Some(json!({"parallel":{"outputs":outputs}})),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({"ctcss":{"enabled":true,"source":"external",
                        "output":{"source":"parallel","pin":[5],"inverted":true}}})),
                ),
            ],
            |candidate| {
                let result = candidate.resolve_radio_profiles();
                if compatible {
                    let profiles = result.unwrap();
                    assert!(profiles.warnings().is_empty());
                    let port = profiles.port(id(2)).unwrap();
                    assert!(port.signals.tx.ctcss.enabled);
                    assert_eq!(port.interface.parallel.outputs[3], ParallelOutput::High);
                } else {
                    assert_eq!(result.unwrap_err().field, "pin");
                }
            },
        );
    }
}

#[test]
fn nhrc_reserved_gpio_lines_cannot_be_authored_as_ordinary_outputs() {
    use rpt_advanced_core::config::resources::{ResourceWarning, profiles::radio::GpioMode};
    with_port(
        &[(
            true,
            Kind::Interface,
            Some(json!({"gpio":{"wiring_profile":"nhrc","pins":{"1":"out1"}}})),
        )],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let gpio = &profiles.port(id(2)).unwrap().interface.gpio;
            assert_eq!(gpio.pins[0], GpioMode::Input);
            assert!(
                profiles
                    .warnings()
                    .iter()
                    .any(|w| w.warning == ResourceWarning::InvalidValue("pins"))
            );
            for pin in 0..=9 {
                assert!(!gpio.wiring_profile.ordinary_pin(pin));
            }
        },
    );
}

#[test]
fn external_ctcss_encoder_respects_radio_interface_output_and_clip_indicator() {
    use rpt_advanced_core::config::resources::profiles::radio::GpioMode;

    for (gpio, compatible) in [
        (json!({}), true),
        (json!({"pins":{"1":"out1"}}), true),
        (json!({"pins":{"1":"out0"}}), false),
        (json!({"pins":{"1":"out1"},"clip_led_pin":1}), false),
    ] {
        with_port(
            &[
                (true, Kind::Interface, Some(json!({"gpio":gpio}))),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({"ctcss":{"enabled":true,"source":"external",
                        "output":{"source":"radio_interface_gpio","pin":[1],"inverted":true}}})),
                ),
            ],
            |candidate| {
                let result = candidate.resolve_radio_profiles();
                if compatible {
                    let profiles = result.unwrap();
                    assert!(profiles.warnings().is_empty());
                    let port = profiles.port(id(2)).unwrap();
                    assert!(port.signals.tx.ctcss.enabled);
                    assert_eq!(port.interface.gpio.pins[0], GpioMode::High);
                } else {
                    assert_eq!(result.unwrap_err().field, "pin");
                }
            },
        );
    }
}

#[test]
fn non_sphusb_ptt_and_custom_tone_pins_preserve_dsp_inversion_rules() {
    use rpt_advanced_core::config::resources::{ResourceWarning, profiles::radio::SignalSource};

    for (wiring, tone_pin_available) in [("custom", true), ("dudeusb", false)] {
        with_port(
            &[
                (
                    true,
                    Kind::Interface,
                    Some(json!({"gpio":{"wiring_profile":wiring}})),
                ),
                (
                    true,
                    Kind::RxSignaling,
                    Some(json!({
                        "squelch":{"source":"dsp","inverted":true},
                        "ctcss":{"source":"radio_interface_gpio","pin":[2],"enabled":true}
                    })),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({"ptt":{"source":"radio_interface_gpio","pin":[3]}})),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let signals = &profiles.port(id(2)).unwrap().signals;
                assert_eq!(signals.tx.ptt.source, SignalSource::SoundChipGpio);
                assert_eq!(signals.tx.ptt.pins, [3]);
                assert_eq!(signals.rx.squelch.binding.source, SignalSource::Dsp);
                assert!(!signals.rx.squelch.binding.inverted);
                assert!(signals.rx.ctcss.enabled);
                let decoder = &signals.rx.ctcss.binding;
                let mut expected_warnings = vec![ResourceWarning::InvalidValue("inverted")];
                if tone_pin_available {
                    assert_eq!(decoder.source, SignalSource::SoundChipGpio);
                    assert_eq!(decoder.pins, [2]);
                } else {
                    assert_eq!(decoder.source, SignalSource::Dsp);
                    assert!(decoder.pins.is_empty());
                    expected_warnings.push(ResourceWarning::InvalidValue("pin"));
                }
                let actual = profiles
                    .warnings()
                    .iter()
                    .map(|warning| {
                        assert_eq!(warning.resource.id, id(4));
                        warning.warning
                    })
                    .collect::<Vec<_>>();
                assert_eq!(actual, expected_warnings);
            },
        );
    }
}

#[test]
fn site_serial_carrier_retains_named_pins_until_the_port_supplies_its_device() {
    use rpt_advanced_core::config::resources::profiles::radio::SignalSource;

    let device = "/dev/ttyUSB0";
    with_port(
        &[
            (
                false,
                Kind::RxSignaling,
                Some(json!({"squelch":{"source":"serial","pin":["DCD","CTS"],"inverted":true}})),
            ),
            (
                true,
                Kind::Interface,
                Some(json!({"serial":{"device":device}})),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            assert!(profiles.warnings().is_empty());
            assert!(profiles.site_diagnostics().iter().any(|diagnostic| {
                diagnostic.resource.id == id(3) && diagnostic.field == "device"
            }));
            let site = profiles.site();
            let port = profiles.port(id(2)).unwrap();
            assert!(site.interface.serial.device.is_none());
            assert_eq!(port.interface.serial.device.as_deref(), Some(device));
            for carrier in [
                &site.signals.rx.squelch.binding,
                &port.signals.rx.squelch.binding,
            ] {
                assert_eq!(carrier.source, SignalSource::Serial);
                assert_eq!(carrier.serial_pins().collect::<Vec<_>>(), ["DCD", "CTS"]);
                assert!(carrier.inverted);
            }
        },
    );
}

#[test]
fn selected_sound_chip_device_overrides_only_its_declared_gpio_settings() {
    use rpt_advanced_core::config::{
        SiteBackend,
        resources::profiles::{
            devices::{EquipmentDevice, EquipmentDevices},
            radio::WiringProfile,
        },
    };

    let devices = EquipmentDevices::from([
        (
            (SiteBackend::Cm119, "North radio".into()),
            EquipmentDevice::SoundChipGpio {
                wiring_profile: Some("dudeusb".into()),
                clip_led_pin: None,
            },
        ),
        (
            (SiteBackend::Cm119, "CM119-A".into()),
            EquipmentDevice::SoundChipGpio {
                wiring_profile: None,
                clip_led_pin: Some(1),
            },
        ),
    ]);
    for (identifier, serial, gpio, profile, clip) in [
        (
            "North radio",
            "CM119-A",
            json!({}),
            WiringProfile::DudeUsb,
            Some(1),
        ),
        (
            "Renamed radio",
            "CM119-A",
            json!({"clip_led_pin":null}),
            WiringProfile::Custom,
            Some(1),
        ),
        (
            "Other radio",
            "CM119-B",
            json!({"clip_led_pin":null}),
            WiringProfile::Custom,
            None,
        ),
    ] {
        with_port(
            &[
                (
                    false,
                    Kind::Interface,
                    Some(json!({"gpio":{
                        "wiring_profile":"custom","pins":{"1":"out1"},"clip_led_pin":1
                    }})),
                ),
                (
                    true,
                    Kind::Interface,
                    Some(json!({
                        "audio":{"device_identifier":identifier,"usb_serial":serial},"gpio":gpio
                    })),
                ),
            ],
            |candidate| {
                let radio = candidate
                    .resolve_radio_profiles_with_devices(&devices, |a, b| a == b)
                    .unwrap();
                let site = &radio.site().interface.gpio;
                let port = &radio.port(id(2)).unwrap().interface.gpio;
                assert_eq!(
                    (site.wiring_profile, site.clip_led_pin),
                    (WiringProfile::Custom, Some(1))
                );
                assert_eq!(
                    (port.wiring_profile, port.clip_led_pin),
                    (profile, clip),
                    "{identifier}"
                );
            },
        );
    }
}

#[test]
fn only_exact_numeric_alsa_pcm_selection_defaults_to_no_ptt_actuator() {
    use rpt_advanced_core::config::resources::profiles::radio::SignalSource::{
        NoActuator, SoundChipGpio,
    };

    for (selection, identifier, expected) in [
        ("exact", "hw:3", NoActuator),
        ("exact", "hw:3,0", NoActuator),
        ("exact", "hw:3,", SoundChipGpio),
        ("exact", "hw:+3", SoundChipGpio),
        ("exact", "hw:4294967296", SoundChipGpio),
        ("exact", "plughw:3,0", SoundChipGpio),
        ("exact", "hw:PCH,0", SoundChipGpio),
        ("exact", "hw:3,DEV=0", SoundChipGpio),
        ("automatic_lowest_alsa_card", "hw:3,0", SoundChipGpio),
    ] {
        with_port(
            &[(
                true,
                Kind::Interface,
                Some(json!({"audio":{
                    "backend":"alsa", "device_selection":selection, "device_identifier":identifier
                }})),
            )],
            |candidate| {
                let radio = candidate.resolve_radio_profiles().unwrap();
                assert_eq!(
                    radio.port(id(2)).unwrap().signals.tx.ptt.source,
                    expected,
                    "{selection} {identifier}"
                );
            },
        );
    }
}

#[test]
fn selected_port_devices_apply_shared_framing_without_changing_inherited_signals() {
    use rpt_advanced_core::config::{
        SiteBackend,
        resources::profiles::{
            devices::{EquipmentDevice, EquipmentDevices},
            radio::{ParallelInput, ParallelOutput, Serial, SerialParity, SignalSource},
        },
    };
    let serial = "/dev/ttyUSB1";
    let parallel = "/dev/parport1";
    let devices = EquipmentDevices::from([
        (
            (SiteBackend::Serial, serial.into()),
            EquipmentDevice::Serial {
                baud: 19200,
                data_bits: 7,
                parity: SerialParity::Odd,
                stop_half_bits: 4,
            },
        ),
        (
            (SiteBackend::Parallel, parallel.into()),
            EquipmentDevice::Parallel {
                base_address: Some(632),
            },
        ),
    ]);
    with_port(
        &[
            (
                false,
                Kind::Interface,
                Some(
                    json!({"serial":{"device":"/dev/ttyUSB0","rtscts":false,"dsrdtr":false,"xonxoff":false},"parallel":{"device":"/dev/parport0"}}),
                ),
            ),
            (
                false,
                Kind::RxSignaling,
                Some(json!({
                    "squelch":{"source":"serial","pin":["CTS"],"inverted":true},
                    "ctcss":{"enabled":true,"source":"parallel","pin":[12]}
                })),
            ),
            (
                false,
                Kind::TxSignaling,
                Some(json!({"ptt":{"source":"parallel","pin":[3]}})),
            ),
            (
                true,
                Kind::Interface,
                Some(
                    json!({"serial":{"device":serial,"rtscts":true,"dsrdtr":true,"xonxoff":true},"parallel":{"device":parallel}}),
                ),
            ),
        ],
        |candidate| {
            let profiles = candidate
                .resolve_radio_profiles_with_devices(&devices, |a, b| a == b)
                .unwrap();
            let warnings = profiles.warnings();
            assert_eq!(warnings.len(), 3);
            for field in ["rtscts", "dsrdtr", "xonxoff"] {
                assert_eq!(
                    profiles.local(id(3)).unwrap().configuration["serial"][field],
                    false
                );
                assert!(
                    profiles.local(id(6)).unwrap().configuration["serial"]
                        .get(field)
                        .is_none()
                );
                assert!(warnings.iter().any(|w| w.resource.id == id(6)
                    && w.warning
                        == rpt_advanced_core::config::resources::ResourceWarning::InvalidValue(
                            field
                        )));
            }
            let site = profiles.site();
            let port = profiles.port(id(2)).unwrap();
            let framing = |s: &Serial| (s.baud_rate, s.data_bits, s.parity, s.stop_bits);
            assert_eq!(
                framing(&site.interface.serial),
                (9600, 8, SerialParity::None, 1.0)
            );
            assert_eq!(site.interface.parallel.base_address, 888);
            assert_eq!(port.interface.serial.device.as_deref(), Some(serial));
            assert_eq!(
                framing(&port.interface.serial),
                (19200, 7, SerialParity::Odd, 2.0)
            );
            assert_eq!(port.interface.parallel.device, parallel);
            assert_eq!(port.interface.parallel.base_address, 632);
            assert_eq!(port.signals, site.signals);
            let carrier = &port.signals.rx.squelch.binding;
            assert_eq!(carrier.source, SignalSource::Serial);
            assert_eq!(carrier.serial_pins().collect::<Vec<_>>(), ["CTS"]);
            assert!(carrier.inverted);
            assert_eq!(port.interface.parallel.inputs[1], ParallelInput::Ctcss);
            assert_eq!(
                port.interface.parallel.outputs[1],
                ParallelOutput::PushToTalk
            );
        },
    );
}

#[test]
fn enabled_ports_cannot_claim_the_same_exact_sound_card() {
    assert_shared_interface_conflict(
        json!({"audio":{"device_identifier":"shared ; serial"}}),
        "device_identifier",
    );
}

#[test]
fn enabled_ports_cannot_claim_the_same_active_parallel_endpoint() {
    assert_shared_interface_conflict(
        json!({"parallel":{"device":"shared ; serial","inputs":{"10":"in"}}}),
        "parallel_device",
    );
}

fn assert_shared_interface_conflict(settings: serde_json::Value, field: &str) {
    let site = id(1);
    let ports = [(id(2), PortKey::new("a")), (id(3), PortKey::new("b"))];
    let interface = ResourceBinding {
        id: id(4),
        scope: ResourceScope::Site(site),
        kind: Kind::Interface,
    };
    let registry = ResourceRegistry::new(site, &ports, &[interface]).unwrap();
    let bodies: Vec<_> = registry
        .bindings()
        .map(|b| {
            let mut v = json!({"id":b.id.to_string(),"kind":b.kind.as_str()});
            v["configuration"] = match (b.scope, b.kind) {
                (_, Kind::Interface) => settings.clone(),
                (ResourceScope::Site(_), _) => json!({"inherit_from":null,"name":"site"}),
                (_, _) => {
                    let key = ports.iter().find(|(id, _)| *id == b.id).unwrap().1.as_str();
                    v["key"] = json!(key);
                    json!({"inherit_from":"site","name":key})
                }
            };
            (b, serde_json::to_vec(&v).unwrap())
        })
        .collect();
    let captures = bodies
        .iter()
        .map(|(b, json)| CapturedResource { binding: *b, json })
        .collect::<Vec<_>>();
    let c = ModularCandidate::assemble(&registry, &captures).unwrap();
    let err = c.resolve_radio_profiles().unwrap_err();
    assert_eq!(err.resource.id, id(3));
    assert_eq!(err.conflicting.unwrap().id, id(2));
    assert_eq!(err.field, field);
    assert!(!err.to_string().contains("shared ; serial"));
}

#[test]
fn hamlib_controls_keep_data_lossless_and_limits_use_integral_hz_and_milliwatts() {
    use rpt_advanced_core::config::resources::ResourceWarning;

    with_port(
        &[
            (
                false,
                Kind::Control,
                Some(
                    json!({"enabled":true,"backend":"hamlib","hamlib":{"model":"RIG_MODEL_DUMMY","device":" /a;b#c ","options":{"custom":" \"raw\" "}}}),
                ),
            ),
            (
                true,
                Kind::Control,
                Some(
                    json!({"hamlib":{"model":"RIG_MODEL_IC-9700","options":{"retry":"9","next":"a;b#c"}}}),
                ),
            ),
            (
                true,
                Kind::Limits,
                Some(
                    json!({"modes":["FM"],"rx_ranges_mhz":[[144.000001,148.0]],"tx_ranges_mhz":[]}),
                ),
            ),
            (false, Kind::Power, Some(json!({"high_w":5}))),
            (
                true,
                Kind::Power,
                Some(json!({"max_w":5.101,"low_w":0.001,"medium_w":5.101,"high_w":5.102})),
            ),
            (true, Kind::Radio, Some(json!({"startup_memory":1}))),
            (
                true,
                Kind::Memories,
                Some(
                    json!({"entries":[{"frequency":146.94,"offset":{"enabled":false,"direction":"minus","frequency":0.6},"mode":"FM","rx_ctcss":{"enabled":false,"frequency":100},"tx_ctcss":{"enabled":false,"frequency":100}}]}),
                ),
            ),
        ],
        |c| {
            let profiles = c.resolve_radio_profiles().unwrap();
            let r = &profiles.port(id(2)).unwrap().remote;
            assert!(r.enabled);
            assert_eq!(r.receive_ranges, [[144000001, 148000000]]);
            assert!(r.transmit_ranges.is_empty());
            assert_eq!(r.maximum_power_mw, Some(5101));
            assert_eq!(r.power_presets_mw, [Some(1), Some(5101), Some(5000)]);
            assert_eq!(r.hamlib_model.as_deref(), Some("RIG_MODEL_DUMMY"));
            assert_eq!(r.hamlib_options.get("rig_pathname").unwrap(), " /a;b#c ");
            assert_eq!(r.hamlib_options.get("custom").unwrap(), " \"raw\" ");
            assert!(!r.hamlib_options.contains_key("retry"));
            assert_eq!(r.hamlib_options.get("next").unwrap(), "a;b#c");
            let diagnostic = format!("{r:?}");
            assert!(diagnostic.contains(&format!(
                "transport_option_count: {}",
                r.hamlib_options.len()
            )));
            assert!(!diagnostic.contains(r.hamlib_options["rig_pathname"].trim()));
            assert!(!diagnostic.contains("raw"));
            for (resource, field) in [(4, "options"), (4, "model"), (7, "high_w")] {
                assert!(
                    profiles
                        .warnings()
                        .iter()
                        .any(|w| w.resource.id == id(resource)
                            && w.warning == ResourceWarning::InvalidValue(field))
                );
            }
        },
    );
}

#[test]
fn invalid_local_receive_limits_inherit_site_values_while_empty_transmit_ranges_clear() {
    use rpt_advanced_core::config::resources::ResourceWarning;

    let site = json!({
        "modes":["FM","AM"],
        "rx_ranges_mhz":[[144,148],[420,450]],
        "tx_ranges_mhz":[[144,148]]
    });
    for (modes, bad_range) in [
        (json!([]), json!([146])),
        (json!(["USB", "NFM"]), json!([0, 146])),
        (json!(["USB", "USB"]), json!([148, 144])),
        (json!([]), json!([-144, 146])),
        (json!([]), json!([146.5200001, 147])),
    ] {
        with_port(
            &[
                (false, Kind::Limits, Some(site.clone())),
                (
                    true,
                    Kind::Limits,
                    Some(json!({
                        "modes":modes,"rx_ranges_mhz":[[145,146],bad_range],"tx_ranges_mhz":[]
                    })),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let remote = &profiles.port(id(2)).unwrap().remote;
                assert_eq!(remote.mode_names().collect::<Vec<_>>(), ["FM", "AM"]);
                assert_eq!(
                    remote.receive_ranges,
                    [[144_000_000, 148_000_000], [420_000_000, 450_000_000]]
                );
                assert!(remote.transmit_ranges.is_empty());
                assert_eq!(profiles.warnings().len(), 2);
                for field in ["modes", "rx_ranges_mhz"] {
                    assert!(profiles.warnings().iter().any(|w| w.resource.id == id(4)
                        && w.warning == ResourceWarning::InvalidValue(field)));
                }
            },
        );
    }
}

#[test]
fn hamlib_port_cannot_enable_until_inherited_receive_limits_are_present() {
    use rpt_advanced_core::config::resources::ResourceWarning;

    for ready in [false, true] {
        let mut limits = json!({"modes":["FM"]});
        if ready {
            limits["rx_ranges_mhz"] = json!([[144, 148]]);
        }
        with_port(
            &[
                (
                    false,
                    Kind::Control,
                    Some(json!({
                        "enabled":ready, "backend":"hamlib",
                        "hamlib":{"model":"RIG_MODEL_DUMMY","options":{"custom":"site"}}
                    })),
                ),
                (
                    true,
                    Kind::Control,
                    Some(json!({
                        "enabled":true,
                        "hamlib":{"model":"RIG_MODEL_","options":{"":"unused","custom":"port"}}
                    })),
                ),
                (false, Kind::Limits, Some(limits)),
                (false, Kind::Radio, Some(json!({"startup_memory":1}))),
                (
                    false,
                    Kind::Memories,
                    Some(json!({"entries":[{"frequency":146.94,"mode":"FM",
                        "offset":{"enabled":false,"direction":"plus","frequency":0},
                        "tx_ctcss":{"enabled":false,"frequency":100},
                        "rx_ctcss":{"enabled":false,"frequency":100}}]})),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let port = profiles.port(id(2)).unwrap();
                assert!(profiles.site_diagnostics().is_empty());
                assert_eq!(profiles.site().remote.enabled, ready);
                assert_eq!(port.remote.enabled, ready);
                assert_eq!(port.remote_settings("376").is_some(), ready);
                assert_eq!(port.remote.mode_names().collect::<Vec<_>>(), ["FM"]);
                if ready {
                    assert_eq!(port.remote.receive_ranges, [[144_000_000, 148_000_000]]);
                } else {
                    assert!(port.remote.receive_ranges.is_empty());
                }
                assert_eq!(port.remote.hamlib_model.as_deref(), Some("RIG_MODEL_DUMMY"));
                assert_eq!(
                    port.remote
                        .authored_hamlib_options()
                        .map(|(key, value)| (key.as_str(), value.as_str()))
                        .collect::<Vec<_>>(),
                    [("custom", "port")]
                );
                for (field, present) in [("model", true), ("options", true), ("enabled", !ready)] {
                    assert_eq!(
                        profiles
                            .warnings()
                            .iter()
                            .any(|warning| warning.resource.id == id(4)
                                && warning.warning == ResourceWarning::InvalidValue(field)),
                        present,
                        "{field}"
                    );
                }
            },
        );
    }
}

#[test]
fn raw_parallel_interface_does_not_supply_a_path_for_an_inactive_rig() {
    with_port(
        &[
            (
                true,
                Kind::Interface,
                Some(json!({"parallel":{"device":"","base_address":888}})),
            ),
            (
                true,
                Kind::Control,
                Some(json!({"backend":"parallel","enabled":false,"parallel":{"model":"rtx"}})),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let settings = profiles.port(id(2)).unwrap();
            assert_eq!(settings.interface.parallel.device, "");
            assert_eq!(settings.interface.parallel.base_address, 888);
            assert!(!settings.remote.enabled);
            assert_eq!(settings.remote.parallel_device, None);
        },
    );
}

#[test]
fn incomplete_local_parallel_device_path_preserves_the_site_selection() {
    use rpt_advanced_core::config::resources::ResourceWarning;

    with_port(
        &[
            (
                false,
                Kind::Control,
                Some(
                    json!({"backend":"parallel","parallel":{"model":"rtx","device":"/dev/parport4"}}),
                ),
            ),
            (
                true,
                Kind::Control,
                Some(json!({"parallel":{"device":"/dev/parport"}})),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let port = profiles.port(id(2)).unwrap();
            assert_eq!(
                port.remote.parallel_device.as_deref(),
                Some("/dev/parport4")
            );
            assert!(profiles.local(id(4)).unwrap().configuration["parallel"]["device"].is_null());
            assert!(
                profiles
                    .warnings()
                    .iter()
                    .any(|warning| warning.resource.id == id(4)
                        && warning.warning == ResourceWarning::InvalidValue("device"))
            );
        },
    );
}

#[test]
fn parallel_control_preserves_saved_backends_and_projects_the_selected_device_and_model() {
    use rpt_advanced_core::config::resources::profiles::radio::{
        ParallelOutput::{High, Low, PushToTalk, Unassigned},
        SignalSource,
    };
    use rpt_advanced_core::config::{
        OutputSettings, ResolvedSiteSettings, SiteBackend, SiteEndpoint,
    };
    let memory = json!({"frequency":146.94,"mode":"FM",
        "offset":{"enabled":false,"direction":"plus","frequency":0},
        "tx_ctcss":{"enabled":false,"frequency":100},
        "rx_ctcss":{"enabled":false,"frequency":100}});
    for (control, model, device, private_backend, channel) in [
        (
            json!({"backend":"parallel","parallel":{"model":"16-channel","device":"/dev/parport2"}}),
            "16-channel",
            "/dev/parport2",
            "parallel_channel",
            json!(0),
        ),
        (
            json!({"backend":"parallel","parallel":{"model":"rtx","device":"/dev/parport3"}}),
            "rtx",
            "/dev/parport3",
            "parallel_rtx",
            Value::Null,
        ),
        (
            json!({"backend":"parallel","parallel":{"model":"rbi-1","device":"/dev/parport4"}}),
            "rbi-1",
            "/dev/parport4",
            "parallel_rbi",
            Value::Null,
        ),
        (
            json!({"backend":"parallel_channel"}),
            "16-channel",
            "/dev/parport7",
            "parallel_channel",
            json!(0),
        ),
        (
            json!({"backend":"parallel_rtx"}),
            "rtx",
            "/dev/parport7",
            "parallel_rtx",
            Value::Null,
        ),
    ] {
        let mut control = control;
        control["enabled"] = json!(true);
        with_port(
            &[
                (true, Kind::Control, Some(control)),
                (
                    true,
                    Kind::Interface,
                    Some(json!({"parallel":{"device":"/dev/parport7"}})),
                ),
                (true, Kind::Radio, Some(json!({"startup_memory":1}))),
                (
                    true,
                    Kind::Limits,
                    Some(json!({"modes":["FM"],"rx_ranges_mhz":[[144,148]]})),
                ),
                (
                    true,
                    Kind::Memories,
                    Some(json!({"entries":[memory.clone(),memory.clone()]})),
                ),
            ],
            |c| {
                let mut profiles = c.resolve_radio_profiles().unwrap();
                let local = &profiles.local(id(3)).unwrap().configuration;
                assert_eq!(local["backend"], "parallel");
                assert_eq!(local["parallel"]["model"], model);
                let port = profiles.port(id(2)).unwrap();
                assert_eq!(port.interface.parallel.device, device);
                if device != "/dev/parport7" {
                    assert_eq!(port.interface.parallel.base_address, u32::from(u16::MAX));
                }
                let expected = match model {
                    "16-channel" => [
                        Unassigned, Unassigned, Unassigned, Unassigned, High, High, High, High,
                    ],
                    "rtx" => [
                        Low, Low, Low, PushToTalk, Low, Unassigned, Unassigned, Unassigned,
                    ],
                    _ => [
                        Low, Low, Unassigned, Unassigned, Unassigned, Unassigned, Unassigned,
                        Unassigned,
                    ],
                };
                assert_eq!(port.interface.parallel.outputs, expected);
                if model == "rtx" {
                    assert_eq!(port.signals.tx.ptt.source, SignalSource::Parallel);
                    assert_eq!(port.signals.tx.ptt.pins, [5]);
                    assert!(!port.signals.tx.ptt.inverted);
                }
                let dto = serde_json::to_value(port.remote_settings("376").unwrap()).unwrap();
                assert_eq!(dto["backend"], private_backend);
                assert_eq!(dto["memories"][0]["state"]["channel"], channel);
                if model == "16-channel" {
                    assert_eq!(dto["memories"][1]["state"]["channel"], 1);
                }
                let site = ResourceScope::Site(id(1));
                let occupied = expected
                    .iter()
                    .position(|mode| *mode != Unassigned)
                    .unwrap()
                    + 2;
                let free = expected
                    .iter()
                    .position(|mode| *mode == Unassigned)
                    .unwrap()
                    + 2;
                for (pin, allowed) in [(occupied, false), (free, true)] {
                    let endpoint = SiteEndpoint {
                        backend: SiteBackend::Parallel,
                        device: device.into(),
                        channel: pin.to_string(),
                    };
                    let mut acquisition = std::collections::BTreeMap::from([(
                        site,
                        ResolvedSiteSettings {
                            outputs: vec![OutputSettings {
                                name: "relay".into(),
                                enabled: true,
                                endpoint: Some(endpoint.clone()),
                                interface: None,
                                active_high: true,
                                startup_on: true,
                                safe_on: false,
                                pulse_ms: 100,
                            }],
                            ..Default::default()
                        },
                    )]);
                    let result = profiles.borrow_equipment_pins(
                        &mut acquisition,
                        &Default::default(),
                        |a, b| a == b,
                    );
                    let output = &acquisition[&site].outputs[0];
                    if allowed {
                        result.unwrap();
                        let bound = output.interface.as_ref().unwrap();
                        assert_eq!(bound.port, id(2));
                        assert_eq!(bound.property, format!("/parallel/pins/{pin}"));
                        assert!(output.endpoint.is_none());
                    } else {
                        assert!(result.is_err());
                        assert_eq!(output.endpoint.as_ref(), Some(&endpoint));
                        assert!(output.interface.is_none());
                    }
                }
            },
        );
    }
}

#[test]
fn parallel_rig_claims_preserve_compatible_wiring_and_report_the_conflicting_resource() {
    use rpt_advanced_core::config::resources::profiles::radio::{
        ParallelInput, ParallelOutput, RadioProfileError,
    };

    let rig_device = "/dev/parport4";
    let other = "/dev/parport7";
    for (interface_device, mut wiring, carrier, ptt_pin, conflict_field) in [
        (other, json!({"outputs":{"2":"out0"}}), false, None, None),
        (
            other,
            json!({"outputs":{"4":"out1"}}),
            false,
            None,
            Some("parallel_device"),
        ),
        (
            other,
            json!({"inputs":{"10":"in"}}),
            false,
            None,
            Some("parallel_device"),
        ),
        (
            rig_device,
            json!({"outputs":{"2":"out1"}}),
            false,
            None,
            Some("pin"),
        ),
        (other, json!({}), true, None, Some("parallel_device")),
        (other, json!({}), false, Some(4u8), Some("parallel_device")),
        (rig_device, json!({}), false, Some(2), Some("pin")),
        (rig_device, json!({}), true, Some(4), None),
    ] {
        wiring["device"] = json!(interface_device);
        with_port(
            &[
                (true, Kind::Interface, Some(json!({"parallel":wiring}))),
                (
                    true,
                    Kind::RxSignaling,
                    carrier.then(|| json!({"squelch":{"source":"parallel","pin":[12]}})),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    ptt_pin.map(|pin| json!({"ptt":{"source":"parallel","pin":[pin]}})),
                ),
                (
                    true,
                    Kind::Control,
                    Some(json!({"enabled":true,"backend":"parallel",
                    "parallel":{"model":"rbi-1","device":rig_device}})),
                ),
                (true, Kind::Radio, Some(json!({"startup_memory":1}))),
                (
                    true,
                    Kind::Limits,
                    Some(json!({"modes":["FM"],"rx_ranges_mhz":[[144,148]]})),
                ),
                (
                    true,
                    Kind::Memories,
                    Some(json!({"entries":[{"frequency":146.52,"mode":"FM",
                    "offset":{"enabled":false,"direction":"minus","frequency":0.6},
                    "tx_ctcss":{"enabled":false,"frequency":100},
                    "rx_ctcss":{"enabled":false,"frequency":100}}]})),
                ),
            ],
            |candidate| {
                let result = candidate.resolve_radio_profiles();
                if let Some(field) = conflict_field {
                    let owner = candidate
                        .registry()
                        .binding(ResourceScope::Port(id(2)), Kind::Metadata)
                        .unwrap();
                    assert_eq!(
                        result.unwrap_err(),
                        RadioProfileError {
                            resource: owner,
                            conflicting: None,
                            field
                        }
                    );
                } else {
                    let profiles = result.unwrap();
                    let port = &profiles.port(id(2)).unwrap().interface.parallel;
                    assert_eq!(port.device, rig_device);
                    assert_eq!(port.base_address, u32::from(u16::MAX));
                    assert_eq!(port.outputs[..2], [ParallelOutput::Low; 2]);
                    if carrier {
                        assert_eq!(port.inputs[1], ParallelInput::Carrier);
                    }
                    if let Some(pin) = ptt_pin {
                        assert_eq!(
                            port.outputs[usize::from(pin - 2)],
                            ParallelOutput::PushToTalk
                        );
                    }
                }
            },
        );
    }
}

#[test]
fn rtx_requires_its_fixed_ptt_and_an_independent_encoder_output_on_the_selected_device() {
    use rpt_advanced_core::config::resources::profiles::radio::{
        ParallelOutput, RadioProfileError,
    };

    let rig = "/dev/parport4";
    for (device, ptt_source, ptt_pin, inverted, encoder_pin, expected_error) in [
        (rig, "parallel", 5, false, 7, None),
        (rig, "radio_interface_gpio", 3, false, 7, Some("pin")),
        (rig, "parallel", 7, false, 8, Some("pin")),
        (rig, "parallel", 5, true, 7, Some("pin")),
        (rig, "parallel", 5, false, 4, Some("pin")),
        (
            "/dev/parport7",
            "parallel",
            5,
            false,
            7,
            Some("parallel_device"),
        ),
    ] {
        with_port(
            &[
                (
                    true,
                    Kind::Control,
                    Some(
                        json!({"enabled":true,"backend":"parallel","parallel":{"model":"rtx","device":rig}}),
                    ),
                ),
                (
                    true,
                    Kind::Interface,
                    Some(json!({"parallel":{"device":device}})),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({
                        "ptt":{"source":ptt_source,"pin":[ptt_pin],"inverted":inverted},
                        "ctcss":{"enabled":true,"source":"external","output":{"source":"parallel","pin":[encoder_pin]}}
                    })),
                ),
                (true, Kind::Radio, Some(json!({"startup_memory":1}))),
                (
                    true,
                    Kind::Limits,
                    Some(json!({"modes":["FM"],"rx_ranges_mhz":[[144,148]]})),
                ),
                (
                    true,
                    Kind::Memories,
                    Some(json!({"entries":[{"frequency":146.94,"mode":"FM",
                    "offset":{"enabled":false,"direction":"plus","frequency":0},
                    "tx_ctcss":{"enabled":true,"frequency":100},"rx_ctcss":{"enabled":false,"frequency":100}}]})),
                ),
            ],
            |candidate| {
                let result = candidate.resolve_radio_profiles();
                if let Some(field) = expected_error {
                    let resource = candidate
                        .registry()
                        .binding(ResourceScope::Port(id(2)), Kind::Metadata)
                        .unwrap();
                    assert_eq!(
                        result.unwrap_err(),
                        RadioProfileError {
                            resource,
                            conflicting: None,
                            field
                        }
                    );
                } else {
                    let profiles = result.unwrap();
                    let port = profiles.port(id(2)).unwrap();
                    assert_eq!(port.interface.parallel.device, rig);
                    assert_eq!(
                        port.interface.parallel.outputs[3],
                        ParallelOutput::PushToTalk
                    );
                    assert_eq!(port.interface.parallel.outputs[5], ParallelOutput::Low);
                    assert_eq!(port.signals.tx.ctcss.output.as_ref().unwrap().pins, [7]);
                }
            },
        );
    }
}

#[test]
fn remote_projection_applies_offset_once_and_carries_safe_unestablished_power() {
    with_port(
        &[
            (
                true,
                Kind::Control,
                Some(
                    json!({"enabled":true,"backend":"hamlib","hamlib":{"model":"RIG_MODEL_DUMMY"}}),
                ),
            ),
            (true, Kind::Radio, Some(json!({"startup_memory":1}))),
            (
                true,
                Kind::Limits,
                Some(
                    json!({"modes":["FM"],"rx_ranges_mhz":[[144,148]],"tx_ranges_mhz":[[144,148]]}),
                ),
            ),
            (true, Kind::Power, Some(json!({"max_w":15,"low_w":2}))),
            (
                true,
                Kind::Memories,
                Some(
                    json!({"entries":[{"frequency":146.940001,"mode":"FM","offset":{"enabled":true,"direction":"minus","frequency":0.600001},"tx_ctcss":{"enabled":true,"frequency":114.8},"rx_ctcss":{"enabled":false,"frequency":100}}]}),
                ),
            ),
        ],
        |c| {
            let profiles = c.resolve_radio_profiles().unwrap();
            let port = profiles.port(id(2)).unwrap();
            let dto = serde_json::to_value(port.remote_settings("376").unwrap()).unwrap();
            let state = &dto["memories"][0]["state"];
            assert_eq!(state["transmit_hz"], 146940001);
            assert_eq!(state["offset_hz"], -600001);
            assert_eq!(port.memories[0].transmit_hz, 146340000);
            assert_eq!(dto["memories"][0]["name"], "1");
            assert_eq!(state["encode"]["tone_tenths_hz"], 1148);
            assert!(state["encode"].get("control_source").is_none());
            assert_eq!(state["decode"]["enabled"], false);
            assert!(state["power_mw"].is_null());
            assert_eq!(dto["maximum_power_mw"], 15000);
            assert_eq!(dto["dtmf_prefix"], "376");
            assert!(dto["offset_magnitude_hz"].is_null());
        },
    );
}

#[test]
fn remote_projection_preserves_inherited_scan_order_and_native_memory_modes() {
    let memories = [(146.94, "AM"), (146.52, "USB"), (147.3, "LSB")].map(|(frequency, mode)| {
        json!({
            "frequency":frequency,"mode":mode,
            "offset":{"enabled":false,"direction":"minus","frequency":0.6},
            "tx_ctcss":{"enabled":false,"frequency":100},
            "rx_ctcss":{"enabled":false,"frequency":100}
        })
    });
    with_port(
        &[
            (
                true,
                Kind::Control,
                Some(json!({
                    "enabled":true,"backend":"hamlib","access":"disabled",
                    "hamlib":{"model":"RIG_MODEL_DUMMY"}
                })),
            ),
            (
                false,
                Kind::Radio,
                Some(json!({"offset_magnitude_mhz":0.600001})),
            ),
            (
                true,
                Kind::Radio,
                Some(json!({"startup_memory":2,"offset_magnitude_mhz":0.6000001})),
            ),
            (
                true,
                Kind::Limits,
                Some(json!({"modes":["AM","USB","LSB"],"rx_ranges_mhz":[[144,148]]})),
            ),
            (true, Kind::Memories, Some(json!({"entries":memories}))),
            (
                false,
                Kind::ScanLists,
                Some(json!({"simplex":{
                    "selector":7,"members":[3,1,2],"priority":2,
                    "timing":{"dwell_ms":610,"resume_delay_ms":642}
                }})),
            ),
            (
                true,
                Kind::ScanLists,
                Some(json!({"simplex":{"timing":{"settle_ms":19}}})),
            ),
        ],
        |c| {
            let profiles = c.resolve_radio_profiles().unwrap();
            let port = profiles.port(id(2)).unwrap();
            let dto = serde_json::to_value(port.remote_settings("376").unwrap()).unwrap();
            let [warning] = profiles.warnings() else {
                panic!("expected only the sub-hertz port offset warning");
            };
            assert_eq!(warning.resource.id, id(5));
            assert_eq!(
                warning.warning,
                rpt_advanced_core::config::resources::ResourceWarning::InvalidValue(
                    "offset_magnitude_mhz"
                )
            );
            assert_eq!(dto["offset_magnitude_hz"], 600001);
            assert_eq!(dto["startup_memory"], 2);
            assert_eq!(dto["dtmf_access"], "disabled");
            assert_eq!(
                dto["scan_lists"],
                json!([{"selector":7,"name":"simplex","members":[3,1,2],"priority":2,
                    "dwell_ms":610,"resume_delay_ms":642,"settle_ms":19}])
            );
            for (index, mode) in [2, 3, 4].into_iter().enumerate() {
                assert_eq!(dto["memories"][index]["selector"], index + 1);
                assert_eq!(dto["memories"][index]["state"]["offset_hz"], 0);
                assert_eq!(dto["memories"][index]["state"]["mode"], mode);
            }
        },
    );
}

#[test]
fn remote_projection_preserves_carrier_and_memory_tone_sources_without_an_external_encoder() {
    use rpt_advanced_core::config::resources::profiles::radio::SignalSource;

    for (audio, carrier, expected_audio, expected_carrier, tx_ctcss, ptt) in [
        (
            "alsa",
            json!({"source":"key_down","scancode":33}),
            "alsa",
            "key_down",
            true,
            "hamlib",
        ),
        (
            "radio_interface",
            json!({"source":"radio_interface_gpio","pin":[3]}),
            "cm119",
            "usb",
            false,
            "hamlib",
        ),
        (
            "alsa",
            json!({"source":"key_down","scancode":33}),
            "alsa",
            "key_down",
            true,
            "none",
        ),
        (
            "radio_interface",
            json!({"source":"radio_interface_gpio","pin":[3]}),
            "cm119",
            "usb",
            false,
            "none",
        ),
    ] {
        with_port(
            &[
                (
                    true,
                    Kind::Interface,
                    Some(
                        json!({"audio":{"backend":audio},"gpio":{"wiring_profile":"sphusb"},"keyboard":{"device":"/dev/input/by-id/radio"}}),
                    ),
                ),
                (
                    true,
                    Kind::Control,
                    Some(
                        json!({"enabled":true,"backend":"hamlib","hamlib":{"model":"RIG_MODEL_DUMMY"}}),
                    ),
                ),
                (true, Kind::Radio, Some(json!({"startup_memory":1}))),
                (
                    true,
                    Kind::Limits,
                    Some(json!({"modes":["FM"],"rx_ranges_mhz":[[144,148]]})),
                ),
                (
                    true,
                    Kind::Memories,
                    Some(json!({"entries":[{"frequency":146.52,"mode":"FM",
                    "offset":{"enabled":false,"direction":"minus","frequency":0.6},
                    "tx_ctcss":{"enabled":tx_ctcss,"frequency":100},"rx_ctcss":{"enabled":true,"frequency":123}}]})),
                ),
                (
                    true,
                    Kind::RxSignaling,
                    Some(json!({"squelch":carrier,"ctcss":{"enabled":true,"source":"hamlib"}})),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({
                        "ptt":{"source":ptt},
                        "ctcss":{"enabled":tx_ctcss,"source":"auto"},
                        "dcs":{"enabled":!tx_ctcss,"source":"hamlib","code":"047N"}
                    })),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let port = profiles.port(id(2)).unwrap();
                assert!(port.remote.enabled);
                let settings = port.remote_settings("376");
                if ptt == "none" {
                    assert_eq!(port.signals.tx.ptt.source, SignalSource::NoActuator);
                    assert!(!port.signals.tx.ctcss.enabled && !port.signals.tx.dcs.enabled);
                    assert!(settings.is_none());
                    return;
                }
                let dto = serde_json::to_value(settings.unwrap()).unwrap();
                assert_eq!(dto["audio_source"], expected_audio);
                assert_eq!(dto["cor_source"], expected_carrier);
                assert_eq!(dto["ptt_source"], "hamlib");
                assert!(dto["external_encode_output"].is_null());
                let state = &dto["memories"][0]["state"];
                assert_eq!(state["encode"]["source"], "automatic");
                assert_eq!(state["encode"]["enabled"], tx_ctcss);
                assert_eq!(state["decode"]["source"], "rig");
                assert_eq!(state["decode"]["tone_tenths_hz"], 1230);
            },
        );
    }
}

#[test]
fn remote_projection_preserves_independent_ptt_carrier_and_external_encoder_bindings() {
    use rpt_advanced_core::config::resources::profiles::radio::{RadioPortProfile, SignalSource};

    for (encoder, output, expected_output, ptt, expected_ptt, squelch, expected_carrier) in [
        (
            "ctcss",
            json!({"source":"radio_interface_gpio","pin":[4],"inverted":true}),
            json!({"usb":4}),
            json!({"source":"serial","pin":["RTS"]}),
            "serial",
            json!({"enabled":false}),
            "open",
        ),
        (
            "dcs",
            json!({"source":"serial","pin":["RTS","DTR"],"inverted":true}),
            json!({"serial":3}),
            json!({"source":"hamlib"}),
            "hamlib",
            json!({"source":"serial","pin":["CTS"]}),
            "serial",
        ),
        (
            "dcs",
            json!({"source":"parallel","pin":[4],"inverted":true}),
            json!({"parallel":4}),
            json!({"source":"hamlib"}),
            "hamlib",
            json!({"source":"parallel","pin":[10]}),
            "parallel",
        ),
    ] {
        with_port(
            &[
                (
                    true,
                    Kind::Control,
                    Some(
                        json!({"enabled":true,"backend":"hamlib","hamlib":{"model":"RIG_MODEL_DUMMY"}}),
                    ),
                ),
                (true, Kind::Radio, Some(json!({"startup_memory":1}))),
                (
                    true,
                    Kind::Limits,
                    Some(json!({"modes":["FM"],"rx_ranges_mhz":[[144,148]]})),
                ),
                (
                    true,
                    Kind::Memories,
                    Some(json!({"entries":[{"frequency":146.52,"mode":"FM",
                    "offset":{"enabled":false,"direction":"minus","frequency":0.6},
                    "tx_ctcss":{"enabled":false,"frequency":100},
                    "rx_ctcss":{"enabled":false,"frequency":100}}]})),
                ),
                (
                    true,
                    Kind::Interface,
                    Some(json!({
                        "serial":{"device":"/dev/serial/by-id/example"},
                        "parallel":{"device":"/dev/parport7"}
                    })),
                ),
                (true, Kind::RxSignaling, Some(json!({"squelch":squelch}))),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({"ptt":ptt,
                    (encoder):{"enabled":true,"source":"external","output":output}})),
                ),
            ],
            |c| {
                let profiles = c.resolve_radio_profiles().unwrap();
                let port = profiles.port(id(2)).unwrap();
                let dto = serde_json::to_value(port.remote_settings("376").unwrap()).unwrap();
                assert_eq!(dto["ptt_source"], expected_ptt);
                assert_eq!(dto["cor_source"], expected_carrier);
                assert_eq!(dto["external_encode_output"], expected_output);
                assert_eq!(dto["external_encode_inverted"], true);
                if encoder == "ctcss" {
                    // A caller constructing the public profile directly cannot project
                    // an invalid typed signal as a usable hardware binding.
                    let invalid_signals: [fn(&mut RadioPortProfile); 3] = [
                        |p| p.settings.signals.rx.ctcss.binding.source = SignalSource::KeyDown,
                        |p| p.settings.signals.tx.ptt.source = SignalSource::Dsp,
                        |p| {
                            p.settings.signals.rx.squelch.enabled = true;
                            p.settings.signals.rx.squelch.binding.source = SignalSource::Hamlib;
                        },
                    ];
                    for replace in invalid_signals {
                        let mut invalid = port.clone();
                        replace(&mut invalid);
                        assert!(
                            std::panic::catch_unwind(|| invalid.remote_settings("376")).is_err()
                        );
                    }
                    let mut invalid = port.clone();
                    invalid
                        .settings
                        .signals
                        .tx
                        .ctcss
                        .output
                        .as_mut()
                        .unwrap()
                        .pins
                        .clear();
                    let dto =
                        serde_json::to_value(invalid.remote_settings("376").unwrap()).unwrap();
                    assert!(dto["external_encode_output"].is_null());
                }
            },
        );
    }
}

#[test]
fn invalid_startup_selection_falls_back_to_valid_ancestor_and_fractional_rx_output_gain_is_rejected()
 {
    with_port(
        &[
            (false, Kind::Radio, Some(json!({"startup_memory":1}))),
            (true, Kind::Radio, Some(json!({"startup_memory":2}))),
            (false, Kind::RxAudio, Some(json!({"output_gain_db":-3}))),
            (true, Kind::RxAudio, Some(json!({"output_gain_db":-0.5}))),
            (
                true,
                Kind::Memories,
                Some(
                    json!({"entries":[{"frequency":146.94,"mode":"FM","offset":{"enabled":false,"direction":"minus","frequency":0.6},"tx_ctcss":{"enabled":false,"frequency":100},"rx_ctcss":{"enabled":false,"frequency":100}}]}),
                ),
            ),
        ],
        |c| {
            let profiles = c.resolve_radio_profiles().unwrap();
            let p = profiles.port(id(2)).unwrap();
            assert_eq!(p.general.startup_memory, Some(1));
            assert_eq!(p.rx_audio.output_gain_db, -3.0);
            assert!(p.memories[0].offset_minus);
            assert_eq!(p.memories[0].offset_magnitude_hz, 600000);
            assert_eq!(p.memories[0].offset_hz, 0);
        },
    );
}

#[test]
fn selected_parallel_signal_pins_build_the_exact_physical_assignments() {
    use rpt_advanced_core::config::resources::profiles::radio::{ParallelInput, ParallelOutput};
    with_port(
        &[
            (
                true,
                Kind::RxSignaling,
                Some(
                    json!({"squelch":{"source":"parallel","pin":[10,15]},"ctcss":{"enabled":true,"source":"parallel","pin":[12]}}),
                ),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ptt":{"source":"parallel","pin":[3,7]}})),
            ),
        ],
        |c| {
            let profiles = c.resolve_radio_profiles().unwrap();
            let p = profiles.port(id(2)).unwrap();
            assert_eq!(
                p.interface.parallel.inputs,
                [
                    ParallelInput::Carrier,
                    ParallelInput::Ctcss,
                    ParallelInput::Unassigned,
                    ParallelInput::Carrier
                ]
            );
            assert_eq!(p.interface.parallel.outputs[1], ParallelOutput::PushToTalk);
            assert_eq!(p.interface.parallel.outputs[5], ParallelOutput::PushToTalk);
        },
    );
}
#[test]
fn changing_to_dsp_discards_obsolete_pin_and_scancode_but_preserves_independent_settings() {
    with_port(
        &[(
            true,
            Kind::RxSignaling,
            Some(json!({"squelch":{"source":"dsp","pin":[12],"scancode":2,"level":610}})),
        )],
        |candidate| {
            let p = candidate.resolve_radio_profiles().unwrap();
            let body = &p.local(id(3)).unwrap().configuration;
            assert_eq!(body["squelch"], json!({"source":"dsp","level":610}));
        },
    );
}
#[test]
fn conflicting_parallel_carrier_and_tone_claims_cannot_admit_one_shared_pin() {
    with_port(
        &[(
            true,
            Kind::RxSignaling,
            Some(
                json!({"squelch":{"source":"parallel","pin":[12]},"ctcss":{"enabled":true,"source":"parallel","pin":[12]}}),
            ),
        )],
        |candidate| {
            assert!(candidate.resolve_radio_profiles().is_err());
        },
    );
}

#[test]
fn scan_settle_overflow_resumes_an_inherited_interval_and_retains_valid_siblings() {
    let m = json!({"frequency":146.94,"offset":{"enabled":false,"direction":"minus","frequency":0.6},"mode":"FM","tx_ctcss":{"enabled":false,"frequency":100},"rx_ctcss":{"enabled":false,"frequency":100}});
    with_port(
        &[
            (true, Kind::Memories, Some(json!({"entries":[m]}))),
            (
                false,
                Kind::ScanLists,
                Some(
                    json!({"scan":{"selector":1,"members":[1],"timing":{"dwell_ms":501,"settle_ms":50}}}),
                ),
            ),
            (
                true,
                Kind::ScanLists,
                Some(json!({"scan":{"timing":{"settle_ms":u64::MAX,"resume_delay_ms":642}}})),
            ),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            let s = &p.port(id(2)).unwrap().scan_lists["scan"];
            assert_eq!((s.dwell_ms, s.settle_ms, s.resume_delay_ms), (501, 50, 642));
            assert!(p.warnings().iter().any(|w| w.resource.id == id(5)));
        },
    );
}

#[test]
fn reserved_sound_chip_outputs_and_unwired_clip_indicators_fall_back_before_sdk_preparation() {
    use rpt_advanced_core::config::resources::profiles::radio::GpioMode;
    with_port(
        &[
            (
                false,
                Kind::Interface,
                Some(
                    json!({"gpio":{"wiring_profile":"dudeusb","pins":{"1":"out0"},"clip_led_pin":"1"}}),
                ),
            ),
            (
                true,
                Kind::Interface,
                Some(json!({"gpio":{"pins":{"3":"out1"},"clip_led_pin":4}})),
            ),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            let g = &p.port(id(2)).unwrap().interface.gpio;
            assert_eq!(g.pins[2], GpioMode::Input);
            assert_eq!(g.clip_led_pin, Some(1));
            assert!(p.warnings().iter().any(|w| w.resource.id == id(4)));
        },
    );
}

#[test]
fn active_tone_maps_keep_both_compatible_inherited_arrays_and_independent_siblings() {
    with_port(
        &[
            (
                false,
                Kind::RxSignaling,
                Some(json!({"ctcss":{"enabled":true,"tones_hz":[100,103.5]}})),
            ),
            (
                false,
                Kind::TxSignaling,
                Some(json!({"ctcss":{"enabled":true,"tones_hz":[123,127.3]}})),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ctcss":{"tones_hz":[67],"level_dbfs":-28.0}})),
            ),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            let signals = &p.port(id(2)).unwrap().signals;
            assert_eq!(signals.rx.ctcss.tones.ordered, [1000, 1035]);
            assert_eq!(signals.tx.ctcss.tones.ordered, [1230, 1273]);
            assert_eq!(signals.tx.ctcss.level_dbfs, -28.0);
            assert!(p.warnings().iter().any(|w| w.resource.id == id(5)));
        },
    );
}

#[test]
fn external_decoder_without_compatible_encoder_map_uses_default_tone_pair() {
    use rpt_advanced_core::config::resources::{ResourceWarning, profiles::radio::SignalSource};

    with_port(
        &[
            (
                true,
                Kind::Interface,
                Some(json!({"gpio":{"wiring_profile":"sphusb"}})),
            ),
            (
                true,
                Kind::RxSignaling,
                Some(json!({
                    "ctcss":{
                        "enabled":true,
                        "source":"radio_interface_gpio",
                        "pin":[2],
                        "frequency_hz":123,
                        "tones_hz":[100,103.5]
                    }
                })),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ctcss":{"enabled":true}})),
            ),
        ],
        |candidate| {
            let profiles = candidate.resolve_radio_profiles().unwrap();
            let signals = &profiles.port(id(2)).unwrap().signals;
            assert!(signals.rx.ctcss.enabled && signals.tx.ctcss.enabled);
            assert_eq!(signals.rx.ctcss.binding.source, SignalSource::SoundChipGpio);
            assert_eq!(signals.rx.ctcss.tones.frequency, 1230);
            assert_eq!(signals.rx.ctcss.tones.ordered, [1000]);
            assert_eq!(signals.tx.ctcss.tones.ordered, [1000]);
            assert!(profiles.warnings().iter().any(|warning| {
                warning.resource.id == id(4)
                    && warning.warning == ResourceWarning::InvalidValue("tones_hz")
            }));
        },
    );
}

#[test]
fn port_tone_map_keeps_valid_encoder_values_when_decoder_keys_or_turnoff_values_are_unusable() {
    use rpt_advanced_core::config::resources::ResourceWarning;

    for keys in [
        json!([]),
        json!(vec![100; 64]),
        json!([100, 69.3]),
        json!([100, 100]),
    ] {
        with_port(
            &[
                (
                    false,
                    Kind::RxSignaling,
                    Some(json!({"ctcss":{"enabled":true,"tones_hz":[100,103.5]}})),
                ),
                (
                    false,
                    Kind::TxSignaling,
                    Some(json!({"ctcss":{"enabled":true,"tones_hz":[123,127.3],
                "turnoff":{"phase_shift_degrees":150,"tail_tone_hz":50}}})),
                ),
                (
                    true,
                    Kind::RxSignaling,
                    Some(json!({"ctcss":{"tones_hz":keys}})),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({"ctcss":{"tones_hz":[114.8,114.8],
                "turnoff":{"phase_shift_degrees":0,"tail_tone_hz":1e100,"timing":{"duration_ms":250}}}})),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let signals = &profiles.port(id(2)).unwrap().signals;
                assert_eq!(signals.rx.ctcss.tones.ordered, [1000, 1035]);
                assert_eq!(signals.tx.ctcss.tones.ordered, [1148, 1148]);
                assert_eq!(signals.tx.ctcss.phase_shift_degrees, 150.0);
                assert_eq!(signals.tx.ctcss.tail_tone_hz, 50.0);
                assert_eq!(signals.tx.ctcss.duration_ms, 250);
                assert_eq!(profiles.warnings().len(), 3);
                for (owner, field) in [
                    (5, "tones_hz"),
                    (6, "phase_shift_degrees"),
                    (6, "tail_tone_hz"),
                ] {
                    assert!(
                        profiles
                            .warnings()
                            .iter()
                            .any(|w| w.resource.id == id(owner)
                                && w.warning == ResourceWarning::InvalidValue(field))
                    );
                }
            },
        );
    }
}

#[test]
fn invalid_port_dcs_codes_keep_the_site_decoder_and_apply_valid_encoder_polarity() {
    use rpt_advanced_core::config::resources::{
        ResourceWarning, candidate::CandidateWarning, profiles::radio::DigitalCode,
    };

    for invalid in ["125", "128I", "125X"] {
        with_port(
            &[
                (
                    false,
                    Kind::RxSignaling,
                    Some(json!({"dcs":{"enabled":true,"code":"125I"}})),
                ),
                (
                    false,
                    Kind::TxSignaling,
                    Some(json!({"dcs":{"enabled":true,"code":"047N"}})),
                ),
                (
                    true,
                    Kind::RxSignaling,
                    Some(json!({"dcs":{"code":invalid}})),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({"dcs":{"code":"047I"}})),
                ),
            ],
            |candidate| {
                let profiles = candidate.resolve_radio_profiles().unwrap();
                let local_rx = profiles.local(id(5)).unwrap();
                assert_eq!(
                    profiles.warnings(),
                    &[CandidateWarning {
                        resource: local_rx.binding,
                        warning: ResourceWarning::InvalidValue("code"),
                    }]
                );
                assert!(
                    local_rx
                        .configuration
                        .get("dcs")
                        .and_then(|dcs| dcs.get("code"))
                        .is_none()
                );
                let port = &profiles.port(id(2)).unwrap().signals;
                assert!(port.rx.dcs.enabled && port.tx.dcs.enabled);
                assert_eq!(
                    port.rx.dcs.code,
                    DigitalCode {
                        code: 0o125,
                        inverted: true
                    }
                );
                assert_eq!(
                    port.tx.dcs.code,
                    DigitalCode {
                        code: 0o47,
                        inverted: true
                    }
                );
                assert_eq!(
                    profiles.site().signals.tx.dcs.code,
                    DigitalCode {
                        code: 0o47,
                        inverted: false
                    }
                );
            },
        );
    }
}

#[test]
fn r1_both_tone_protocols_are_rejected_after_each_direction_inherits() {
    for kind in [Kind::RxSignaling, Kind::TxSignaling] {
        for (site, port) in [
            (
                json!({}),
                json!({"ctcss":{"enabled":true},"dcs":{"enabled":true}}),
            ),
            (
                json!({"ctcss":{"enabled":true}}),
                json!({"dcs":{"enabled":true}}),
            ),
            (
                json!({"dcs":{"enabled":true}}),
                json!({"ctcss":{"enabled":true}}),
            ),
        ] {
            with_port(
                &[(false, kind, Some(site)), (true, kind, Some(port))],
                |c| {
                    let error = c
                        .resolve_radio_profiles()
                        .expect_err("one qualifier would be lost");
                    assert_eq!(error.resource.id, id(4));
                },
            );
        }
        with_port(
            &[
                (false, kind, Some(json!({"ctcss":{"enabled":true}}))),
                (
                    true,
                    kind,
                    Some(json!({"ctcss":{"enabled":false},"dcs":{"enabled":true}})),
                ),
            ],
            |c| assert!(c.resolve_radio_profiles().is_ok()),
        );
    }
}
#[test]
fn r1_exact_selected_pins_replace_only_cor_tone_and_ptt_roles() {
    use rpt_advanced_core::config::resources::profiles::radio::{
        ParallelInput as I, ParallelOutput as O,
    };
    let dev = json!({"parallel":{"inputs":{"10":"cor","12":"ctcss","15":"in"},"outputs":{"2":"ptt","5":"out1"}}});
    for explicit in [true, false] {
        let rx = if explicit {
            json!({"squelch":{"source":"parallel","pin":[12]},"ctcss":{"enabled":true,"source":"parallel","pin":[13]}})
        } else {
            json!({"squelch":{"source":"parallel"},"ctcss":{"enabled":true,"source":"parallel"}})
        };
        let tx = if explicit {
            json!({"ptt":{"source":"parallel","pin":[3]}})
        } else {
            json!({"ptt":{"source":"parallel"}})
        };
        with_port(
            &[
                (true, Kind::Interface, Some(dev.clone())),
                (true, Kind::RxSignaling, Some(rx)),
                (true, Kind::TxSignaling, Some(tx)),
            ],
            |c| {
                let resolved = c.resolve_radio_profiles().unwrap();
                let pins = &resolved.port(id(2)).unwrap().interface.parallel;
                let (inputs, keys) = if explicit {
                    (
                        [I::Unassigned, I::Carrier, I::Ctcss, I::Input],
                        [O::Unassigned, O::PushToTalk],
                    )
                } else {
                    (
                        [I::Carrier, I::Ctcss, I::Unassigned, I::Input],
                        [O::PushToTalk, O::Unassigned],
                    )
                };
                assert_eq!(pins.inputs, inputs);
                assert_eq!(pins.outputs[..2], keys);
                assert_eq!(pins.outputs[3], O::High);
            },
        );
    }
}
#[test]
fn r1_unknown_source_keeps_valid_local_pin_for_inherited_parallel() {
    with_port(
        &[
            (
                false,
                Kind::RxSignaling,
                Some(json!({"squelch":{"source":"parallel","pin":[10]}})),
            ),
            (
                true,
                Kind::RxSignaling,
                Some(json!({"squelch":{"source":"typo","pin":[12],"level":611}})),
            ),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            let sq = &p.port(id(2)).unwrap().signals.rx.squelch;
            assert_eq!(sq.binding.pins, [12]);
            assert_eq!(sq.level, 611);
            assert_eq!(
                p.local(id(4)).unwrap().configuration["squelch"],
                json!({"pin":[12],"level":611})
            );
            assert!(p.warnings().iter().any(|w| w.resource.id == id(4)));
        },
    );
}
#[test]
fn r1_raw_parallel_reservations_cover_raw_only_and_automatic_fallback() {
    let site = id(1);
    let ports = [(id(2), PortKey::new("a")), (id(3), PortKey::new("b"))];
    let slots = [0, 1].map(|i| ResourceBinding {
        id: id(4 + i),
        scope: ResourceScope::Port(id(2 + i)),
        kind: Kind::Interface,
    });
    let registry = ResourceRegistry::new(site, &ports, &slots).unwrap();
    for (paths, bases, pins, collision) in [
        (["", ""], [888, 888], [true, true], true),
        (
            ["/dev/parport0", "/dev/parport1"],
            [888, 888],
            [true, true],
            true,
        ),
        (["", ""], [888, 632], [true, true], false),
        (["", ""], [888, 888], [true, false], false),
    ] {
        let bodies:Vec<_>=registry.bindings().map(|b|{
            let mut v=json!({"id":b.id.to_string(),"kind":b.kind.as_str()});
            v["configuration"]=if let Some(i)=slots.iter().position(|s|s.id==b.id) {
                json!({"parallel":{"device":paths[i],"base_address":bases[i],"inputs":{"10":if pins[i]{"in"}else{""}}}})
            }else if b.id==site {json!({"inherit_from":null,"name":"site"})}else{
                let key=ports.iter().find(|(id,_)|*id==b.id).unwrap().1.as_str();v["key"]=json!(key);json!({"inherit_from":"site","name":key})
            };(b,serde_json::to_vec(&v).unwrap())
        }).collect();
        let captures: Vec<_> = bodies
            .iter()
            .map(|(b, json)| CapturedResource { binding: *b, json })
            .collect();
        let c = ModularCandidate::assemble(&registry, &captures).unwrap();
        let result = c.resolve_radio_profiles();
        if collision
            && cfg!(all(
                target_os = "linux",
                any(target_arch = "x86", target_arch = "x86_64")
            ))
        {
            let e = result.unwrap_err();
            assert_eq!(
                (e.resource.id, e.conflicting.unwrap().id, e.field),
                (id(3), id(2), "parallel_base_address")
            );
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn ambiguous_active_scalar_and_programmed_rx_map_cannot_discard_either_intention() {
    with_port(
        &[(
            true,
            Kind::RxSignaling,
            Some(json!({"ctcss":{"enabled":true,"frequency_hz":123,"tones_hz":[100,123]}})),
        )],
        |candidate| {
            let e = candidate.resolve_radio_profiles().unwrap_err();
            assert_eq!((e.resource.id, e.field), (id(3), "frequency_hz"));
        },
    );
}
#[test]
fn repeated_transmit_tones_retain_warning_free_sparse_and_effective_maps() {
    with_port(
        &[
            (
                true,
                Kind::RxSignaling,
                Some(json!({"ctcss":{"enabled":true,"tones_hz":[100,123]}})),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ctcss":{"enabled":true,"tones_hz":[88.5,88.5]}})),
            ),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            assert_eq!(
                p.local(id(4)).unwrap().configuration["ctcss"]["tones_hz"],
                json!([88.5, 88.5])
            );
            assert!(p.warnings().is_empty());
        },
    );
}

#[test]
fn a_zero_port_site_resolves_radio_and_independent_processing_without_claiming_hardware() {
    let site = id(1);
    let bindings = [
        (Kind::Radio, json!({"duplex_mode":"full"})),
        (Kind::PeerAudio, json!({})),
        (
            Kind::Interface,
            json!({"audio":{"device_identifier":"site policy; no open"}}),
        ),
    ];
    let slots: Vec<_> = bindings
        .iter()
        .enumerate()
        .map(|(i, (kind, _))| ResourceBinding {
            id: id(i as u32 + 3),
            scope: ResourceScope::Site(site),
            kind: *kind,
        })
        .collect();
    let registry = ResourceRegistry::new(site, &[], &slots).unwrap();
    let docs: Vec<_> = registry
        .bindings()
        .map(|b| {
            let settings = slots
                .iter()
                .position(|r| r.id == b.id)
                .map(|i| bindings[i].1.clone())
                .unwrap_or_else(|| json!({"name":"site","inherit_from":null}));
            (
                b,
                serde_json::to_vec(
                    &json!({"id":b.id.to_string(),"kind":b.kind.as_str(),"configuration":settings}),
                )
                .unwrap(),
            )
        })
        .collect();
    let captures: Vec<_> = docs
        .iter()
        .map(|(binding, json)| CapturedResource {
            binding: *binding,
            json,
        })
        .collect();
    let candidate = ModularCandidate::assemble(&registry, &captures).unwrap();
    let resolved = candidate.resolve_radio_profiles().unwrap();
    let policy = resolved.site();
    assert!(policy.general.full_duplex());
    assert_eq!(
        policy.interface.audio.device_identifier,
        "site policy; no open"
    );
    assert!(policy.processing.link.is_some());
    assert!(policy.processing.local.is_none());
    assert!(resolved.port(site).is_none());
}

#[test]
fn site_radio_projection_and_registered_port_use_their_own_precedence_and_capture() {
    with_port(
        &[
            (
                false,
                Kind::RxSignaling,
                Some(json!({"squelch":{"level":713}})),
            ),
            (
                true,
                Kind::RxSignaling,
                Some(json!({"squelch":{"level":206}})),
            ),
            (true, Kind::PeerAudio, Some(json!({}))),
        ],
        |c| {
            let resolved = c.resolve_radio_profiles().unwrap();
            assert_eq!(resolved.site().signals.rx.squelch.level, 713);
            assert!(resolved.site().processing.link.is_none());
            let local = resolved.port(id(2)).unwrap();
            assert_eq!(local.signals.rx.squelch.level, 206);
            assert!(local.processing.link.is_some());
        },
    );
}

#[test]
fn site_unresolved_scan_keeps_its_typed_selectors_while_a_real_port_supplies_its_memories() {
    let m = json!({"frequency":146.52,"offset":{"enabled":false,"direction":"minus","frequency":0.6},"mode":"FM","tx_ctcss":{"enabled":false,"frequency":100},"rx_ctcss":{"enabled":false,"frequency":100}});
    with_port(
        &[
            (false, Kind::Radio, Some(json!({"startup_memory":1}))),
            (
                false,
                Kind::ScanLists,
                Some(json!({"north":{"selector":2,"members":[1],"priority":1}})),
            ),
            (true, Kind::Memories, Some(json!({"entries":[m]}))),
            (true, Kind::PeerAudio, None),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            assert_eq!(p.site().scan_lists["north"].members, [1]);
            assert_eq!(p.site().general.startup_memory, Some(1));
            assert!(
                p.site_diagnostics()
                    .iter()
                    .any(|d| d.resource.id == id(4) && d.field == "members")
            );
            assert_eq!(
                p.port(id(2)).unwrap().settings.scan_lists["north"].members,
                [1]
            );
            assert_eq!(
                p.source(ResourceScope::Site(id(1)), Kind::ScanLists)
                    .unwrap()
                    .id,
                id(4)
            );
            assert!(
                p.source(ResourceScope::Port(id(2)), Kind::PeerAudio)
                    .is_none()
            );
        },
    );
}
#[test]
fn public_radio_timings_and_hamlib_device_are_lossless_before_native_projection() {
    with_port(
        &[
            (
                false,
                Kind::RxSignaling,
                Some(json!({"timing":{"on_delay_ms":21}})),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ptt":{"timing":{"off_delay_ms":39}}})),
            ),
            (
                false,
                Kind::Control,
                Some(
                    json!({"hamlib":{"device":" /dev/station ","options":{"custom":" keep ","rig_pathname":"ignored","bad\0name":"ignored"}}}),
                ),
            ),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            let site = p.site();
            assert_eq!(
                (site.signals.rx.on_delay_ms, site.signals.rx.on_delay_blocks),
                (21, 2)
            );
            let radio = p.port(id(2)).unwrap();
            assert_eq!(
                (
                    radio.signals.tx.off_delay_ms,
                    radio.signals.tx.off_delay_blocks
                ),
                (39, 2)
            );
            assert_eq!(radio.general.duplex_mode.as_str(), "half");
            assert_eq!(radio.remote.hamlib_device(), Some(" /dev/station "));
            assert_eq!(
                radio
                    .remote
                    .authored_hamlib_options()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect::<Vec<_>>(),
                [("custom", " keep ")]
            );
            assert_eq!(
                radio.remote.hamlib_options["rig_pathname"],
                " /dev/station "
            );
        },
    );
}

#[test]
fn site_scan_rows_without_selectors_or_members_remain_typed_and_editable() {
    with_port(
        &[(
            false,
            Kind::ScanLists,
            Some(json!({"north":{"timing":{"dwell_ms":750},"priority":2}})),
        )],
        |candidate| {
            let resolved = candidate.resolve_radio_profiles().unwrap();
            let scan = &resolved.partial_site_scans()["north"];
            assert_eq!(
                (scan.selector, scan.members.as_deref(), scan.priority),
                (None, None, Some(2))
            );
            assert_eq!(scan.dwell_ms, 750);
            assert!(resolved.port(id(2)).unwrap().scan_lists.is_empty());
        },
    );
}

#[test]
fn c1_site_ptt_retains_parallel_source_when_only_the_port_supplies_the_connector() {
    with_port(
        &[
            (
                false,
                Kind::TxSignaling,
                Some(json!({"ptt":{"source":"parallel","inverted":true}})),
            ),
            (
                true,
                Kind::Interface,
                Some(json!({"parallel":{"outputs":{"2":"ptt"}}})),
            ),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            let site = &p.site().signals.tx.ptt;
            assert_eq!(site.source.as_str(), "parallel");
            assert!(site.pins.is_empty() && site.inverted);
            assert!(
                p.site_diagnostics()
                    .iter()
                    .any(|d| d.resource.id == id(3) && d.field == "pin")
            );
            let child = &p.port(id(2)).unwrap().signals.tx.ptt;
            assert_eq!(child.source.as_str(), "parallel");
            assert_eq!(child.pins, [2]);
            assert!(child.inverted);
        },
    );
}
#[test]
fn c1_site_clip_indicator_retains_pin_when_only_the_port_supplies_output_direction() {
    with_port(
        &[
            (
                false,
                Kind::Interface,
                Some(json!({"gpio":{"clip_led_pin":1}})),
            ),
            (
                true,
                Kind::Interface,
                Some(json!({"gpio":{"pins":{"1":"out0"}}})),
            ),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            assert_eq!(p.site().interface.gpio.clip_led_pin, Some(1));
            assert!(
                p.site_diagnostics()
                    .iter()
                    .any(|d| d.resource.id == id(3) && d.field == "clip_led_pin")
            );
            assert_eq!(p.port(id(2)).unwrap().interface.gpio.clip_led_pin, Some(1));
            assert_eq!(
                p.port(id(2)).unwrap().interface.gpio.pins[0].as_str(),
                "out0"
            );
        },
    );
}
#[test]
fn c1_site_ctcss_hang_retains_duration_when_only_the_port_supplies_the_ptt_hang() {
    with_port(
        &[
            (
                false,
                Kind::TxSignaling,
                Some(json!({"ctcss":{"timing":{"hang_ms":100}}})),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ptt":{"timing":{"hang_ms":200}}})),
            ),
        ],
        |c| {
            let p = c.resolve_radio_profiles().unwrap();
            assert_eq!(
                (
                    p.site().signals.tx.ctcss.hang_ms,
                    p.site().signals.tx.hang_ms
                ),
                (100, 0)
            );
            assert!(
                p.site_diagnostics()
                    .iter()
                    .any(|d| d.resource.id == id(3) && d.field == "hang_ms")
            );
            let tx = &p.port(id(2)).unwrap().signals.tx;
            assert_eq!((tx.ctcss.hang_ms, tx.hang_ms), (100, 200));
        },
    );
}
#[test]
fn c2_only_the_inheriting_port_projects_its_signaling_pin_onto_the_interface() {
    for registered in [false, true] {
        with_scopes(
            registered,
            &[
                (
                    false,
                    Kind::Interface,
                    Some(json!({"parallel":{"outputs":{"2":"ptt","5":"out1"}}})),
                ),
                (
                    false,
                    Kind::TxSignaling,
                    Some(json!({"ptt":{"source":"parallel","pin":[3]}})),
                ),
            ],
            |c| {
                let p = c.resolve_radio_profiles().unwrap();
                assert_eq!(
                    p.site().interface.parallel.outputs[..4]
                        .iter()
                        .map(|o| o.as_str())
                        .collect::<Vec<_>>(),
                    ["ptt", "", "", "out1"]
                );
                assert_eq!(p.site().signals.tx.ptt.pins, [3]);
                assert!(p.site_diagnostics().is_empty());
                if !registered {
                    assert!(p.port(id(2)).is_none());
                    return;
                }
                let child = p.port(id(2)).unwrap();
                assert_eq!(
                    child.interface.parallel.outputs[..4]
                        .iter()
                        .map(|o| o.as_str())
                        .collect::<Vec<_>>(),
                    ["", "ptt", "", "out1"]
                );
            },
        );
    }
}

#[test]
fn dedicated_serial_bindings_preserve_dte_names_and_fall_back_on_wrong_pin_direction() {
    use rpt_advanced_core::config::{
        InputSettings, ResolvedSiteSettings, SiteBackend, SiteEndpoint,
    };

    with_port(
        &[
            (
                false,
                Kind::Interface,
                Some(json!({"serial":{"device":"/dev/serial/by-id/example"},
                    "audio":{"device_selection":"exact","device_identifier":"site-relay"}})),
            ),
            (
                false,
                Kind::RxSignaling,
                Some(json!({"squelch":{"source":"serial","pin":["DSR","CTS"],"inverted":true}})),
            ),
            (
                true,
                Kind::RxSignaling,
                Some(json!({"squelch":{"source":"serial","pin":["RTS"]}})),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ptt":{"source":"serial","pin":["DTR","RTS"]}})),
            ),
        ],
        |candidate| {
            let mut profiles = candidate.resolve_radio_profiles().unwrap();
            let radio = profiles.port(id(2)).unwrap();
            let carrier = &radio.signals.rx.squelch.binding;
            assert_eq!(carrier.serial_pins().collect::<Vec<_>>(), ["DSR", "CTS"]);
            assert_eq!(carrier.pins, [6, 8]);
            assert!(carrier.inverted);
            assert_eq!(
                radio.signals.tx.ptt.serial_pins().collect::<Vec<_>>(),
                ["DTR", "RTS"]
            );
            assert!(profiles.warnings().iter().any(|w| matches!(
                w.warning,
                rpt_advanced_core::config::resources::ResourceWarning::InvalidValue("pin")
            )));

            let site = ResourceScope::Site(id(1));
            let input = InputSettings {
                name: "contact".into(),
                enabled: true,
                endpoint: Some(SiteEndpoint {
                    backend: SiteBackend::Serial,
                    device: "/dev/serial/by-id/site-relay".into(),
                    channel: "DCD".into(),
                }),
                interface: None,
                active_high: true,
                debounce_ms: 20,
                dtmf_id: None,
                on_active: vec![],
                on_inactive: vec![],
            };
            let mut acquisition = std::collections::BTreeMap::from([(
                site,
                ResolvedSiteSettings {
                    inputs: vec![input.clone()],
                    ..Default::default()
                },
            )]);
            let checked = std::cell::Cell::new(0);
            profiles
                .borrow_equipment_pins(&mut acquisition, &Default::default(), |radio, contact| {
                    checked.set(checked.get() + 1);
                    assert_eq!(
                        radio, "/dev/serial/by-id/example",
                        "only a radio serial claim can own a serial contact"
                    );
                    assert_eq!(contact, "/dev/serial/by-id/site-relay");
                    radio == contact
                })
                .unwrap();
            assert_eq!(checked.get(), 1);
            assert_eq!(acquisition[&site].inputs, [input]);

            // Neither a named modem pin nor a directly constructed numeric endpoint
            // can borrow the serial line already owned by the radio's hardware lease.
            for channel in ["DCD", "1"] {
                let configured = acquisition.get_mut(&site).unwrap().inputs[0]
                    .endpoint
                    .as_mut()
                    .unwrap();
                configured.device = "/dev/serial/by-id/example".into();
                configured.channel = channel.into();
                let expected = configured.clone();
                assert!(
                    profiles
                        .borrow_equipment_pins(&mut acquisition, &Default::default(), |a, b| a == b)
                        .is_err()
                );
                let retained = &acquisition[&site].inputs[0];
                assert_eq!(retained.endpoint.as_ref(), Some(&expected));
                assert!(retained.interface.is_none());
            }
        },
    );
}

#[test]
fn site_equipment_reuses_the_active_parallel_bank_and_cannot_write_its_ptt() {
    use rpt_advanced_core::config::{
        OutputSettings, ResolvedSiteSettings, SiteBackend, SiteEndpoint,
        resources::profiles::radio::ParallelOutput,
    };
    use std::collections::BTreeMap;

    with_port(
        &[
            (
                true,
                Kind::Interface,
                Some(json!({"parallel":{"device":"/dev/parport7"}})),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ptt":{"source":"parallel","pin":[3]}})),
            ),
        ],
        |candidate| {
            for (pin, allowed) in [("3", false), ("4", true)] {
                let mut radio = candidate.resolve_radio_profiles().unwrap();
                let site = ResourceScope::Site(id(1));
                let mut acquisition = BTreeMap::from([(
                    site,
                    ResolvedSiteSettings {
                        outputs: vec![OutputSettings {
                            name: "relay".into(),
                            enabled: true,
                            endpoint: Some(SiteEndpoint {
                                backend: SiteBackend::Parallel,
                                device: "/dev/parallel-alias".into(),
                                channel: pin.into(),
                            }),
                            interface: None,
                            active_high: true,
                            startup_on: false,
                            safe_on: false,
                            pulse_ms: 100,
                        }],
                        ..ResolvedSiteSettings::default()
                    },
                )]);
                let converted =
                    radio.borrow_equipment_pins(&mut acquisition, &Default::default(), |a, b| {
                        a == "/dev/parport7" && b == "/dev/parallel-alias"
                    });
                assert_eq!(converted.is_ok(), allowed, "pin {pin}");
                let settings = &radio.port(id(2)).unwrap().interface.parallel.outputs;
                assert_eq!(settings[1], ParallelOutput::PushToTalk);
                if allowed {
                    let output = &acquisition[&site].outputs[0];
                    assert!(output.endpoint.is_none());
                    assert_eq!(output.interface.as_ref().unwrap().port, id(2));
                    assert_eq!(
                        output.interface.as_ref().unwrap().property,
                        "/parallel/pins/4"
                    );
                    assert_eq!(settings[2], ParallelOutput::Low);
                }
            }
        },
    );
}

#[test]
fn shared_radio_inputs_borrow_without_claiming_a_second_output_writer() {
    use rpt_advanced_core::config::{
        InputSettings, OutputSettings, ResolvedSiteSettings, SiteBackend, SiteEndpoint,
        resources::profiles::radio::{GpioMode, ParallelInput},
    };
    use std::collections::BTreeMap;

    let site = ResourceScope::Site(id(1));
    let parallel_contact = |pin: &str| InputSettings {
        name: "contact".into(),
        enabled: true,
        endpoint: Some(SiteEndpoint {
            backend: SiteBackend::Parallel,
            device: "/dev/parport7".into(),
            channel: pin.into(),
        }),
        interface: None,
        active_high: true,
        debounce_ms: 0,
        dtmf_id: None,
        on_active: vec![],
        on_inactive: vec![],
    };
    for (audio_backend, identifier, active_high, expected_gpio) in [
        (
            "radio_interface",
            "fixture-radio",
            false,
            Some(GpioMode::High),
        ),
        (
            "radio_interface",
            "fixture-radio",
            true,
            Some(GpioMode::Low),
        ),
        ("alsa", "hw:3,0", true, None),
    ] {
        let lamp = OutputSettings {
            name: "lamp".into(),
            enabled: true,
            endpoint: Some(SiteEndpoint {
                backend: SiteBackend::Cm119,
                device: identifier.into(),
                channel: "4".into(),
            }),
            interface: None,
            active_high,
            startup_on: false,
            safe_on: false,
            pulse_ms: 100,
        };
        with_port(
            &[
                (
                    true,
                    Kind::Interface,
                    Some(json!({
                        "audio":{"device_identifier":identifier,"backend":audio_backend},
                        "parallel":{"device":"/dev/parport7"}
                    })),
                ),
                (
                    true,
                    Kind::RxSignaling,
                    Some(json!({"squelch":{"source":"parallel","pin":[10]}})),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({"ptt":{"source":"parallel","pin":[3]}})),
                ),
            ],
            |candidate| {
                let mut radio = candidate.resolve_radio_profiles().unwrap();
                let same_device = |a: &str, b: &str| a == b;
                let devices = Default::default();
                let occupied = parallel_contact("10");
                let mut conflicting = BTreeMap::from([(
                    site,
                    ResolvedSiteSettings {
                        inputs: vec![occupied.clone()],
                        ..Default::default()
                    },
                )]);
                assert!(
                    radio
                        .borrow_equipment_pins(&mut conflicting, &devices, same_device)
                        .is_err()
                );
                assert_eq!(conflicting[&site].inputs, [occupied]);

                let mut acquisition = BTreeMap::from([(
                    site,
                    ResolvedSiteSettings {
                        inputs: vec![parallel_contact("12")],
                        outputs: vec![lamp.clone()],
                        ..Default::default()
                    },
                )]);
                radio
                    .borrow_equipment_pins(&mut acquisition, &devices, same_device)
                    .unwrap();
                let port = radio.port(id(2)).unwrap();
                assert_eq!(
                    port.interface.parallel.inputs[..2],
                    [ParallelInput::Carrier, ParallelInput::Input]
                );
                assert_eq!(
                    port.interface.gpio.pins[3],
                    expected_gpio.unwrap_or(GpioMode::Input)
                );

                let settings = acquisition.get_mut(&site).unwrap();
                assert!(settings.inputs[0].endpoint.is_none());
                assert_eq!(
                    settings.inputs[0].interface.as_ref().unwrap().property,
                    "/parallel/pins/12"
                );
                if expected_gpio.is_some() {
                    assert!(settings.outputs[0].endpoint.is_none());
                    assert_eq!(
                        settings.outputs[0].interface.as_ref().unwrap().property,
                        "/gpio/pins/4"
                    );
                    settings.outputs.push(OutputSettings {
                        name: "duplicate".into(),
                        ..lamp
                    });
                    assert!(
                        radio
                            .borrow_equipment_pins(&mut acquisition, &devices, same_device)
                            .is_err()
                    );
                    assert!(acquisition[&site].outputs[1].endpoint.is_some());
                } else {
                    assert_eq!(settings.outputs, [lamp]);
                }
            },
        );
    }
}

#[test]
fn shared_sound_chip_contacts_can_only_borrow_free_input_pins() {
    use rpt_advanced_core::config::{
        InputSettings, ResolvedSiteSettings, SiteBackend, SiteEndpoint,
    };
    use std::collections::BTreeMap;

    for (gpio, rx, tx, contacts) in [
        (
            json!({"wiring_profile":"dudeusb","pins":{"1":"out0","4":"out1"},"clip_led_pin":4}),
            json!({}),
            json!({}),
            &[
                ("1", None),
                ("3", None),
                ("4", None),
                ("5", Some("/gpio/pins/5")),
            ][..],
        ),
        (
            json!({"wiring_profile":"sphusb"}),
            json!({
                "squelch":{"source":"radio_interface_gpio","pin":[3]},
                "ctcss":{"source":"radio_interface_gpio","pin":[2],"enabled":true}
            }),
            json!({"ptt":{"source":"radio_interface_gpio","pin":[4]}}),
            &[
                ("2", None),
                ("3", None),
                ("4", None),
                ("1", Some("/gpio/pins/1")),
            ][..],
        ),
    ] {
        with_port(
            &[
                (
                    true,
                    Kind::Interface,
                    Some(json!({"audio":{"device_identifier":"fixture-radio"},"gpio":gpio})),
                ),
                (true, Kind::RxSignaling, Some(rx)),
                (true, Kind::TxSignaling, Some(tx)),
            ],
            |candidate| {
                let mut radio = candidate.resolve_radio_profiles().unwrap();
                assert!(radio.warnings().is_empty());
                let site = ResourceScope::Site(id(1));
                for &(pin, property) in contacts {
                    let endpoint = SiteEndpoint {
                        backend: SiteBackend::Cm119,
                        device: "fixture-radio".into(),
                        channel: pin.into(),
                    };
                    let mut acquisition = BTreeMap::from([(
                        site,
                        ResolvedSiteSettings {
                            inputs: vec![InputSettings {
                                name: "contact".into(),
                                enabled: true,
                                endpoint: Some(endpoint.clone()),
                                interface: None,
                                active_high: true,
                                debounce_ms: 0,
                                dtmf_id: None,
                                on_active: vec![],
                                on_inactive: vec![],
                            }],
                            ..Default::default()
                        },
                    )]);
                    let result = radio.borrow_equipment_pins(
                        &mut acquisition,
                        &Default::default(),
                        |a, b| a == b,
                    );
                    let contact = &acquisition[&site].inputs[0];
                    if let Some(property) = property {
                        result.unwrap();
                        assert!(contact.endpoint.is_none());
                        let bound = contact.interface.as_ref().unwrap();
                        assert_eq!((bound.port, bound.property.as_str()), (id(2), property));
                    } else {
                        assert!(result.is_err(), "pin {pin}");
                        assert!(contact.interface.is_none());
                        assert_eq!(contact.endpoint.as_ref(), Some(&endpoint));
                    }
                }
            },
        );
    }
}

#[test]
fn equipment_cannot_reassign_an_active_external_encoder_output() {
    use rpt_advanced_core::config::{
        OutputSettings, ResolvedSiteSettings, SiteBackend, SiteEndpoint,
    };
    use std::collections::BTreeMap;

    for (encoder, backend, source, device) in [
        (
            "ctcss",
            SiteBackend::Cm119,
            "radio_interface_gpio",
            "fixture-radio",
        ),
        ("dcs", SiteBackend::Parallel, "parallel", "/dev/parport7"),
    ] {
        with_port(
            &[
                (
                    true,
                    Kind::Interface,
                    Some(json!({
                        "audio":{"device_identifier":"fixture-radio"},
                        "parallel":{"device":"/dev/parport7"}
                    })),
                ),
                (
                    true,
                    Kind::TxSignaling,
                    Some(json!({
                        "ptt":{"source":"parallel","pin":[3]},
                        (encoder):{"enabled":true,"source":"external","output":{"source":source,"pin":[4]}}
                    })),
                ),
            ],
            |candidate| {
                let mut radio = candidate.resolve_radio_profiles().unwrap();
                let tx = &radio.port(id(2)).unwrap().signals.tx;
                assert_eq!(tx.ctcss.enabled, encoder == "ctcss");
                assert_eq!(tx.dcs.enabled, encoder == "dcs");
                let mut acquisition = BTreeMap::from([(
                    ResourceScope::Site(id(1)),
                    ResolvedSiteSettings {
                        outputs: vec![OutputSettings {
                            name: "relay".into(),
                            enabled: true,
                            endpoint: Some(SiteEndpoint {
                                backend,
                                device: device.into(),
                                channel: "4".into(),
                            }),
                            interface: None,
                            active_high: true,
                            startup_on: false,
                            safe_on: false,
                            pulse_ms: 100,
                        }],
                        ..ResolvedSiteSettings::default()
                    },
                )]);
                assert!(
                    radio
                        .borrow_equipment_pins(&mut acquisition, &Default::default(), |a, b| a == b)
                        .is_err()
                );
                if encoder == "ctcss" {
                    let site = ResourceScope::Site(id(1));
                    acquisition.get_mut(&site).unwrap().outputs[0].endpoint = Some(SiteEndpoint {
                        backend: SiteBackend::Parallel,
                        device: "/dev/parport7".into(),
                        channel: "5".into(),
                    });
                    radio
                        .borrow_equipment_pins(&mut acquisition, &Default::default(), |a, b| a == b)
                        .unwrap();
                    let output = &acquisition[&site].outputs[0];
                    let bound = output.interface.as_ref().unwrap();
                    assert_eq!(
                        (bound.port, bound.property.as_str()),
                        (id(2), "/parallel/pins/5")
                    );
                    assert!(output.endpoint.is_none());
                }
            },
        );
    }
}

#[cfg(all(target_os = "linux", any(target_arch = "x86", target_arch = "x86_64")))]
#[test]
fn site_equipment_borrows_raw_parallel_io_only_at_the_claimed_address() {
    use rpt_advanced_core::config::{
        OutputSettings, ResolvedSiteSettings, SiteBackend, SiteEndpoint,
        resources::profiles::devices::EquipmentDevice,
    };
    use std::collections::BTreeMap;

    let owner = ResourceScope::Site(id(1));
    with_port(
        &[
            (
                true,
                Kind::Interface,
                Some(json!({"parallel":{"device":"","base_address":888}})),
            ),
            (
                true,
                Kind::TxSignaling,
                Some(json!({"ptt":{"source":"parallel","pin":[3]}})),
            ),
        ],
        |candidate| {
            for (base_address, borrowed) in [(888, true), (632, false)] {
                let mut radio = candidate.resolve_radio_profiles().unwrap();
                let devices = BTreeMap::from([(
                    (SiteBackend::Parallel, "/dev/port".into()),
                    EquipmentDevice::Parallel {
                        base_address: Some(base_address),
                    },
                )]);
                let mut acquisition = BTreeMap::from([(
                    owner,
                    ResolvedSiteSettings {
                        outputs: vec![OutputSettings {
                            name: "relay".into(),
                            enabled: true,
                            endpoint: Some(SiteEndpoint {
                                backend: SiteBackend::Parallel,
                                device: "/dev/port".into(),
                                channel: "4".into(),
                            }),
                            interface: None,
                            active_high: true,
                            startup_on: true,
                            safe_on: false,
                            pulse_ms: 100,
                        }],
                        ..ResolvedSiteSettings::default()
                    },
                )]);
                radio
                    .borrow_equipment_pins(&mut acquisition, &devices, |a, b| a == b)
                    .unwrap();
                let relay = &acquisition[&owner].outputs[0];
                assert_eq!(relay.endpoint.is_none(), borrowed);
                assert_eq!(
                    relay.interface.as_ref().map(|p| p.property.as_str()),
                    borrowed.then_some("/parallel/pins/4")
                );
            }
        },
    );
}
