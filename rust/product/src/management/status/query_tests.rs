//! Product binding tests against the installed status descriptor.
use super::*;
use rptadv_peer_support::https::{STATUS_MAX_HZ, STATUS_METER_RATES};
use serde_json::json;

#[test]
fn released_status_contract_matches_station_resources_and_transport() {
    let id: Id = "361c602c-7664-4600-990d-6bd6cae4b32c".parse().unwrap();
    let query = format!("port={id}&topics=meters,phone_patch");
    let snapshot = Query::parse(Some(&format!("{query}&cursor={id}&page=2")), false).unwrap();
    assert_eq!(snapshot.page, Some((id, 2)));
    assert_eq!(snapshot.selection.ports, BTreeSet::from([id]));
    assert_eq!(
        snapshot.selection.selector,
        format!("port={id}&topics=phone_patch%2Cmeters")
    );
    let stream = Query::parse(Some(&query), true).unwrap();
    assert_eq!(stream.selection, snapshot.selection);
    assert_eq!(stream.meter_hz, Some(STATUS_MAX_HZ));
    let discovery = profile(true).unwrap();
    assert_eq!(discovery["meter_hz"], json!(STATUS_METER_RATES));
    assert_eq!(discovery["default_meter_hz"], STATUS_MAX_HZ);
    assert_eq!(discovery["topics"], profile(false).unwrap()["topics"]);
    assert!(matches!(
        Query::parse(Some("topics=x"), false),
        Err(Fault::Malformed)
    ));
}

#[test]
fn provider_requires_a_complete_v1_descriptor() {
    // SAFETY: the installed versioned getter returns a static table.
    let table = unsafe { *abi::rptadv_status_descriptor_v1() };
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
            render: None,
            ..table
        },
        Descriptor {
            release: None,
            ..table
        },
    ];
    for ptr in std::iter::once(std::ptr::null()).chain(bad.iter().map(std::ptr::from_ref)) {
        // SAFETY: either null or a live table for the duration of validation.
        assert!(matches!(
            unsafe { Provider::checked(ptr) },
            Err(Fault::Unavailable)
        ));
    }
}

#[test]
fn malformed_success_releases_its_handle_exactly_once() {
    unsafe extern "C" fn release(owner: *mut c_void) {
        // SAFETY: this test lends a live counter to each call.
        unsafe { *owner.cast::<usize>() += 1 };
    }
    let mut oversized = vec![b' '; 16 * 1024 + 1];
    oversized[0] = b'0'; // Valid JSON if the consumer ignores its output limit.
    for (data, len) in [
        (ptr::null(), 1),
        (oversized.as_ptr(), 0),
        (oversized.as_ptr(), oversized.len()),
        (b"!".as_ptr(), 1),
    ] {
        let mut releases = 0usize;
        let document = Document {
            owner: ptr::from_mut(&mut releases).cast(),
            data,
            len,
        };
        // SAFETY: valid owner, with readable bytes for every in-bounds non-null span.
        let result = unsafe { decode::<Value>(document, release) };
        assert_eq!(result, Err(Fault::Unavailable));
        assert_eq!(releases, 1);
    }
}
