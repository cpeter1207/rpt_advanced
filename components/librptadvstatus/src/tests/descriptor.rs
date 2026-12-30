//! Check the consumer-visible descriptor, result lifetime and profile agreement.
use super::*;
use std::ptr::null;

fn call(kind: u32, bytes: &[u8]) -> Option<Value> {
    let api = unsafe { &*rptadv_status_descriptor_v1() };
    assert_eq!(api.abi_version, 1);
    assert_eq!(api.struct_size as usize, size_of::<Descriptor>());
    let mut doc = Document::default();
    let status = unsafe { (api.render)(kind, bytes.as_ptr(), bytes.len(), &mut doc) };
    if status != 0 {
        assert!(doc.owner.is_null() && doc.data.is_null() && doc.len == 0);
        return None;
    }
    let result = unsafe { std::slice::from_raw_parts(doc.data, doc.len) };
    let view = serde_json::from_slice(result).unwrap();
    unsafe { (api.release)(doc.owner) };
    Some(view)
}

#[test]
fn pinned_descriptor_rejects_invalid_input_without_lending_output() {
    let mut out = Document::default();
    let api = unsafe { &*rptadv_status_descriptor_v1() };
    unsafe {
        assert_ne!((api.render)(0, null(), 0, std::ptr::null_mut()), 0);
        assert_ne!(
            (api.render)(0, null(), 0, std::ptr::dangling_mut::<u8>().cast()),
            0
        );
        assert_ne!((api.render)(0, null(), 1, &mut out), 0);
        assert_eq!((api.render)(0, null(), 0, &mut out), 0);
        (api.release)(out.owner);
        (api.release)(std::ptr::null_mut());
    }
    for (op, bytes) in [
        (0, &[0xff][..]),
        (2, b"x"),
        (3, b"x"),
        (4, b""),
        (0, b"oops"),
    ] {
        assert!(call(op, bytes).is_none());
    }
    assert!(call(0, &vec![b'&'; 16 * 1024 + 1]).is_none());
    assert!(call(0, &vec![b'&'; 16 * 1024]).is_some());
}

#[test]
fn snapshot_stream_and_page_preserve_the_same_selection() {
    let id = "361c602c-7664-4600-990d-6bd6cae4b32c";
    for (scope, site) in [
        (format!("port={id}"), false),
        (format!("site=true&port={id}&port={id}"), true),
    ] {
        let raw = format!("{scope}&topics=meters%2Cphone_patch%2Cradio");
        let snapshot = call(0, raw.as_bytes()).unwrap();
        let prefix = if site { "site=true&" } else { "" };
        assert_eq!(
            snapshot["query"],
            format!("{prefix}port={id}&topics=radio%2Cphone_patch%2Cmeters")
        );
        assert_eq!(
            snapshot["selection"],
            json!({"site":site,"ports":[id],"topics":["radio","phone_patch","meters"]})
        );
        assert_eq!(snapshot["page"], Value::Null);
        assert_eq!(snapshot["meter_hz"], Value::Null);
        let page = call(0, format!("{raw}&cursor={id}&page=2").as_bytes()).unwrap();
        assert_eq!(page["page"], json!([id, 2]));
        assert_eq!(page["selection"], snapshot["selection"]);
        let stream = call(1, format!("{raw}&meter_hz=10").as_bytes()).unwrap();
        assert_eq!(stream["selection"], snapshot["selection"]);
        assert_eq!(stream["meter_hz"], 10);
    }
    let all = call(0, b"all_ports=true").unwrap();
    assert_eq!(all["query"], "site=true&all_ports=true");
    assert_eq!(all["selection"]["all_ports"], true);
}

#[test]
fn advertised_meter_rates_are_the_only_rates_accepted() {
    let snap = call(2, b"").unwrap();
    let live = call(3, b"").unwrap();
    assert_eq!(snap["topics"], live["topics"]);
    assert_eq!(
        snap["default_topics"],
        call(0, b"").unwrap()["selection"]["topics"]
    );
    assert_eq!(live["subprotocol"], "rptadv.status.v1");
    assert_eq!(live["meter_hz"], json!([1, 2, 5, 10, 15]));
    assert_eq!(live["default_meter_hz"], 15);
    assert!(snap.get("meter_hz").is_none());
    for rate in 0u8..=255 {
        let parsed = call(1, format!("topics=meters&meter_hz={rate}").as_bytes());
        if live["meter_hz"].as_array().unwrap().contains(&json!(rate)) {
            assert_eq!(parsed.unwrap()["meter_hz"], rate);
        } else {
            assert!(parsed.is_none());
        }
    }
}
