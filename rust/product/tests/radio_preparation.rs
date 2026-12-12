//! Real, hardware-independent USBRadioPlus peer-role preparation.
use rptadv_product::configuration_radio::{PreparationError, RadioPreparationApi};

#[test]
fn absent_roles_compare_after_dropping_the_original_api_and_can_construct_distinct_live_peers() {
    let api = RadioPreparationApi::open().expect("matched product capability");
    let left = api.prepare_link(None).unwrap();
    let right = api.prepare_link(None).unwrap();
    drop(api);
    assert!(left.equivalent(&right).unwrap());
    let mut a = left.prepare_peer(8000, 160).unwrap();
    let mut b = right.prepare_peer(16000, 320).unwrap();
    drop((left, right));
    let mut x = [8000i16; 160];
    let mut y = [-8000i16; 320];
    a.process(&mut x).unwrap();
    b.process(&mut y).unwrap();
    assert_eq!(x, [8000i16; 160]);
    assert_eq!(y, [-8000i16; 320]);
}

#[test]
fn refuses_a_loaded_provider_without_the_required_preparation_capability() {
    let radio_abi = std::path::Path::new("librptadvradio.so.5");
    // SAFETY: this is the installed native radio SDK. It does not export the
    // USBRadioPlus preparation getters and loading it does not acquire a radio.
    let _loaded =
        unsafe { libloading::Library::new(radio_abi) }.expect("installed native radio ABI");
    assert!(matches!(
        unsafe { RadioPreparationApi::open_at(radio_abi) },
        Err(PreparationError::Unavailable)
    ));
}

use rpt_advanced_core::config::resources::{
    candidate::ResourceKind as K, profiles::radio::RadioPortProfile,
};
use serde_json::{Value, json};

fn station(f: impl FnOnce(&RadioPortProfile)) {
    station_with(&[], f)
}

fn station_with(extra: &[(K, Value)], f: impl FnOnce(&RadioPortProfile)) {
    station_inheriting(&[], extra, |p, _| f(p));
}

fn station_inheriting(
    parent: &[(K, Value)],
    extra: &[(K, Value)],
    f: impl FnOnce(
        &RadioPortProfile,
        &[rpt_advanced_core::config::resources::candidate::CandidateWarning],
    ),
) {
    use rpt_advanced_core::config::resources::{
        PortKey,
        candidate::{
            CapturedResource, ModularCandidate, ResourceBinding, ResourceId, ResourceRegistry,
            ResourceScope,
        },
    };
    let id = |i| {
        format!("00000000-0000-4000-8000-{i:012x}")
            .parse::<ResourceId>()
            .unwrap()
    };
    let site = id(1);
    let port = id(2);
    let mut body = vec![
        (
            K::Interface,
            json!({"audio":{"device_identifier":" exact; # port ", "input_gain_db":0.0}}),
        ),
        (K::PeerAudio, json!({"input_gain_db":-6})),
        (K::Radio, json!({"duplex_mode":"full"})),
        (
            K::RxSignaling,
            json!({"squelch":{"level":500},"timing":{"on_delay_ms":21}}),
        ),
        (K::TxSignaling, json!({"ptt":{"timing":{"settle_ms":77}}})),
    ];
    for (kind, configuration) in extra {
        if let Some((_, existing)) = body.iter_mut().find(|(k, _)| k == kind) {
            *existing = configuration.clone()
        } else {
            body.push((*kind, configuration.clone()))
        }
    }
    let mut bindings: Vec<_> = body
        .iter()
        .enumerate()
        .map(|(i, (kind, _))| ResourceBinding {
            scope: ResourceScope::Port(port),
            kind: *kind,
            id: id(3 + i),
        })
        .collect();
    for (kind, value) in parent {
        bindings.push(ResourceBinding {
            scope: ResourceScope::Site(site),
            kind: *kind,
            id: id(3 + body.len()),
        });
        body.push((*kind, value.clone()));
    }
    let registry = ResourceRegistry::new(
        site,
        &[(port, PortKey::new("literal display #"))],
        &bindings,
    )
    .unwrap();
    let bodies: Vec<_> = registry
        .bindings()
        .map(|b| {
            let mut r = json!({"id":b.id.to_string(),"kind":b.kind.as_str()});
            r["configuration"] = if b.id == site {
                json!({"inherit_from":null,"name":"site"})
            } else if b.id == port {
                r["key"] = json!("literal display #");
                json!({"inherit_from":"site","name":"local"})
            } else {
                body[bindings.iter().position(|v| v.id == b.id).unwrap()]
                    .1
                    .clone()
            };
            (b, serde_json::to_vec(&r).unwrap())
        })
        .collect();
    let captured = bodies
        .iter()
        .map(|(b, v)| CapturedResource {
            binding: *b,
            json: v,
        })
        .collect::<Vec<_>>();
    let candidate = ModularCandidate::assemble(&registry, &captured).unwrap();
    let radios = candidate.resolve_radio_profiles().unwrap();
    f(radios.port(port).unwrap(), radios.warnings())
}

#[test]
fn actual_prepared_station_visits_typed_values_and_uses_port_uuid_identity() {
    station(|p| {
        let api = RadioPreparationApi::open().unwrap();
        let a = api.prepare_station(p, "6").unwrap();
        let b = api.prepare_station(p, "6").unwrap();
        drop(api);
        assert!(a.equivalent(&b).unwrap());
        assert_eq!(a.port_id(), p.id);
        let inspection = a.inspect().unwrap();
        assert_eq!(
            inspection.device_identifier.as_deref(),
            Some(" exact; # port ")
        );
        assert_eq!(inspection.receive_on_delay_blocks, 2);
        assert_eq!(inspection.settle_ms, 77);
        assert!(inspection.full_duplex);
        assert!(a.remote_commands().unwrap().is_none());
        let mut x = a.prepare_peer(8000, 160).unwrap();
        drop((a, b));
        let mut pcm = [8000i16; 160];
        x.process(&mut pcm).unwrap();
    });
}

#[test]
fn changing_only_tx_settle_grace_changes_the_prepared_station() {
    station(|profile| {
        let api = RadioPreparationApi::open().unwrap();
        let original = api.prepare_station(profile, "6").unwrap();
        let mut changed = profile.clone();
        changed.settings.signals.tx.settle_grace_ms = 0;
        let updated = api.prepare_station(&changed, "6").unwrap();
        assert!(!original.equivalent(&updated).unwrap());
        assert_eq!(original.controller_policy(), updated.controller_policy());
    });
}

#[test]
fn a_matching_product_can_compare_neutral_and_configured_peer_roles_after_station_preparation() {
    station(|p| {
        let api = RadioPreparationApi::open().unwrap();
        let neutral = api.prepare_link(None).unwrap();
        let selected = api.prepare_link(p.processing.link.as_ref()).unwrap();
        assert!(!neutral.equivalent(&selected).unwrap());
        let mut active = selected.prepare_peer(8000, 160).unwrap();
        let mut pcm = [8000i16; 160];
        active.process(&mut pcm).unwrap();
        assert!(pcm[120] < 8000);
    });
}

#[test]
fn native_create_rejects_an_empty_provider_manifest_and_keeps_the_prepared_station() {
    use rptadv_product::configuration_radio::NativeBindings;
    use std::sync::Arc;
    station(|p| {
        let api = RadioPreparationApi::open().unwrap();
        let prepared = api.prepare_station(p, "6").unwrap();
        // SAFETY: these zero-filled ABI records contain no callbacks, pointers or borrowed resources.
        // They intentionally advertise an unsupported manifest. The owning Arc remains alive.
        let bindings = unsafe {
            NativeBindings::from_owned(Arc::new(()), std::mem::zeroed(), std::mem::zeroed())
        };
        assert!(prepared.create_stopped(bindings, 1, 160).is_err());
        assert_eq!(prepared.inspect().unwrap().settle_ms, 77);
    });
}

#[test]
fn released_remote_engine_admits_a_policy_and_preserves_the_prepared_owner_when_another_is_rejected()
 {
    use rpt_advanced_core::remote_base_command::RemoteDtmfAccess;

    let radio = json!({"startup_memory":1,"duplex_mode":"full"});
    let mem = json!({"entries":[{"frequency":146.940001,"offset":{"enabled":true,"direction":"minus","frequency":0.600001},"mode":"FM","tx_ctcss":{"enabled":false,"frequency":100},"rx_ctcss":{"enabled":false,"frequency":100}}]});
    let control = json!({"enabled":true,"backend":"hamlib","access":"open","hamlib":{"model":"RIG_MODEL_DUMMY","device":" /optional #; device ","options":{"literal":" a;b# "}}});
    let mut rows = vec![
        (K::Radio, radio),
        (K::Control, control),
        (
            K::Limits,
            json!({"rx_ranges_mhz":[[144,148]],"tx_ranges_mhz":[[144,148]],"modes":["FM"]}),
        ),
        (K::Memories, mem),
    ];
    let api = RadioPreparationApi::open().unwrap();
    let mut current = None;
    station_with(&rows, |p| {
        let diagnostic = format!("{:?}", p.remote);
        assert!(diagnostic.contains("transport_option_count: 2"));
        assert!(!diagnostic.contains("/optional #; device"));
        assert!(!diagnostic.contains("a;b#"));
        current = Some(api.prepare_station(p, "782").unwrap());
    });
    let current = current.unwrap();
    let open = current.remote_commands().unwrap().unwrap();
    assert_eq!(open.prefix, "782");
    assert_eq!(open.access, RemoteDtmfAccess::Open);

    let mut default_access = rows.clone();
    let (_, control) = default_access
        .iter_mut()
        .find(|(kind, _)| *kind == K::Control)
        .unwrap();
    control.as_object_mut().unwrap().remove("access");
    station_with(&default_access, |p| {
        let station = api.prepare_station(p, "782").unwrap();
        let locked = station.remote_commands().unwrap().unwrap();
        assert_eq!(locked.prefix, open.prefix);
        assert_eq!(locked.access, RemoteDtmfAccess::Locked);
    });
    let mut speaker_only = rows.clone();
    speaker_only.push((K::TxSignaling, json!({"ptt":{"source":"none"}})));
    station_with(&speaker_only, |p| {
        let Err(error) = api.prepare_station(p, "782") else {
            panic!("remote control requires a PTT actuator");
        };
        assert_eq!(error, PreparationError::Unsupported("ptt_source"));
        assert_eq!(
            error.to_string(),
            "radio capability unavailable for ptt_source"
        );
    });
    // The public memory has no established RF power. The provider must enforce the authored ceiling.
    rows.push((K::Power, json!({"max_w":15.25})));
    station_with(&rows, |p| {
        let Err(error) = api.prepare_station(p, "782") else {
            panic!("provider must enforce maximum RF power");
        };
        let PreparationError::Rejected { field, status } = &error else {
            panic!("expected a provider rejection, got {error}");
        };
        assert_ne!(*status, 0);
        assert_eq!(field.as_deref(), Some("remote"));
        assert_eq!(
            error.to_string(),
            format!("radio provider rejected remote ({status})")
        );
    });
    assert_eq!(current.remote_commands().unwrap(), Some(open));
}

#[test]
fn controller_owned_tx_admission_is_independent_from_native_audio_and_rollback_equality() {
    station(|baseline| {
        let api = RadioPreparationApi::open().unwrap();
        let active = api.prepare_station(baseline, "6").unwrap();
        station_with(
            &[
                (K::TxAudio, json!({"enabled":false})),
                (
                    K::Radio,
                    json!({"duplex_mode":"full","parrot":{"enabled":true}}),
                ),
            ],
            |changed| {
                let prepared = api.prepare_station(changed, "6").unwrap();
                assert!(!active.equivalent(&prepared).unwrap());
                let policy = prepared.controller_policy();
                assert!(!policy.transmit_enabled);
                let mut settings = Default::default();
                policy.apply(&mut settings);
                assert!(settings.parrot_enabled);
            },
        );
    });
}

#[test]
fn physical_parallel_inputs_prepare_with_per_pin_polarity_and_positive_radio_qualification() {
    let api = RadioPreparationApi::open().unwrap();
    for (name, expected_source) in [("squelch", 5), ("ctcss", 4)] {
        let prepare = |inverted| {
            let mut owner = None;
            station_with(
                &[(
                    K::RxSignaling,
                    json!({(name):{"enabled":true,"source":"parallel","pin":[10,12],"inverted":inverted}}),
                )],
                |profile| owner = Some(api.prepare_station(profile, "6").unwrap()),
            );
            owner.unwrap()
        };
        let active_low = prepare(true);
        let active_high = prepare(false);
        assert!(!active_low.equivalent(&active_high).unwrap());
        active_low
            .visit(|station| {
                // SAFETY: native visit retains the radio request through this synchronous call.
                let radio = unsafe { station.radio.as_ref().unwrap() };
                let qualifier = if name == "squelch" {
                    radio.qualification.carrier_source
                } else {
                    radio.qualification.subaudible_source
                };
                assert_eq!(qualifier, expected_source);
            })
            .unwrap();
    }
}

#[test]
fn physical_ordinary_parallel_ptt_prepares_for_sound_chip_and_generic_alsa_without_remote_policy() {
    let api = RadioPreparationApi::open().unwrap();
    let mut previous = None;
    for backend in ["radio_interface", "alsa"] {
        let resources = [
            (
                K::Interface,
                json!({"audio":{"backend":backend,"device_identifier":"hw:2,0"}}),
            ),
            (
                K::TxSignaling,
                json!({"ptt":{"source":"parallel","pin":[2,3],"inverted":true}}),
            ),
        ];
        station_with(&resources, |profile| {
            let station = api.prepare_station(profile, "6").unwrap();
            assert!(station.remote_commands().unwrap().is_none());
            if let Some(usb) = &previous {
                assert!(!station.equivalent(usb).unwrap());
            }
            previous = Some(station);
        });
    }
}
#[test]
fn r1_operating_ctcss_frequency_changes_the_visited_decoder_mask_and_semantic_equality() {
    use rpt_advanced_core::config::resources::profiles::radio::Tones;
    let api = RadioPreparationApi::open().unwrap();
    let mut previous = None;
    for hz in [100, 123] {
        station_with(
            &[(
                K::RxSignaling,
                json!({"ctcss":{"enabled":true,"source":"dsp","frequency_hz":hz}}),
            )],
            |p| {
                let candidate = api.prepare_station(p, "6").unwrap();
                candidate
                    .visit(|s| {
                        // SAFETY: the provider lends the radio and its decoder mask for this visit.
                        let r = unsafe { s.radio.as_ref() }.unwrap();
                        assert_eq!(
                            r.receive.ctcss_tone_mask,
                            1 << Tones::native_index(hz * 10).unwrap()
                        );
                    })
                    .unwrap();
                if let Some(old) = previous.as_ref() {
                    assert!(!candidate.equivalent(old).unwrap())
                }
                previous = Some(candidate);
            },
        );
    }
}
#[test]
fn r1_many_to_one_ctcss_map_preserves_each_native_decoder_slot() {
    use rpt_advanced_core::config::resources::profiles::radio::Tones;
    let api = RadioPreparationApi::open().unwrap();
    station_with(
        &[
            (
                K::RxSignaling,
                json!({"ctcss":{"enabled":true,"tones_hz":[100,123]}}),
            ),
            (
                K::TxSignaling,
                json!({"ctcss":{"enabled":true,"tones_hz":[88.5,88.5]}}),
            ),
        ],
        |p| {
            assert_eq!(p.signals.tx.ctcss.tones.ordered, [885, 885]);
            api.prepare_station(p, "6")
                .unwrap()
                .visit(|s| {
                    // SAFETY: these indexed rows are borrowed from the live native visitor.
                    let r = unsafe { s.radio.as_ref() }.unwrap();
                    for hz in [1000, 1230] {
                        assert_eq!(
                            r.transmit.mapped_ctcss_frequency_tenths_hz
                                [Tones::native_index(hz).unwrap()],
                            885
                        );
                    }
                })
                .unwrap();
        },
    );
}

#[test]
fn explicit_parallel_signal_roles_prepare_the_same_native_owner_with_or_without_stale_interface_assignments()
 {
    let api = RadioPreparationApi::open().unwrap();
    let mut previous = None;
    for stale in [false, true] {
        let mut interface = json!({"audio":{"device_identifier":"test"},"parallel":{"outputs":{"5":"out1"},"inputs":{"15":"in"}}});
        if stale {
            interface["parallel"]["outputs"]["2"] = json!("ptt");
            interface["parallel"]["inputs"]["10"] = json!("cor");
        }
        let rows = [
            (K::Interface, interface),
            (
                K::RxSignaling,
                json!({"squelch":{"source":"parallel","pin":[12]}}),
            ),
            (
                K::TxSignaling,
                json!({"ptt":{"source":"parallel","pin":[3]}}),
            ),
            (K::Radio, json!({"startup_memory":1})),
            (
                K::Control,
                json!({"enabled":true,"backend":"hamlib","hamlib":{"model":"RIG_MODEL_DUMMY"}}),
            ),
            (
                K::Limits,
                json!({"rx_ranges_mhz":[[144,148]],"tx_ranges_mhz":[[144,148]],"modes":["FM"]}),
            ),
            (
                K::Memories,
                json!({"entries":[{"frequency":146.52,"offset":{"enabled":false,"direction":"minus","frequency":0.6},"mode":"FM","tx_ctcss":{"enabled":false,"frequency":100},"rx_ctcss":{"enabled":false,"frequency":100}}]}),
            ),
        ];
        station_with(&rows, |p| {
            let prepared = api.prepare_station(p, "782").unwrap();
            if let Some(old) = previous.as_ref() {
                assert!(prepared.equivalent(old).unwrap());
            }
            previous = Some(prepared);
        });
    }
}

#[test]
fn r2_disabled_parallel_ctcss_preserves_the_dormant_frequency_and_prepares_without_a_decoder() {
    let api = RadioPreparationApi::open().unwrap();
    station_with(
        &[(
            K::RxSignaling,
            json!({"ctcss":{"enabled":false,"source":"parallel","pin":[10],"frequency_hz":123.4}}),
        )],
        |p| {
            let tone = &p.signals.rx.ctcss;
            assert!(!tone.enabled);
            assert_eq!(tone.tones.frequency, 1234);
            let station = api
                .prepare_station(p, "6")
                .expect("disabled physical qualifier with a valid dormant setting");
            station
                .visit(|s| {
                    // SAFETY: the matched provider lends this radio record only for this visit.
                    let r = unsafe { s.radio.as_ref() }.unwrap();
                    assert_eq!(r.receive.ctcss_enabled, 0);
                    assert_eq!(r.qualification.subaudible_source, 0);
                })
                .unwrap();
            assert_eq!(tone.tones.ordered, [1000]);
        },
    );
}

#[test]
fn r2_parallel_decoder_length_fallback_keeps_the_native_default_table() {
    let api = RadioPreparationApi::open().unwrap();
    let rx = json!({"ctcss":{"enabled":true,"source":"parallel","pin":[10],"frequency_hz":123.4,"tones_hz":[100,123]}});
    let tx = json!({"ctcss":{"enabled":true,"source":"dsp","tones_hz":[88.5]}});
    station_with(&[(K::RxSignaling, rx), (K::TxSignaling, tx)], |p| {
        assert_eq!(p.signals.rx.ctcss.tones.frequency, 1234);
        let station = api
            .prepare_station(p, "6")
            .expect("parallel input and one effective map entry");
        station
            .visit(|s| {
                // SAFETY: the matched provider lends this radio record only for this visit.
                let r = unsafe { s.radio.as_ref() }.unwrap();
                assert_eq!(r.receive.ctcss_enabled, 0);
                assert_eq!(r.qualification.subaudible_source, 4);
            })
            .unwrap();
        assert_eq!(p.signals.rx.ctcss.tones.ordered, [1000]);
        assert_eq!(p.signals.tx.ctcss.tones.ordered, [885]);
    });
}

#[test]
fn physical_ordinary_hamlib_owns_only_configured_ptt_without_a_startup_memory() {
    let api = RadioPreparationApi::open().unwrap();
    let resources = [
        (
            K::Control,
            json!({"enabled":false,"backend":"hamlib","hamlib":{"model":"RIG_MODEL_DUMMY","options":{"ptt_type":"RIG"}}}),
        ),
        (K::TxSignaling, json!({"ptt":{"source":"hamlib"}})),
    ];
    station_with(&resources, |profile| {
        assert!(!profile.remote.enabled);
        let station = api.prepare_station(profile, "6").unwrap();
        assert!(station.remote_commands().unwrap().is_none());
    });
}

#[test]
fn physical_dedicated_serial_station_prepares_both_modem_directions_without_cat() {
    use rpt_advanced_core::config::resources::profiles::radio::SignalSource;
    let api = RadioPreparationApi::open().unwrap();
    let resources = [
        (
            K::Interface,
            json!({"audio":{"backend":"alsa","device_identifier":"hw:3,0"},"serial":{"device":"/fixture/modem"}}),
        ),
        (
            K::RxSignaling,
            json!({"squelch":{"source":"serial","pin":["CTS","DSR"],"inverted":true},"ctcss":{"enabled":true,"source":"serial","pin":["DCD","RI"]}}),
        ),
        (
            K::TxSignaling,
            json!({"ptt":{"source":"serial","pin":["DTR","RTS"],"inverted":true}}),
        ),
    ];
    station_with(&resources, |profile| {
        assert_eq!(
            profile.signals.rx.squelch.binding.source,
            SignalSource::Serial
        );
        assert_eq!(profile.signals.rx.squelch.binding.pins, [8, 6]);
        assert_eq!(profile.signals.tx.ptt.pins, [4, 7]);
        let candidate = api.prepare_station(profile, "6").unwrap();
        assert!(candidate.remote_commands().unwrap().is_none());
    });
}

#[test]
fn physical_explicit_keyboard_endpoint_prepares_receive_carrier_without_changing_actuator() {
    use rpt_advanced_core::config::resources::profiles::radio::SignalSource;
    let api = RadioPreparationApi::open().unwrap();
    station_with(
        &[
            (
                K::Interface,
                json!({"audio":{"device_selection":"automatic_lowest_alsa_card"},"keyboard":{"device":"/fixture/explicit-event"}}),
            ),
            (
                K::RxSignaling,
                json!({"squelch":{"source":"key_down","scancode":42,"inverted":true}}),
            ),
        ],
        |profile| {
            assert_eq!(
                profile.signals.rx.squelch.binding.source,
                SignalSource::KeyDown
            );
            assert_eq!(profile.signals.tx.ptt.source, SignalSource::SoundChipGpio);
            let station = api.prepare_station(profile, "6").unwrap();
            station
                .visit(|record| {
                    // SAFETY: this callback borrows the matched provider-owned radio record.
                    let radio = unsafe { record.radio.as_ref() }.unwrap();
                    assert_eq!(radio.qualification.carrier_source, 7);
                })
                .unwrap();
        },
    );
}

#[test]
fn physical_serial_ptt_and_separate_external_encoder_prepare_with_independent_polarity() {
    use rpt_advanced_core::config::resources::profiles::radio::SignalSource;
    let api = RadioPreparationApi::open().unwrap();
    station_with(
        &[
            (
                K::Interface,
                json!({"audio":{"device_selection":"automatic_lowest_alsa_card"},"serial":{"device":"/fixture/modem"}}),
            ),
            (
                K::TxSignaling,
                json!({
                    "ptt":{"source":"serial","pin":["RTS"]},
                    "ctcss":{"enabled":true,"source":"external","output":{"source":"serial","pin":["DTR"],"inverted":true}}
                }),
            ),
        ],
        |profile| {
            let binding = profile.signals.tx.ctcss.output.as_ref().unwrap();
            assert_eq!(binding.source, SignalSource::Serial);
            assert_eq!(binding.serial_pins().collect::<Vec<_>>(), ["DTR"]);
            assert!(binding.inverted);
            assert!(
                api.prepare_station(profile, "6")
                    .unwrap()
                    .remote_commands()
                    .unwrap()
                    .is_none()
            );
        },
    );
}

#[test]
fn inherited_serial_stop_bits_prepare_with_independent_port_overrides() {
    use rpt_advanced_core::config::resources::ResourceWarning;
    let parent = [(
        K::Interface,
        json!({"serial":{"data_bits":8,"stop_bits":1}}),
    )];
    let child = [
        (
            K::Interface,
            json!({"audio":{"backend":"alsa","device_identifier":"hw:3,0"},"serial":{"device":"/fixture/tty","baud_rate":19200,"stop_bits":1.5}}),
        ),
        (
            K::RxSignaling,
            json!({"squelch":{"source":"serial","pin":["CTS"]}}),
        ),
        (
            K::TxSignaling,
            json!({"ptt":{"source":"serial","pin":["RTS"]}}),
        ),
    ];
    station_inheriting(&parent, &child, |profile, warnings| {
        let config = &profile.interface.serial;
        assert_eq!(
            (config.data_bits, config.stop_bits, config.baud_rate),
            (8, 1.0, 19200)
        );
        assert!(warnings.iter().any(|w| w.resource.kind == K::Interface
            && matches!(w.warning, ResourceWarning::InvalidValue("stop_bits"))));
        RadioPreparationApi::open()
            .unwrap()
            .prepare_station(profile, "6")
            .unwrap();
    });
}

#[test]
fn physical_radio_interface_roles_preserve_both_native_polarities() {
    let api = RadioPreparationApi::open().unwrap();
    for (carrier, inverted, expected) in [
        (true, false, (3, 0)),
        (true, true, (4, 0)),
        (false, false, (8, 1)),
        (false, true, (8, 2)),
    ] {
        let rx = json!({
            "squelch":{"enabled":carrier,"source":"radio_interface_gpio","inverted":inverted},
            "ctcss":{"enabled":!carrier,"source":"radio_interface_gpio","inverted":inverted}
        });
        station_with(&[(K::RxSignaling, rx)], |profile| {
            let prepared = api.prepare_station(profile, "6").unwrap();
            prepared
                .visit(|station| {
                    // SAFETY: this synchronous visit borrows the complete accepted template.
                    let radio = unsafe { station.radio.as_ref() }.unwrap();
                    assert_eq!(
                        (
                            radio.qualification.carrier_source,
                            radio.qualification.subaudible_source
                        ),
                        expected
                    );
                })
                .unwrap();
        });
    }
}

#[test]
fn exact_alsa_microphone_and_speaker_prepare_without_a_physical_transmitter() {
    let api = RadioPreparationApi::open().unwrap();
    for (source, controls) in [
        ("key_down", json!({"source":"key_down","scancode":42})),
        ("serial", json!({"source":"serial","pin":["CTS"]})),
    ] {
        let resources = [
            (
                K::Interface,
                json!({"audio":{"backend":"alsa","device_identifier":"hw:3,0"},
                "keyboard":{"device":"/fixture/explicit-event"},"serial":{"device":"/fixture/modem"}}),
            ),
            (K::RxSignaling, json!({"squelch":controls})),
            (K::TxSignaling, json!({"ptt":{"timing":{"settle_ms":500}}})),
        ];
        station_with(&resources, |profile| {
            assert_eq!(profile.signals.rx.squelch.binding.source.as_str(), source);
            assert_eq!(
                profile.signals.tx.ptt.source.as_str(),
                "none",
                "plain ALSA with no authored actuator uses speaker playback"
            );
            let station = api.prepare_station(profile, "6").unwrap();
            assert!(station.remote_commands().unwrap().is_none());
        });
    }
}

#[test]
fn remote_fallback_preserves_receive_carrier_and_claims_only_active_rf_outputs() {
    use rpt_advanced_core::config::resources::ResourceWarning;
    use rpt_advanced_core::config::resources::profiles::radio::{ParallelInput, ParallelOutput};

    let site = [(
        K::TxSignaling,
        json!({"ctcss":{"enabled":true,"source":"external","output":{"source":"parallel","pin":[3]}}}),
    )];
    for physical in [false, true] {
        let tx = if physical {
            json!({"ptt":{"source":"parallel","pin":[2]}})
        } else {
            json!({})
        };
        let port = [
            (K::Control, json!({"enabled":true})),
            (
                K::Interface,
                json!({"audio":{"backend":"alsa","device_identifier":"hw:3,0"}}),
            ),
            (
                K::RxSignaling,
                json!({"squelch":{"source":"parallel","pin":[10],"inverted":true}}),
            ),
            (K::TxSignaling, tx),
        ];
        station_inheriting(&site, &port, |profile, warnings| {
            assert!(!profile.remote.enabled);
            assert!(warnings.iter().any(|w| w.resource.kind == K::Control
                && matches!(w.warning, ResourceWarning::InvalidValue("enabled"))));
            let rx = &profile.signals.rx.squelch;
            assert!(rx.enabled && rx.binding.inverted);
            assert_eq!(rx.binding.pins, [10]);
            assert_eq!(profile.interface.parallel.inputs[0], ParallelInput::Carrier);
            assert_eq!(profile.signals.tx.ctcss.enabled, physical);
            let outputs = &profile.interface.parallel.outputs[..2];
            if physical {
                assert_eq!(profile.signals.tx.ptt.source.as_str(), "parallel");
                assert_eq!(outputs, [ParallelOutput::PushToTalk, ParallelOutput::Low]);
            } else {
                assert_eq!(profile.signals.tx.ptt.source.as_str(), "none");
                assert_eq!(outputs, [ParallelOutput::Unassigned; 2]);
            }
        });
    }
}

#[test]
fn ordinary_station_preserves_dsp_encoder_plan_when_rig_encoding_is_requested() {
    let api = RadioPreparationApi::open().unwrap();
    let prepare = |tx: Value, outputs: Value| {
        let mut candidate = None;
        station_with(
            &[
                (
                    K::Interface,
                    json!({"audio":{"device_identifier":"fixture-radio"},
                    "parallel":{"outputs":outputs}}),
                ),
                (K::TxAudio, json!({"output_a_assignment":"composite"})),
                (K::TxSignaling, tx),
            ],
            |profile| {
                assert!(!profile.remote.enabled);
                candidate = Some(api.prepare_station(profile, "6"));
            },
        );
        candidate.unwrap()
    };

    let dsp = json!({"ptt":{"source":"radio_interface_gpio"},"ctcss":{"enabled":false},
        "dcs":{"enabled":true,"source":"dsp","code":"025I"}});
    let retained = prepare(dsp.clone(), json!({})).unwrap();
    // A stored parallel PTT assignment belongs only to a selected parallel actuator.
    let dormant_pin = prepare(dsp, json!({"2":"ptt"})).unwrap();
    assert!(retained.equivalent(&dormant_pin).unwrap());

    for tx in [
        json!({"ctcss":{"enabled":true,"source":"hamlib","frequency_hz":100},
            "dcs":{"enabled":false}}),
        json!({"ctcss":{"enabled":false},"dcs":{"enabled":true,"source":"hamlib","code":"025I"}}),
    ] {
        assert!(matches!(
            prepare(tx, json!({})),
            Err(PreparationError::Unsupported("encode_source"))
        ));
    }
    retained
        .visit(|station| {
            // SAFETY: the matched provider lends this initialized radio record for the synchronous visit.
            let radio = unsafe { station.radio.as_ref() }.unwrap();
            assert_eq!(
                (
                    radio.transmit.dcs_transmit_enabled,
                    radio.transmit.dcs_code,
                    radio.transmit.dcs_inverted
                ),
                (1, 0o25, 1)
            );
        })
        .unwrap();
}

#[path = "radio_preparation/directional_admission.rs"]
mod directional_admission;
