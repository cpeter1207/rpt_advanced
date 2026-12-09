//! Cached radio owner snapshots distinguish acceptance, service and electrical readback.
use super::*;
use crate::site::equipment_fixture::{endpoint, input, output, sensor};
use rpt_advanced_core::config::{ResolvedSiteSettings, SiteBackend};
use std::collections::BTreeMap;

#[path = "radio_reload_tests.rs"]
mod reload;

fn settings() -> BTreeMap<String, ResolvedSiteSettings> {
    let mut door = input("door", endpoint(SiteBackend::Cm119, "1000", "2"));
    door.active_high = false;
    let mut relay = output("relay", endpoint(SiteBackend::Cm119, "1000", "7"));
    relay.active_high = false;
    relay.startup_on = true;
    BTreeMap::from([
        ("1000".into(), ResolvedSiteSettings::default()),
        (
            "2000".into(),
            ResolvedSiteSettings {
                inputs: vec![door],
                outputs: vec![relay],
                ..Default::default()
            },
        ),
    ])
}

#[test]
fn site_radio_bank_borrows_owner_and_requires_serviced_state_before_claiming_submission() {
    let mut site = RadioSite::prepare(&settings()).unwrap();
    let mut physical = snapshot();
    let mut commands = Vec::new();
    let observations = site.poll(2000, |owner, bank, operation| {
        assert_eq!((owner, bank), ("1000", 0));
        if let Operation::Snapshot = operation {
            return Ok(Some(physical));
        }
        commands.push(operation);
        Ok(None)
    });
    assert_eq!(observations["2000"].inputs["door"].value, Some(false));
    assert_eq!(
        observations["2000"].inputs["door"].observed_at_ms,
        Some(1950)
    );
    let [Operation::Bind(binding)] = &commands[..] else {
        panic!("one aggregated bank binding");
    };
    assert_eq!(binding.generation, 7);
    assert_eq!(binding.output_mask, 0x40);
    assert_eq!(binding.initial_high_mask, 0);
    assert_eq!(binding.safe_high_mask, 0x40);
    assert_eq!(site.output_status("2000", "relay").unwrap().submitted, None);
    site.poll(2001, |_, _, operation| {
        assert!(matches!(operation, Operation::Snapshot));
        Ok(Some(physical))
    }); // The binding has not advanced its generation yet.
    assert_eq!(site.output_status("2000", "relay").unwrap().submitted, None);
    // The token is globally assigned, not necessarily previous + 1.
    physical.generation = 19;
    physical.claimed_mask = 0x40;
    physical.serviced_generation = 19;
    physical.submitted_generation = 7;
    site.poll(2002, |_, _, operation| {
        assert!(matches!(operation, Operation::Snapshot));
        Ok(Some(physical))
    });
    assert_eq!(site.output_status("2000", "relay").unwrap().submitted, None);
    physical.submitted_generation = 19;
    physical.submitted_high_mask = 0x40;
    site.poll(2003, |_, _, operation| {
        assert!(matches!(operation, Operation::Snapshot));
        Ok(Some(physical))
    });
    assert_eq!(site.output_status("2000", "relay").unwrap().submitted, None);
    physical.submitted_high_mask = 0;
    physical.serviced_generation = 7;
    physical.submitted_generation = 19;
    site.poll(2010, |_, _, op| {
        assert!(matches!(op, Operation::Snapshot));
        Ok(Some(physical))
    });
    assert_eq!(site.output_status("2000", "relay").unwrap().submitted, None);
    physical.serviced_generation = 19;
    let observations = site.poll(2020, |_, _, op| {
        assert!(matches!(op, Operation::Snapshot));
        Ok(Some(physical))
    });
    assert!(observations["2000"].outputs["relay"].available);
    assert_eq!(
        site.output_status("2000", "relay").unwrap().submitted,
        Some((1.0, 2020))
    );
    site.output("2000", "relay", 0.0).unwrap();
    commands.clear();
    site.poll(2030, |_, _, op| {
        if matches!(op, Operation::Snapshot) {
            return Ok(Some(physical));
        }
        commands.push(op);
        Ok(None)
    });
    let [Operation::Publish(request)] = &commands[..] else {
        panic!("one steady request");
    };
    assert_eq!(
        (request.generation, request.output_mask, request.high_mask),
        (19, 0x40, 0x40)
    );
    assert_eq!(
        site.output_status("2000", "relay").unwrap().submitted,
        Some((1.0, 2020))
    );
    physical.requested_high_mask = 0x40;
    physical.submitted_high_mask = 0x40;
    physical.serviced_high_mask = 0x40;
    physical.last_command_error = 5; // Sticky history is not current failure.
    site.poll(2040, |_, _, op| {
        assert!(matches!(op, Operation::Snapshot));
        Ok(Some(physical))
    });
    assert_eq!(
        site.output_status("2000", "relay").unwrap().submitted,
        Some((0.0, 2040))
    );
    assert!(site.output("2000", "relay", 0.5).is_err());
    assert!(site.output("2000", "missing", 0.0).is_err());
    assert!(site.output("missing", "relay", 0.0).is_err());
    assert!(site.output_status("missing", "relay").is_none());
}

#[test]
fn site_radio_bank_rejects_alias_owners_and_reserved_bits_without_writes() {
    let mut settings = settings();
    let mut duplicate = settings["2000"].outputs[0].clone();
    duplicate.name = "alias".into();
    duplicate.endpoint.as_mut().unwrap().channel = "07".into();
    settings.get_mut("2000").unwrap().outputs.push(duplicate);
    assert!(RadioSite::prepare(&settings).is_err());
    settings.get_mut("2000").unwrap().outputs.pop();
    let mut site = RadioSite::prepare(&settings).unwrap();
    let mut physical = snapshot();
    physical.reserved_mask = 0x40;
    let observations = site.poll(2000, |_, _, op| {
        assert!(matches!(op, Operation::Snapshot));
        Ok(Some(physical))
    });
    assert!(!observations["2000"].outputs["relay"].available);
    assert_ne!(
        site.output_status("2000", "relay").unwrap().quality,
        ReadingQuality::Valid
    );
}

#[test]
fn site_radio_bank_ignores_external_bindings_and_reports_rejected_writes() {
    let mut definitions = settings();
    let node = definitions.get_mut("2000").unwrap();
    let mut input = node.inputs[0].clone();
    input.name = "external-input".into();
    input.endpoint.as_mut().unwrap().backend = rpt_advanced_core::config::SiteBackend::Gpiod;
    node.inputs.push(input);
    let mut output = node.outputs[0].clone();
    output.name = "external-output".into();
    output.endpoint.as_mut().unwrap().backend = rpt_advanced_core::config::SiteBackend::Gpiod;
    node.outputs.push(output);
    node.sensors.push(sensor(
        "external-voltage",
        endpoint(SiteBackend::Hwmon, "/sys/class/hwmon/hwmon0", "in1_input"),
    ));
    let mut site = RadioSite::prepare(&definitions).unwrap();
    let observations = site.poll(0, |owner, _, operation| {
        assert_eq!(owner, "1000");
        match operation {
            Operation::Snapshot => Ok(Some(snapshot())),
            Operation::Bind(_) => Err(-1),
            Operation::Publish(_) => panic!("no claimed binding"),
        }
    });
    assert!(!observations["2000"].inputs.contains_key("external-input"));
    assert!(!observations["2000"].outputs.contains_key("external-output"));
    assert!(
        !observations["2000"]
            .sensors
            .contains_key("external-voltage")
    );
    assert!(!observations["2000"].outputs["relay"].available);
    let output = site.output_status("2000", "relay").unwrap();
    assert_eq!(output.quality, ReadingQuality::Fault);
    assert_eq!(output.submitted, None);
}

#[test]
fn site_radio_bank_cached_submission_does_not_keep_stopped_service_available() {
    for (observed_at_valid, observed_at_ms, snapshot_at_ms, quality) in [
        (1, 950, 5950, ReadingQuality::Stale),
        (0, 950, 1000, ReadingQuality::Unavailable),
        (1, 1001, 1000, ReadingQuality::Unavailable),
    ] {
        let mut site = RadioSite::prepare(&settings()).unwrap();
        let mut physical = snapshot();
        site.poll(2000, |_, _, operation| {
            Ok(matches!(operation, Operation::Snapshot).then_some(physical))
        });
        physical.generation = 19;
        physical.claimed_mask = 0x40;
        physical.submitted_generation = 19;
        physical.serviced_generation = 19;
        site.poll(2020, |_, _, operation| {
            assert!(matches!(operation, Operation::Snapshot));
            Ok(Some(physical))
        });
        let submitted = site.output_status("2000", "relay").unwrap().submitted;
        assert_eq!(submitted, Some((1.0, 2020)));
        physical.observed_at_valid = observed_at_valid;
        physical.observed_at_ms = observed_at_ms;
        physical.snapshot_at_ms = snapshot_at_ms;
        let observations = site.poll(7000, |_, _, operation| {
            Ok(matches!(operation, Operation::Snapshot).then_some(physical))
        });
        assert!(!observations["2000"].outputs["relay"].available);
        let state = site.output_status("2000", "relay").unwrap();
        assert_eq!(state.quality, quality);
        assert_eq!(state.submitted, submitted);
        physical.observed_at_valid = 1;
        physical.observed_at_ms = 8000;
        physical.snapshot_at_ms = 8000;
        let recovered = site.poll(8000, |_, _, operation| {
            Ok(matches!(operation, Operation::Snapshot).then_some(physical))
        });
        assert!(recovered["2000"].outputs["relay"].available);
    }
}

#[test]
fn disabled_radio_sensor_does_not_borrow_its_declared_bank() {
    use crate::fixture::station::LOCAL;
    use rpt_advanced_core::config::resources::{PortKey, profiles::equipment::BoundInterface};

    let mut contact = sensor("contact", endpoint(SiteBackend::Cm119, "1000", "8"));
    contact.endpoint = None;
    contact.interface = Some(BoundInterface {
        port: LOCAL.parse().unwrap(),
        key: PortKey::new("1000"),
        property: "/gpio/pins/8".into(),
    });
    for enabled in [false, true] {
        contact.enabled = enabled;
        let settings = BTreeMap::from([(
            "site".to_owned(),
            ResolvedSiteSettings {
                sensors: vec![contact.clone()],
                ..Default::default()
            },
        )]);
        let mut site = RadioSite::prepare_modular(&settings).unwrap();
        let mut physical = snapshot();
        physical.input_mask = 0x80;
        physical.input_high_mask = 0x80;
        let readings = site.poll(1000, |owner, bank, operation| {
            assert!(enabled, "a disabled sensor must not borrow a radio");
            assert_eq!((owner, bank), (LOCAL, 0));
            assert!(matches!(operation, Operation::Snapshot));
            Ok(Some(physical))
        });
        if enabled {
            let reading = &readings["site"].sensors["contact"];
            assert_eq!(reading.value, Some(1.0));
            assert_eq!(reading.quality, ReadingQuality::Valid);
        } else {
            assert!(readings.is_empty());
        }
    }
}

#[test]
fn station_device_name_is_not_interpreted_as_a_radio_lease() {
    use rpt_advanced_core::config::{ResolvedSiteSettings, SiteBackend};
    use std::collections::BTreeMap;

    let direct = endpoint(SiteBackend::Parallel, "/dev/parport0", "2");
    let settings = BTreeMap::from([(
        "site".to_owned(),
        ResolvedSiteSettings {
            outputs: vec![output("relay", direct)],
            ..Default::default()
        },
    )]);
    let mut station = RadioSite::prepare_modular(&settings).unwrap();
    let mut borrowed = false;
    station.poll(0, |_, _, _| {
        borrowed = true;
        Ok(None)
    });
    assert!(
        !borrowed,
        "a direct device is acquired only by its device worker"
    );
}

#[test]
fn parallel_status_pin_stays_readable_when_a_relay_candidate_selects_it() {
    use crate::fixture::station::LOCAL;
    use rpt_advanced_core::config::resources::{PortKey, profiles::equipment::BoundInterface};

    let binding = BoundInterface {
        port: LOCAL.parse().unwrap(),
        key: PortKey::new("1000"),
        property: "/parallel/pins/10".into(),
    };
    let mut definitions = settings();
    let node = definitions.get_mut("2000").unwrap();
    let mut relay = node.outputs.pop().unwrap();
    let door = &mut node.inputs[0];
    door.endpoint = None;
    door.interface = Some(binding.clone());
    let mut incumbent = RadioSite::prepare_modular(&definitions).unwrap();

    relay.endpoint = None;
    relay.interface = Some(binding);
    definitions.get_mut("2000").unwrap().outputs.push(relay);
    assert!(matches!(
        RadioSite::prepare_modular(&definitions),
        Err(ReadingQuality::Unavailable)
    ));

    for (now, high) in [(1000, true), (1010, false)] {
        let mut physical = snapshot();
        physical.input_mask = 0x4000;
        physical.input_high_mask = if high { 0x4000 } else { 0 };
        physical.snapshot_at_ms = now;
        physical.observed_at_ms = now;
        let observed = incumbent.poll(now, |owner, bank, operation| {
            assert_eq!((owner, bank), (LOCAL, 1));
            assert!(matches!(operation, Operation::Snapshot));
            Ok(Some(physical))
        });
        let reading = &observed["2000"].inputs["door"];
        assert_eq!(reading.value, Some(!high));
        assert_eq!(reading.quality, ReadingQuality::Valid);
        assert_eq!(reading.observed_at_ms, Some(now));
    }
}

#[test]
fn radio_owned_gpio_and_parallel_contacts_do_not_start_device_workers() {
    use crate::site::{acquisition::Acquisition, backends::SiteBackends};
    use std::{sync::Arc, time::Instant};

    let definitions = BTreeMap::from([(
        "1000".to_owned(),
        ResolvedSiteSettings {
            inputs: vec![
                input("door", endpoint(SiteBackend::Cm119, "1000", "2")),
                input("ready", endpoint(SiteBackend::Parallel, "1000", "10")),
            ],
            ..Default::default()
        },
    )]);
    let providers = SiteBackends::load_scopes(definitions.values()).unwrap();
    let acquisition =
        Acquisition::prepare(&definitions, Arc::new(providers), Instant::now()).unwrap();
    assert!(acquisition.keys().is_empty());

    let mut station = RadioSite::prepare(&definitions).unwrap();
    let observed = station.poll(1000, |owner, bank, operation| {
        assert_eq!(owner, "1000");
        assert!(matches!(operation, Operation::Snapshot));
        let mut physical = snapshot();
        if bank == 1 {
            physical.input_mask = 0x4000;
            physical.input_high_mask = 0;
        } else {
            assert_eq!(bank, 0);
        }
        Ok(Some(physical))
    });
    let inputs = &observed["1000"].inputs;
    assert_eq!(inputs.len(), 2);
    for (name, active) in [("door", true), ("ready", false)] {
        assert_eq!(inputs[name].value, Some(active));
        assert_eq!(inputs[name].quality, ReadingQuality::Valid);
        assert_eq!(inputs[name].observed_at_ms, Some(950));
    }
}
