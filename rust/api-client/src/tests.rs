use super::*;
use rptadv_peer_support::https::{PublicRead, ReadBody};
use serde_json::json;

fn read(body: ReadBody) -> PublicRead {
    PublicRead {
        revision: "current".into(),
        inventory: json!({"mount":"/api/v1","webrtc":false,"preview":false,
            "voice":false,"access":false,"commissioning":false,"stream_profile":{"mode":"live"}}),
        body,
    }
}

#[test]
fn inventory_is_reused_only_while_the_full_station_selection_matches() {
    let cache = Mutex::new(None);
    let mut public = read(ReadBody::OpenApi).inventory;
    let current = Inventory::select(&cache, public.clone()).unwrap();
    let same = Inventory::select(&cache, public.clone()).unwrap();
    assert!(Arc::ptr_eq(&current, &same));
    assert!(current.document().unwrap()["paths"]["/commissioning/"].is_null());
    public["commissioning"] = json!(true);
    let setup = Inventory::select(&cache, public.clone()).unwrap();
    assert!(!Arc::ptr_eq(&current, &setup));
    assert!(setup.document().unwrap()["paths"]["/commissioning/"].is_object());
    public["stream_profile"]["mode"] = json!("updated");
    let changed = Inventory::select(&cache, public.clone()).unwrap();
    assert_eq!(
        changed.document().unwrap()["x-rptadv-status-stream"]["mode"],
        "updated"
    );
    assert_eq!(
        setup.document().unwrap()["x-rptadv-status-stream"]["mode"],
        "live"
    );
    public["mount"] = json!("/next");
    let moved = Inventory::select(&cache, public).unwrap();
    assert_eq!(moved.selection.mount, "/next");
    assert!(Inventory::select(&cache, Value::Null).is_err());
    assert!(Arc::ptr_eq(&cache.lock().unwrap().clone().unwrap(), &moved));
}

#[test]
fn only_editable_resources_advertise_patch_and_errors_omit_methods() {
    let edit = present(
        "/api/v1/configuration/site/radio/".parse().unwrap(),
        read(ReadBody::Resource(json!({}))),
    )
    .unwrap();
    assert_eq!(
        edit.headers()["accept-patch"],
        "application/json-patch+json"
    );
    let error = response(StatusCode::BAD_REQUEST, json!({}), None, "application/json");
    assert!(!error.headers().contains_key("allow"));
    assert!(!error.headers().contains_key("accept-patch"));
}

#[test]
fn oversized_profile_fails_closed_without_poisoning_the_next_selection() {
    let path: PathAndQuery = "/api/v1/openapi.json".parse().unwrap();
    let mut invalid = read(ReadBody::OpenApi);
    invalid.inventory["stream_profile"] = json!({"padding": "x".repeat(1024 * 1024)});
    assert_eq!(
        present(path.clone(), invalid).unwrap_err(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let current = present(path, read(ReadBody::OpenApi)).unwrap();
    assert_eq!(current.status(), StatusCode::OK);
}

#[test]
fn authorized_read_keeps_etag_content_negotiation_and_input_target() {
    let target = "/api/v1/health/";
    let body = json!({"status":{"ready":true}});
    let rendered = present(
        target.parse().unwrap(),
        read(ReadBody::Resource(body.clone())),
    )
    .unwrap();
    assert_eq!(
        rendered.headers()["etag"],
        validator(target, "current", &body)
    );
    assert_ne!(
        rendered.headers()["etag"],
        validator(target, "previous", &body)
    );
    assert_eq!(rendered.headers()["content-type"], "application/hal+json");
    assert_eq!(rendered.headers()["allow"], "GET");
    assert_eq!(rendered.headers()["cache-control"], "no-store");
    let local = validated_response(
        target,
        "current",
        body.clone(),
        &Inventory::select(&Mutex::new(None), read(ReadBody::OpenApi).inventory)
            .unwrap()
            .routes["/health/"],
        "application/hal+json",
    );
    assert_eq!(local.headers(), rendered.headers());
    assert_eq!(local.body(), rendered.body());
    assert_eq!(
        serde_json::from_slice::<Value>(rendered.body()).unwrap(),
        body
    );
}

#[test]
fn openapi_is_generated_from_owner_selection_and_never_from_client_fields() {
    let target = "/api/v1/openapi.json";
    let response = present(target.parse().unwrap(), read(ReadBody::OpenApi)).unwrap();
    let body: Value = serde_json::from_slice(response.body()).unwrap();
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(body["x-rptadv-status-stream"]["mode"], "live");
    assert!(body["paths"]["/commissioning/"].is_null());
    assert_eq!(
        response.headers()["etag"],
        validator(target, "current", &body)
    );
    for (path, kind) in [
        (target, ReadBody::Resource(json!({}))),
        ("/api/v1/health/", ReadBody::OpenApi),
        ("/api/v1/commissioning/", ReadBody::Resource(json!({}))),
        ("/unrelated/", ReadBody::Resource(json!({}))),
    ] {
        assert_eq!(
            present(path.parse().unwrap(), read(kind)).unwrap_err(),
            StatusCode::BAD_GATEWAY
        );
    }
    let mut malformed = read(ReadBody::OpenApi);
    malformed.inventory = json!({"mount":"/api/v1"});
    assert_eq!(
        present(target.parse().unwrap(), malformed).unwrap_err(),
        StatusCode::BAD_GATEWAY
    );
}

#[test]
fn discovery_uses_the_admitted_permissions_for_each_request() {
    let root = |accounts, commissioning| {
        let mut input = read(ReadBody::Root(Some(RootAccess {
            permissions: json!(["read"]),
            accounts,
            commissioning,
        })));
        input.inventory["access"] = json!(true);
        input.inventory["commissioning"] = json!(true);
        let response = present("/api/v1/".parse().unwrap(), input).unwrap();
        let body: Value = serde_json::from_slice(response.body()).unwrap();
        assert_eq!(body["permissions"], json!(["read"]));
        assert_eq!(body["_links"]["self"]["href"], "/api/v1/");
        assert_eq!(body["_links"]["rpt:health"]["href"], "/api/v1/health/");
        assert_eq!(body["_links"]["rpt:access-users"].is_object(), accounts);
        assert_eq!(
            body["_links"]["rpt:commissioning"].is_object(),
            commissioning
        );
        assert!(body["_links"]["rpt:voice-messaging"].is_null());
        response.headers()["etag"].to_owned()
    };
    let full = root(true, true);
    let restricted = root(false, false);
    assert_ne!(full, restricted);
    assert_ne!(root(true, false), root(false, true));
    assert_eq!(root(true, true), full);

    let default = || read(ReadBody::Root(None));
    let response = present("/api/v1/".parse().unwrap(), default()).unwrap();
    let body: Value = serde_json::from_slice(response.body()).unwrap();
    assert!(body.get("permissions").is_none());
    assert!(body["_links"]["rpt:access-users"].is_null());
    assert_eq!(
        present("/api/v1/health/".parse().unwrap(), default()).unwrap_err(),
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        present("/api/v1/status/".parse().unwrap(), default()).unwrap_err(),
        StatusCode::BAD_GATEWAY
    );
}

#[test]
fn relation_discovery_rejects_unknown_relations_and_preserves_registered_aliases() {
    let routes = rptadv_controller_routes::routes::inventory_with_voice(true, false, false, false);
    for name in ["status", "warning-macro", "close"] {
        let definition = relation(&routes, Some(name)).unwrap();
        assert_eq!(definition["relation"], name);
    }
    for name in [None, Some("not-a-controller-relation")] {
        assert!(matches!(relation(&routes, name), Err(Fault::Missing)));
    }
}

#[test]
fn live_status_renders_only_on_its_own_route_without_a_configuration_validator() {
    use rptadv_peer_support::https::{StatusPage, StatusRead};
    let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".parse().unwrap();
    let boot = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let selector = "site=true";
    let page = StatusPage {
        selector: selector.into(),
        id,
        boot,
        active_revision: None,
        utc: None,
        monotonic_ms: 101,
        cursor: 5,
        selection: json!({"site":true}),
        index: 1,
        complete: false,
        status: json!({"site":{"ready":true}}),
    };
    let snapshot = "/api/v1/status/snapshot/?site=true";
    let stream = "/api/v1/status/stream/?site=true";
    let expected = format!("{snapshot}&cursor={id}&page=1");
    let render =
        |path: &str, status| present(path.parse().unwrap(), read(ReadBody::Status(status)));
    let reply = render(&expected, StatusRead::Page(Box::new(page.clone()))).unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert!(!reply.headers().contains_key("etag"));
    let body: Value = serde_json::from_slice(reply.body()).unwrap();
    assert_eq!(body["_links"]["self"]["href"], expected);
    assert_eq!(body["_links"]["canonical"]["href"], snapshot);
    assert_eq!(
        body["_links"]["next"]["href"],
        format!("{snapshot}&cursor={id}&page=2")
    );
    assert_eq!(body["_links"]["rpt:status-stream"]["href"], stream);
    assert_eq!(body["boot_id"], boot.to_string());
    assert_eq!(body["state_cursor"], "5");
    assert_eq!(body["status"], page.status);
    let pushed = status::document("/api/v1", page, true);
    assert_eq!(pushed["_links"]["self"]["href"], snapshot);
    assert!(pushed["_links"].get("next").is_none());
    let expired = StatusRead::Expired(selector.into());
    let upgrade = StatusRead::Upgrade(selector.into());
    assert_eq!(
        render(&expected, expired.clone()).unwrap().status(),
        StatusCode::GONE
    );
    let handshake = render(stream, upgrade.clone()).unwrap();
    assert_eq!(handshake.status(), StatusCode::UPGRADE_REQUIRED);
    assert_eq!(handshake.headers()["upgrade"], "websocket");
    assert_eq!(
        render(stream, expired).unwrap_err(),
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        render(snapshot, upgrade).unwrap_err(),
        StatusCode::BAD_GATEWAY
    );
}

#[test]
fn operation_reads_render_the_original_links_receipt_and_etag_on_the_api_side() {
    use rptadv_peer_support::https::{OperationIndex, OperationOutcome, OperationView};
    let boot = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".parse().unwrap();
    let request = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".parse().unwrap();
    let target = "cccccccc-cccc-4ccc-8ccc-cccccccccccc".parse().unwrap();
    let path = format!("/api/v1/operations/{boot}/{request}/");
    let index = ReadBody::Operations(OperationIndex {
        boot,
        items: vec![(boot, request)],
    });
    let detail = ReadBody::Operation(OperationView {
        boot,
        request,
        version: target,
        configuration: json!({"submitted":true}),
        state: "completed".into(),
        outcomes: vec![
            OperationOutcome {
                target,
                outcome: "ok".into(),
                result: Some(json!({"current":true})),
            },
            OperationOutcome {
                target: request,
                outcome: "skipped".into(),
                result: None,
            },
        ],
    });
    for (name, body, document) in [
        (
            "/api/v1/operations/",
            index.clone(),
            json!({"boot_id":boot,"_links":{
               "self":{"href":"/api/v1/operations/"},"profile":{"href":"/api/v1/profiles/operations/"},
               "curies":[{"name":"rpt","href":"/api/v1/rels/{rel}/","templated":true}],
               "up":{"href":"/api/v1/"},"item":[{"href":path}],
               "rpt:request":{"href":format!("/api/v1/operations/{boot}/{{request}}/"),"templated":true}
            }}),
        ),
        (
            path.as_str(),
            detail.clone(),
            json!({
               "_links":{"self":{"href":path},"up":{"href":"/api/v1/operations/"},
               "profile":{"href":"/api/v1/profiles/operation/"},"curies":[{"name":"rpt","href":"/api/v1/rels/{rel}/","templated":true}]},
               "configuration":{"submitted":true},"meta":{"request_version":target},
               "receipt":{"state":"completed","outcomes":[{"target":target,"outcome":"ok","result":{"current":true}},{"target":request,"outcome":"skipped"}]}
            }),
        ),
    ] {
        let mut input = read(body);
        input.revision.clear();
        let wire = serde_json::to_vec(&input).unwrap();
        let reply = present(
            name.parse().unwrap(),
            serde_json::from_slice(&wire).unwrap(),
        )
        .unwrap();
        assert_eq!(reply.body(), &serde_json::to_vec(&document).unwrap());
        assert_eq!(
            reply.headers()["etag"].to_str().unwrap(),
            validator(name, "", &document)
        );
    }
    for (name, body) in [
        (path.clone(), index),
        ("/api/v1/operations/".into(), detail.clone()),
        (
            format!("/api/v1/operations/{target}/{request}/"),
            detail.clone(),
        ),
        (format!("/api/v1/operations/{boot}/{target}/"), detail),
    ] {
        assert_eq!(
            present(name.parse().unwrap(), read(body)).unwrap_err(),
            StatusCode::BAD_GATEWAY
        );
    }
}

#[test]
fn projected_root_retains_the_stations_verified_message_locales() {
    let body = json!({"_embedded":{"rpt:message-locales":{"locales":["en-US","es"]}}});
    let rendered = present(
        "/api/v1/".parse().unwrap(),
        read(ReadBody::Resource(body.clone())),
    )
    .unwrap();
    assert_eq!(rendered.status(), StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(rendered.body()).unwrap(),
        body
    );
}
