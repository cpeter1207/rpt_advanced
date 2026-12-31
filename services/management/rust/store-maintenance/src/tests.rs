use super::*;
unsafe extern "C" fn run(
    _: u32,
    _: *const c_char,
    _: usize,
    _: Option<Sink>,
    _: *mut c_void,
) -> i32 {
    0
}
#[test]
fn optional_boundary_requires_complete_exact_versioned_table() {
    let mut api = Descriptor {
        header: Header {
            size: 32,
            abi: 1,
            capability: *b"rptadv.store1\0\0\0",
        },
        run: Some(run),
    };
    assert!(unsafe { maintenance_run(&api) }.is_ok());
    api.header.size = 24;
    assert!(unsafe { maintenance_run(&api) }.is_err());
    api.header.size = 32;
    api.header.abi = 2;
    assert!(unsafe { maintenance_run(&api) }.is_err());
    api.header.abi = 1;
    api.header.capability[0] = 0;
    assert!(unsafe { maintenance_run(&api) }.is_err());
    api.header.capability = *b"rptadv.store1\0\0\0";
    api.run = None;
    assert!(unsafe { maintenance_run(&api) }.is_err());
}
#[test]
fn validates_current_product_and_rejects_previous_or_malformed_headers() {
    let current = Header {
        size: 96,
        abi: 8,
        capability: *b"rptadv.prod8\0\0\0\0",
    };
    assert!(product_valid(&current));
    for previous_or_malformed in [
        Header {
            size: 128,
            abi: 7,
            capability: *b"rptadv.prod7\0\0\0\0",
        },
        Header {
            size: 88,
            ..current
        },
        Header {
            size: 104,
            ..current
        },
        Header { abi: 7, ..current },
        Header {
            capability: [0; 16],
            ..current
        },
    ] {
        assert!(!product_valid(&previous_or_malformed));
    }
}

#[test]
fn maintenance_commands_encode_their_distinct_preconditions() {
    for (words, expected_operation, fields) in [
        (
            &["init", "store", "id", "key"][..],
            7,
            json!({"write_key_id":"key"}),
        ),
        (&["inspect", "store", "id"], 1, json!({})),
        (
            &["gc", "store", "id", "none"],
            2,
            json!({"expected_state_sha256":null}),
        ),
        (
            &["backup", "store", "id", "backup"],
            3,
            json!({"other_root":"backup"}),
        ),
        (
            &[
                "restore", "store", "id", "backup", "key", "state", "working",
            ],
            4,
            json!({"other_root":"backup","write_key_id":"key","expected_state_sha256":"state","working_sha256":"working"}),
        ),
        (
            &["verify-restore", "store", "id", "key"],
            8,
            json!({"write_key_id":"key"}),
        ),
        (
            &["rotate", "store", "id", "current", "next", "state"],
            5,
            json!({"write_key_id":"current","new_key_id":"next","expected_state_sha256":"state"}),
        ),
        (
            &["retain", "store", "id", "state", "key", "[]"],
            6,
            json!({"write_key_id":"key","expected_state_sha256":"state","retained_recovery":[]}),
        ),
    ] {
        let (operation, bytes) =
            request(&words.iter().map(|word| (*word).into()).collect::<Vec<_>>()).unwrap();
        let mut expected = json!({"store_root":"store","store_uuid":"id"});
        expected
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        assert_eq!(operation, expected_operation, "{words:?}");
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    }
}

#[test]
fn malformed_and_oversized_requests_are_rejected_before_loading_the_provider() {
    for words in [
        &["inspect", "store"][..],
        &["unsupported", "store", "id"],
        &["inspect", "store", "id", "extra"],
        &["verify-restore", "store", "id"],
        &["verify-restore", "store", "id", "key", "extra"],
        &["retain", "store", "id", "state", "key", "["],
    ] {
        let args = words.iter().map(|word| (*word).into()).collect::<Vec<_>>();
        assert_eq!(request(&args), Err(()), "{words:?}");
    }
    assert_eq!(
        request(&["inspect".into(), "x".repeat(64 * 1024), "id".into()]),
        Err(())
    );
}

#[test]
fn provider_output_checks_the_entire_response_before_reading_a_chunk() {
    let mut result = Output {
        bytes: Vec::new(),
        invalid: false,
    };
    let context = (&mut result as *mut Output).cast::<c_void>();
    let chunk = vec![b'x'; 32 * 1024];
    // Both chunks fit exactly. Reusing that span for an extra byte must not advance the output.
    unsafe {
        output(context, chunk.as_ptr().cast(), chunk.len());
        output(context, chunk.as_ptr().cast(), chunk.len());
        output(context, chunk.as_ptr().cast(), 1);
    }
    assert_eq!(result.bytes.len(), 64 * 1024);
    assert!(result.bytes.iter().all(|&byte| byte == b'x'));
    assert!(result.invalid);

    let mut result = Output {
        bytes: Vec::new(),
        invalid: false,
    };
    let context = (&mut result as *mut Output).cast::<c_void>();
    // A null pointer must be rejected even for an empty chunk.
    unsafe { output(context, std::ptr::null(), 0) };
    assert!(result.bytes.is_empty());
    assert!(result.invalid);
}
