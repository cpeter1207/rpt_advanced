use super::*;
use crate::{
    command::LinkAction,
    remote_base_command::{RemoteCommand, parse_remote_command},
};
use serde_json::{Value, json};
#[test]
fn prepared_macros_require_destinations_only_for_link_actions_that_use_them() {
    let parse = |body| prepare_macro_action(&body);
    assert!(parse(json!({"action":"disconnect_all"})).is_ok());
    assert!(parse(json!({"action":"connect_permanent"})).is_err());
    assert!(parse(json!({"action":"connect_permanent","parameter":"0"})).is_ok());
    assert!(parse(json!({"action":"connect","parameter":"0002","enabled":true})).is_err());
}
#[test]
fn every_example_has_an_exact_typed_shape_and_persisted_source_policy() {
    let examples: Value = serde_json::from_str(include_str!(
        "../../../../examples/controller-actions.example.json"
    ))
    .unwrap();
    for (i, v) in examples["actions"].as_array().unwrap().iter().enumerate() {
        assert!(prepare_runtime_action(v).is_ok(), "runtime example {i}");
        let source_only = matches!(
            v["action"].as_str().unwrap(),
            "unlock_administration"
                | "lock_administration"
                | "start_pad_test"
                | "phone_session"
                | "controller_lifecycle"
                | "controller_admission"
                | "radio_host_query"
                | "feed_dtmf_symbol"
                | "actual_receiver_unkey"
                | "controller_input"
        ) || v["action"].as_str().unwrap().starts_with("phone_");
        assert_eq!(
            prepare_macro_action(v).is_err(),
            source_only,
            "persisted example {i}"
        );
    }
}

#[test]
fn every_advertised_action_preserves_its_variant_fields_during_overlay() {
    let schema: Value =
        serde_json::from_str(include_str!("../../../../repeater-management.schema.json")).unwrap();
    let definitions = &schema["$defs"];
    let mut pending = vec![&definitions["controllerAction"]];
    let mut checked = 0;
    while let Some(variant) = pending.pop() {
        if let Some(reference) = variant["$ref"].as_str() {
            let name = reference.strip_prefix("#/$defs/").unwrap();
            pending.push(definitions.get(name).unwrap());
            continue;
        }
        if let Some(alternatives) = variant["oneOf"].as_array() {
            pending.extend(alternatives);
            continue;
        }
        let properties = variant["properties"].as_object().unwrap();
        let action_schema = &properties["action"];
        let actions = action_schema["enum"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(&action_schema["const"]));
        let operation = variant["properties"]["operation"]["const"].as_str();
        let target = variant["properties"]["target"]["const"].as_str();
        let expected: std::collections::BTreeSet<_> = properties
            .keys()
            .map(String::as_str)
            .filter(|field| !matches!(*field, "action" | "parameter"))
            .collect();
        for action in actions {
            let action = action.as_str().unwrap();
            let actual = shape::fields(action, operation, target).unwrap_or_else(|| {
                panic!("missing overlay schema for {action} {operation:?} {target:?}")
            });
            assert_eq!(
                actual
                    .iter()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>(),
                expected,
                "{action} {operation:?} {target:?}"
            );
            if operation.is_some() {
                assert!(shape::fields(action, Some("future_operation"), target).is_none());
            }
            checked += 1;
        }
        assert!(properties.keys().all(|field| shape::known_field(field)));
    }
    assert!(checked > 100);
    assert_eq!(shape::fields("radio", None, None), Some(&[][..]));
    assert!(shape::fields("rx_mute_toggle", None, Some("future_target")).is_none());
    assert!(shape::fields("future_action", None, None).is_none());
    assert!(!shape::known_field("future_field"));

    let language = CommandLanguage::resolve(
        &json!({"mappings":{"enter":{
            "command":"A", "protected":false, "action":"enter_voice_menu", "future_field":true
        }}}),
        &json!({}),
    )
    .unwrap();
    assert!(language.warnings.contains(&LanguageWarning::Unknown));
    assert!(matches!(
        language.match_completed("A").unwrap().decode(),
        Ok(Action::VoiceMenu { exit: false })
    ));
    for action in ["enter_voice_menu", "exit_voice_menu"] {
        assert_eq!(
            prepare_macro_action(&json!({"action":action})).err(),
            Some(ActionError::SourceOnly)
        );
    }
}

#[test]
fn binding_discriminates_persisted_literals_from_source_parameters() {
    let prepare = |fields: Value| {
        let mut body = json!({"command":"A", "protected":true});
        body.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        Mapping::prepare("test", &body)
    };
    for (fields, field) in [
        (json!({"action":"link_status", "command":"E"}), "command"),
        (
            json!({"action":"link_status", "binding_enabled":1}),
            "binding_enabled",
        ),
        (
            json!({"action":"link_status", "protected":null}),
            "protected",
        ),
    ] {
        assert_eq!(prepare(fields).err(), Some(ActionError::Field(field)));
    }
    for fields in [
        json!({"action":"connect", "parameter":"123"}),
        json!({"action":"unlock_administration", "code":"42"}),
        json!({"action":"phone_session", "operation":"authenticate", "pin":"42"}),
        json!({"action":"phone_session", "operation":"retire"}),
        json!({"action":"pause_permanent_links", "link_type":"echolink"}),
    ] {
        assert_eq!(prepare(fields).err(), Some(ActionError::SourceOnly));
    }
    let pin = json!({
        "action":"interface_control", "operation":"write_pin",
        "pin":{"domain":"parallel", "pin":2}, "state":"on"
    });
    assert!(prepare(pin).is_ok());

    for (action, accepted, rejected) in [
        ("site_status", "12", ""),
        ("message", "12", "/"),
        ("set_echo_telemetry", "3", "4"),
        ("unlock_administration", "42", ""),
        ("lock_administration", "", "A"),
    ] {
        let mapping = prepare(json!({"action":action})).unwrap();
        assert!(
            Completed {
                mapping: &mapping,
                parameter: accepted
            }
            .decode()
            .is_ok(),
            "{action}"
        );
        assert_eq!(
            Completed {
                mapping: &mapping,
                parameter: rejected
            }
            .decode()
            .err(),
            Some(ActionError::Parameter),
            "{action}"
        );
    }
}

#[test]
fn fixed_keypad_actions_use_the_configured_selector_mode_and_message() {
    let mut port = json!({"mappings":{
        "meter":{"command":"A","protected":false,"action":"site_status","selector":"12"},
        "follow":{"command":"B","protected":true,"action":"set_echo_telemetry","mode":"follow"},
        "notice":{"command":"C","protected":true,"action":"message","message":"Net is open","destination":"local"}
    }});
    let language = CommandLanguage::resolve(&json!({}), &port).unwrap();
    let decode = |code: &str| language.match_completed(code).unwrap().decode();
    for (code, action, selector) in [
        ("A", LinkAction::SiteStatus, "12"),
        ("B", LinkAction::EchoTelemetry, "2"),
    ] {
        assert!(
            matches!(decode(code), Ok(Action::Link(command)) if command.action == action && command.node.as_str() == selector)
        );
    }
    assert!(
        matches!(decode("C"), Ok(Action::Message(text, Destination::Local)) if text == "Net is open")
    );
    for digits in ["A1", "B1", "C1"] {
        assert_eq!(decode(digits).err(), Some(ActionError::Parameter));
    }

    port["mappings"]["notice"]
        .as_object_mut()
        .unwrap()
        .remove("message");
    assert_eq!(
        CommandLanguage::resolve(&json!({}), &port).err(),
        Some(LanguageError::Incomplete)
    );
}

#[test]
fn bare_voice_and_attach_bindings_do_not_capture_commands_with_extra_digits() {
    let commands = CommandLanguage::standard();
    for (digits, entry, exit, attach) in [
        ("*87", true, false, false),
        ("*88", false, true, false),
        ("*3", false, false, true),
        ("*879", false, false, false),
        ("*889", false, false, false),
        ("*312345", false, false, false),
    ] {
        let command = commands.match_completed(digits).unwrap();
        assert_eq!(
            (
                command.voice_entry(),
                command.voice_exit(),
                command.phone_attach()
            ),
            (entry, exit, attach),
            "{digits}"
        );
    }
}

#[test]
fn invalid_nested_overrides_preserve_valid_pin_timing_and_radio_values() {
    let site = json!({"mappings":{
        "pulse":{
            "action":"interface_control","operation":"write_pin","command":"A",
            "protected":true,"pin":{"domain":"parallel","pin":2},"state":"pulse",
            "timing":{"duration_ms":200}
        },
        "rig":{
            "action":"radio","operation":"set","command":"B","protected":true,
            "state":{"mode":"FM"}
        }
    }});
    for (timing, warning) in [
        (json!({"duration_ms":99}), "duration_ms"),
        (json!({"duration_ms":150}), "duration_ms"),
        (json!("not a timing object"), "timing"),
    ] {
        let port = json!({"mappings":{
            "pulse":{"pin":{"domain":"unknown","pin":10,"extra":true},"timing":timing,
                     "binding_name":"  Fan test  "},
            "rig":{"state":false,"binding_name":"Control\ncharacters"}
        }});
        let language = CommandLanguage::resolve(&site, &port).unwrap();
        assert!(matches!(
            language.match_completed("A").unwrap().decode(),
            Ok(Action::Interface(InterfaceAction::Pulse(
                Pin::Parallel(2),
                2
            )))
        ));
        let Action::Radio(RadioAction::Set(radio)) =
            language.match_completed("B").unwrap().decode().unwrap()
        else {
            panic!("expected inherited radio mode");
        };
        assert_eq!(radio.mode, Some("FM"));
        let accepted = &language.local[1]["mappings"];
        assert_eq!(accepted["pulse"]["binding_name"], "Fan test");
        assert!(accepted["rig"].get("binding_name").is_none());
        for diagnostic in [
            LanguageWarning::Invalid("pin"),
            LanguageWarning::Invalid(warning),
            LanguageWarning::Invalid("state"),
            LanguageWarning::Invalid("binding_name"),
            LanguageWarning::Unknown,
        ] {
            assert!(language.warnings.contains(&diagnostic), "{diagnostic:?}");
        }
    }
}
#[test]
fn account_operation_selectors_require_authenticated_management() {
    let source = CommandSource::Management("operator".into());
    let invalid = [
        json!({"action":"pause_permanent_links","link_type":"webrtc"}),
        json!({"action":"pause_permanent_links","link_type":"echolink","parameter":"2"}),
        json!({"action":"phone_hangup","parameter":"00000000000000000000000000000000"}),
    ];
    for body in invalid {
        assert!(prepare_runtime_action(&body).is_err());
    }
    for body in [
        json!({"action":"pause_permanent_links","link_type":"echolink"}),
        json!({"action":"phone_hangup","parameter":"all"}),
        json!({"action":"phone_hangup","parameter":"aabbccddeeff00112233445566778899"}),
    ] {
        let action = prepare_runtime_action(&body).unwrap();
        assert!(action.check_source(&source).is_ok());
        assert!(action.check_source(&CommandSource::Receiver).is_err());
        assert!(prepare_macro_action(&body).is_err());
    }
    let legacy = prepare_runtime_action(&json!({"action":"phone_hangup"})).unwrap();
    assert!(legacy.check_source(&CommandSource::Receiver).is_ok());
}

#[test]
fn service_control_has_exact_protected_defaults_and_no_typed_authority() {
    let language = CommandLanguage::standard();
    for (name, digits, expected) in [
        (
            "restart_controller",
            "*802",
            ServiceAction::RestartController,
        ),
        ("reboot_system", "*803", ServiceAction::RebootSystem),
    ] {
        let matched = language.match_completed(digits).unwrap();
        assert!(matched.mapping.protected);
        assert!(matches!(matched.decode(), Ok(Action::Service(action)) if action == expected));
        assert!(
            language
                .match_completed(&format!("{digits}0"))
                .unwrap()
                .decode()
                .is_err()
        );
        let action = json!({"action":name});
        let prepared = prepare_runtime_action(&action).unwrap();
        for source in [
            CommandSource::Receiver,
            CommandSource::Management("operator".into()),
            CommandSource::Scheduler,
            CommandSource::Provider,
            CommandSource::Host,
        ] {
            assert!(prepared.check_source(&source).is_err());
        }
        assert!(prepare_macro_action(&action).is_err());
        for value in ["", "1"] {
            assert!(prepare_runtime_action(&json!({"action":name,"parameter":value})).is_err());
        }
        assert!(prepare_runtime_action(&json!({"action":name,"enabled":true})).is_err());
    }
}

#[test]
fn defaults_match_actual_radio_decoder_and_keep_raw_tails() {
    let catalog = CommandLanguage::standard();
    let inventory: Value =
        serde_json::from_str(include_str!("../../../../docs/dtmf-mapping-inventory.json")).unwrap();
    assert_eq!(
        catalog.mappings.len(),
        inventory["canonical_default_mappings"]
            .as_object()
            .unwrap()
            .len()
    );
    for (key, body) in inventory["canonical_default_mappings"].as_object().unwrap() {
        assert_eq!(
            catalog.mappings[key].command,
            body["command"].as_str().unwrap()
        );
        assert_eq!(
            catalog.mappings[key].protected,
            body["protected"].as_bool().unwrap()
        );
    }
    for (prefix, tail) in [
        ("*640", ""),
        ("*6711", ""),
        ("*6997", "0000"),
        ("*6997", "0001"),
        ("*62", "100*0"),
        ("*691", "1*1*0012*2"),
    ] {
        let digits = format!("{prefix}{tail}");
        let m = catalog.match_completed(&digits).unwrap();
        assert_eq!(m.parameter, tail);
        let matched = m.decode().unwrap();
        assert!(
            matches!(matched,Action::Radio(RadioAction::Command(c)) if Some(c)==parse_remote_command(&digits[2..]))
        );
    }
    assert!(catalog.match_completed("*6401").unwrap().decode().is_err());
    assert!(matches!(
        catalog.match_completed("*699700").unwrap().decode(),
        Ok(Action::Radio(RadioAction::Command(
            RemoteCommand::Priority(None)
        )))
    ));
    assert!(
        matches!(catalog.match_completed("*816").unwrap().decode(),Ok(Action::Link(c)) if c.action==LinkAction::ReconnectPermanentAll)
    );
    assert!(
        matches!(catalog.match_completed("*806").unwrap().decode(),Ok(Action::Link(c)) if c.action==LinkAction::DisconnectPermanentAll)
    );
    assert!(catalog.match_completed("*99").unwrap().mapping.phone_only);
}
#[test]
fn final_mapping_and_macro_graph_validate_after_both_layers() {
    let site = json!({"macros":{"x":{"actions":[{"action":"call_macro","macro":"y"}]}}, "mappings":{"status":{"command":"A","protected":true},"long":{"command":"AB","protected":true,"action":"call_macro","macro":"x"}}});
    let port = json!({"macros":{"y":{"actions":[{"action":"pause"}]}},"mappings":{"status":{"command":""}}});
    let c = CommandLanguage::resolve(&site, &port).unwrap();
    assert!(c.match_completed("A").is_none());
    let m = c.match_completed("AB001").unwrap();
    assert_eq!(m.parameter, "001");
    assert!(m.mapping.protected && m.decode().is_err());
    for v in [
        json!({}),
        json!({"macros":{"y":{"actions":[{"action":"call_macro","macro":"x"}]}}}),
    ] {
        assert!(CommandLanguage::resolve(&site, &v).is_err());
    }
    for command in ["*70", "A#"] {
        assert!(CommandLanguage::resolve(&json!({}),&json!({"mappings":{"new":{"action":"announce_time","command":command,"protected":false}}})).is_err());
    }
}

#[test]
fn disabled_bindings_preserve_digits_and_do_not_compete_for_active_codes() {
    let site = json!({"mappings":{
        "status":{"binding_enabled":false},
        "alternative":{"action":"announce_time","command":"*70","protected":false},
        "contains_terminator":{"action":"announce_time","command":"B#","protected":false,"binding_enabled":false}
    }});
    let empty = json!({});
    let mut effective = std::collections::BTreeMap::new();
    let language = CommandLanguage::resolve_with_mappings(&site, &empty, |key, binding| {
        effective.insert(key.to_owned(), binding.clone());
    })
    .unwrap();
    assert_eq!(effective["status"]["command"], "*70");
    assert_eq!(effective["status"]["binding_enabled"], false);
    assert_eq!(effective["alternative"]["binding_enabled"], true);
    assert_eq!(
        language.local[0]["mappings"]["status"],
        json!({"binding_enabled":false})
    );
    assert!(matches!(language.match_completed("*70").unwrap().decode(),
        Ok(Action::Link(command)) if command.action == LinkAction::Time));
    assert!(language.match_completed("B#").is_none());

    let port = json!({"mappings":{
        "status":{"action":"last_keyed","command":"A","binding_enabled":"invalid"},
        "alternative":{"command":"","binding_enabled":true}
    }});
    let language = CommandLanguage::resolve_with_mappings(&site, &port, |key, binding| {
        effective.insert(key.to_owned(), binding.clone());
    })
    .unwrap();
    assert_eq!(effective["status"]["command"], "A");
    assert_eq!(effective["status"]["action"], "last_keyed");
    assert_eq!(effective["status"]["binding_enabled"], false);
    assert!(
        language
            .warnings
            .contains(&LanguageWarning::Invalid("binding_enabled"))
    );
    assert!(language.match_completed("A").is_none());
    assert!(language.match_completed("*70").is_none());

    let mut enabled = port;
    enabled["mappings"]["status"]["binding_enabled"] = json!(true);
    let language = CommandLanguage::resolve(&site, &enabled).unwrap();
    assert!(matches!(language.match_completed("A").unwrap().decode(),
        Ok(Action::Link(command)) if command.action == LinkAction::LastKeyed));
    let collision = json!({"mappings":{"status":{"binding_enabled":true}}});
    assert!(matches!(
        CommandLanguage::resolve(&site, &collision),
        Err(LanguageError::CodeCollision)
    ));
}

#[test]
fn dtmf_display_names_keep_the_binding_key_and_inherit_across_action_changes() {
    let unicode = "📻".repeat(63);
    let site = json!({"mappings":{
        "status":{"binding_name":"  Net status  "},
        "radio_set_tone_2":{"binding_name":"Signal control"},
        "time":{"binding_name":unicode}
    }});
    let mut port = json!({"mappings":{
        "status":{"action":"last_keyed"},
        "radio_set_tone_2":{"operation":"status", "detail":"short"}
    }});
    let mut effective = std::collections::BTreeMap::new();
    fn resolve(
        site: &Value,
        port: &Value,
        names: &mut std::collections::BTreeMap<String, Value>,
    ) -> CommandLanguage {
        CommandLanguage::resolve_with_mappings(site, port, |key, binding| {
            names.insert(key.to_owned(), binding.clone());
        })
        .unwrap()
    }
    let language = resolve(&site, &port, &mut effective);
    assert_eq!(
        language.local[0]["mappings"]["status"]["binding_name"],
        "Net status"
    );
    assert_eq!(effective["status"]["binding_name"], "Net status");
    assert_eq!(effective["status"]["command"], "*70");
    assert_eq!(effective["status"]["action"], "last_keyed");
    assert_eq!(
        effective["radio_set_tone_2"]["binding_name"],
        "Signal control"
    );
    assert_eq!(effective["radio_set_tone_2"]["operation"], "status");
    assert!(effective["radio_set_tone_2"].get("direction").is_none());
    assert_eq!(effective["time"]["binding_name"], unicode);
    assert!(!effective.contains_key("Net status"));
    assert!(effective["disconnect"].get("binding_name").is_none());

    for invalid in [
        json!("  "),
        json!(7),
        json!("\u{0000}hidden"),
        json!("📻".repeat(64)),
    ] {
        port["mappings"]["status"]["binding_name"] = invalid;
        let language = resolve(&site, &port, &mut effective);
        assert_eq!(effective["status"]["binding_name"], "Net status");
        assert!(
            language.local[1]["mappings"]["status"]
                .get("binding_name")
                .is_none()
        );
        assert!(
            language
                .warnings
                .contains(&LanguageWarning::Invalid("binding_name"))
        );
    }
    port["mappings"]["status"]["binding_name"] = json!("Local status");
    let language = resolve(&site, &port, &mut effective);
    assert_eq!(effective["status"]["binding_name"], "Local status");
    assert_eq!(
        language.local[1]["mappings"]["status"]["binding_name"],
        "Local status"
    );
    assert!(matches!(language.match_completed("*70").unwrap().decode(),
        Ok(Action::Link(command)) if command.action == LinkAction::LastKeyed));
}

#[test]
fn partial_radio_arguments_and_mapped_fixed_state_never_replace_authored_values() {
    let lang=CommandLanguage::resolve(&json!({}),&json!({"mappings":{
        "frequency":{"command":"A","protected":false,"action":"radio","operation":"set_frequency","offset_direction":"minus"},
        "setting":{"command":"B","protected":false,"action":"radio","operation":"set_setting","selector":7},
        "tone":{"command":"C","protected":false,"action":"radio","operation":"set_tone","direction":"tx","frequency_hz":100.0},
        "fixed_frequency":{"command":"D","protected":false,"action":"radio","operation":"set_frequency","frequency_mhz":146.52}
    }})).unwrap();
    assert!(matches!(
        lang.match_completed("A146*52*1").unwrap().decode(),
        Ok(Action::Radio(RadioAction::Command(
            RemoteCommand::Frequency {
                hertz: 146520000,
                ..
            }
        )))
    ));
    assert!(lang.match_completed("A146*52*3").unwrap().decode().is_err());
    assert!(lang.match_completed("B7*0*12*0").unwrap().decode().is_ok());
    assert!(lang.match_completed("B1*0*12*0").unwrap().decode().is_err());
    assert!(lang.match_completed("C100*0").unwrap().decode().is_err());
    assert!(lang.match_completed("D146*52*3").unwrap().decode().is_ok());
    assert!(lang.match_completed("D146*53*3").unwrap().decode().is_err());
}
#[test]
fn stale_and_invalid_fields_are_absent_from_sparse_projection() {
    let site = json!({"mappings":{"custom":{"action":"radio","operation":"set_frequency","frequency_mhz":146.52,"offset_direction":"plus","command":"A","protected":true}}});
    let port = json!({"mappings":{"custom":{"operation":"set_tone","direction":"rx","frequency_hz":100,"offset_direction":"plus","unknown":"opaque"},"status":{"protected":"no"}},"inactivity_timeout_ms":0});
    let lang = CommandLanguage::resolve(&site, &port).unwrap();
    assert_eq!(
        lang.local[1]["mappings"]["custom"],
        json!({"operation":"set_tone","direction":"rx","frequency_hz":100})
    );
    assert_eq!(lang.local[1]["mappings"]["status"], json!({}));
    assert_eq!(lang.inactivity_timeout_ms, 3000);
    assert!(lang.mappings["custom"].protected);
    let original = json!({"action":"radio","operation":"set_scan_dwell","timing":{"duration_ms":125},"command":"A","protected":true});
    let c = CommandLanguage::resolve(
        &json!({"mappings":{"custom":original}}),
        &json!({"mappings":{"custom":{"timing":{"duration_ms":false,"extra":1}}}}),
    )
    .unwrap();
    assert!(matches!(
        c.match_completed("A").unwrap().decode(),
        Ok(Action::Radio(RadioAction::Command(RemoteCommand::Dwell(
            125
        ))))
    ));
    assert_eq!(c.local[1]["mappings"]["custom"]["timing"], json!({}));
}
#[test]
fn prepared_macro_and_mapping_configuration_cannot_retain_credential_inputs() {
    for body in [
        json!({"macros":{"x":{"actions":[{"action":"execute_dtmf","digits":"*8001234#"}]}}}),
        json!({"macros":{"x":{"actions":[{"action":"lock_administration","parameter":""}]}}}),
        json!({"mappings":{"status":{"parameter":"001"}}}),
        json!({"mappings":{"status":{"code":"001"}}}),
    ] {
        assert!(matches!(
            CommandLanguage::resolve(&body, &json!({})),
            Err(LanguageError::SourcePolicy)
        ));
    }
}

#[test]
fn real_generation_source_and_protection_survive_parameter_conversion_and_nested_waits() {
    use crate::{
        config::resources::candidate::ResourceScope,
        link::{PeerSignals, PhoneAccountId, PhoneCallId, PhoneSource},
        runtime::{GenerationSettings, NodeHost, RuntimeGeneration},
    };
    use std::sync::Arc;
    let mut host = NodeHost::new(
        RuntimeGeneration::prepare(
            4,
            GenerationSettings {
                node: "1234".into(),
                device: "test".into(),
                receive_maximum: 480,
                transmit_maximum: 480,
                squelch_delay_ms: 0,
                status_snapshot_interval_ms: 50,
            },
            (),
            (),
        )
        .unwrap(),
    );
    let lang=Arc::new(CommandLanguage::resolve(&json!({"macro_limits":{"max_actions":2,"max_symbols":2,"max_depth":2,"timing":{"max_duration_ms":3}},"mappings":{"remote":{"command":"A"},"long":{"action":"connect_permanent","command":"AA","protected":true}}}),&json!({})).unwrap());
    let mut ctx = InvocationContext {
        owner: ResourceScope::Port("11111111-1111-4111-8111-111111111111".parse().unwrap()),
        generation: Arc::new(host.control().work().unwrap()),
        source: CommandSource::Receiver,
        requires_grant: false,
        authorization: None,
    };
    for digits in ["*651", "*699717"] {
        let match_ = lang.match_completed(digits).unwrap();
        assert!(match_.mapping.radio());
        assert_eq!(
            match_.admit(&ctx, false, false, false).err(),
            Some(ActionError::SourceOnly)
        );
        assert!(match_.admit(&ctx, false, true, false).is_ok());
    }
    let read = lang.match_completed("*70").unwrap();
    assert!(!read.mapping.radio());
    assert!(read.admit(&ctx, false, false, false).is_ok());

    let pad = lang.match_completed("*82").unwrap();
    assert!(matches!(
        pad.admit(&ctx, false, true, false).unwrap().action,
        Action::PadTest
    ));
    assert_eq!(
        pad.admit(&ctx, false, true, true).err(),
        Some(ActionError::SourceOnly)
    );
    let unlock = lang.match_completed("*8001234").unwrap();
    assert!(unlock.admit(&ctx, false, true, false).is_ok());
    for digits in ["*800", "*8001234", "*8011234"] {
        assert_eq!(
            lang.match_completed(digits)
                .unwrap()
                .admit(&ctx, false, true, true)
                .err(),
            Some(ActionError::SourceOnly)
        );
    }
    assert!(
        lang.match_completed("*801")
            .unwrap()
            .admit(&ctx, false, true, true)
            .is_ok()
    );
    let maintenance = Mapping::prepare(
        "maintenance",
        &json!({
            "action":"radio_maintenance","operation":"status","command":"D","protected":false
        }),
    )
    .unwrap();
    let request = Completed {
        mapping: &maintenance,
        parameter: "",
    };
    assert_eq!(
        request.admit(&ctx, false, true, false).err(),
        Some(ActionError::SourceOnly)
    );
    let mut maintenance_host = ctx.clone();
    maintenance_host.source = CommandSource::Host;
    assert!(request.admit(&maintenance_host, false, true, false).is_ok());
    assert_eq!(
        pad.admit(&maintenance_host, false, true, false).err(),
        Some(ActionError::SourceOnly)
    );
    assert_eq!(
        unlock.admit(&maintenance_host, false, true, false).err(),
        Some(ActionError::SourceOnly)
    );
    drop(maintenance_host);
    {
        let revision = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let mut user = ctx.clone();
        user.source = CommandSource::Management("operator".into());
        user.authorization = Some(Arc::new(CommandAuthorization::new(
            Arc::clone(&revision),
            1,
            |action| matches!(action, Action::Link(command) if command.action == LinkAction::Status),
        )));
        let read = lang.match_completed("*70").unwrap();
        let mutation = lang.match_completed("*350001").unwrap();
        assert!(read.admit(&user, false, true, true).is_ok());
        assert!(matches!(
            mutation.admit(&user, true, true, true),
            Err(ActionError::SourceOnly)
        ));
        assert!(mutation.admit(&ctx, false, true, false).is_ok());
        revision.store(2, std::sync::atomic::Ordering::Release);
        assert!(matches!(
            read.admit(&user, false, true, true),
            Err(ActionError::SourceOnly)
        ));
    }
    {
        let secret_test = "*5806492#";
        let prepared = prepare_runtime_action(
            &json!({"action":"execute_dtmf","digits":secret_test,"parameter":secret_test}),
        )
        .unwrap();
        let mut management = ctx.clone();
        management.source = CommandSource::Management("test".into());
        let admitted = prepared.admit(&management, false).unwrap();
        let (Action::ExecuteDtmf(held), Action::ExecuteDtmf(dispatched)) =
            (&prepared.action, &admitted.action)
        else {
            unreachable!()
        };
        assert_eq!(held.as_ptr(), dispatched.as_ptr());
        assert_eq!(
            prepared.parameter.as_ref().unwrap().as_ptr(),
            admitted.parameter.as_ref().unwrap().as_ptr()
        );
        assert!(!format!("{dispatched:?} {:?}", admitted.parameter).contains(secret_test));
    }
    let mut without_port = ctx.clone();
    without_port.owner =
        ResourceScope::Site("11111111-1111-4111-8111-111111111111".parse().unwrap());
    let connect = prepare_macro_action(&json!({"action":"connect","parameter":"1"})).unwrap();
    assert!(connect.admit(&without_port, true).is_err());
    let pause = prepare_macro_action(&json!({"action":"pause"})).unwrap();
    assert!(pause.admit(&without_port, false).is_ok());
    assert!(
        lang.match_completed("*31")
            .unwrap()
            .admit(&without_port, true, true, false)
            .is_err()
    );
    let query =
        prepare_runtime_action(&json!({"action":"radio_host_query","operation":"receive_policy"}))
            .unwrap();
    without_port.source = CommandSource::Host;
    assert!(matches!(
        query.admit(&without_port, false),
        Err(ActionError::SourceOnly)
    ));
    let mut port_host = ctx.clone();
    port_host.source = CommandSource::Host;
    assert!(query.admit(&port_host, false).is_ok());
    drop(port_host);
    drop(without_port);
    let matched = lang.match_completed("AA0").unwrap();
    assert!(matched.admit(&ctx, false, true, false).is_err());
    let admitted = matched.admit(&ctx, true, true, false).unwrap();
    assert!(admitted.context.requires_grant);
    assert_eq!(admitted.origin, ParameterOrigin::Dtmf);
    assert_eq!(admitted.parameter.as_deref().map(|v| v.as_str()), Some("0"));
    assert_eq!(
        prepare_macro_action(&json!({"action":"connect","parameter":"0"}))
            .unwrap()
            .admit(&ctx, false)
            .unwrap()
            .origin,
        ParameterOrigin::Typed
    );
    let mut budget = MacroBudget::start(lang.clone(), admitted.context.clone(), 10);
    assert_eq!(budget.context().owner, admitted.context.owner);
    assert_eq!(budget.language().limits.max_actions, 2);
    assert!(budget.resume(true, 13).is_ok());
    assert_eq!(budget.resume(false, 13), Err(MacroOutcome::Cancelled));
    assert_eq!(budget.resume(true, 13), Err(MacroOutcome::Cancelled));
    drop(budget);
    for fail in 0..5 {
        let mut budget = MacroBudget::start(lang.clone(), admitted.context.clone(), 10);
        budget.enter_child(false).unwrap();
        budget.charge(&Action::ExecuteDtmf("12".into())).unwrap();
        let result = match fail {
            0 => budget.enter_child(false),
            1 => budget.charge(&Action::ExecuteDtmf("3".into())),
            2 => budget.resume(true, 14),
            3 => budget.resume(true, 9),
            _ => {
                budget.charge(&Action::Pause(None)).unwrap();
                budget.charge(&Action::Pause(None))
            }
        };
        assert_eq!(result, Err(MacroOutcome::Limit));
    }
    let mut budget = MacroBudget::start(lang.clone(), admitted.context.clone(), 10);
    budget.enter_child(false).unwrap();
    assert_eq!(budget.finish_frame(), None);
    assert_eq!(budget.finish_frame(), Some(MacroOutcome::Completed));
    assert_eq!(
        budget.charge(&Action::Pause(None)),
        Err(MacroOutcome::Completed)
    );
    assert_eq!(budget.enter_child(false), Err(MacroOutcome::Completed));
    assert_eq!(budget.finish_frame(), Some(MacroOutcome::Completed));
    ctx.source = CommandSource::Scheduler;
    assert!(matched.admit(&ctx, true, true, true).is_err());
    let mute = lang.match_completed("*99").unwrap();
    assert!(mute.admit(&ctx, false, true, true).is_err());
    let phone = PeerSignals::for_phone(
        PhoneSource::new(
            PhoneAccountId::new("account").unwrap(),
            1,
            PhoneCallId::new([3; 16]).unwrap(),
            2,
            3,
        )
        .unwrap(),
    );
    ctx.source = CommandSource::Connection {
        reply: phone.reply_target(),
        origin: PhoneCallId::new([3; 16]).unwrap().to_string(),
    };
    let mut old_call = ctx.clone();
    if let CommandSource::Connection { origin, .. } = &mut old_call.source {
        *origin = PhoneCallId::new([2; 16]).unwrap().to_string();
    }
    assert_eq!(old_call.recheck(false), Err(ActionError::SourceOnly));
    drop(old_call);
    assert!(mute.admit(&ctx, false, true, false).is_err());
    assert!(phone.authenticate_phone());
    assert!(matches!(
        mute.admit(&ctx, false, true, false).unwrap().action,
        Action::Mute(MuteTarget::PhonePatch(None))
    ));
    let admit_phone = |digits| {
        lang.match_completed(digits)
            .unwrap()
            .admit(&ctx, false, true, false)
    };
    assert!(matches!(
        admit_phone("*3").unwrap().action,
        Action::Host(HostAction::PhoneGrammar(action))
            if matches!(&*action, crate::phone_dtmf::PhoneDtmfAction::Attach(None))
    ));
    let connect = admit_phone("*3506316").unwrap();
    assert_eq!(connect.context.owner, ctx.owner);
    assert!(matches!(
        &connect.action,
        Action::Link(command)
            if command.action == LinkAction::Transceive
                && command.node.as_str() == "506316"
    ));
    assert!(matches!(
        admit_phone("A506316"),
        Err(ActionError::SourceOnly)
    ));
    drop(connect);
    assert!(ctx.recheck(false).is_ok());
    super::binding::RETIRE_SOURCE_AFTER_RECHECK.set(true);
    assert_eq!(
        mute.admit(&ctx, false, true, false).err(),
        Some(ActionError::SourceOnly)
    );
    assert!(phone.ended());
    assert_eq!(ctx.recheck(false), Err(ActionError::SourceOnly));
    assert!(mute.admit(&ctx, false, true, false).is_err());
    host.control().stop(15).unwrap();
    assert!(admitted.context.recheck(true).is_err());
    drop(budget);
    drop(admitted);
    drop(ctx);
    host.control().mark_detached(4).unwrap();
    assert!(host.reclaim());
}
#[test]
fn registry_macro_override_uses_the_actual_invoking_port_and_rejects_absent_equipment() {
    use crate::config::resources::{PortKey, candidate::*};
    let id = |n: u8| {
        format!("00000000-0000-4000-8000-{n:012}")
            .parse::<ResourceId>()
            .unwrap()
    };
    let site = ResourceScope::Site(id(1));
    let port = ResourceScope::Port(id(2));
    let other = ResourceScope::Port(id(3));
    let mut owned = vec![];
    let mut members = vec![];
    let mut ordinary = vec![];
    for (i, scope, kind, key, body) in [
        (
            1,
            site,
            ResourceKind::Metadata,
            None,
            json!({"name":"test","inherit_from":null}),
        ),
        (
            2,
            port,
            ResourceKind::Metadata,
            None,
            json!({"name":"port","inherit_from":"site"}),
        ),
        (
            3,
            other,
            ResourceKind::Metadata,
            None,
            json!({"name":"other","inherit_from":"site"}),
        ),
        (
            4,
            site,
            ResourceKind::Macro,
            Some("a/b"),
            json!({"actions":[{"action":"announce_time"}]}),
        ),
        (
            5,
            port,
            ResourceKind::Macro,
            Some("a/b"),
            json!({"actions":[{"action":"set_output","name":"fan","state":"on"}]}),
        ),
        (6, port, ResourceKind::Output, Some("fan"), json!({})),
        (
            8,
            site,
            ResourceKind::Sensor,
            Some("meter"),
            json!({"dtmf_id":"1"}),
        ),
        (
            9,
            port,
            ResourceKind::Sensor,
            Some("meter"),
            json!({"dtmf_id":""}),
        ),
        (
            12,
            port,
            ResourceKind::Sensor,
            Some("counter"),
            json!({"dtmf_id":"01"}),
        ),
        (
            10,
            other,
            ResourceKind::Input,
            Some("switch"),
            json!({"dtmf_id":"1"}),
        ),
        (
            11,
            site,
            ResourceKind::Macro,
            Some("report"),
            json!({"actions":[{"action":"site_status","selector":"1"}]}),
        ),
        (
            7,
            site,
            ResourceKind::Command,
            None,
            json!({"mappings":{"status":{"action":"call_macro","macro":"a/b"}},"macros":{"bogus":{"actions":[{"action":"link_status"}]}}}),
        ),
    ] {
        let binding = ResourceBinding {
            id: id(i),
            scope,
            kind,
        };
        let mut v = json!({"id":id(i).to_string(),"kind":kind.as_str(),"configuration":body});
        if let Some(key) = key {
            v["key"] = json!(key);
            members.push((binding, PortKey::new(key)));
        } else if kind != ResourceKind::Metadata {
            ordinary.push(binding);
        }
        owned.push((binding, serde_json::to_vec(&v).unwrap()));
    }
    let registry = ResourceRegistry::with_members(
        id(1),
        &[(id(2), PortKey::new("p")), (id(3), PortKey::new("q"))],
        &ordinary,
        &members,
    )
    .unwrap();
    let mut captures: Vec<_> = owned
        .iter()
        .map(|(binding, json)| CapturedResource {
            binding: *binding,
            json,
        })
        .collect();
    let c = ModularCandidate::assemble(&registry, &captures).unwrap();
    assert!(matches!(
        c.command_language(other),
        Err(LanguageError::MissingResource)
    ));
    captures.retain(|c| c.binding.kind != ResourceKind::Input);
    {
        let c = ModularCandidate::assemble(&registry, &captures).unwrap();
        let p = c.command_language(port).unwrap();
        assert_eq!(
            p.language
                .warnings
                .iter()
                .filter(|warning| **warning == LanguageWarning::Invalid("dtmf_id"))
                .count(),
            2
        );
        let q = c.command_language(other).unwrap();
        assert_eq!(p.named_macro("a/b").unwrap().0.id, id(5));
        assert_eq!(q.named_macro("a/b").unwrap().0.id, id(4));
        assert!(matches!(
            p.named_macro("a/b").unwrap().1[0].action,
            Action::Site(_)
        ));
        assert!(matches!(
            q.named_macro("a/b").unwrap().1[0].action,
            Action::Link(_)
        ));
        assert!(p.named_macro("bogus").is_none());
        assert!(p.local(id(7)).unwrap().get("macros").is_none());
        let authored = p.authored().collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(authored[&id(5)], p.local(id(5)).unwrap());
        assert!(!authored.contains_key(&id(4)));
        assert!(p.local(id(4)).is_some());
    }
    captures.retain(|c| c.binding.kind != ResourceKind::Output);
    let c = ModularCandidate::assemble(&registry, &captures).unwrap();
    assert!(matches!(
        c.command_language(port),
        Err(LanguageError::MissingResource)
    ));
    assert!(c.command_language(other).is_ok());
}

#[test]
fn all_fifty_one_radio_aliases_select_the_existing_payload_for_their_source_spelling() {
    let c = CommandLanguage::standard();
    let audit: Value =
        serde_json::from_str(include_str!("../../../../docs/dtmf-mapping-inventory.json")).unwrap();
    let radios = audit["radio_mappings"].as_array().unwrap();
    assert_eq!(radios.len(), 51);
    for r in radios {
        let prefix = r["command"].as_str().unwrap();
        let tail = if r["match_kind"] == "fixed" {
            ""
        } else {
            match r["operation"].as_str().unwrap() {
                "set_frequency" => "146*52000*3",
                "set_tone" => "100*0",
                "set_setting" => "17*1*4200*3",
                _ => "001",
            }
        };
        let text = format!("{prefix}{tail}");
        let m = c.match_completed(&text).unwrap();
        assert_eq!(m.mapping.command, prefix);
        assert_eq!(m.parameter, tail);
        let expected = parse_remote_command(text.strip_prefix("*6").unwrap()).unwrap();
        assert!(
            matches!(m.decode(),Ok(Action::Radio(RadioAction::Command(actual))) if actual==expected)
        );
        if tail.is_empty() {
            let extra = format!("{prefix}1");
            let m = c.match_completed(&extra).unwrap();
            assert!(m.decode().is_err());
        }
    }
    let fallback = c.match_completed("*688").unwrap();
    assert_eq!(fallback.mapping.command, "*6");
    assert_eq!(fallback.parameter, "88");
    assert!(fallback.decode().is_err());
    let schema: Value =
        serde_json::from_str(include_str!("../../../../repeater-management.schema.json")).unwrap();
    let builtins: Value = serde_json::from_str(include_str!("defaults.json")).unwrap();
    assert_eq!(
        schema["$defs"]["commandSettings"]["properties"]["mappings"]["default"],
        builtins
    );
}
#[test]
fn strict_native_units_bounds_and_variant_fields_survive_exact_json_decoding() {
    let parse = |s: &[u8]| prepare_runtime_action(&rptadv_json::decode_value(s).unwrap());
    assert!(matches!(
        parse(br#"{"action":"radio","operation":"step","step_mhz":-9.223372036854775808e12}"#)
            .unwrap()
            .action,
        Action::Radio(RadioAction::Command(RemoteCommand::Step(i64::MIN)))
    ));
    assert!(parse(br#"{"action":"radio","operation":"step","step_mhz":1e-7}"#).is_err());
    assert!(matches!(parse(br#"{"action":"radio","operation":"set_frequency","offset_direction":"plus","frequency_mhz":18446744073709.551615}"#).unwrap().action,Action::Radio(RadioAction::Command(RemoteCommand::Frequency{hertz:u64::MAX,..}))));
    for v in [
        json!({"action":"radio_maintenance","operation":"transmit","keyed":false,"ctcss_frequency_hz":100}),
        json!({"action":"radio_maintenance","operation":"set_mixer","level":1000,"target":"receive"}),
        json!({"action":"radio_maintenance","operation":"write_eeprom","words":vec![0;63]}),
        json!({"action":"interface_control","operation":"write_pin","pin":{"domain":"parallel","pin":1},"state":"on"}),
        json!({"action":"interface_control","operation":"write_pin","pin":{"domain":"parallel","pin":2},"state":"pulse","timing":{"duration_ms":150}}),
        json!({"action":"rx_mute_toggle","target":"port","link_type":"echolink"}),
        json!({"action":"site_status","selector":""}),
    ] {
        assert!(prepare_runtime_action(&v).is_err());
    }
    let hw = json!({"command":"A","protected":true,"action":"interface_control","operation":"write_pin","pin":{"domain":"parallel","pin":2},"state":"pulse","timing":{"duration_ms":200}});
    let c = CommandLanguage::resolve(&json!({"mappings":{"pulse":hw}}), &json!({})).unwrap();
    assert!(matches!(
        c.match_completed("A").unwrap().decode(),
        Ok(Action::Interface(InterfaceAction::Pulse(
            Pin::Parallel(2),
            2
        )))
    ));
}

#[test]
fn radio_state_distinguishes_clearing_an_override_from_omitting_it() {
    let parse = |state| {
        let prepared = prepare_runtime_action(&json!({
            "action":"radio", "operation":"set", "state":state
        }))?;
        match prepared.action {
            Action::Radio(RadioAction::Set(state)) => Ok(state),
            _ => panic!("expected prepared operating state"),
        }
    };
    let selected = parse(json!({
        "channel":15, "power_mw":10000, "tx_frequency_mhz":445.975,
        "encode":{"source":"dsp", "control_source":"hamlib", "dcs":{"bits":511,"inverted":true}},
        "decode":{"dcs":{"inverted":false}}
    }))
    .unwrap();
    assert_eq!(selected.power_mw, Some(Some(10000)));
    assert_eq!(selected.channel, Some(Some(15)));
    assert_eq!(selected.tx_hz, Some(Some(445_975_000)));
    let encode = selected.encode.unwrap();
    assert_eq!(encode.source, Some("dsp"));
    assert_eq!(encode.control_source, Some(Some("hamlib")));
    assert_eq!(encode.dcs, Some(511));
    assert_eq!(encode.inverted, Some(true));
    let decode = selected.decode.unwrap();
    assert_eq!(decode.control_source, None);
    assert_eq!(decode.dcs, None);
    assert_eq!(decode.inverted, Some(false));

    let cleared = parse(json!({
        "channel":null, "power_mw":null, "tx_frequency_mhz":null,
        "encode":{"control_source":null}
    }))
    .unwrap();
    assert_eq!(cleared.power_mw, Some(None));
    assert_eq!(cleared.channel, Some(None));
    assert_eq!(cleared.tx_hz, Some(None));
    assert_eq!(cleared.encode.unwrap().control_source, Some(None));

    let untouched = parse(json!({"mode":"FM"})).unwrap();
    assert_eq!(untouched.power_mw, None);
    assert_eq!(untouched.channel, None);
    assert_eq!(untouched.tx_hz, None);
    assert!(untouched.encode.is_none());

    for (state, error) in [
        (json!({}), ActionError::Field("state")),
        (json!([]), ActionError::Field("state")),
        (json!({"channel":16}), ActionError::Field("channel")),
        (json!({"power_mw":"10000"}), ActionError::Field("power_mw")),
        (
            json!({"tx_frequency_mhz":0}),
            ActionError::Field("tx_frequency_mhz"),
        ),
        (
            json!({"encode":{"control_source":"unknown"}}),
            ActionError::Field("control_source"),
        ),
        (
            json!({"encode":{"dcs":{"bits":512}}}),
            ActionError::Field("bits"),
        ),
        (
            json!({"decode":{"dcs":{"inverted":5}}}),
            ActionError::Field("inverted"),
        ),
        (json!({"decode":{"dcs":{"unknown":5}}}), ActionError::Extra),
    ] {
        assert_eq!(parse(state).err(), Some(error));
    }
}

#[test]
fn action_errors_report_field_names_without_echoing_operands() {
    let errors = [
        (
            json!({"action":"set_fan","name":"","duty":"auto"}),
            ActionError::Field("name"),
        ),
        (
            json!({"action":"set_fan","name":"x".repeat(64),"duty":"auto"}),
            ActionError::Field("name"),
        ),
        (
            json!({"action":"set_fan","name":"fan:1","duty":"auto"}),
            ActionError::Field("name"),
        ),
        (
            json!({"action":"set_fan","name":"fan 1","duty":"auto"}),
            ActionError::Field("name"),
        ),
        (
            json!({"action":"execute_dtmf","digits":""}),
            ActionError::Field("digits"),
        ),
        (
            json!({"action":"execute_dtmf","digits":"1".repeat(4097)}),
            ActionError::Field("digits"),
        ),
        (
            json!({"action":"execute_dtmf","digits":"1?"}),
            ActionError::Field("digits"),
        ),
        (
            json!({"action":"phone_dial","parameter":""}),
            ActionError::Parameter,
        ),
        (
            json!({"action":"phone_dial","parameter":"1".repeat(65)}),
            ActionError::Parameter,
        ),
        (
            json!({"action":"phone_dial","parameter":"+1-555-0100"}),
            ActionError::Parameter,
        ),
        (
            json!({"action":"phone_session","operation":"authenticate","mailbox":"","pin":"0000"}),
            ActionError::Invalid,
        ),
        (
            json!({"action":"phone_session","operation":"authenticate","mailbox":"10","pin":"abc0"}),
            ActionError::Invalid,
        ),
        (
            json!({"action":"phone_session","operation":"authenticate","mailbox":"10","pin":"00"}),
            ActionError::Invalid,
        ),
        (
            json!({"action":"site_status","selector":"0"}),
            ActionError::Field("selector"),
        ),
        (
            json!({"action":"enter_voice_menu","parameter":"1"}),
            ActionError::Parameter,
        ),
        (
            json!({"action":"call_macro","macro":""}),
            ActionError::Field("macro"),
        ),
        (
            json!({"action":"call_macro","macro":"x".repeat(64)}),
            ActionError::Field("macro"),
        ),
        (
            json!({"action":"call_macro","macro":"status","parameter":"1"}),
            ActionError::Parameter,
        ),
        (
            json!({"action":"message","message":"x".repeat(65537),"destination":"local"}),
            ActionError::Field("message"),
        ),
        (
            json!({"action":"set_telemetry_enabled","kind":"tail","name":"","enabled":true}),
            ActionError::Field("name"),
        ),
        (
            json!({"action":"set_telemetry_enabled","kind":"tail","name":"tail:1","enabled":true}),
            ActionError::Field("name"),
        ),
        (
            json!({"action":"set_telemetry_enabled","kind":"tail","name":"tail 1","enabled":true}),
            ActionError::Field("name"),
        ),
        (
            json!({"action":"rx_mute_toggle","target":"unknown"}),
            ActionError::Field("target"),
        ),
        (
            json!({"action":"unlock_administration","code":"0000","parameter":"0000"}),
            ActionError::Parameter,
        ),
        (
            json!({"action":"unlock_administration"}),
            ActionError::Parameter,
        ),
        (
            json!({"action":"lock_administration","code":"abcd"}),
            ActionError::Parameter,
        ),
    ];
    for (request, expected) in errors {
        assert_eq!(prepare_runtime_action(&request).err(), Some(expected));
    }
    for action in [
        "controller_query",
        "controller_management",
        "controller_lifecycle",
        "controller_admission",
        "phone_session",
    ] {
        let request = json!({"action":action,"operation":"unknown"});
        assert_eq!(
            prepare_runtime_action(&request).err(),
            Some(ActionError::Field("operation"))
        );
    }
    for action in ["radio_host_query", "controller_input", "unknown"] {
        let request = json!({"action":action,"operation":"unknown"});
        assert_eq!(
            prepare_runtime_action(&request).err(),
            Some(ActionError::Invalid)
        );
    }
    for request in [
        json!({"action":"lock_administration","code":"0000"}),
        json!({"action":"lock_administration","parameter":"0000"}),
    ] {
        assert_eq!(
            prepare_macro_action(&request).err(),
            Some(ActionError::SourceOnly)
        );
    }
}

#[test]
fn configured_radio_settings_preserve_enum_values_and_accept_clearing_scan_priority() {
    let setting =
        |value| json!({"action":"radio","operation":"set_setting","selector":7,"value":value});
    let text = prepare_runtime_action(&setting(json!("narrow"))).unwrap();
    assert!(
        matches!(text.action, Action::Radio(RadioAction::Setting(7, CapabilityValue::Text(value), None)) if value == "narrow")
    );
    assert_eq!(
        prepare_runtime_action(&setting(json!([]))).err(),
        Some(ActionError::Field("value"))
    );
    let boolean = prepare_runtime_action(&setting(json!(true))).unwrap();
    assert!(matches!(
        boolean.action,
        Action::Radio(RadioAction::Setting(
            7,
            CapabilityValue::Boolean(true),
            None
        ))
    ));
    let units = Mapping::prepare("setting_units", &json!({"action":"radio","operation":"set_setting","units":"Hz","command":"D","protected":false})).unwrap();
    let invoked = Completed {
        mapping: &units,
        parameter: "7*0*100*0",
    }
    .decode()
    .unwrap();
    assert!(
        matches!(invoked, Action::Radio(RadioAction::ConstrainedSetting {selector:7, value:None, units:Some(units),..}) if units == "Hz")
    );
    let priority = prepare_runtime_action(
        &json!({"action":"radio","operation":"set_scan_priority","selector":null}),
    )
    .unwrap();
    assert!(matches!(
        priority.action,
        Action::Radio(RadioAction::Command(RemoteCommand::Priority(None)))
    ));
    let invalid = json!({"action":"radio","operation":"unknown"});
    assert_eq!(
        prepare_runtime_action(&invalid).err(),
        Some(ActionError::Field("operation"))
    );
    let incomplete = json!({"action":"radio","operation":"status","command":"D","protected":false});
    assert_eq!(
        Mapping::prepare("status", &incomplete).err(),
        Some(ActionError::Field("detail"))
    );
}

#[test]
fn explicit_runtime_options_select_the_authored_link_and_fan_operations() {
    let echo =
        prepare_runtime_action(&json!({"action":"set_echo_telemetry","mode":"follow"})).unwrap();
    assert!(
        matches!(echo.action, Action::Link(command) if command.action == LinkAction::EchoTelemetry && command.node.as_str() == "2")
    );
    let fan =
        prepare_runtime_action(&json!({"action":"set_fan","name":"rack","duty":"auto"})).unwrap();
    assert!(
        matches!(fan.action, Action::Site(crate::site::SiteCommand::Fan {name, duty: None}) if name == "rack")
    );
    let lock = prepare_macro_action(&json!({"action":"lock_administration"})).unwrap();
    assert!(matches!(lock.action, Action::Administration(false, None)));
    let invalid_digit = json!({"action":"feed_dtmf_symbol","digit":"AB"});
    assert_eq!(
        prepare_runtime_action(&invalid_digit).err(),
        Some(ActionError::Field("digit"))
    );
}

#[test]
fn interface_commands_report_unsupported_operations_and_pin_values() {
    for (body, field) in [
        (
            json!({"action":"radio_maintenance","operation":"unsupported"}),
            "operation",
        ),
        (
            json!({"action":"interface_control","operation":"unsupported"}),
            "operation",
        ),
        (
            json!({"action":"interface_control","operation":"write_pin","pin":{"domain":"unknown","pin":2},"state":"on"}),
            "pin",
        ),
        (
            json!({"action":"interface_control","operation":"write_pin","pin":{"domain":"parallel","pin":2},"state":"unknown"}),
            "state",
        ),
    ] {
        assert_eq!(
            prepare_runtime_action(&body).err(),
            Some(ActionError::Field(field))
        );
    }
}

#[test]
fn unknown_nested_fields_and_invalid_radio_overrides_keep_independent_state_leaves() {
    let site = json!({"mappings":{"rig":{"action":"radio","operation":"set","command":"A","protected":true,"state":{"mode":"FM","rx_frequency_mhz":146.52,"encode":{"enabled":true,"ctcss":{"frequency_hz":100.0}}}}}});
    let port = json!({"mappings":{"rig":{"state":{"mode":"future","offset_mhz":-0.6,"encode":{"unrecognized":"omitted","enabled":false,"ctcss":{"frequency_hz":"bad","mystery":8}}}}},"macros":{"m":{"actions":[{"action":"pause","timing":{"extra":"ignored","duration_ms":200}}]}}});
    let c = CommandLanguage::resolve(&site, &port).unwrap();
    let Action::Radio(RadioAction::Set(state)) = c.match_completed("A").unwrap().decode().unwrap()
    else {
        panic!("expected prepared operating state")
    };
    assert_eq!(state.mode, Some("FM"));
    assert_eq!(state.offset_hz, Some(-600000));
    assert_eq!(state.rx_hz, Some(146520000));
    let signal = state.encode.as_ref().unwrap();
    assert_eq!(signal.enabled, Some(false));
    assert_eq!(signal.ctcss, Some(1000));
    assert_eq!(
        c.local[1]["mappings"]["rig"]["state"],
        json!({"offset_mhz":-0.6,"encode":{"enabled":false,"ctcss":{}}})
    );
    assert_eq!(
        c.local[1]["macros"]["m"]["actions"][0]["timing"],
        json!({"duration_ms":200})
    );
}

#[test]
fn fixed_injection_bindings_obey_the_effective_ingress_policy() {
    let site = json!({"mappings":{"inject":{"action":"execute_dtmf","digits":"A#","command":"B","protected":true}}});
    let port = json!({"mappings":{"inject_source":{"action":"start_pad_test","command":"A","protected":false}}});
    assert!(matches!(
        CommandLanguage::resolve(&site, &port),
        Err(LanguageError::SourcePolicy)
    ));
    assert!(CommandLanguage::resolve(&site, &json!({})).is_ok());
    // An accepted site literal remains public even if the port replaces its digits.
    let protected = json!({"mappings":{"inject_source":{"action":"unlock_administration","command":"A","protected":false},"inject":{"digits":"C#"}}});
    assert!(matches!(
        CommandLanguage::resolve(&site, &protected),
        Err(LanguageError::SourcePolicy)
    ));
}
#[test]
fn invalid_radio_operation_keeps_the_inherited_binding() {
    let c = CommandLanguage::resolve(
        &json!({}),
        &json!({"mappings":{"radio_status_51":{"operation":42,"protected":true}}}),
    )
    .unwrap();
    let m = c.match_completed("*651").unwrap();
    assert!(matches!(
        m.decode(),
        Ok(Action::Radio(RadioAction::Command(RemoteCommand::Status {
            long: true
        })))
    ));
    assert!(m.mapping.protected);
    assert_eq!(
        c.local[1]["mappings"]["radio_status_51"],
        json!({"protected":true})
    );
    assert!(c.warnings.contains(&LanguageWarning::Invalid("operation")));
}

#[test]
fn unknown_action_does_not_reinterpret_a_port_override() {
    let site = json!({"mappings":{"receiver":{"action":"rx_mute_toggle","target":"port","command":"A","protected":false}}});
    let port = json!({"mappings":{"receiver":{"action":"future","target":"phone","command":"B","protected":true}}});
    let commands = CommandLanguage::resolve(&site, &port).unwrap();
    assert!(commands.match_completed("A").is_none());
    let mapping = commands.match_completed("B").unwrap();
    assert!(mapping.mapping.protected);
    assert!(matches!(
        mapping.decode(),
        Ok(Action::Mute(MuteTarget::Port))
    ));
    assert_eq!(
        commands.local[1]["mappings"]["receiver"],
        json!({"command":"B","protected":true})
    );
    assert!(
        commands
            .warnings
            .contains(&LanguageWarning::Invalid("action"))
    );
}

#[test]
fn new_binding_waits_for_a_usable_action_after_both_configuration_layers() {
    for (incomplete, completed, tone) in [
        (
            json!({"command":"A","protected":false,"action":"future"}),
            json!({"action":"link_status"}),
            false,
        ),
        (
            json!({"command":"A"}),
            json!({"action":"link_status","protected":false}),
            false,
        ),
        (
            json!({"command":"A","protected":false,"action":"radio","operation":"set_tone"}),
            json!({"direction":"rx","frequency_hz":100}),
            true,
        ),
    ] {
        let site = json!({"mappings":{"custom":incomplete}});
        assert_eq!(
            CommandLanguage::resolve(&site, &json!({})).err(),
            Some(LanguageError::Incomplete)
        );
        let port = json!({"mappings":{"custom":completed}});
        let c = CommandLanguage::resolve(&site, &port).unwrap();
        let decoded = c.match_completed("A").unwrap().decode().unwrap();
        if tone {
            assert!(matches!(
                decoded,
                Action::Radio(RadioAction::Command(RemoteCommand::Tone {
                    encode: false,
                    tenths_hz: 1000,
                }))
            ));
        } else {
            assert!(matches!(decoded, Action::Link(link) if link.action == LinkAction::Status));
        }
        assert_eq!(c.local[1]["mappings"], port["mappings"]);
    }
}

#[test]
fn sparse_radio_and_interface_mappings_keep_their_inherited_controls() {
    let site = json!({"mappings":{
        "rig":{"command":"A","protected":false,"action":"radio","operation":"set",
               "state":{"mode":"FM","rx_frequency_mhz":146.52}},
        "relay":{"command":"B","protected":true,"action":"interface_control","operation":"write_pin",
                 "pin":{"domain":"parallel","pin":2},"state":"on"},
        "channel":{"command":"C","protected":true,"action":"interface_control",
                   "operation":"set_channel","channel":6}
    }});
    let port = json!({"mappings":{
        "rig":{"command":"AB","protected":true},
        "relay":{"state":"off"},
        "channel":{"channel":7}
    }});
    let c = CommandLanguage::resolve(&site, &port).unwrap();
    assert!(c.match_completed("A").is_none());
    let rig = c.match_completed("AB").unwrap();
    assert!(rig.mapping.protected);
    let Action::Radio(RadioAction::Set(state)) = rig.decode().unwrap() else {
        panic!("inherited radio settings");
    };
    assert_eq!((state.mode, state.rx_hz), (Some("FM"), Some(146_520_000)));
    assert!(matches!(
        c.match_completed("B").unwrap().decode(),
        Ok(Action::Interface(InterfaceAction::Write(
            Pin::Parallel(2),
            false
        )))
    ));
    assert!(matches!(
        c.match_completed("C").unwrap().decode(),
        Ok(Action::Interface(InterfaceAction::Channel(7)))
    ));
    assert_eq!(c.local[1]["mappings"], port["mappings"]);
    assert!(c.warnings.is_empty());
}

#[test]
fn incomplete_pin_overrides_leave_the_inherited_macro_intact() {
    let site = json!({"macros":{"relay":{"actions":[
        {"action":"interface_control","operation":"write_pin","pin":{"domain":"parallel","pin":2},"state":"on"}
    ]}}});
    for pin in [None, Some(json!({"domain":"future","pin":2}))] {
        let mut action =
            json!({"action":"interface_control","operation":"write_pin","state":"off"});
        if let Some(pin) = pin {
            action["pin"] = pin;
        }
        let port = json!({"macros":{"relay":{"actions":[action]}}});
        let c = CommandLanguage::resolve(&site, &port).unwrap();
        assert!(matches!(
            &c.macros["relay"][0].action,
            Action::Interface(InterfaceAction::Write(Pin::Parallel(2), true))
        ));
        assert_eq!(c.local[1]["macros"]["relay"], json!({}));
        assert!(c.warnings.contains(&LanguageWarning::Invalid("actions")));
    }
}

#[test]
fn valid_source_bound_operations_are_rejected_as_authored_dtmf_mappings() {
    for mut action in [
        json!({"action":"actual_receiver_unkey"}),
        json!({"action":"controller_lifecycle","operation":"stop"}),
        json!({"action":"controller_input","operation":"dtmf","digits":"A#"}),
        json!({"action":"phone_session","operation":"retire"}),
    ] {
        assert!(prepare_runtime_action(&action).is_ok());
        action["command"] = json!("A");
        action["protected"] = json!(true);
        let mapping = json!({"mappings":{"control":action}});
        for (site, port) in [(&mapping, &json!({})), (&json!({}), &mapping)] {
            assert_eq!(
                CommandLanguage::resolve(site, port).err(),
                Some(LanguageError::SourcePolicy)
            );
        }
    }
}

#[test]
fn injected_lock_can_use_the_grant_but_cannot_submit_credentials() {
    let port =
        |digits| json!({"macros":{"lock":{"actions":[{"action":"execute_dtmf","digits":digits}]}}});
    let site = json!({});
    assert!(CommandLanguage::resolve(&site, &port("*801#")).is_ok());
    assert!(matches!(
        CommandLanguage::resolve(&site, &port("*8011234#")),
        Err(LanguageError::SourcePolicy)
    ));
}

#[test]
fn injected_completed_calls_use_the_effective_static_call_graph() {
    let site = json!({"mappings":{"call":{"action":"call_macro","macro":"x","command":"A","protected":true}}});
    let port = |digits: &str| json!({"maximum_digits":2,"macros":{"x":{"actions":[{"action":"execute_dtmf","digits":digits}]}}});
    for digits in ["A#", "A", "00#A"] {
        assert!(matches!(
            CommandLanguage::resolve(&site, &port(digits)),
            Err(LanguageError::Cycle)
        ));
    }
    for digits in ["000#", "A1#", "B#"] {
        assert!(CommandLanguage::resolve(&site, &port(digits)).is_ok());
    }
    let mut aliases = site.clone();
    aliases["mappings"]["call"]["command"] = json!("AAA");
    assert!(CommandLanguage::resolve(&aliases, &port("AAA#")).is_ok());
    aliases["mappings"]["indirect"] =
        json!({"action":"execute_dtmf","command":"B","protected":false,"digits":"A#"});
    aliases["mappings"]["call"]["command"] = json!("A");
    assert!(matches!(
        CommandLanguage::resolve(&aliases, &port("B#")),
        Err(LanguageError::Cycle)
    ));
}
#[test]
fn mixer_target_falls_back_without_losing_level() {
    let site = json!({"mappings":{"mix":{"action":"radio_maintenance","operation":"set_mixer","command":"A","protected":true,"target":"receive","level":100}}});
    let c = CommandLanguage::resolve(
        &site,
        &json!({"mappings":{"mix":{"target":"future","level":125}}}),
    )
    .unwrap();
    assert!(matches!(
        c.match_completed("A").unwrap().decode(),
        Ok(Action::Maintenance(MaintenanceAction::SetMixer(
            MixerTarget::Receive,
            125
        )))
    ));
    assert_eq!(c.local[1]["mappings"]["mix"], json!({"level":125}));
    assert!(c.warnings.contains(&LanguageWarning::Invalid("target")));
}
#[test]
fn invalid_optional_macro_mode_preserves_replacement_order() {
    let site = json!({"macros":{"x":{"actions":[{"action":"cancel_message"}]}}});
    let c = CommandLanguage::resolve(&site, &json!({"macros":{"x":{"actions":[{"action":"connect","parameter":"1234","mode":"future"},{"action":"announce_time"}]}}})).unwrap();
    let actions = &c.macros["x"];
    assert_eq!(actions.len(), 2);
    assert!(
        matches!(&actions[0].action, Action::Link(c) if c.action==LinkAction::Transceive && c.node.as_str()=="1234")
    );
    assert!(matches!(&actions[1].action, Action::Link(c) if c.action==LinkAction::Time));
    assert_eq!(
        c.local[1]["macros"]["x"]["actions"][0],
        json!({"action":"connect","parameter":"1234"})
    );
    assert!(c.warnings.contains(&LanguageWarning::Invalid("mode")));
}
#[test]
fn fixed_setting_value_constrains_raw_decimal_input() {
    let c = CommandLanguage::resolve(&json!({"mappings":{"rig":{"action":"radio","operation":"set_setting","value":12,"command":"A","protected":true}}}), &json!({})).unwrap();
    for (tail, magnitude, places) in [("7*0*12*0", 12, 0), ("7*0*120*1", 120, 1)] {
        let digits = format!("A{tail}");
        assert!(matches!(
            c.match_completed(&digits).unwrap().decode(),
            Ok(Action::Radio(RadioAction::ConstrainedSetting {
                selector: 7, raw, value: Some(CapabilityValue::Number(n)), units: None
            })) if n.as_u64() == Some(12) && !raw.negative && raw.magnitude == magnitude && raw.decimal_places == places
        ));
    }
    for digits in ["A7*0*13*0", "A7*1*12*0"] {
        assert!(matches!(
            c.match_completed(digits).unwrap().decode(),
            Err(ActionError::Parameter)
        ));
    }
    let c = CommandLanguage::resolve(&json!({"mappings":{"rig":{"action":"radio","operation":"set_setting","value":"auto","units":"declared","command":"A","protected":true}}}), &json!({})).unwrap();
    assert!(
        matches!(c.match_completed("A7*1*0*0").unwrap().decode(), Ok(Action::Radio(RadioAction::ConstrainedSetting {selector:7,raw,value:Some(CapabilityValue::Text(name)),units:Some(units)})) if raw.negative && raw.magnitude==0 && name=="auto" && units=="declared")
    );
}

#[test]
fn fixed_numeric_setting_preserves_its_authored_type_for_provider_validation() {
    let c = CommandLanguage::resolve(
        &json!({"mappings":{"typed":{"action":"radio","operation":"set_setting","value":1,"command":"A","protected":true}}}),
        &json!({}),
    ).unwrap();
    // The provider declares selector 16 (encode_enabled) boolean. Its raw keypad
    // representation alone cannot distinguish an authored JSON number from a boolean.
    let raw = crate::remote_base_command::DecimalValue {
        negative: false,
        magnitude: 1,
        decimal_places: 0,
    };
    assert!(matches!(
        c.match_completed("*69116*0*1*0").unwrap().decode(),
        Ok(Action::Radio(RadioAction::Command(RemoteCommand::SetSetting { selector:16, value }))) if value == raw
    ));
    assert!(matches!(
        c.match_completed("A16*0*1*0").unwrap().decode(),
        Ok(Action::Radio(RadioAction::ConstrainedSetting {selector:16, raw: tuple, value:Some(CapabilityValue::Number(n)), units:None}))
        if tuple == raw && n.as_u64() == Some(1)
    ));
}

#[test]
fn prepared_and_admitted_arguments_keep_their_redacted_owners() {
    let operand = "8059176";
    let action = prepare_runtime_action(&json!({"action":"connect","parameter":operand})).unwrap();
    let Action::Link(link) = &action.action else {
        unreachable!()
    };
    assert_eq!(link.node.as_str(), operand);
    assert!(!format!("{link:?} {:?}", action.parameter).contains(operand));
    let typed = prepare_runtime_action(&json!({"action":"execute_dtmf","digits":operand})).unwrap();
    let Action::ExecuteDtmf(digits) = typed.action else {
        unreachable!()
    };
    let copy = digits.clone();
    assert!(std::ptr::eq(digits.as_ptr(), copy.as_ptr()));
    assert_eq!(format!("{copy:?}"), "ProtectedOperand([redacted])");
}

#[test]
fn telemetry_enable_action_preserves_exact_members_and_requires_an_explicit_state() {
    let action = |kind, enabled| json!({"action":"set_telemetry_enabled","kind":kind,"name":"net-id","enabled":enabled});
    for kind in ["identifier", "announcement", "tail"] {
        for enabled in [false, true] {
            let body = action(kind, enabled);
            assert!(prepare_macro_action(&body).is_ok());
            let mut missing = body.clone();
            missing.as_object_mut().unwrap().remove("enabled");
            assert!(prepare_macro_action(&missing).is_err());
            let mut extra = body;
            extra["parameter"] = json!("other-key");
            assert!(prepare_macro_action(&extra).is_err());
        }
    }
    assert!(prepare_macro_action(&action("courtesy", true)).is_err());
}

#[test]
fn factory_commands_use_unoccupied_link_phone_and_control_codes() {
    let language = CommandLanguage::standard();
    for (digits, expected) in [
        ("*71", LinkAction::DisconnectAll),
        ("*74", LinkAction::ReconnectAll),
        ("*792", LinkAction::EchoTelemetry),
    ] {
        let matched = language.match_completed(digits).unwrap();
        assert!(matched.mapping.protected);
        assert!(matches!(matched.decode(), Ok(Action::Link(c)) if c.action == expected));
    }
    assert!(language.match_completed("*794").unwrap().decode().is_err());
    let dial = language.match_completed("*68000123").unwrap();
    assert!(dial.mapping.protected);
    assert_eq!(dial.parameter, "00123");
    assert!(matches!(dial.decode(), Ok(Action::PhoneDial(n)) if n.as_str() == "00123"));
    let hangup = language.match_completed("*681").unwrap();
    assert!(hangup.mapping.protected);
    assert!(matches!(
        hangup.decode(),
        Ok(Action::PhoneHangup(PhoneHangupTarget::UniqueOutgoing))
    ));

    for (digits, expected) in [
        ("*902", None),
        ("*904", Some(crate::link::ProtocolId::AllStarLink)),
        ("*905", Some(crate::link::ProtocolId::EchoLink)),
        ("*906", Some(crate::link::ProtocolId::WebRtc)),
    ] {
        let matched = language.match_completed(digits).unwrap();
        assert!(matched.mapping.protected);
        assert!(matches!(
            matched.decode(),
            Ok(Action::Mute(MuteTarget::Peers(protocol))) if protocol == expected
        ));
    }
    for digits in ["*900", "*90133009999", "*910", "*911"] {
        let matched = language.match_completed(digits).unwrap();
        assert!(matched.mapping.protected);
        assert!(matched.decode().is_ok(), "{digits}");
    }
}

#[test]
fn additional_factory_commands_yield_to_authored_prefixes_in_both_layers() {
    let site = json!({"mappings":{
        "existing_phone":{"command":"*6801","action":"phone_dial","protected":false},
        "existing_status":{"command":"*74","action":"link_status","protected":false},
        "phone_dial":{"binding_name":"Call by phone"}
    }});
    let port = json!({"mappings":{
        "existing_control":{"command":"*90","action":"message","protected":false}
    }});
    let language = CommandLanguage::resolve(&site, &port).unwrap();
    for (key, digits) in [
        ("phone_dial", "*680"),
        ("reconnect_links", "*74"),
        ("rx_mute_port", "*900"),
    ] {
        assert_eq!(language.mappings[key].command, digits);
        assert!(!language.mappings[key].binding_enabled, "{key}");
    }
    let dial = language.match_completed("*68011234").unwrap();
    assert_eq!(dial.parameter, "1234");
    assert!(!dial.mapping.protected);
    assert!(matches!(
        language.match_completed("*74").unwrap().decode(),
        Ok(Action::Link(c)) if c.action == LinkAction::Status
    ));
    assert!(matches!(
        language.match_completed("*905").unwrap().decode(),
        Ok(Action::Link(c)) if c.action == LinkAction::Message
    ));
    assert!(language.mappings["phone_hangup"].binding_enabled);
}

#[test]
fn additional_factory_commands_respect_the_authored_terminator() {
    let language = CommandLanguage::standard();
    let additional = ["disconnect_links", "reconnect_links", "echo_telemetry"];
    let disabled: serde_json::Map<String, Value> = language
        .mappings
        .iter()
        .filter(|(key, m)| m.command.contains('7') && !additional.contains(&key.as_str()))
        .map(|(key, _)| (key.clone(), json!({"binding_enabled":false})))
        .collect();
    let mut site = json!({"terminator":"7","mappings":disabled});
    let port = json!({});
    let language = CommandLanguage::resolve(&site, &port).unwrap();
    assert_eq!(language.terminator, '7');
    assert_eq!(language.voice_terminator(), '#');
    for key in additional {
        assert!(!language.mappings[key].binding_enabled);
    }
    site["mappings"]["disconnect_links"] = json!({"binding_enabled":true});
    assert!(matches!(
        CommandLanguage::resolve(&site, &port),
        Err(LanguageError::CodeCollision)
    ));
}
