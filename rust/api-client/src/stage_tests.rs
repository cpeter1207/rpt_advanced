//! Binding, ownership and HTTP error contracts for the released authoring provider.
use super::*;
use serde_json::json;

const POLICY: PatchPolicy<'_> = PatchPolicy {
    writable: &["/configuration"],
    server_owned: &["/meta"],
    secret_slots: &["/configuration/first", "/configuration/second"],
};

#[test]
fn staged_edits_outlive_the_provider_without_exposing_values() {
    let prior = json!({"configuration":{"public":7}});
    let body = br#"[
        {"op":"remove","path":"/configuration/second"},
        {"op":"replace","path":"/configuration/first","value":"synthetic\u0020input"}
    ]"#;
    let result = Mode::Patch(&prior)
        .stage(&POLICY, body, Fault::TooLarge)
        .unwrap();
    assert_eq!(result.authoring, prior);
    assert_eq!(result.private_edits.len(), 2);
    let first = &result.private_edits[0];
    assert_eq!(first.slot, 0);
    let PrivateChange::Set(value) = &first.change else {
        panic!("expected an explicit value");
    };
    assert!(value.as_json() == br#""synthetic\u0020input""#);
    assert_eq!(result.private_edits[1].slot, 1);
    assert!(matches!(
        result.private_edits[1].change,
        PrivateChange::Remove
    ));
    assert!(!format!("{value:?}{result:?}").contains("synthetic"));
    let public = br#"{"configuration":{"public":8}}"#;
    let replacement = Mode::Replace
        .stage(&POLICY, public, Fault::TooLarge)
        .unwrap();
    assert!(replacement.private_edits.is_empty());
    assert_eq!(replacement.authoring["configuration"]["public"], 8);
}

#[test]
fn draft_and_admin_modes_preserve_the_public_and_private_split() {
    let prior = json!({"configuration":{}});
    let patch = br#"[
        {"op":"add","path":"/configuration/count","value":1},
        {"op":"add","path":"/configuration/first","value":"synthetic"}
    ]"#;
    let replacement = br#"{"configuration":{"count":1,"first":"synthetic"}}"#;
    for (mode, body) in [
        (Mode::Draft(&prior), patch.as_slice()),
        (Mode::AdminPatch(&prior), patch.as_slice()),
        (Mode::AdminReplace, replacement.as_slice()),
    ] {
        let result = mode.stage(&POLICY, body, Fault::TooLarge).unwrap();
        assert_eq!(result.authoring, json!({"configuration":{"count":1}}));
        assert_eq!(result.private_edits.len(), 1);
        assert_eq!(result.private_edits[0].slot, 0);
        assert!(!format!("{result:?}").contains("synthetic"));
    }
}

#[test]
fn trusted_context_and_request_are_distinct_and_bounded() {
    let prior = json!({"configuration":{"public":7}});
    for (body, expected) in [
        (r#"{"mode":"replace","secret_slots":[]}"#, Fault::Malformed),
        (
            r#"[{"op":"test","path":"/configuration/public","value":8}]"#,
            Fault::Conflict,
        ),
        (
            r#"[{"op":"copy","from":"/configuration/first","path":"/configuration/public"}]"#,
            Fault::Invalid,
        ),
        (
            r#"[{"op":"remove","path":"/configuration/missing"}]"#,
            Fault::Invalid,
        ),
    ] {
        assert_eq!(
            Mode::Patch(&prior)
                .stage(&POLICY, body.as_bytes(), Fault::TooLarge)
                .unwrap_err(),
            expected
        );
    }
    let too_many = serde_json::to_vec(&vec![
        json!({"op":"test","path":"/configuration/public","value":7});
        513
    ])
    .unwrap();
    for limit in [Fault::Invalid, Fault::TooLarge] {
        for input in [&too_many, &vec![b' '; 1024 * 1024 + 1]] {
            assert_eq!(
                Mode::Patch(&prior)
                    .stage(&POLICY, input, limit)
                    .unwrap_err(),
                limit
            );
        }
    }
    let oversized = json!({"configuration":{"public":"x".repeat(2 * 1024 * 1024)}});
    assert_eq!(
        Mode::Patch(&oversized)
            .stage(&POLICY, b"[]", Fault::TooLarge)
            .unwrap_err(),
        Fault::TooLarge
    );
}

#[test]
fn oversized_status_metadata_cannot_supply_a_partial_document() {
    let input = rptadv_controller_routes::schema::Description {
        mount: "/api/v1".into(),
        webrtc: false,
        preview: false,
        access: false,
        voice: false,
        commissioning: false,
        stream_profile: json!({"padding":"x".repeat(BODY_LIMIT)}),
    };
    assert_eq!(describe(&input), Err(Fault::Unavailable));
}

#[test]
fn provider_requires_a_complete_v1_descriptor() {
    // SAFETY: the linked getter promises the installed immutable v1 table.
    let table = unsafe { *abi::rptadv_controller_api_descriptor_v1() };
    let bad = [
        Descriptor {
            struct_size: 0,
            ..table
        },
        Descriptor {
            abi_version: 2,
            ..table
        },
        Descriptor {
            stage: None,
            ..table
        },
        Descriptor {
            describe: None,
            ..table
        },
        Descriptor {
            release: None,
            ..table
        },
    ];
    for ptr in std::iter::once(ptr::null()).chain(bad.iter().map(ptr::from_ref)) {
        // SAFETY: either null or a live table for the duration of validation.
        assert!(matches!(
            unsafe { Provider::checked(ptr) },
            Err(Fault::Unavailable)
        ));
    }
    assert_eq!(fault(-1, Fault::Invalid), Fault::Unavailable);
}

#[test]
fn malformed_outputs_release_the_owner_once_without_applying_partial_edits() {
    unsafe extern "C" fn release(owner: *mut c_void) {
        // SAFETY: every fixture below lends a live counter for this call.
        unsafe { *owner.cast::<usize>() += 1 };
    }
    let removal = Edit {
        slot: 0,
        data: ptr::null(),
        len: 0,
    };
    let duplicate = [removal, removal];
    let out_of_bounds = Edit { slot: 2, ..removal };
    let bad_token = Edit {
        data: b"!".as_ptr(),
        len: 1,
        ..removal
    };
    let bad_length = Edit { len: 1, ..removal };
    let sample = Output {
        owner: ptr::null_mut(),
        data: b"{}".as_ptr(),
        len: 2,
        edits: duplicate.as_ptr(),
        edit_count: duplicate.len(),
        operation: usize::MAX,
    };
    for mut output in [
        sample,
        Output { len: 0, ..sample },
        Output {
            data: ptr::null(),
            ..sample
        },
        Output {
            data: b"!".as_ptr(),
            len: 1,
            ..sample
        },
        Output {
            data: b"[]".as_ptr(),
            ..sample
        },
        Output {
            edits: ptr::null(),
            ..sample
        },
        Output {
            edits: duplicate.as_ptr().wrapping_byte_add(1),
            ..sample
        },
        Output {
            edit_count: 3,
            ..sample
        },
        Output {
            edits: &out_of_bounds,
            edit_count: 1,
            ..sample
        },
        Output {
            edits: &bad_token,
            edit_count: 1,
            ..sample
        },
        Output {
            edits: &bad_length,
            edit_count: 1,
            ..sample
        },
    ] {
        let mut releases = 0usize;
        output.owner = ptr::from_mut(&mut releases).cast();
        // SAFETY: all readable, aligned spans within the supplied limits have live storage.
        let result = unsafe { adopt(output, 2, release) };
        assert_eq!(result.unwrap_err(), Fault::Unavailable);
        assert_eq!(releases, 1);
    }
}
