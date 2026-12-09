use super::*;
use crate::config::{
    ResolvedMorseSettings, ResolvedSpeechSettings,
    resources::candidate::{CapturedResource, ResourceRegistry},
};
use crate::messages::MessageCatalog;
use serde_json::json;

#[test]
fn scoped_equipment_preserves_real_interface_observation_and_site_fan_ownership() {
    let id = |n: u8| {
        format!("929e52be-6854-4c46-85f2-{n:012}")
            .parse::<ResourceId>()
            .unwrap()
    };
    let site = ResourceScope::Site(id(1));
    let port = ResourceScope::Port(id(2));
    let b = |n, scope, kind| ResourceBinding {
        id: id(n),
        scope,
        kind,
    };
    let mut rows = vec![
        (
            b(1, site, ResourceKind::Metadata),
            None,
            json!({"inherit_from":null,"name":"Equipment"}),
        ),
        (
            b(3, site, ResourceKind::Fan),
            Some("shared"),
            json!({"enabled":true,"mode":"combined","temperature_sensor":"temperature","on_temperature":36.5,"off_temperature":34.0,"output":"blower"}),
        ),
        (
            b(7, site, ResourceKind::Sensor),
            Some("temperature"),
            json!({"enabled":true,"label":"Air temperature","source":{"type":"hwmon","device":"board","channel":"temp1_input"}}),
        ),
        (
            b(8, site, ResourceKind::Output),
            Some("blower"),
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"pwm1"}}),
        ),
        (
            b(9, site, ResourceKind::Alarm),
            Some("hot"),
            json!({"enabled":true,"source":"temperature","condition":"above","trip_value":37,"clear_value":34,"trip_message":"High temperature"}),
        ),
    ];
    for with_port in [false, true] {
        if with_port {
            rows.extend([
                    (b(2,port,ResourceKind::Metadata),None,json!({"inherit_from":"site","name":"local"})),
                    (b(4,site,ResourceKind::Sensor),Some("door"),json!({"enabled":true,"source":{"type":"interface","node":"a / b","property":"/gpio/pins/1"},"unit":"V","calibration":{"mode":"two_point","input":{"low":0,"high":1},"value":{"low":10,"high":20}}})),
                    (b(5,port,ResourceKind::Sensor),Some("door"),json!({"precision":4,"source":{"property":"/gpio/pins/99"},"timing":{"smoothing_ms":12}})),
                    (b(6,port,ResourceKind::Fan),Some("local"),json!({"enabled":false})),
                ]);
        }
        let members = rows
            .iter()
            .filter_map(|(b, k, _)| k.map(|k| (*b, PortKey::new(k))))
            .collect::<Vec<_>>();
        let ports = if with_port {
            vec![(id(2), PortKey::new("a / b"))]
        } else {
            Vec::new()
        };
        let registry = ResourceRegistry::with_members(id(1), &ports, &[], &members).unwrap();
        let docs = rows
            .iter()
            .map(|(b, k, body)| {
                let mut doc =
                    json!({"id":b.id.to_string(),"kind":b.kind.as_str(),"configuration":body});
                if let Some(k) = k {
                    doc["key"] = json!(k);
                }
                (*b, serde_json::to_vec(&doc).unwrap())
            })
            .collect::<Vec<_>>();
        let caps = docs
            .iter()
            .map(|(b, json)| CapturedResource { binding: *b, json })
            .collect::<Vec<_>>();
        let candidate = ModularCandidate::assemble(&registry, &caps).unwrap();
        let scope = if with_port { port } else { site };
        let commands = candidate.command_language(scope).unwrap();
        let catalog = MessageCatalog::from_sources(
            "en-US",
            include_str!("../../../../../../../messages/en-US.ftl"),
            None,
        )
        .unwrap();
        let messages = candidate
            .message_profiles(
                scope,
                catalog,
                &"en-US".parse().unwrap(),
                &ResolvedSpeechSettings {
                    voice: String::new(),
                    speed_percent: 100,
                    level_db: 0,
                },
                &ResolvedMorseSettings {
                    frequency_hz: 800,
                    speed_wpm: 20,
                    level_db: -6,
                },
            )
            .unwrap();
        let profile = candidate
            .equipment_profiles(
                scope,
                |_, interface| {
                    (interface.property == "/gpio/pins/1").then_some(InterfaceCapability::Boolean)
                },
                &commands,
                &messages,
            )
            .unwrap();
        assert!(
            profile
                .settings
                .fans
                .iter()
                .find(|f| f.name == "shared")
                .unwrap()
                .ptt_nodes
                .is_empty()
        );
        let shared = profile
            .settings
            .fans
            .iter()
            .find(|f| f.name == "shared")
            .unwrap();
        assert!(profile.labels.contains_key("temperature"));
        assert!(
            profile
                .alarm_messages
                .contains_key(&("hot".to_owned(), "trip_message"))
        );
        let mut fan = crate::site::FanState::new(shared.clone());
        assert_eq!(
            fan.advance(
                100,
                &Default::default(),
                Some(39.0),
                None,
                crate::site::FanOutput {
                    available: true,
                    pwm: true
                }
            )
            .duty,
            1.0
        );
        if with_port {
            let sensor = profile
                .settings
                .sensors
                .iter()
                .find(|s| s.name == "door")
                .unwrap();
            assert_eq!(
                profile
                    .source(
                        ResourceKind::Sensor,
                        &PortKey::new("door"),
                        &["source", "property"]
                    )
                    .unwrap()
                    .id,
                id(4)
            );
            assert!(profile.local[&id(5)].get("source").is_none());
            assert_eq!(sensor.precision, 4);
            let source = sensor.interface.as_ref().unwrap().clone();
            assert_eq!(source.port, id(2));
            assert_eq!(source.key.as_str(), "a / b");
            assert!(sensor.endpoint.is_none());
            assert_eq!(
                profile
                    .settings
                    .fans
                    .iter()
                    .find(|f| f.name == "local")
                    .unwrap()
                    .ptt_nodes,
                [PortKey::new("a / b")]
            );
            let mut observations = Default::default();
            let mut cache = BTreeMap::from([(
                source.clone(),
                InterfaceObservation::Boolean(Observation {
                    value: Some(true),
                    observed_at_ms: Some(17),
                    quality: ReadingQuality::Valid,
                }),
            )]);
            profile.cached_observations(&cache, &mut observations);
            assert_eq!(
                observations.sensors["door"],
                Observation {
                    value: Some(1.0),
                    observed_at_ms: Some(17),
                    quality: ReadingQuality::Valid
                }
            );
            assert_eq!(
                sensor
                    .calibration
                    .apply(observations.sensors["door"].value.unwrap()),
                Some(20.0)
            );
            cache.insert(
                source,
                InterfaceObservation::Boolean(Observation {
                    value: None,
                    observed_at_ms: Some(21),
                    quality: ReadingQuality::Fault,
                }),
            );
            profile.cached_observations(&cache, &mut observations);
            assert_eq!(
                observations.sensors["door"],
                Observation {
                    value: None,
                    observed_at_ms: Some(21),
                    quality: ReadingQuality::Fault
                }
            );
            assert!(
                candidate
                    .equipment_profiles(
                        scope,
                        |_, _| Some(InterfaceCapability::DigitalOutput),
                        &commands,
                        &messages
                    )
                    .is_err()
            );
        }
    }
}

type Row = (u8, u8, ResourceKind, &'static str, Value);
fn identity(n: u8) -> ResourceId {
    format!("929e52be-6854-4c46-85f2-{n:012}").parse().unwrap()
}
fn owner(n: u8) -> ResourceScope {
    if n == 1 {
        ResourceScope::Site(identity(n))
    } else {
        ResourceScope::Port(identity(n))
    }
}
fn projected(rows: &[Row]) -> Result<Vec<ScopedEquipment>, EquipmentError> {
    projected_with_capabilities(rows, |_, _| Some(InterfaceCapability::Boolean))
}

fn projected_with_capabilities(
    rows: &[Row],
    capability: impl Fn(ResourceKind, &BoundInterface) -> Option<InterfaceCapability>,
) -> Result<Vec<ScopedEquipment>, EquipmentError> {
    let bind = |id, scope, kind| ResourceBinding {
        id: identity(id),
        scope: owner(scope),
        kind,
    };
    let members = rows
        .iter()
        .filter(|(_, _, kind, _, _)| kind.is_named())
        .map(|(id, s, k, n, _)| (bind(*id, *s, *k), PortKey::new(*n)))
        .collect::<Vec<_>>();
    let sections = rows
        .iter()
        .filter(|(_, _, kind, _, _)| !kind.is_named())
        .map(|(id, s, kind, _, _)| bind(*id, *s, *kind))
        .collect::<Vec<_>>();
    let ports = [
        (identity(2), PortKey::new("a")),
        (identity(3), PortKey::new("b")),
    ];
    let reg = ResourceRegistry::with_members(identity(1), &ports, &sections, &members).unwrap();
    let mut docs = Vec::new();
    for n in 1..=3 {
        let b = bind(n, n, ResourceKind::Metadata);
        docs.push((b,serde_json::to_vec(&json!({"id":b.id.to_string(),"kind":"metadata","configuration":{"inherit_from":if n==1{Value::Null}else{json!("site")},"name":format!("owner{n}")}})).unwrap()));
    }
    for (id, scope, kind, key, body) in rows {
        let b = bind(*id, *scope, *kind);
        let mut doc = json!({"id":b.id.to_string(),"kind":kind.as_str(),"configuration":body});
        if kind.is_named() {
            doc["key"] = json!(key);
        }
        docs.push((b, serde_json::to_vec(&doc).unwrap()));
    }
    let caps = docs
        .iter()
        .map(|(b, bytes)| CapturedResource {
            binding: *b,
            json: bytes,
        })
        .collect::<Vec<_>>();
    let candidate = ModularCandidate::assemble(&reg, &caps).unwrap();
    (1..=3)
        .map(|n| {
            let scope = owner(n);
            let commands = candidate.command_language(scope).unwrap();
            let catalog = MessageCatalog::from_sources(
                "en-US",
                include_str!("../../../../../../../messages/en-US.ftl"),
                None,
            )
            .unwrap();
            let messages = candidate
                .message_profiles(
                    scope,
                    catalog,
                    &"en-US".parse().unwrap(),
                    &ResolvedSpeechSettings {
                        voice: String::new(),
                        speed_percent: 100,
                        level_db: 0,
                    },
                    &ResolvedMorseSettings {
                        frequency_hz: 800,
                        speed_wpm: 20,
                        level_db: -6,
                    },
                )
                .unwrap();
            candidate.equipment_profiles(scope, &capability, &commands, &messages)
        })
        .collect()
}
#[test]
fn equipment_reload_rejects_retired_port_commands_and_messages_independently() {
    use crate::station_fixture::{PORT, SECOND, SITE};

    let output = [(SITE, ResourceKind::Output, "blower", gpio("2"))];
    let before = crate::capture::Fixture::new(&[(PORT, "retired"), (SECOND, "kept")], &output);
    let after = crate::capture::Fixture::new(&[(SECOND, "kept")], &output);
    let before = before.candidate();
    let after = after.candidate();
    let retired = ResourceScope::Port(PORT.parse().unwrap());
    let kept = ResourceScope::Port(SECOND.parse().unwrap());
    let prepare = |candidate: &ModularCandidate<'_>, scope| {
        let commands = candidate.command_language(scope).unwrap();
        let catalog = MessageCatalog::from_sources(
            "en-US",
            include_str!("../../../../../../../messages/en-US.ftl"),
            None,
        )
        .unwrap();
        let (_, messages, _) = candidate
            .prepare_telemetry(scope, catalog, &"en-US".parse().unwrap())
            .unwrap();
        (commands, messages)
    };
    let (old_commands, old_messages) = prepare(&before, retired);
    let (commands, messages) = prepare(&after, kept);
    for (scope, commands, messages) in [
        (retired, &old_commands, &old_messages),
        (kept, &old_commands, &messages),
        (kept, &commands, &old_messages),
    ] {
        assert!(matches!(
            after.equipment_profiles(scope, |_, _| None, commands, messages),
            Err(EquipmentError::Scope)
        ));
    }
    let equipment = after
        .equipment_profiles(kept, |_, _| None, &commands, &messages)
        .unwrap();
    let [output] = equipment.settings.outputs.as_slice() else {
        panic!("expected the shared output");
    };
    assert_eq!(output.name, "blower");
    assert_eq!(output.endpoint.as_ref().unwrap().channel, "2");
}

fn gpio(line: &str) -> Value {
    json!({"enabled":true,"source":{"type":"gpiod","device":"gpiochip0","line":line}})
}

#[test]
fn port_inputs_replace_inherited_pin_aliases_and_select_the_local_interface() {
    use crate::config::resources::ResourceWarning;

    let views = projected(&[
        (10, 1, ResourceKind::Input, "door", gpio("1")),
        (
            16,
            3,
            ResourceKind::Input,
            "door",
            json!({"source":{"type":"iio","property":"/gpio/pins/1","device":"gpiochip1"}}),
        ),
        (
            11,
            2,
            ResourceKind::Input,
            "door",
            json!({"source":{"pin":"2"}}),
        ),
        (
            12,
            2,
            ResourceKind::Input,
            "local",
            json!({"enabled":true,"source":{"type":"interface","property":"/gpio/pins/1"}}),
        ),
        (
            13,
            1,
            ResourceKind::Input,
            "gate",
            json!({"enabled":true,"source":{"type":"gpiod","device":"gpiochip0","pin":"10"}}),
        ),
        (
            14,
            2,
            ResourceKind::Input,
            "gate",
            json!({"source":{"line":"11","channel":"unused"}}),
        ),
        (
            15,
            3,
            ResourceKind::Input,
            "gate",
            json!({"source":{"type":"unknown-source","line":"invalid-line"}}),
        ),
    ])
    .unwrap();
    let door = (ResourceKind::Input, PortKey::new("door"));
    assert_eq!(views[0].effective[&door].1["source"]["line"], "1");
    assert!(views[1].effective[&door].1["source"].get("line").is_none());
    assert_eq!(views[1].effective[&door].1["source"]["pin"], "2");
    assert_eq!(
        views[2].effective[&door].1["source"],
        json!({"type":"gpiod","device":"gpiochip1","line":"1"})
    );
    assert_eq!(
        views[2]
            .acquisition_owner(ResourceKind::Input, &door.1)
            .unwrap()
            .id,
        identity(16)
    );
    assert_eq!(
        views[2].local[&identity(16)]["source"],
        json!({"device":"gpiochip1"})
    );
    assert_eq!(
        views[2]
            .warnings
            .iter()
            .filter(|w| w.resource.id == identity(16))
            .map(|w| w.warning)
            .collect::<Vec<_>>(),
        [
            ResourceWarning::InvalidValue("type"),
            ResourceWarning::UnknownField
        ]
    );
    let (binding, _) = &views[1].effective[&door];
    assert_eq!(binding.id, identity(11));
    let local = views[1]
        .settings
        .inputs
        .iter()
        .find(|input| input.name == "local")
        .unwrap();
    let observed = local.interface.as_ref().unwrap();
    assert_eq!(observed.port, identity(2));
    assert_eq!(observed.key.as_str(), "a");
    let gate = (ResourceKind::Input, PortKey::new("gate"));
    assert_eq!(
        views[1].effective[&gate].1["source"],
        json!({"type":"gpiod","device":"gpiochip0","line":"11"})
    );
    assert_eq!(
        views[2].effective[&gate].1["source"],
        views[0].effective[&gate].1["source"]
    );
    assert!(
        views[1]
            .warnings
            .iter()
            .any(|w| w.resource.id == identity(14) && w.warning == ResourceWarning::UnknownField)
    );
    let diagnostics: Vec<_> = views[2]
        .warnings
        .iter()
        .filter(|warning| warning.resource.id == identity(15))
        .map(|warning| warning.warning)
        .collect();
    assert_eq!(
        diagnostics,
        [
            ResourceWarning::InvalidValue("type"),
            ResourceWarning::InvalidValue("line"),
            ResourceWarning::InvalidValue("source")
        ]
    );
    assert!(!views[2].local[&identity(15)].contains_key("source"));
    assert!(
        matches!(projected(&[(13, 1, ResourceKind::Input, "unbound", json!({"enabled":true,"source":{"type":"interface","property":"/gpio/pins/1"}}))]), Err(EquipmentError::Relationship(resource)) if resource.id==identity(13))
    );
}

#[test]
fn authored_stale_thresholds_below_the_poll_period_restore_the_inherited_value() {
    let views = projected(&[
        (10, 1, ResourceKind::Sensor, "default", json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1_input"},"timing":{"poll_interval_ms":1000,"stale_after_ms":250}})),
        (11, 1, ResourceKind::Sensor, "shared", json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp2_input"},"timing":{"stale_after_ms":6000}})),
        (12, 2, ResourceKind::Sensor, "shared", json!({"timing":{"stale_after_ms":200}})),
    ]).unwrap();
    let default = views[0]
        .settings
        .sensors
        .iter()
        .find(|sensor| sensor.name == "default")
        .unwrap();
    let inherited = views[1]
        .settings
        .sensors
        .iter()
        .find(|sensor| sensor.name == "shared")
        .unwrap();
    assert_eq!(default.stale_after_ms, 5_000);
    assert_eq!(inherited.stale_after_ms, 6_000);
    assert!(
        views[1].local[&identity(12)]["timing"]
            .get("stale_after_ms")
            .is_none()
    );
    let provenance = views[1]
        .source(
            ResourceKind::Sensor,
            &PortKey::new("shared"),
            &["timing", "stale_after_ms"],
        )
        .unwrap();
    assert_eq!(provenance.id, identity(11));
}

#[test]
fn interface_value_projections_preserve_type_polarity_and_observation_quality() {
    let voltage = Observation {
        value: Some(2.5),
        observed_at_ms: Some(11),
        quality: ReadingQuality::Valid,
    };
    let signal = InterfaceObservation::Number(voltage.clone());
    assert_eq!(signal.sensor(), voltage);
    assert_eq!(
        signal.input(true),
        Observation {
            value: None,
            observed_at_ms: None,
            quality: ReadingQuality::Unavailable
        }
    );
    let signal = InterfaceObservation::Boolean(Observation {
        value: Some(true),
        observed_at_ms: Some(12),
        quality: ReadingQuality::Valid,
    });
    assert_eq!(
        signal.input(true),
        Observation {
            value: Some(true),
            observed_at_ms: Some(12),
            quality: ReadingQuality::Valid
        }
    );
    assert_eq!(
        signal.input(false),
        Observation {
            value: Some(false),
            observed_at_ms: Some(12),
            quality: ReadingQuality::Valid
        }
    );
}

#[test]
fn cached_interface_inputs_preserve_owner_polarity_and_report_missing_reads() {
    let views = projected(&[
        (
            10,
            2,
            ResourceKind::Input,
            "door",
            json!({
                "enabled":true,
                "active_level":"low",
                "source":{"type":"interface","property":"/gpio/pins/1"}
            }),
        ),
        (11, 2, ResourceKind::Input, "physical", gpio("2")),
        (
            12,
            2,
            ResourceKind::Sensor,
            "voltage",
            json!({
                "enabled":true,
                "source":{"type":"interface","property":"/gpio/pins/1"}
            }),
        ),
    ])
    .unwrap();
    let scope = &views[1];
    let input = scope
        .settings
        .inputs
        .iter()
        .find(|item| item.name == "door")
        .unwrap();
    let source = input.interface.as_ref().unwrap().clone();
    let mut observations = Default::default();
    scope.cached_observations(&BTreeMap::new(), &mut observations);
    assert_eq!(observations.inputs.len(), 1);
    assert_eq!(
        observations.inputs["door"].quality,
        ReadingQuality::Unavailable
    );
    assert_eq!(
        observations.sensors["voltage"].quality,
        ReadingQuality::Unavailable
    );

    let cache = BTreeMap::from([(
        source,
        InterfaceObservation::Boolean(Observation {
            value: Some(true),
            observed_at_ms: Some(99),
            quality: ReadingQuality::Valid,
        }),
    )]);
    scope.cached_observations(&cache, &mut observations);
    assert_eq!(
        observations.inputs["door"],
        Observation {
            value: Some(false),
            observed_at_ms: Some(99),
            quality: ReadingQuality::Valid
        }
    );
    assert_eq!(observations.sensors["voltage"].value, Some(1.0));
}

#[test]
fn input_and_alarm_actions_use_the_fan_instead_of_driving_its_output() {
    use ResourceKind::*;

    let mut door = gpio("1");
    door["on_inactive"] = json!(["fan:cooler:auto"]);
    let rows = [
        (10, 1, Input, "door", door),
        (11, 1, Output, "blower", gpio("2")),
        (
            12,
            1,
            Fan,
            "cooler",
            json!({"enabled":true,"output":"blower"}),
        ),
        (
            13,
            1,
            Alarm,
            "open",
            json!({
                "enabled":true,"source":"door","condition":"active","on_clear":["fan:cooler:auto"]
            }),
        ),
    ];
    let site = &projected(&rows).unwrap()[0].settings;
    let automatic = [SiteAction::Fan {
        name: "cooler".into(),
        duty: None,
    }];
    assert_eq!(site.inputs[0].on_inactive, automatic);
    assert_eq!(site.alarms[0].on_clear, automatic);

    for (index, field) in [(0, "on_inactive"), (3, "on_clear")] {
        let binding = ResourceBinding {
            id: identity(rows[index].0),
            scope: owner(1),
            kind: rows[index].2,
        };
        for output in ["blower", "unregistered"] {
            let mut conflict = rows.clone();
            conflict[index].4[field] = json!([format!("output:{output}:off")]);
            assert_eq!(
                projected(&conflict).err(),
                Some(EquipmentError::Relationship(binding)),
                "{output}"
            );
        }
    }
}

#[test]
fn invalid_port_action_names_preserve_the_entire_inherited_input_action_list() {
    use crate::config::resources::ResourceWarning;

    let mut door = gpio("1");
    door["on_active"] = json!(["inhibit:on"]);
    for action in [
        "fan::auto".to_owned(),
        "output:roof vent:on".to_owned(),
        "output:lamp:blink".to_owned(),
        format!("macro:{}", "x".repeat(64)),
    ] {
        let views = projected(&[
            (10, 1, ResourceKind::Input, "door", door.clone()),
            (
                11,
                2,
                ResourceKind::Input,
                "door",
                json!({"on_active":["inhibit:off",action]}),
            ),
        ])
        .unwrap();
        let child = &views[1];
        assert_eq!(
            child.settings.inputs[0].on_active,
            [SiteAction::Inhibit(true)]
        );
        assert!(child.warnings.iter().any(|w| w.resource.id == identity(11)
            && w.warning == ResourceWarning::InvalidValue("on_active")));
    }
}

#[test]
fn shared_input_actions_and_alarm_overrides_run_only_for_their_authors() {
    use ResourceKind::*;
    let mut door = gpio("1");
    door["on_active"] = json!(["inhibit:on"]);
    door["on_inactive"] = json!(["inhibit:off"]);
    let views = projected(&[
        (10, 1, Input, "door", door),
        (11, 2, Input, "door", json!({"on_inactive":["inhibit:on"]})),
        (12, 1, Output, "lamp", gpio("2")),
        (
            13,
            1,
            Alarm,
            "alarm",
            json!({"enabled":true,"source":"door","condition":"active"}),
        ),
        (14, 2, Alarm, "alarm", json!({"latched":true})),
    ])
    .unwrap();
    let site = views[0].policy();
    let changed = views[1].policy();
    let inherited = views[2].policy();

    assert_eq!(site.inputs[0].on_active, [SiteAction::Inhibit(true)]);
    assert_eq!(site.inputs[0].on_inactive, [SiteAction::Inhibit(false)]);
    assert!(changed.inputs[0].on_active.is_empty());
    assert_eq!(changed.inputs[0].on_inactive, [SiteAction::Inhibit(true)]);
    assert!(inherited.inputs[0].on_active.is_empty());
    assert!(inherited.inputs[0].on_inactive.is_empty());
    assert!(site.outputs[0].enabled);
    assert!(!changed.outputs[0].enabled && !inherited.outputs[0].enabled);
    assert!(!site.alarms[0].latched && changed.alarms[0].latched);
    assert!(inherited.alarms.is_empty());

    let plan = ScopedEquipment::acquisition_plan(&views).unwrap();
    assert_eq!(plan[&owner(1)].outputs.len(), 1);
    assert!(plan[&owner(2)].outputs.is_empty());
    assert_eq!(plan[&owner(2)].alarms.len(), 1);
    assert!(plan[&owner(3)].alarms.is_empty());
}

#[test]
fn equipment_round_trips_named_interfaces_and_each_physical_pin_family() {
    use ResourceKind::*;
    let mut rows = vec![
        (
            10,
            1,
            Input,
            "door",
            json!({"enabled":true,"source":{
                "type":"interface","node":"a","property":"/gpio/pins/1"
            }}),
        ),
        (
            11,
            1,
            Output,
            "disabled-interface",
            json!({"enabled":false,"source":{
                "type":"interface","node":"a","property":"/gpio/pins/2"
            }}),
        ),
        (
            12,
            1,
            Sensor,
            "temperature",
            json!({"enabled":true,"source":{
                "type":"iio","device":"probe","channel":"in_temp_input"
            }}),
        ),
    ];
    for (id, backend, pin) in [
        (13, "radio_interface_gpio", "1"),
        (14, "parallel", "2"),
        (15, "serial", "RTS"),
    ] {
        rows.push((
            id,
            1,
            Output,
            backend,
            json!({"enabled":true,"source":{
                "type":backend,"device":"device","pin":pin
            }}),
        ));
    }
    let views = projected(&rows).unwrap();
    let view = &views[0];
    for (_, _, kind, key, settings) in rows {
        let fields = &view.effective[&(kind, PortKey::new(key))].1;
        assert_eq!(fields.get("source"), settings.get("source"), "{key}");
    }
    assert_eq!(
        view.settings.inputs[0].interface.as_ref().unwrap().port,
        identity(2)
    );
    assert!(
        view.settings
            .outputs
            .iter()
            .find(|output| output.name == "disabled-interface")
            .unwrap()
            .interface
            .is_some()
    );
}

#[test]
fn port_fan_curves_replace_or_inherit_without_losing_independent_run_on_timing() {
    use crate::config::resources::ResourceWarning;
    use ResourceKind::*;

    let point = |temperature: i32, duty: f64| json!({"temperature":temperature,"duty":duty});
    let mut rows = [
        (
            10,
            1,
            Sensor,
            "temp",
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1_input"}}),
        ),
        (
            11,
            1,
            Output,
            "blower",
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"pwm1"}}),
        ),
        (
            12,
            1,
            Fan,
            "cooler",
            json!({"enabled":true,"mode":"combined","output":"blower","temperature_sensor":"temp",
            "temperature_curve":[point(30,0.25), point(45,1.0)]}),
        ),
        (13, 2, Fan, "cooler", json!({"timing":{"run_on_ms":5000}})),
    ];
    for (curve, accepted) in [
        (json!([point(35, 0.5)]), false),
        (json!([point(30, 0.5), point(45, 1.5)]), false),
        (
            json!([{"temperature":-f64::MAX,"duty":0.25},{"temperature":f64::MAX,"duty":1.0}]),
            false,
        ),
        (json!([point(35, 0.5), point(35, 1.0)]), false),
        (json!([point(35, 0.5), point(40, 0.25)]), false),
        (json!([point(35, 0.5), point(40, 0.5)]), true),
    ] {
        rows[3].4["temperature_curve"] = curve;
        let views = projected(&rows).unwrap();
        let port = &views[1];
        let fan = &port.settings.fans[0];
        assert_eq!(fan.run_on_ms, 5000);
        assert_eq!(
            fan.temperature_curve,
            if accepted {
                [(35.0, 0.5), (40.0, 0.5)]
            } else {
                [(30.0, 0.25), (45.0, 1.0)]
            }
        );
        assert_eq!(
            port.local[&identity(13)].contains_key("temperature_curve"),
            accepted
        );
        assert_eq!(
            port.warnings.iter().any(|w| w.resource.id == identity(13)
                && w.warning == ResourceWarning::InvalidValue("temperature_curve")),
            !accepted
        );
    }
}

#[test]
fn switched_fan_requires_a_known_sensor_and_usable_temperature_thresholds() {
    use ResourceKind::*;

    let mut rows = [
        (
            10,
            1,
            Sensor,
            "temp",
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1_input"}}),
        ),
        (11, 1, Output, "blower", gpio("2")),
        (
            12,
            1,
            Fan,
            "cooler",
            json!({"enabled":true,"mode":"temperature","output":"blower",
            "temperature_sensor":"temp", "on_temperature":40, "off_temperature":35}),
        ),
        (13, 2, Fan, "cooler", json!({"off_temperature":40})),
    ];
    let accepted = projected(&rows).unwrap();
    let fan = &accepted[1].settings.fans[0];
    assert_eq!(
        (fan.on_temperature, fan.off_temperature),
        (Some(40.0), Some(40.0))
    );
    let key = PortKey::new("cooler");
    assert_eq!(
        accepted[1]
            .source(Fan, &key, &["on_temperature"])
            .map(|binding| binding.id),
        Some(identity(12))
    );
    assert_eq!(
        accepted[1]
            .source(Fan, &key, &["off_temperature"])
            .map(|binding| binding.id),
        Some(identity(13))
    );
    for invalid in [
        json!({"temperature_sensor":"unregistered"}),
        json!({"off_temperature":41}),
        json!({"rpm_sensor":"unregistered","minimum_rpm":300}),
    ] {
        rows[3].4 = invalid;
        assert_eq!(
            projected(&rows).err(),
            Some(EquipmentError::Relationship(ResourceBinding {
                id: identity(13),
                kind: Fan,
                scope: owner(2),
            }))
        );
    }
    let mut rows = rows.to_vec();
    rows.push((
        14,
        1,
        Sensor,
        "tach",
        json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"fan1_input"}}),
    ));
    rows[3].4 = json!({"rpm_sensor":"tach"});
    assert_eq!(
        projected(&rows).err(),
        Some(EquipmentError::Relationship(ResourceBinding {
            id: identity(13),
            kind: Fan,
            scope: owner(2),
        }))
    );
    rows[3].4["minimum_rpm"] = json!(300);
    assert_eq!(
        projected(&rows).unwrap()[1].settings.fans[0].minimum_rpm,
        Some(300.0)
    );

    rows.push((
        15,
        1,
        Fan,
        "spare",
        json!({"enabled":true,"output":"blower"}),
    ));
    assert_eq!(
        projected(&rows).err(),
        Some(EquipmentError::Relationship(ResourceBinding {
            id: identity(15),
            kind: Fan,
            scope: owner(1),
        }))
    );
}

#[test]
fn temperature_curve_requires_a_pwm_capable_backend() {
    use ResourceKind::{Fan, Output, Sensor};

    let mut rows = [
        (
            10,
            1,
            Sensor,
            "temp",
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1_input"}}),
        ),
        (
            11,
            1,
            Output,
            "blower",
            json!({"enabled":true,"source":{"type":"interface","node":"a","property":"/gpio/pins/7"}}),
        ),
        (
            12,
            1,
            Fan,
            "cooler",
            json!({"enabled":true,"output":"blower","mode":"temperature","temperature_sensor":"temp",
                   "temperature_curve":[{"temperature":30,"duty":0.25},{"temperature":45,"duty":1.0}]}),
        ),
    ];
    let capability =
        |kind, _: &BoundInterface| (kind == Output).then_some(InterfaceCapability::DigitalOutput);
    assert_eq!(
        projected_with_capabilities(&rows, capability).err(),
        Some(EquipmentError::Relationship(ResourceBinding {
            id: identity(12),
            scope: owner(1),
            kind: Fan,
        }))
    );

    rows[1].4 = json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"pwm1"}});
    let selected = projected_with_capabilities(&rows, capability).unwrap();
    let plan = ScopedEquipment::acquisition_plan(&selected).unwrap();
    assert_eq!(plan[&owner(1)].fans[0].temperature_curve.len(), 2);
}

#[test]
fn inherited_fan_claims_only_its_declared_sink() {
    use ResourceKind::*;
    let site_output: Row = (
        10,
        1,
        Output,
        "blower",
        json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"pwm1"}}),
    );
    let child_output: Row = (12, 2, Output, "blower", gpio("2"));
    let site_fan: Row = (
        11,
        1,
        Fan,
        "cooler",
        json!({"enabled":true,"output":"blower"}),
    );
    let child_input: Row = (
        13,
        2,
        Input,
        "switch",
        json!({"enabled":true,"source":{"type":"gpiod","device":"gpiochip0","line":"3"},"on_active":["output:blower:on"]}),
    );
    let child_macro: Row = (
        14,
        2,
        Macro,
        "switch-on",
        json!({"actions":[{"action":"set_output","name":"blower","state":"on"}]}),
    );
    let child_mapping: Row = (
        15,
        2,
        Command,
        "",
        json!({"mappings":{"switch":{"command":"B","protected":true,"action":"set_output","name":"blower","state":"on"}}}),
    );
    let child_fan: Row = (
        16,
        2,
        Fan,
        "second",
        json!({"enabled":true,"output":"blower"}),
    );
    let temperature: Row = (
        17,
        1,
        Sensor,
        "temp",
        json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1_input"}}),
    );
    let thermal = json!({
        "enabled":true,"output":"blower","mode":"temperature","temperature_sensor":"temp",
        "temperature_curve":[{"temperature":30,"duty":0.25},{"temperature":45,"duty":1.0}]
    });
    let thermal_site = (11, 1, Fan, "cooler", thermal.clone());
    let thermal_child = (16, 2, Fan, "second", thermal);
    let cases = [
        (
            "named input action",
            vec![child_output.clone(), child_input.clone()],
            &[][..],
        ),
        (
            "named macro",
            vec![child_output.clone(), child_macro.clone()],
            &[],
        ),
        (
            "DTMF mapping",
            vec![child_output.clone(), child_mapping.clone()],
            &[],
        ),
        (
            "declared PWM fan with digital child output",
            vec![child_output.clone(), temperature.clone(), thermal_site],
            &[],
        ),
        (
            "named action addresses shared sink",
            vec![child_input],
            &[11, 13],
        ),
        ("macro addresses shared sink", vec![child_macro], &[11]),
        (
            "DTMF mapping addresses shared sink",
            vec![child_mapping],
            &[11],
        ),
        (
            "two fans address shared sink",
            vec![child_fan.clone()],
            &[16],
        ),
        (
            "two fans address independent sinks",
            vec![child_output.clone(), child_fan],
            &[],
        ),
        (
            "declared child fan requires a PWM sink",
            vec![child_output, temperature, thermal_child],
            &[16],
        ),
    ];
    let mut mismatches = Vec::new();
    for (case, extra, expected) in cases {
        let mut rows = vec![site_output.clone(), site_fan.clone()];
        for row in extra {
            if row.0 == 11 {
                rows[1] = row;
            } else {
                rows.push(row);
            }
        }
        let result = projected(&rows).and_then(|all| {
            let key = (Output, PortKey::new("blower"));
            let child = rows.iter().any(|row| row.0 == 12);
            let child_id = if child { 12 } else { 10 };
            for (i, output_id) in [10, child_id, 10].into_iter().enumerate() {
                assert_eq!(all[i].effective[&key].0.id, identity(output_id), "{case}");
                assert_eq!(
                    all[i].settings.outputs[0]
                        .endpoint
                        .as_ref()
                        .unwrap()
                        .channel,
                    if output_id == 12 { "2" } else { "pwm1" },
                    "{case}"
                );
            }
            ScopedEquipment::validate_owners(&all)
        });
        let matches = match result {
            Ok(()) => expected.is_empty(),
            Err(EquipmentError::Relationship(binding)) => {
                expected.iter().any(|id| binding.id == identity(*id))
            }
            Err(EquipmentError::Scope) => false,
        };
        if !matches {
            mismatches.push(format!(
                "{case}: expected relationship IDs {expected:?}, got {result:?}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn round_one_shared_fan_prohibits_sibling_fan_and_direct_action() {
    use ResourceKind::*;
    for other in [
        (
            12,
            3,
            Fan,
            "second",
            json!({"enabled":true,"output":"blower"}),
        ),
        (
            12,
            3,
            Input,
            "switch",
            json!({"enabled":true,"source":{"type":"gpiod","device":"gpiochip0","line":"3"},"on_active":["output:blower:on"]}),
        ),
    ] {
        for sibling_allowed in [true, false] {
            let mut output = gpio("1");
            if !sibling_allowed {
                output["deny_ports"] = json!(["b"]);
            }
            let all = projected(&[
                (10, 1, Output, "blower", output),
                (
                    11,
                    2,
                    Fan,
                    "cooler",
                    json!({"enabled":true,"output":"blower"}),
                ),
                other.clone(),
            ])
            .unwrap();
            assert!(all[1].allows(Output, "blower"));
            assert_eq!(all[2].allows(Output, "blower"), sibling_allowed);
            let result = ScopedEquipment::validate_owners(&all);
            if !sibling_allowed {
                assert_eq!(result, Ok(()));
            } else {
                let (id, port) = if other.2 == Fan { (12, 3) } else { (11, 2) };
                assert_eq!(
                    result,
                    Err(EquipmentError::Relationship(ResourceBinding {
                        id: identity(id),
                        scope: owner(port),
                        kind: Fan,
                    }))
                );
            }
        }
    }
    let shared = projected(&[
        (10, 1, Output, "blower", gpio("1")),
        (
            11,
            1,
            Fan,
            "cooler",
            json!({"enabled":true,"output":"blower"}),
        ),
    ])
    .unwrap();
    assert!(ScopedEquipment::validate_owners(&shared).is_ok());
}
#[test]
fn equipment_keys_preserve_the_limit_and_reject_ambiguous_action_names() {
    const MAXIMUM: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789a";
    const OVER_LIMIT: &str = concat!(
        "abcdefghijklmnopqrstuvwxyz",
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "0123456789aa"
    );

    let binding = ResourceBinding {
        id: identity(10),
        scope: owner(1),
        kind: ResourceKind::Input,
    };
    let rows = |name| [(10, 1, ResourceKind::Input, name, gpio("1"))];
    let views = projected(&rows(MAXIMUM)).unwrap();
    let plan = ScopedEquipment::acquisition_plan(&views).unwrap();
    assert_eq!(plan[&owner(1)].inputs[0].name, MAXIMUM);

    for invalid in ["", OVER_LIMIT, "door contact", "door[inner]", "door:inner"] {
        assert_eq!(
            projected(&rows(invalid)).err(),
            Some(EquipmentError::Relationship(binding)),
            "{invalid:?}"
        );
    }
}

#[test]
fn site_fan_rejects_a_ptt_target_absent_from_the_current_registry() {
    use ResourceKind::{Fan, Output};

    let mut rows = [
        (10, 1, Output, "blower", gpio("1")),
        (
            11,
            1,
            Fan,
            "cooler",
            json!({"enabled":true,"output":"blower","ptt_nodes":["a","b"]}),
        ),
    ];
    let selected = projected(&rows).unwrap();
    let plan = ScopedEquipment::acquisition_plan(&selected).unwrap();
    assert_eq!(
        plan[&owner(1)].fans[0].ptt_nodes,
        [PortKey::new("a"), PortKey::new("b")]
    );
    assert!(plan[&owner(2)].fans.is_empty() && plan[&owner(3)].fans.is_empty());

    rows[1].4["ptt_nodes"] = json!(["a", "retired"]);
    assert_eq!(
        projected(&rows).err(),
        Some(EquipmentError::Relationship(ResourceBinding {
            id: identity(11),
            scope: owner(1),
            kind: Fan,
        }))
    );
    rows[1].4["ptt_nodes"] = json!(["a"]);
    let revised = projected(&rows).unwrap();
    assert_eq!(revised[0].settings.fans[0].ptt_nodes, [PortKey::new("a")]);
}

#[test]
fn aliased_radio_interface_outputs_require_one_active_declaration_per_pin() {
    let output =
        |pin: &str| json!({"enabled":true,"source":{"type":"interface","node":"a","property":pin}});
    let mut rows = [
        (
            10,
            1,
            ResourceKind::Output,
            "blower",
            output("/gpio/pins/7"),
        ),
        (11, 1, ResourceKind::Output, "relay", output("/gpio/pins/7")),
    ];
    let capabilities = |kind, _: &BoundInterface| {
        (kind == ResourceKind::Output).then_some(InterfaceCapability::DigitalOutput)
    };
    assert_eq!(
        projected_with_capabilities(&rows, capabilities).err(),
        Some(EquipmentError::Relationship(ResourceBinding {
            id: identity(11),
            scope: owner(1),
            kind: ResourceKind::Output,
        }))
    );
    rows[1].4["enabled"] = json!(false);
    let views = projected_with_capabilities(&rows, capabilities).unwrap();
    let site_outputs = &views[0].settings.outputs;
    assert_eq!(
        site_outputs
            .iter()
            .filter(|output| output.enabled)
            .map(|output| output.name.as_str())
            .collect::<Vec<_>>(),
        ["blower"]
    );

    rows[1].4 = output("/gpio/pins/8");
    let views = projected_with_capabilities(&rows, capabilities).unwrap();
    let plan = ScopedEquipment::acquisition_plan(&views).unwrap();
    let bound_outputs: Vec<_> = plan[&owner(1)]
        .outputs
        .iter()
        .filter(|output| output.enabled)
        .map(|output| {
            let source = output.interface.as_ref().unwrap();
            (source.port, source.property.as_str())
        })
        .collect();
    assert_eq!(
        bound_outputs,
        [(identity(2), "/gpio/pins/7"), (identity(2), "/gpio/pins/8")]
    );
}

#[test]
fn round_one_gpio_aliases_match_physical_line_within_and_between_scopes() {
    use ResourceKind::*;
    for second in [2, 3] {
        let found = projected(&[
            (10, 2, Output, "one", gpio("1")),
            (11, second, Output, "two", gpio("01")),
        ]);
        assert!(
            found
                .and_then(|p| ScopedEquipment::validate_owners(&p))
                .is_err()
        );
    }
}
#[test]
fn round_one_view_override_preserves_acquisition_and_changed_source_owns_job() {
    use ResourceKind::*;
    let all = projected(&[
        (
            10,
            1,
            Sensor,
            "temp",
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1"}}),
        ),
        (
            11,
            2,
            Sensor,
            "temp",
            json!({"precision":4,"timing":{"poll_interval_ms":75}}),
        ),
        (12, 3, Sensor, "temp", json!({"source":{"channel":"temp2"}})),
    ])
    .unwrap();
    assert_eq!(all[0].owned(owner(1)).sensors.len(), 1);
    assert!(all[1].owned(owner(2)).sensors.is_empty());
    assert_eq!(all[2].owned(owner(3)).sensors.len(), 1);
    assert_eq!(all[1].settings.sensors[0].precision, 4);
    let jobs = ScopedEquipment::acquisition_plan(&all).unwrap();
    assert_eq!(jobs[&owner(1)].sensors[0].poll_interval_ms, 75);
    assert_eq!(all[0].settings.sensors[0].poll_interval_ms, 1000);
    assert!(jobs[&owner(2)].sensors.is_empty());
    assert_eq!(
        all[1]
            .acquisition_owner(Sensor, &PortKey::new("temp"))
            .unwrap()
            .id,
        identity(10)
    );
}
#[test]
fn round_one_zero_rpm_inherits_positive_or_fails_unusable_relationship() {
    use ResourceKind::*;
    let mut rows = vec![
        (10, 1, Output, "blower", gpio("1")),
        (
            11,
            1,
            Sensor,
            "tach",
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"fan1_input"}}),
        ),
        (
            12,
            1,
            Fan,
            "cooler",
            json!({"enabled":true,"output":"blower","rpm_sensor":"tach","minimum_rpm":300}),
        ),
        (13, 2, Fan, "cooler", json!({"minimum_rpm":0})),
    ];
    let all = projected(&rows).unwrap();
    assert_eq!(all[1].settings.fans[0].minimum_rpm, Some(300.0));
    assert!(!all[1].warnings.is_empty());
    rows[2].4["minimum_rpm"] = json!(0);
    assert!(projected(&rows).is_err());
}
#[test]
fn round_one_fallback_provenance_and_finite_calibration_spans() {
    use ResourceKind::*;
    let good = json!({"mode":"two_point","input":{"low":0,"high":2},"value":{"low":0,"high":1}});
    let bad =
        json!({"mode":"two_point","input":{"low":-1e308,"high":1e308},"value":{"low":0,"high":1}});
    let mut rows = vec![
        (
            10,
            1,
            Sensor,
            "temp",
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1"},"calibration":good,"timing":{"stale_after_ms":6000}}),
        ),
        (
            11,
            2,
            Sensor,
            "temp",
            json!({"timing":{"poll_interval_ms":7000},"calibration":bad}),
        ),
    ];
    let all = projected(&rows).unwrap();
    let key = PortKey::new("temp");
    assert_eq!(all[1].settings.sensors[0].stale_after_ms, 7001);
    assert!(
        all[1]
            .source(Sensor, &key, &["timing", "stale_after_ms"])
            .is_none()
    );
    assert_eq!(all[1].settings.sensors[0].calibration.apply(1.0), Some(0.5));
    assert!(all[1].local[&identity(11)].get("calibration").is_none());
    // Finite engineering endpoints can still overflow when forming the output span.
    rows[1].4["calibration"] =
        json!({"mode":"two_point","input":{"low":0,"high":2},"value":{"low":-1e308,"high":1e308}});
    let overflow = projected(&rows).unwrap();
    assert_eq!(
        overflow[1].settings.sensors[0].calibration.apply(1.0),
        Some(0.5)
    );
    assert!(!overflow[1].local[&identity(11)].contains_key("calibration"));
    rows[0].4["calibration"] = bad;
    let all = projected(&rows).unwrap();
    assert!(all[0].local[&identity(10)].get("calibration").is_none());
    assert!(
        all[0]
            .source(Sensor, &key, &["calibration", "mode"])
            .is_none()
    );
    assert_eq!(
        all[0].effective[&(Sensor, key)].1["calibration"]["mode"],
        "none"
    );
}

#[test]
fn round_two_equipment_discarded_fan_override_keeps_one_enabled_site_policy() {
    use ResourceKind::*;
    let all=projected(&[
        (10,1,Output,"blower",gpio("1")),
        (11,1,Sensor,"tach",json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"fan1_input"}})),
        (12,1,Fan,"cooler",json!({"enabled":true,"output":"blower","rpm_sensor":"tach","minimum_rpm":300,"ptt_nodes":[]})),
        (13,2,Fan,"cooler",json!({"minimum_rpm":0,"timing":{"run_on_ms":"bad"}})),
    ]).unwrap();
    assert!(all[1].settings.fans[0].ptt_nodes.is_empty());
    assert_eq!(all[1].settings.fans[0].minimum_rpm, Some(300.0));
    assert!(all[1].local[&identity(13)].get("minimum_rpm").is_none());
    assert!(!all[1].warnings.is_empty());
    let plan = ScopedEquipment::acquisition_plan(&all).unwrap();
    assert_eq!(plan[&owner(1)].fans.len(), 1);
    assert!(plan[&owner(2)].fans.is_empty());
    assert!(plan[&owner(3)].fans.is_empty());
    assert_eq!(
        all[1]
            .source(Fan, &PortKey::new("cooler"), &["minimum_rpm"])
            .unwrap()
            .id,
        identity(12)
    );
}
#[test]
fn round_two_equipment_unsafe_calibration_requires_explicit_valid_recovery() {
    use ResourceKind::*;
    for (cal, enabled, expected) in [
        (json!({}), false, 0.0),
        (json!({"unknown":1}), false, 0.0),
        (json!({"mode":"invalid"}), false, 0.0),
        (json!({"input":{"low":0,"high":1}}), false, 0.0),
        (json!({"mode":"none"}), true, 1.0),
        (
            json!({"mode":"two_point","input":{"low":0,"high":2},"value":{"low":0,"high":1}}),
            true,
            0.5,
        ),
    ] {
        let all=projected(&[
            (10,1,Sensor,"temp",json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1"},"calibration":{"mode":"two_point","input":{"low":1,"high":1},"value":{"low":0,"high":1}}})),
            (11,2,Sensor,"temp",json!({"calibration":cal})),
        ]).unwrap();
        let key = PortKey::new("temp");
        let plan = ScopedEquipment::acquisition_plan(&all).unwrap();
        assert!(!all[0].settings.sensors[0].enabled);
        assert_eq!(all[1].settings.sensors[0].enabled, enabled);
        assert_eq!(
            all[1].acquisition_owner(Sensor, &key).map(|b| b.id),
            enabled.then_some(identity(11))
        );
        assert_eq!(
            plan[&owner(2)].sensors.iter().filter(|s| s.enabled).count(),
            usize::from(enabled)
        );
        if enabled {
            assert_eq!(
                all[1].settings.sensors[0].calibration.apply(1.0),
                Some(expected)
            );
        }
    }
}
#[test]
fn round_two_equipment_incomplete_endpoints_do_not_own_any_acquisition() {
    use ResourceKind::*;
    let all = projected(&[
        (10, 1, Input, "door", json!({"enabled":true})),
        (
            11,
            2,
            Sensor,
            "temp",
            json!({"enabled":true,"source":{"type":"hwmon"}}),
        ),
    ])
    .unwrap();
    let plan = ScopedEquipment::acquisition_plan(&all).unwrap();
    for view in &all {
        assert!(!view.settings.inputs[0].enabled);
        assert!(
            view.acquisition_owner(Input, &PortKey::new("door"))
                .is_none()
        );
        assert!(view.settings.sensors.iter().all(|s| !s.enabled));
        assert!(
            view.acquisition_owner(Sensor, &PortKey::new("temp"))
                .is_none()
        );
    }
    assert!(
        plan.values()
            .all(|group| group.sensors.is_empty() && group.inputs.is_empty())
    );
}

#[test]
fn port_source_overrides_complete_only_their_own_equipment_acquisitions() {
    use crate::config::resources::ResourceWarning;
    use ResourceKind::{Input, Sensor};

    let all = projected(&[
        (
            10,
            1,
            Sensor,
            "temperature",
            json!({"enabled":true,"source":{"device":"board","channel":"temp1_input"}}),
        ),
        (
            11,
            2,
            Sensor,
            "temperature",
            json!({"source":{"type":"hwmon","property":"/gpio/pins/1"}}),
        ),
        (
            12,
            1,
            Input,
            "door",
            json!({"enabled":true,"source":{"type":"interface","node":"a"}}),
        ),
        (
            13,
            2,
            Input,
            "door",
            json!({"source":{"property":"/gpio/pins/1"}}),
        ),
    ])
    .unwrap();

    for view in [&all[0], &all[2]] {
        assert!(!view.settings.sensors[0].enabled);
        assert!(!view.settings.inputs[0].enabled);
        assert!(
            view.acquisition_owner(Sensor, &PortKey::new("temperature"))
                .is_none()
        );
        assert!(
            view.acquisition_owner(Input, &PortKey::new("door"))
                .is_none()
        );
    }
    let port = &all[1];
    let sensor = &port.settings.sensors[0];
    let input = &port.settings.inputs[0];
    assert!(sensor.enabled && input.enabled);
    let endpoint = sensor.endpoint.as_ref().unwrap();
    assert_eq!(
        (
            endpoint.backend,
            endpoint.device.as_str(),
            endpoint.channel.as_str()
        ),
        (SiteBackend::Hwmon, "board", "temp1_input")
    );
    let interface = input.interface.as_ref().unwrap();
    assert_eq!(
        (interface.port, interface.property.as_str()),
        (identity(2), "/gpio/pins/1")
    );
    assert_eq!(
        port.acquisition_owner(Sensor, &PortKey::new("temperature"))
            .unwrap()
            .id,
        identity(11)
    );
    assert_eq!(
        port.acquisition_owner(Input, &PortKey::new("door"))
            .unwrap()
            .id,
        identity(13)
    );
    assert!(
        port.warnings
            .iter()
            .any(|w| w.resource.id == identity(11) && w.warning == ResourceWarning::UnknownField)
    );
}

#[test]
fn port_contacts_and_inherited_sensors_share_names_and_dtmf_selectors() {
    use ResourceKind::{Input, Sensor};

    for (contact, selector, valid) in [
        ("temperature", "2", false),
        ("door", "1", false),
        ("door", "2", true),
    ] {
        let result = projected(&[
            (
                10,
                1,
                Sensor,
                "temperature",
                json!({"enabled":true,"dtmf_id":"1","source":{"type":"hwmon","device":"board","channel":"temp1_input"}}),
            ),
            (
                11,
                2,
                Input,
                contact,
                json!({"enabled":true,"dtmf_id":selector,"source":{"type":"gpiod","device":"gpiochip0","line":"1"}}),
            ),
        ]);
        if valid {
            let views = result.unwrap();
            assert_eq!(views[1].settings.sensors[0].dtmf_id.as_deref(), Some("1"));
            assert_eq!(views[1].settings.inputs[0].dtmf_id.as_deref(), Some("2"));
            assert!(views[2].settings.inputs.is_empty());
        } else {
            assert_eq!(
                result.err(),
                Some(EquipmentError::Relationship(ResourceBinding {
                    id: identity(11),
                    scope: owner(2),
                    kind: Input
                }))
            );
        }
    }
}

#[test]
fn input_access_preserves_the_site_owner_and_filters_each_port_policy() {
    use ResourceKind::Input;
    let mut input = gpio("2");
    input["allow_ports"] = json!(["a", "b"]);
    input["deny_ports"] = json!(["b"]);
    let all = projected(&[(10, 1, Input, "switch", input)]).unwrap();
    let input_names = |view: &ScopedEquipment| {
        view.policy()
            .inputs
            .into_iter()
            .map(|input| input.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(input_names(&all[0]), ["switch"]);
    assert_eq!(input_names(&all[1]), ["switch"]);
    assert!(input_names(&all[2]).is_empty());
    assert_eq!(
        ScopedEquipment::acquisition_plan(&all).unwrap()[&owner(1)]
            .inputs
            .len(),
        1
    );
}

#[test]
fn cached_contacts_publish_only_enabled_inputs_visible_to_each_port() {
    use ResourceKind::Input;
    let source = json!({"type":"interface","node":"a","property":"/gpio/pins/1"});
    let all = projected(&[
        (
            10,
            1,
            Input,
            "switch",
            json!({"enabled":true,"source":source,"allow_ports":["a","b"],"deny_ports":["b"]}),
        ),
        (
            11,
            1,
            Input,
            "spare",
            json!({"enabled":false,"source":source}),
        ),
    ])
    .unwrap();
    let switch = all[0]
        .settings
        .inputs
        .iter()
        .find(|input| input.name == "switch")
        .unwrap();
    let reading = Observation {
        value: Some(true),
        observed_at_ms: Some(75),
        quality: ReadingQuality::Valid,
    };
    let cache = BTreeMap::from([(
        switch.interface.clone().unwrap(),
        InterfaceObservation::Boolean(reading.clone()),
    )]);
    for (view, allowed) in all.iter().zip([true, true, false]) {
        let mut observed = Default::default();
        view.cached_observations(&cache, &mut observed);
        assert_eq!(observed.inputs.get("switch"), allowed.then_some(&reading));
        assert!(!observed.inputs.contains_key("spare"));
    }
}

#[test]
fn equipment_rejects_malformed_and_unregistered_access_port_lists() {
    use ResourceKind::{Input, Output};
    for (kind, field, value) in [
        (Input, "allow_ports", json!("a")),
        (Input, "allow_ports", json!(["a", "a"])),
        (Output, "deny_ports", json!(["A"])),
        (Output, "allow_ports", json!(["missing"])),
    ] {
        let mut equipment = gpio("2");
        equipment[field] = value;
        assert!(
            matches!(
                projected(&[(10, 1, kind, "equipment", equipment)]),
                Err(EquipmentError::Relationship(binding)) if binding.id == identity(10)
            ),
            "{kind:?} {field}"
        );
    }
}

#[test]
fn independently_prepared_equipment_fields_keep_provenance_and_check_acquisition_owners() {
    use ResourceKind::{Alarm, Output, Sensor};

    let mut rows = vec![
        (
            10,
            1,
            Sensor,
            "temp",
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"temp1"}}),
        ),
        (
            11,
            1,
            Alarm,
            "hot",
            json!({"enabled":true,"source":"temp","condition":"above","trip_value":50.0,"clear_value":45.0,"on_trip":["output:lamp:on"]}),
        ),
        (12, 1, Output, "lamp", gpio("1")),
        (
            14,
            1,
            Sensor,
            "voltage",
            json!({"enabled":true,"source":{"type":"hwmon","device":"board","channel":"in1"}}),
        ),
    ];
    let mut before = projected(&rows).unwrap();
    rows[0].4["enabled"] = json!(false);
    rows[1].4["trip_value"] = json!(50);
    rows[1].4["clear_value"] = json!(40);
    rows[1].4["on_trip"] = json!(["output:aux:on"]);
    rows.push((13, 1, Output, "aux", gpio("2")));
    let after = projected(&rows).unwrap();

    // Independently published effective values still need the correct author.
    let key = PortKey::new("hot");
    let slot = (Alarm, key.clone());
    let (author, fields) = &after[0].effective[&slot];
    assert!(before[0].local[&author.id]["trip_value"].is_f64());
    assert!(fields["trip_value"].is_u64());
    before[0]
        .effective
        .get_mut(&slot)
        .unwrap()
        .1
        .clone_from(fields);
    assert_eq!(
        before[0].source(Alarm, &key, &["trip_value"]),
        Some(*author)
    );
    assert_eq!(before[0].source(Alarm, &key, &["clear_value"]), None);

    // The newer alarm's target does not claim an output in the old registry.
    let actions = &after[0].settings.alarms[0].on_trip;
    assert!(matches!(actions.as_slice(), [SiteAction::Output { name, .. }] if name == "aux"));
    before[0].settings.alarms[0].on_trip.clone_from(actions);
    assert!(
        !before[0]
            .effective
            .contains_key(&(Output, PortKey::new("aux")))
    );
    assert_eq!(ScopedEquipment::validate_owners(&before), Ok(()));

    // An enabled port reading cannot poll a site sensor that has since been disabled.
    let sensor = PortKey::new("temp");
    let owner = before[1].acquisition_owner(Sensor, &sensor).unwrap();
    assert_eq!(owner.id, identity(10));
    let disabled = &after[0].settings.sensors[0];
    assert!(!disabled.enabled);
    let original = std::mem::replace(&mut before[0].settings.sensors[0], disabled.clone());
    assert_eq!(
        ScopedEquipment::acquisition_plan(&before).err(),
        Some(EquipmentError::Relationship(owner)),
    );
    before[0].settings.sensors[0] = original;
    let plan = ScopedEquipment::acquisition_plan(&before).unwrap();
    let jobs = &plan[&owner.scope].sensors;
    assert_eq!(
        jobs.iter()
            .map(|sensor| sensor.name.as_str())
            .collect::<Vec<_>>(),
        ["temp", "voltage"]
    );
    assert!(plan[&before[1].scope].sensors.is_empty());
}
