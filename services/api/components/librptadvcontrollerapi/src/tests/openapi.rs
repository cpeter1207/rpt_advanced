//! Route descriptions transferred from Product. Live profile reads stay in the host fixture.
use super::*;
use crate::routes::{inventory_with_access, inventory_with_voice, inventory_with_webrtc};

#[test]
fn openapi_lists_every_registered_route_method() {
    use std::collections::BTreeSet;

    let api = inventory_with_voice(true, true, true, true);
    let document = document("/api/v1", &api, Value::Null);
    // Crate metadata must not change the public document or its strong ETag.
    assert_eq!(document["info"]["description"], "");
    assert!(
        document["components"]["schemas"]["ManagementError"]
            .get("description")
            .is_none()
    );
    for route in api.values() {
        let methods = document["paths"][&route.path]
            .as_object()
            .unwrap()
            .keys()
            .filter(|key| key.as_str() != "parameters")
            .cloned()
            .collect::<BTreeSet<_>>();
        let registered = route
            .methods
            .iter()
            .map(|method| method.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        assert_eq!(methods, registered, "{}", route.path);
    }
}

#[test]
fn openapi_creation_describes_the_registered_member_resource() {
    let api = inventory_with_access(false, false, true);
    let document = document("/api/v1", &api, Value::Null);
    for (collection, member) in [
        ("/access/users/", "/access/users/{username}/"),
        ("/access/roles/", "/access/roles/{request}/"),
        ("/access/role-groups/", "/access/role-groups/{request}/"),
    ] {
        let created = &document["paths"][collection]["post"]["responses"]["201"];
        let read = &document["paths"][member]["get"]["responses"]["200"];
        let reference = &created["content"]["application/hal+json"]["schema"]["$ref"];
        assert!(reference.is_string(), "{collection}");
        assert_eq!(
            reference, &read["content"]["application/hal+json"]["schema"]["$ref"],
            "{collection}"
        );
        assert!(created["headers"]["ETag"].is_object(), "{collection}");
        assert!(created["headers"]["Location"].is_object(), "{collection}");
    }
}

#[test]
fn voice_inventory_requires_its_owner_and_describes_private_writes() {
    let disabled = inventory_with_access(false, false, true);
    assert!(!disabled.values().any(|route| route.target.is_voice()));
    let enabled = inventory_with_voice(false, false, true, true);
    let doc = document("/api/v1", &enabled, Value::Null);
    let paths = &doc["paths"];
    let count = &paths["/voice-messaging/sessions/"]["get"]["responses"]["200"]["content"]["application/hal+json"]
        ["schema"];
    assert_eq!(count["properties"]["unread_count"]["type"], "integer");
    assert_eq!(count["properties"]["unread_count"]["minimum"], 0);
    let start = &paths["/voice-messaging/sessions/"]["post"]["requestBody"]["content"]["application/hal+json"]
        ["schema"];
    assert_eq!(start["type"], "object");
    assert_eq!(start["additionalProperties"], false);
    assert!(start.get("properties").is_none() && start.get("required").is_none());
    let announcement = &paths["/voice-messaging/announcements/"]["post"]["requestBody"]["content"]
        ["application/hal+json"]["schema"];
    assert_eq!(
        announcement["properties"]["pcm_s16le_48000"]["maxLength"],
        5_760_000
    );
    assert_eq!(announcement["oneOf"][0]["required"][0], "pcm_s16le_48000");
    assert_eq!(announcement["oneOf"][1]["required"][0], "pcm_s16le_8000");
    for (path, method) in [
        ("/voice-messaging/sessions/", "post"),
        ("/voice-messaging/sessions/{session}/", "delete"),
        ("/voice-messaging/sessions/{session}/deposits/", "post"),
        ("/voice-messaging/announcements/", "post"),
    ] {
        let operation = &paths[path][method];
        assert!(operation.is_object(), "missing {method} {path}");
        assert!(
            operation["parameters"].as_array().is_none_or(|parameters| {
                parameters
                    .iter()
                    .all(|parameter| parameter["name"] != "If-Match")
            }),
            "{method} {path} advertises a validator the handler does not require"
        );
    }
    let item = &paths["/voice-messaging/sessions/{session}/messages/{member}/"];
    assert_eq!(item["patch"]["parameters"][0]["name"], "If-Match");
    assert_eq!(item["patch"]["parameters"][0]["required"], true);
    assert!(item["get"]["responses"]["200"]["headers"]["ETag"].is_object());
    let audio = &paths["/voice-messaging/sessions/{session}/messages/{member}/audio/"];
    assert_eq!(
        audio["get"]["responses"]["200"]["content"]["audio/ogg"]["schema"]["format"],
        "binary"
    );
}

#[test]
fn webrtc_openapi_uses_browser_runtime_schemas_and_generation_preconditions() {
    let api = inventory_with_webrtc(true);
    let description = document("/api/v1", &api, Value::Null);
    let paths = &description["paths"];
    let collection = &paths["/webrtc/ports/{port}/sessions/"];
    let member = &paths["/webrtc/ports/{port}/sessions/{boot}/{session}/"];
    let candidates = &paths["/webrtc/ports/{port}/sessions/{boot}/{session}/candidates/"];

    assert_eq!(
        collection["post"]["responses"]["201"]["content"]["application/hal+json"]["schema"]["$ref"],
        "/api/v1/schemas/webrtc-session-response/"
    );
    assert_eq!(
        candidates["post"]["requestBody"]["content"]["application/hal+json"]["schema"]["$ref"],
        "/api/v1/schemas/webrtc-candidates-create/"
    );
    assert!(
        collection["post"]["description"]
            .as_str()
            .unwrap()
            .contains("OIDC browser principal")
    );
    assert!(member.get("patch").is_none());
    assert!(member["put"].get("parameters").is_none());
    assert_eq!(member["delete"]["parameters"][0]["name"], "ice_generation");
    assert_eq!(member["delete"]["parameters"][0]["required"], true);
    assert!(candidates["post"]["responses"]["200"].is_object());
}

#[test]
fn commissioning_uses_session_validators_and_the_provided_stream_profile() {
    let routes = crate::routes::commissioning_routes()
        .into_iter()
        .map(|route| (route.path.clone(), route))
        .collect();
    let stream = serde_json::json!({"revision":"one"});
    let doc = document("/api/v1", &routes, stream.clone());
    assert_eq!(doc["x-rptadv-status-stream"], stream);
    let paths = &doc["paths"];
    assert!(
        paths["/commissioning/"]["post"]["description"]
            .as_str()
            .unwrap()
            .contains("authorized browser operator")
    );
    let session = &paths["/commissioning/{session}/"];
    assert!(session["get"]["responses"]["410"].is_object());
    assert!(session["post"]["responses"]["201"]["headers"]["ETag"].is_object());
    assert!(session["delete"]["responses"]["204"].is_object());
}

#[test]
fn authentication_account_and_storage_errors_remain_distinct_on_the_wire() {
    for (fault, status, code) in [
        (Fault::Unauthorized, 401, "unauthorized"),
        (Fault::AccountExists, 409, "account_exists"),
        (Fault::LastAccount, 409, "last_account"),
        (Fault::Storage, 503, "storage_fault"),
        (Fault::DurabilityUnknown, 503, "durability_unknown"),
    ] {
        let (actual, name) = fault.wire();
        assert_eq!((actual.as_u16(), name), (status, code));
    }
}
