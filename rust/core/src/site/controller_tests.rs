use super::*;
use crate::site::{FanOutput, Observation, OutputRequest, ReadingQuality, SiteError};
use crate::{
    config::{ResolvedSiteSettings, resources::candidate::ResourceKind},
    station_fixture::equipment,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn settings(extra: &[(ResourceKind, &str, Value)]) -> ResolvedSiteSettings {
    let mut rows = vec![
        (
            ResourceKind::Sensor,
            "supply",
            json!({"enabled":true,"source":{"type":"iio","device":"adc","channel":"v"},"precision":1}),
        ),
        (
            ResourceKind::Input,
            "door",
            json!({"enabled":true,"source":{"type":"gpiod","device":"chip","line":"0"},"on_active":["output:relay:pulse"]}),
        ),
        (
            ResourceKind::Output,
            "relay",
            json!({"enabled":true,"source":{"type":"gpiod","device":"chip","line":"1"}}),
        ),
    ];
    rows.extend_from_slice(extra);
    equipment(&rows)
}
fn observation<T>(value: T, now: u64) -> Observation<T> {
    Observation {
        value: Some(value),
        observed_at_ms: Some(now),
        quality: ReadingQuality::Valid,
    }
}
fn observations(value: f64, now: u64) -> SiteObservations {
    SiteObservations {
        sensors: BTreeMap::from([("supply".into(), observation(value, now))]),
        inputs: BTreeMap::new(),
        outputs: BTreeMap::from([(
            "relay".into(),
            FanOutput {
                available: true,
                pwm: false,
            },
        )]),
    }
}

#[test]
fn site_output_pending_acquisition_preserves_startup_without_claiming_availability() {
    let mut policy = settings(&[]);
    policy.outputs[0].startup_on = true;
    let mut site = SiteController::new(policy);
    let pending = SiteObservations::default();
    site.advance(0, &pending, &BTreeMap::new());
    let output = site.snapshot(0).outputs["relay"];
    assert!(
        output.requested_on,
        "startup demand must survive pending device acquisition"
    );
    assert!(output.fault, "pending must not claim available hardware");
    assert_eq!(
        site.command(
            SiteCommand::Output {
                name: "relay".into(),
                request: OutputRequest::Pulse
            },
            0
        ),
        Err(SiteError::Unavailable)
    );
    site.advance(1, &observations(12.5, 1), &BTreeMap::new());
    assert!(site.snapshot(1).outputs["relay"].requested_on);
    assert!(!site.snapshot(1).outputs["relay"].fault);
    site.advance(2, &pending, &BTreeMap::new());
    assert!(
        !site.snapshot(2).outputs["relay"].requested_on,
        "lost known owner must request safe state"
    );
    assert!(site.snapshot(2).outputs["relay"].fault);
}

#[test]
fn site_reload_preserves_pulse_fan_alarm_and_measurement_state() {
    let policy = settings(&[
        (
            ResourceKind::Output,
            "cooling",
            json!({"enabled":true,"source":{"type":"gpiod","device":"chip","line":"2"}}),
        ),
        (
            ResourceKind::Fan,
            "cooling",
            json!({"enabled":true,"output":"cooling","mode":"ptt","timing":{"run_on_ms":1000}}),
        ),
        (
            ResourceKind::Alarm,
            "high",
            json!({"enabled":true,"source":"supply","condition":"above","trip_value":14,"clear_value":13,"latched":true,"on_trip":["inhibit:on"]}),
        ),
    ]);
    let mut site = SiteController::new(policy.clone());
    let node = crate::config::resources::PortKey::new("1000");
    let mut readings = observations(15.0, 1000);
    readings.outputs.insert(
        "cooling".into(),
        FanOutput {
            available: true,
            pwm: false,
        },
    );
    site.advance(1000, &readings, &BTreeMap::from([(node.clone(), true)]));
    site.command(
        SiteCommand::Output {
            name: "relay".into(),
            request: OutputRequest::Pulse,
        },
        1000,
    )
    .unwrap();
    site.command(SiteCommand::AlarmAcknowledge("high".into()), 1000)
        .unwrap();
    site.advance(1100, &readings, &BTreeMap::from([(node.clone(), false)]));
    let mut replacement = policy;
    replacement.sensors[0].precision = 3;
    site.reconfigure(replacement);
    let restored = site.snapshot(1200);
    assert_eq!(restored.outputs["relay"].pulse_deadline_ms, Some(1500));
    assert_eq!(restored.fans["cooling"].run_on_until_ms, Some(2100));
    assert_eq!(restored.sensors["supply"].maximum.unwrap().value, 15.0);
    assert!(restored.alarms["high"].acknowledged);
    assert!(restored.transmit_inhibited);
    let unkeyed = BTreeMap::from([(node, false)]);
    site.retry_actuator_delivery(ResourceKind::Sensor, "supply");
    assert!(site.advance(1200, &readings, &unkeyed).is_empty());
    site.retry_actuator_delivery(ResourceKind::Output, "relay");
    assert_eq!(
        site.advance(1201, &readings, &unkeyed),
        [SiteEffect::Output {
            name: "relay".into(),
            on: true
        }]
    );
    site.retry_actuator_delivery(ResourceKind::Fan, "cooling");
    assert_eq!(
        site.advance(1202, &readings, &unkeyed),
        [SiteEffect::Fan {
            name: "cooling".into(),
            duty: 1.0
        }]
    );
    assert!(site.advance(1203, &readings, &unkeyed).is_empty());
    assert_eq!(
        site.advance(1500, &readings, &unkeyed),
        [SiteEffect::Output {
            name: "relay".into(),
            on: false
        }]
    );
    assert!(!site.snapshot(1500).outputs["relay"].requested_on);
    assert_eq!(
        site.advance(2100, &readings, &unkeyed),
        [SiteEffect::Fan {
            name: "cooling".into(),
            duty: 0.0
        }]
    );
    assert_eq!(site.snapshot(2100).fans["cooling"].duty, 0.0);
}

#[test]
fn site_reload_rebinds_interface_properties_before_reusing_readings_or_pulses() {
    use crate::config::resources::{PortKey, profiles::equipment::BoundInterface};

    let binding = |property: &str| BoundInterface {
        port: crate::station_fixture::PORT.parse().unwrap(),
        key: PortKey::new("1000"),
        property: property.into(),
    };
    let mut policy = settings(&[]);
    policy.sensors[0].endpoint = None;
    policy.sensors[0].interface = Some(binding("/gpio/pins/1"));
    policy.outputs[0].endpoint = None;
    policy.outputs[0].interface = Some(binding("/gpio/pins/7"));
    policy.outputs[0].startup_on = true;
    let mut site = SiteController::new(policy.clone());
    let mut readings = observations(1.0, 1000);
    readings
        .inputs
        .insert("door".into(), observation(false, 1000));
    let ptt = BTreeMap::new();
    site.advance(1000, &readings, &ptt);
    for request in [OutputRequest::Off, OutputRequest::Pulse] {
        site.command(
            SiteCommand::Output {
                name: "relay".into(),
                request,
            },
            1000,
        )
        .unwrap();
    }
    let before = site.snapshot(1000);
    assert_eq!(before.sensors["supply"].maximum.unwrap().value, 1.0);
    assert_eq!(before.inputs["door"].value, Some(false));
    assert_eq!(before.outputs["relay"].pulse_deadline_ms, Some(1500));

    policy.sensors[0].interface = Some(binding("/gpio/pins/2"));
    policy.outputs[0].interface = Some(binding("/gpio/pins/8"));
    site.reconfigure(policy);
    let changed = site.snapshot(1100);
    assert_eq!(
        changed.sensors["supply"].current.quality,
        ReadingQuality::Unavailable
    );
    assert!(changed.sensors["supply"].maximum.is_none());
    assert_eq!(changed.inputs["door"], before.inputs["door"]);
    assert_eq!(changed.outputs["relay"].pulse_deadline_ms, None);
    assert!(changed.outputs["relay"].fault);
    assert!(changed.outputs["relay"].requested_on);

    let readings = observations(0.0, 1200);
    assert_eq!(
        site.advance(1200, &readings, &ptt),
        [SiteEffect::Output {
            name: "relay".into(),
            on: true
        }]
    );
    let acquired = site.snapshot(1200);
    assert_eq!(acquired.sensors["supply"].maximum.unwrap().value, 0.0);
    assert!(!acquired.outputs["relay"].fault);
    assert!(site.advance(1500, &readings, &ptt).is_empty());
    assert!(site.snapshot(1500).outputs["relay"].requested_on);
}

#[test]
fn site_reload_resets_changed_endpoints_without_replaying_old_outputs() {
    let policy = settings(&[]);
    let mut site = SiteController::new(policy.clone());
    let mut readings = observations(14.0, 1000);
    readings
        .inputs
        .insert("door".into(), observation(false, 1000));
    site.advance(1000, &readings, &BTreeMap::new());
    site.command(SiteCommand::Inhibit(true), 1000).unwrap();
    site.command(
        SiteCommand::Output {
            name: "relay".into(),
            request: OutputRequest::Pulse,
        },
        1000,
    )
    .unwrap();
    let mut replacement = policy;
    replacement.sensors[0].endpoint.as_mut().unwrap().device = "different-adc".into();
    replacement.inputs[0].endpoint.as_mut().unwrap().device = "different-chip".into();
    replacement.outputs[0].endpoint.as_mut().unwrap().device = "different-chip".into();
    site.reconfigure(replacement.clone());
    let changed = site.snapshot(1200);
    assert_eq!(changed.outputs["relay"].pulse_deadline_ms, None);
    assert!(!changed.outputs["relay"].requested_on);
    assert!(changed.outputs["relay"].fault);
    assert!(changed.sensors["supply"].maximum.is_none());
    assert_eq!(changed.inputs["door"].quality, ReadingQuality::Unavailable);
    assert!(changed.transmit_inhibited);
    assert_eq!(
        site.advance(1200, &readings, &BTreeMap::new()),
        vec![SiteEffect::Output {
            name: "relay".into(),
            on: false
        }]
    );
    replacement.outputs[0].enabled = false;
    site.reconfigure(replacement);
    assert!(site.snapshot(1201).outputs["relay"].fault);
    site.reconfigure(ResolvedSiteSettings::default());
    assert!(site.snapshot(1202).outputs.is_empty());
    assert!(site.snapshot(1202).sensors.is_empty());
}

#[test]
fn site_controller_alarm_actions_are_transition_only_and_keep_protection() {
    let policy = settings(&[(
        ResourceKind::Alarm,
        "high",
        json!({"enabled":true,"source":"supply","condition":"above","trip_value":14,"clear_value":13,"latched":true,"timing":{"repeat_interval_ms":100},"on_trip":["output:relay:on","inhibit:on"],"on_clear":["output:relay:off","inhibit:off"],"trip_message":"trip","repeat_message":"repeat","clear_message":"clear"}),
    )]);
    let mut site = SiteController::new(policy);
    site.advance(0, &observations(13.96, 0), &BTreeMap::new());
    assert!(!site.snapshot(0).alarms["high"].active);
    let trip = site.advance(100, &observations(14.0, 100), &BTreeMap::new());
    assert_eq!(
        trip,
        vec![
            SiteEffect::Output {
                name: "relay".into(),
                on: true
            },
            SiteEffect::TransmitInhibit(true),
            SiteEffect::Message {
                alarm: "high".into(),
                event: crate::site::AlarmEvent::Trip
            }
        ]
    );
    assert!(site.snapshot(100).transmit_inhibited);
    let repeat = site.advance(200, &observations(14.0, 200), &BTreeMap::new());
    assert_eq!(
        repeat,
        vec![SiteEffect::Message {
            alarm: "high".into(),
            event: crate::site::AlarmEvent::Repeat
        }]
    );
    assert_eq!(
        site.command(SiteCommand::AlarmReset("high".into()), 200),
        Err(SiteError::Unsafe)
    );
    site.command(SiteCommand::Inhibit(false), 200).unwrap();
    assert!(site.snapshot(200).transmit_inhibited);
    site.command(SiteCommand::AlarmAcknowledge("high".into()), 200)
        .unwrap();
    assert!(
        site.advance(300, &observations(14.0, 300), &BTreeMap::new())
            .is_empty()
    );
    site.advance(400, &observations(12.0, 400), &BTreeMap::new());
    assert_eq!(
        site.command(SiteCommand::AlarmReset("high".into()), 400)
            .unwrap(),
        vec![
            SiteEffect::Output {
                name: "relay".into(),
                on: false
            },
            SiteEffect::TransmitInhibit(false),
            SiteEffect::Message {
                alarm: "high".into(),
                event: crate::site::AlarmEvent::Clear
            }
        ]
    );
}

#[test]
fn site_controller_debounce_and_extrema_reset() {
    let mut site = SiteController::new(settings(&[]));
    let mut readings = observations(13.0, 0);
    readings.inputs.insert("door".into(), observation(false, 0));
    site.advance(0, &readings, &BTreeMap::new());
    readings
        .inputs
        .insert("door".into(), observation(true, 100));
    site.advance(100, &readings, &BTreeMap::new());
    assert!(
        site.advance(200, &readings, &BTreeMap::new()).is_empty(),
        "cached input cannot prove a completed debounce"
    );
    readings
        .inputs
        .insert("door".into(), observation(true, 150));
    assert_eq!(
        site.advance(200, &readings, &BTreeMap::new()),
        vec![SiteEffect::Output {
            name: "relay".into(),
            on: true
        }]
    );
    assert!(site.advance(201, &readings, &BTreeMap::new()).is_empty());
    assert_eq!(
        site.advance(700, &readings, &BTreeMap::new()),
        vec![SiteEffect::Output {
            name: "relay".into(),
            on: false
        }]
    );
    site.command(SiteCommand::ResetExtrema("supply".into()), 700)
        .unwrap();
    assert!(site.snapshot(700).sensors["supply"].minimum.is_none());
    assert!(
        site.command(
            SiteCommand::Output {
                name: "missing".into(),
                request: OutputRequest::On
            },
            700
        )
        .is_err()
    );
}

#[test]
fn site_controller_alarm_uses_selected_unrounded_measurement() {
    let mut policy = settings(&[(
        ResourceKind::Alarm,
        "high",
        json!({"enabled":true,"source":"supply","condition":"above","trip_value":9,"clear_value":8,"reading":"smoothed"}),
    )]);
    policy.sensors[0].smoothing_ms = 1000;
    let mut site = SiteController::new(policy);
    site.advance(0, &observations(0.0, 0), &BTreeMap::new());
    site.advance(100, &observations(10.0, 100), &BTreeMap::new());
    assert!(!site.snapshot(100).alarms["high"].active);
    site.advance(3000, &observations(10.0, 3000), &BTreeMap::new());
    assert!(site.snapshot(3000).alarms["high"].active);
}

#[test]
fn site_controller_lost_input_is_unknown_without_clearing_alarm() {
    let mut site = SiteController::new(settings(&[(
        ResourceKind::Alarm,
        "door_open",
        json!({"enabled":true,"source":"door","condition":"active","latched":true,"on_trip":["inhibit:on"],"on_clear":["inhibit:off"]}),
    )]));
    let mut readings = observations(12.0, 0);
    readings.inputs.insert("door".into(), observation(true, 0));
    site.advance(0, &readings, &BTreeMap::new());
    assert!(site.snapshot(0).alarms["door_open"].active);
    readings.inputs.clear();
    site.advance(100, &readings, &BTreeMap::new());
    assert_eq!(
        site.snapshot(100).inputs["door"].quality,
        ReadingQuality::Unavailable
    );
    assert_eq!(
        site.snapshot(100).alarms["door_open"].unsafe_condition,
        None
    );
    assert!(site.snapshot(100).transmit_inhibited);
    assert_eq!(
        site.command(SiteCommand::AlarmReset("door_open".into()), 100),
        Err(SiteError::Unsafe)
    );
}

#[test]
fn site_controller_failed_output_does_not_skip_protection_or_repeat_actions() {
    let mut site = SiteController::new(settings(&[(
        ResourceKind::Alarm,
        "high",
        json!({"enabled":true,"source":"supply","condition":"above","trip_value":14,"clear_value":13,"on_trip":["output:relay:on","inhibit:on"],"trip_message":"trip"}),
    )]));
    site.advance(0, &observations(12.0, 0), &BTreeMap::new());
    let mut readings = observations(15.0, 100);
    readings.outputs.clear();
    assert_eq!(
        site.advance(100, &readings, &BTreeMap::new()),
        vec![
            SiteEffect::Fault {
                target: "alarm:high".into(),
                error: SiteError::Unavailable
            },
            SiteEffect::TransmitInhibit(true),
            SiteEffect::Message {
                alarm: "high".into(),
                event: crate::site::AlarmEvent::Trip
            }
        ]
    );
    assert!(site.advance(101, &readings, &BTreeMap::new()).is_empty());
}

#[test]
fn site_controller_fan_owner_blocks_direct_output_override() {
    let mut policy = settings(&[]);
    policy.inputs[0].on_active.clear();
    let extra = equipment(&[
        (ResourceKind::Output, "relay", json!({})),
        (
            ResourceKind::Fan,
            "cooling",
            json!({"enabled":true,"output":"relay"}),
        ),
    ]);
    policy.fans = extra.fans;
    let mut site = SiteController::new(policy);
    site.advance(0, &observations(12.0, 0), &BTreeMap::new());
    assert_eq!(
        site.command(
            SiteCommand::Output {
                name: "relay".into(),
                request: OutputRequest::On
            },
            1
        ),
        Err(SiteError::Unsafe)
    );
    assert_eq!(
        site.command(
            SiteCommand::Fan {
                name: "cooling".into(),
                duty: Some(1.0)
            },
            1
        )
        .unwrap(),
        vec![SiteEffect::Fan {
            name: "cooling".into(),
            duty: 1.0
        }]
    );
    assert_eq!(
        site.command(
            SiteCommand::Fan {
                name: "cooling".into(),
                duty: None
            },
            2
        )
        .unwrap(),
        vec![SiteEffect::Fan {
            name: "cooling".into(),
            duty: 0.0
        }]
    );
}

#[test]
fn site_input_bounce_and_invalid_time_cannot_trigger_actions() {
    let mut policy = settings(&[]);
    policy.inputs[0].on_inactive = vec![crate::config::SiteAction::Output {
        name: "relay".into(),
        request: OutputRequest::Off,
    }];
    let mut site = SiteController::new(policy);
    for (time, value, event) in [
        (0, false, false),
        (100, true, false),
        (120, false, false),
        (150, true, false),
        (199, true, false),
        (200, true, true),
        (250, false, false),
        (300, false, true),
    ] {
        let mut readings = observations(12.0, time);
        readings
            .inputs
            .insert("door".into(), observation(value, time));
        let effects = site.advance(time, &readings, &BTreeMap::new());
        if time != 0 {
            assert_eq!(!effects.is_empty(), event, "time {time}");
        }
    }
    assert!(!site.snapshot(300).outputs["relay"].requested_on);
    for invalid in [
        observation(true, 500),
        observation(true, 100),
        Observation {
            value: Some(true),
            observed_at_ms: None,
            quality: ReadingQuality::Valid,
        },
    ] {
        let mut readings = observations(12.0, 400);
        readings.inputs.insert("door".into(), invalid);
        assert!(site.advance(400, &readings, &BTreeMap::new()).is_empty());
        let input = &site.snapshot(400).inputs["door"];
        assert_eq!(input.quality, ReadingQuality::Fault);
        assert_eq!(input.value, Some(false));
        assert_eq!(input.observed_at_ms, Some(300));
    }
}

#[test]
fn site_reload_adds_and_disables_instances_without_retaining_old_demand() {
    let mut policy = settings(&[
        (ResourceKind::Alarm, "unused", json!({})),
        (ResourceKind::Fan, "unused", json!({})),
    ]);
    let mut site = SiteController::new(policy.clone());
    site.advance(0, &observations(12.0, 0), &BTreeMap::new());
    assert_eq!(
        site.command(
            SiteCommand::Fan {
                name: "missing".into(),
                duty: None
            },
            0
        ),
        Err(SiteError::Unavailable)
    );
    assert!(
        site.command(
            SiteCommand::Output {
                name: "relay".into(),
                request: OutputRequest::On
            },
            0
        )
        .is_ok(),
        "disabled fans must not reserve an output"
    );
    assert!(
        site.command(SiteCommand::AlarmReset("unused".into()), 0)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        site.command(
            SiteCommand::Fan {
                name: "unused".into(),
                duty: None
            },
            0
        ),
        Err(SiteError::Unavailable)
    );
    assert_eq!(site.fan_output("unused"), None);
    assert_eq!(site.fan_output("missing"), None);
    let mut added = policy.sensors[0].clone();
    added.name = "new".into();
    policy.sensors.push(added);
    let mut added = policy.outputs[0].clone();
    added.name = "new".into();
    added.endpoint.as_mut().unwrap().channel = "3".into();
    policy.outputs.push(added);
    policy.outputs[0].active_high = false;
    policy.alarms[0].source = "supply".into();
    site.reconfigure(policy.clone());
    assert_eq!(
        site.snapshot(10).sensors["new"].current.quality,
        ReadingQuality::Unavailable
    );
    assert!(site.snapshot(10).outputs["new"].fault);
    policy.sensors[0].enabled = false;
    policy.inputs[0].enabled = false;
    policy.outputs[0].enabled = false;
    site.reconfigure(policy);
    site.advance(20, &SiteObservations::default(), &BTreeMap::new());
    assert_eq!(
        site.snapshot(20).sensors["supply"].current.quality,
        ReadingQuality::Unavailable
    );
    assert_eq!(
        site.snapshot(20).inputs["door"].quality,
        ReadingQuality::Unavailable
    );
    assert!(site.snapshot(20).outputs["relay"].fault);
}

#[test]
fn authored_site_maintenance_macro_controls_cooling_and_clears_only_extrema() {
    use crate::{
        command_language::{Action, PreparedAction},
        config::resources::candidate::ResourceScope,
        station_fixture::{PORT, configuration},
    };

    let configuration = configuration(
        &[(PORT, "radio")],
        &[
            (
                PORT,
                ResourceKind::Sensor,
                "supply",
                json!({"enabled":true,"source":{"type":"iio","device":"adc","channel":"temperature"}}),
            ),
            (
                PORT,
                ResourceKind::Output,
                "relay",
                json!({"enabled":true,"source":{"type":"hwmon","device":"chip","channel":"pwm1"}}),
            ),
            (
                PORT,
                ResourceKind::Fan,
                "cooling",
                json!({"enabled":true,"output":"relay","mode":"temperature","temperature_sensor":"supply","on_temperature":14,"off_temperature":12}),
            ),
            (
                PORT,
                ResourceKind::Macro,
                "maintenance",
                json!({"actions":[
                    {"action":"set_fan","name":"cooling","duty":0.5},
                    {"action":"reset_extrema","name":"supply"},
                    {"action":"set_fan","name":"cooling","duty":"auto"}
                ]}),
            ),
        ],
    );
    let scope = ResourceScope::Port(PORT.parse().unwrap());
    let port = &configuration.scopes[&scope];
    let (binding, actions) = port.commands.named_macro("maintenance").unwrap();
    assert_eq!(binding.scope, scope);
    let [override_fan, reset_extrema, restore_auto] = actions else {
        panic!("expected all three maintenance steps");
    };

    let mut site = SiteController::new(port.equipment.settings.clone());
    let mut readings = observations(10.0, 0);
    readings.outputs.get_mut("relay").unwrap().pwm = true;
    site.advance(0, &readings, &BTreeMap::new());
    readings
        .sensors
        .insert("supply".into(), observation(13.0, 100));
    site.advance(100, &readings, &BTreeMap::new());
    let before = site.snapshot(100);
    let supply = &before.sensors["supply"];
    assert_eq!(supply.minimum.unwrap().value, 10.0);
    assert_eq!(supply.maximum.unwrap().value, 13.0);
    assert_eq!(before.fans["cooling"].duty, 0.0);

    let apply = |site: &mut SiteController, action: &PreparedAction| {
        let Action::Site(command) = &action.action else {
            panic!("expected a prepared site action");
        };
        site.command(command.clone(), 100).unwrap()
    };
    assert_eq!(
        apply(&mut site, override_fan),
        [SiteEffect::Fan {
            name: "cooling".into(),
            duty: 0.5
        }]
    );
    assert!(apply(&mut site, reset_extrema).is_empty());
    let after = site.snapshot(100);
    let reset = &after.sensors["supply"];
    assert_eq!(reset.current, supply.current);
    assert!(reset.minimum.is_none() && reset.maximum.is_none());
    assert_eq!(after.fans["cooling"].duty, 0.5);
    assert_eq!(
        apply(&mut site, restore_auto),
        [SiteEffect::Fan {
            name: "cooling".into(),
            duty: 0.0
        }]
    );
}

#[test]
fn site_thermal_fan_actions_and_reload_follow_current_ownership() {
    let mut policy = settings(&[
        (
            ResourceKind::Output,
            "cooling",
            json!({"enabled":true,"source":{"type":"hwmon","device":"chip","channel":"pwm1"}}),
        ),
        (
            ResourceKind::Fan,
            "cooling",
            json!({"enabled":true,"output":"cooling","mode":"temperature","temperature_sensor":"supply","on_temperature":14,"off_temperature":12}),
        ),
    ]);
    policy.inputs[0].on_active = vec![
        crate::config::SiteAction::Macro("resume".into()),
        crate::config::SiteAction::Fan {
            name: "cooling".into(),
            duty: Some(0.5),
        },
    ];
    let mut site = SiteController::new(policy.clone());
    site.reconfigure(policy.clone()); // No status exists before first acquisition.
    assert_eq!(site.fan_output("cooling"), Some("cooling"));
    let mut readings = observations(10.0, 0);
    readings.outputs.insert(
        "cooling".into(),
        FanOutput {
            available: true,
            pwm: true,
        },
    );
    readings.inputs.insert("door".into(), observation(false, 0));
    site.advance(0, &readings, &BTreeMap::new());
    readings
        .inputs
        .insert("door".into(), observation(true, 100));
    site.advance(100, &readings, &BTreeMap::new());
    readings
        .inputs
        .insert("door".into(), observation(true, 150));
    let effects = site.advance(150, &readings, &BTreeMap::new());
    assert_eq!(
        effects,
        vec![
            SiteEffect::Macro("resume".into()),
            SiteEffect::Fan {
                name: "cooling".into(),
                duty: 0.5
            }
        ]
    );
    site.reconfigure(policy.clone());
    assert_eq!(site.snapshot(200).fans["cooling"].duty, 0.5);
    policy
        .outputs
        .iter_mut()
        .find(|o| o.name == "cooling")
        .unwrap()
        .active_high = false;
    site.reconfigure(policy.clone());
    assert!(site.snapshot(200).fans.is_empty());
    site.advance(200, &readings, &BTreeMap::new());
    assert_eq!(site.snapshot(200).fans["cooling"].duty, 0.0);
    policy.fans[0].run_on_ms = 0;
    site.reconfigure(policy);
    assert!(site.snapshot(200).fans.is_empty());
}
