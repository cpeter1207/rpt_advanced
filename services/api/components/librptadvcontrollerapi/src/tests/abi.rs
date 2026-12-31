use super::*;
use serde_json::json;

fn apply(context: &[u8], body: &[u8]) -> (i32, Output) {
    let mut out = Output::default();
    let api = rptadv_controller_api_descriptor_v1();
    let code = unsafe {
        ((*api).stage)(
            context.as_ptr(),
            context.len(),
            body.as_ptr(),
            body.len(),
            &mut out,
        )
    };
    (code, out)
}

#[test]
fn write_only_slots_and_public_bytes_have_one_lifetime() {
    let context = json!({
        "mode":"patch","prior":{"configuration":{}},"writable":["/configuration"],
        "server_owned":[],"secret_slots":["/configuration/password","/configuration/other"]
    });
    for mode in ["patch", "draft", "replace", "admin_patch", "admin_replace"] {
        let mut ctx = context.clone();
        ctx["mode"] = mode.into();
        let body = if mode.ends_with("replace") {
            json!({"configuration":{"password":"synthetic","count":1}})
        } else {
            json!([{"op":"add","path":"/configuration/count","value":1},
                {"op":"add","path":"/configuration/password","value":"synthetic"}])
        };
        let (code, out) = apply(ctx.to_string().as_bytes(), body.to_string().as_bytes());
        assert_eq!(code, 0, "{mode}");
        assert_eq!(out.operation, usize::MAX);
        assert_eq!(out.edit_count, 1);
        unsafe {
            let public = std::slice::from_raw_parts(out.data, out.len);
            assert_eq!(public, br#"{"configuration":{"count":1}}"#);
            let edit = &*out.edits;
            assert_eq!(edit.slot, 0);
            assert_eq!(
                std::slice::from_raw_parts(edit.data, edit.len),
                br#""synthetic""#
            );
            release(out.owner);
        }
    }
    let ctx = context.to_string();
    let (code, out) = apply(
        ctx.as_bytes(),
        br#"[{"op":"remove","path":"/configuration/password"}]"#,
    );
    assert_eq!(code, 0);
    unsafe {
        assert_eq!((*out.edits).len, 0);
        assert!((*out.edits).data.is_null());
        release(out.owner);
    }
    for (ctx, body, expected, index) in [
        (
            ctx.as_bytes(),
            br#"[{"op":"test","path":"/configuration/password","value":"synthetic"}]"#.as_slice(),
            4,
            0,
        ),
        (ctx.as_bytes(), b"bad", 1, usize::MAX),
        (b"{}", b"[]", -1, usize::MAX),
    ] {
        let (code, out) = apply(ctx, body);
        assert_eq!((code, out.operation), (expected, index));
        assert!(out.owner.is_null() && out.data.is_null() && out.edits.is_null());
    }
}

#[test]
fn reject_invalid_arguments_before_access_and_clear_the_output() {
    let mut out = Output::default();
    let data = b"[]".as_ptr();
    let nil = std::ptr::null();
    unsafe {
        assert_eq!(stage(data, 2, data, 2, std::ptr::null_mut()), -1);
        assert_eq!(
            stage(data, 2, data, 2, std::ptr::dangling_mut::<u8>().cast()),
            -1
        );
        for (a, n, b, m) in [
            (nil, 2, data, 2),
            (data, 2, nil, 2),
            (data, usize::MAX, data, 2),
            (data, 2, data, usize::MAX),
        ] {
            assert_eq!(stage(a, n, b, m, &mut out), -1);
            assert!(out.owner.is_null());
        }
        release(std::ptr::null_mut());
    }
}

#[test]
fn malformed_replacement_returns_no_partial_public_or_private_output() {
    let ctx =
        br#"{"mode":"replace","prior":{},"writable":[""],"server_owned":[],"secret_slots":[]}"#;
    let (code, out) = apply(ctx, br#"{"field":0,"field":1}"#);
    assert_eq!((code, out.operation), (1, usize::MAX));
    assert!(out.owner.is_null() && out.data.is_null() && out.edits.is_null());
}

#[test]
fn admin_array_policy_rejects_nested_hash_fields() {
    let path = jsonptr::Pointer::parse("/configuration/admin").unwrap();
    for (raw, allow) in [
        (r#"[{"other":[1]}]"#, true),
        (r#"[{"inner":{"lock_hash":"synthetic"}}]"#, false),
        (r#"[{"unlock_hash":null}]"#, false),
    ] {
        let value = rptadv_json::decode_borrowed(raw.as_bytes()).unwrap();
        assert_eq!(allow_admin_array(path, &value), allow);
        assert!(!allow_admin_array(jsonptr::Pointer::root(), &value));
    }
}

#[test]
fn describe_uses_the_selected_owners_and_releases_one_public_document() {
    let api = unsafe { &*rptadv_controller_api_descriptor_v1() };
    for commissioning in [false, true] {
        let input = json!({
          "mount":"/api/v1", "webrtc":true, "preview":false, "access":true,
          "voice":false, "commissioning":commissioning, "stream_profile":{"sample":2}
        })
        .to_string();
        let mut out = Output::default();
        unsafe {
            assert_eq!((api.describe)(input.as_ptr(), input.len(), &mut out), 0);
            assert!(!out.owner.is_null());
            assert_eq!((out.operation, out.edit_count), (usize::MAX, 0));
            let doc: Value =
                serde_json::from_slice(slice::from_raw_parts(out.data, out.len)).unwrap();
            (api.release)(out.owner);
            assert_eq!(doc["paths"]["/commissioning/"].is_object(), commissioning);
            assert!(doc["paths"]["/access/users/"].is_object());
            assert!(doc["paths"]["/webrtc/ports/{port}/sessions/"].is_object());
            assert!(doc["paths"]["/voice-messaging/"].is_null());
            assert_eq!(doc["x-rptadv-status-stream"]["sample"], 2);
        }
    }
}

#[test]
fn describe_rejects_missing_context_bad_output_and_unsupported_inventory() {
    let api = unsafe { &*rptadv_controller_api_descriptor_v1() };
    let mut out = Output::default();
    let data = b"{}".as_ptr();
    unsafe {
        assert_eq!((api.describe)(data, 2, ptr::null_mut()), -1);
        assert_eq!(
            (api.describe)(data, 2, ptr::dangling_mut::<u8>().cast()),
            -1
        );
        for (p, n) in [(ptr::null(), 2), (data, usize::MAX), (data, 2)] {
            assert_eq!((api.describe)(p, n, &mut out), -1);
            assert!(out.owner.is_null() && out.data.is_null());
        }
    }
}
