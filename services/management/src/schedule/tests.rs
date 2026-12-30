use super::*;

#[test]
fn uses_native_occurrences_and_does_not_catch_up_missed_minutes() {
    let schedule = evaluate("every day at 0:00 in UTC", Some("America/Chicago"), 43).unwrap();
    assert_eq!(schedule.zone, "UTC");
    assert_eq!(schedule.due, Some(0));
    assert_eq!(schedule.next, Some(86400));
    assert_eq!(
        evaluate("every day at 0:00", Some("UTC"), 60).unwrap().due,
        None
    );
    assert_eq!(
        evaluate("every day at 0:00", None, 0).unwrap_err(),
        "invalid_schedule"
    );
    assert_eq!(
        evaluate("invalid", Some("UTC"), 0).unwrap_err(),
        "invalid_schedule"
    );
    assert!(evaluate("every day at 0:00 in UTC", None, -62_135_510_401).is_err());
}

#[test]
fn spring_gap_and_autumn_repeat_follow_the_appliance_zone() {
    let at = |hour: &str, t| {
        evaluate(&format!("every day at {hour}"), Some("America/Chicago"), t).unwrap()
    };
    // America/Chicago, 2026-03-08 02:30 skipped, 2026-11-01 01:30 only once.
    assert_eq!(at("02:30", 1772956800).next, Some(1773041400));
    assert_eq!(at("01:30", 1793514600).due, Some(1793514600));
    assert_eq!(at("01:30", 1793518200).due, None);
}
#[test]
fn rejects_incompatible_recurrence_prefix_identity_range_and_operations() {
    let production = unsafe { validate(rptadv_recurrence_descriptor()).unwrap() };
    assert!(unsafe { validate(ptr::null()) }.is_err());
    let short = 0_u32;
    assert!(unsafe { validate(ptr::from_ref(&short).cast()) }.is_err());
    let broken = [
        Descriptor {
            version: 2,
            ..*production
        },
        Descriptor {
            name: ptr::null(),
            ..*production
        },
        Descriptor {
            name: c"rptadv.schedule".as_ptr(),
            ..*production
        },
        Descriptor {
            min_second: 0,
            ..*production
        },
        Descriptor {
            end_second: 0,
            ..*production
        },
        Descriptor {
            create: None,
            ..*production
        },
        Descriptor {
            clone_handle: None,
            ..*production
        },
        Descriptor {
            destroy: None,
            ..*production
        },
        Descriptor {
            equal: None,
            ..*production
        },
        Descriptor {
            zone: None,
            ..*production
        },
        Descriptor {
            match_minute: None,
            ..*production
        },
        Descriptor {
            next_after: None,
            ..*production
        },
        Descriptor {
            previous_before: None,
            ..*production
        },
    ];
    for table in &broken {
        assert!(unsafe { validate(table) }.is_err());
    }
}
