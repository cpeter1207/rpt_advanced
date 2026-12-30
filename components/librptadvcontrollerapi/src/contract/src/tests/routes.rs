//! Transferred controller route inventory and canonical parameter tests.
use super::*;
fn id(n: u8) -> ResourceId {
    format!("00000000-0000-4000-8000-{n:012x}").parse().unwrap()
}

#[test]
fn device_configuration_has_one_site_owner() {
    let routes = inventory();
    assert_eq!(
        routes
            .get("/configuration/site/devices/")
            .map(|route| route.methods),
        Some(COLLECTION)
    );
    assert_eq!(
        routes
            .get("/configuration/site/devices/{member}/")
            .map(|route| route.methods),
        Some(MEMBER)
    );
    assert!(!routes.contains_key("/configuration/ports/{port}/devices/"));
    assert!(!routes.contains_key("/effective/ports/{port}/devices/{member}/"));
    assert_eq!(
        routes["/configuration/ports/{port}/outputs/"].methods,
        MEMBER
    );
    assert_eq!(
        routes["/configuration/ports/{port}/alarms/"].methods,
        COLLECTION
    );
}

#[test]
fn rig_control_options_route_is_read_only() {
    let routes = inventory();
    let route = &routes["/rig-control/options/"];
    assert_eq!(route.relation(), "rig-control-options");
    assert_eq!(route.methods, &["GET"]);
}

#[test]
fn private_owners_advertise_only_their_supported_routes_and_methods() {
    let base = inventory();
    let routes = inventory_with_voice(true, true, true, true);
    for route in routes.values() {
        assert_eq!(route.target.is_access(), route.path.starts_with("/access/"));
        assert_eq!(
            route.target.is_voice(),
            route.path.starts_with("/voice-messaging/")
        );
        assert_eq!(route.target.is_webrtc(), route.path.starts_with("/webrtc/"));
        assert_eq!(
            route.target.is_radio_preview(),
            route.path.contains("/preview/")
        );
    }
    for (path, methods) in [
        ("/access/users/", &["GET", "POST"][..]),
        ("/access/users/{username}/", MEMBER),
        ("/access/api-keys/{request}/", &["GET", "DELETE"]),
        ("/voice-messaging/announcements/", &["GET", "POST"]),
        ("/voice-messaging/sessions/{session}/", &["GET", "DELETE"]),
        (
            "/voice-messaging/sessions/{session}/messages/{member}/",
            MEMBER,
        ),
        (
            "/voice-messaging/sessions/{session}/messages/{member}/audio/",
            READ,
        ),
        (
            "/voice-messaging/sessions/{session}/deposits/",
            &["GET", "POST"],
        ),
        (
            "/configuration/ports/{port}/rx/audio/preview/{request}/",
            MEMBER,
        ),
    ] {
        assert_eq!(routes[path].methods, methods, "{path}");
        assert!(!base.contains_key(path));
    }
    let user = &routes["/access/users/{username}/"];
    let maximum = format!("a{}", "0".repeat(31));
    for name in ["operator_1-b", "_radio", &maximum] {
        assert_eq!(
            user.match_path(&format!("/access/users/{name}/"))
                .unwrap()
                .name,
            Some(name)
        );
    }
    let oversized = format!("{maximum}x");
    for name in [
        "",
        "Radio",
        "1radio",
        "one two",
        "radio.extra",
        "{username}",
        &oversized,
    ] {
        assert!(user.match_path(&format!("/access/users/{name}/")).is_none());
    }
    let session = id(10);
    let member = id(11);
    let item = &routes["/voice-messaging/sessions/{session}/messages/{member}/"];
    let path = format!("/voice-messaging/sessions/{session}/messages/{member}/");
    let parsed = item.match_path(&path).unwrap();
    assert_eq!(
        (parsed.session, parsed.member),
        (Some(session), Some(member))
    );
    assert!(item.match_path(path.trim_end_matches('/')).is_none());
    assert!(item.match_path(&format!("{path}extra")).is_none());

    let profile = &routes["/profiles/{name}/"];
    assert_eq!(
        profile.match_path("/profiles/radio-2/").unwrap().name,
        Some("radio-2")
    );
    for path in ["/profiles//", "/profiles/Radio/", "/profiles/word_space/"] {
        assert!(profile.match_path(path).is_none());
    }
}

#[test]
fn webrtc_route_inventory_requires_live_support_and_exact_session_paths() {
    let collection = "/webrtc/ports/{port}/sessions/";
    let member = "/webrtc/ports/{port}/sessions/{boot}/{session}/";
    let candidates = "/webrtc/ports/{port}/sessions/{boot}/{session}/candidates/";
    assert!(!inventory().contains_key(collection));
    let routes = inventory_with_webrtc(true);
    assert_eq!(routes[collection].methods, &["GET", "POST"]);
    assert_eq!(routes[member].methods, &["GET", "PUT", "DELETE"]);
    assert_eq!(routes[candidates].methods, &["GET", "POST"]);

    let (port, boot, session) = (id(2), id(3), id(10));
    let key = format!("/webrtc/ports/{port}/sessions/{boot}/{session}/");
    let parsed = routes[member].match_path(&key).unwrap();
    assert_eq!(parsed.port, Some(port));
    assert_eq!(parsed.boot, Some(boot));
    assert_eq!(parsed.session, Some(session));
    assert_eq!(
        routes[candidates].match_path(&format!("{key}candidates/")),
        Some(parsed)
    );
    let uppercase = session.to_string().to_ascii_uppercase();
    let noncanonical = format!("/webrtc/ports/{port}/sessions/{boot}/{uppercase}/");
    assert!(routes[member].match_path(&noncanonical).is_none());
}

/// Method and HAL checks transferred from the controller ownership fixture.
#[test]
fn canonical_relations_and_methods_follow_the_inventory() {
    let routes = inventory();
    for r in routes.values() {
        assert_eq!(r.methods.first(), Some(&"GET"));
        if r.target == Target::SpeechVoices {
            assert_eq!(r.methods, &["GET", "POST"]);
            assert_eq!(routes["/speech/voices/{request}/"].methods, MEMBER);
        } else if r.methods.contains(&"POST") {
            assert!(r.methods.contains(&"DELETE"));
        }
        assert_eq!(r.methods.contains(&"PATCH"), r.methods.contains(&"PUT"));
        if matches!(r.view, Some(View::Effective | View::Status)) {
            assert_eq!(r.methods, READ);
        }
    }
    let config = "/configuration/ports/{port}/";
    for (path, relation) in [
        ("/configuration/ports/".to_owned(), "ports"),
        (format!("{config}telemetry/announcements/"), "announcements"),
        (format!("{config}protocols/echolink/"), "echolink"),
        (
            format!("{config}protocols/echolink/{{member}}/"),
            "echolink",
        ),
        (
            format!("{config}protocols/echolink/{{member}}/proxy/"),
            "proxy",
        ),
        (
            format!("{config}protocols/phone-patch/{{member}}/credentials/"),
            "credentials",
        ),
    ] {
        assert_eq!(routes[&path].relation(), relation);
    }
}

#[test]
fn lookup_matches_literal_paths_and_typed_commissioning_sessions() {
    let mut routes = inventory_with_voice(true, true, true, true);
    let mount = "/api/v1";
    assert!(lookup(mount, &routes, "/api/v1/commissioning/").is_none());
    routes.extend(commissioning_routes().map(|r| (r.path.clone(), r)));
    for route in routes.values() {
        assert_eq!(
            route.target.is_commissioning(),
            route.path.starts_with("/commissioning/")
        );
        assert!(!route.relation().is_empty());
        let concrete = route
            .path
            .replace("{name}", "station-1")
            .replace("{username}", "operator")
            .replace("{port}", &id(1).to_string())
            .replace("{member}", &id(2).to_string())
            .replace("{boot}", &id(3).to_string())
            .replace("{request}", &id(4).to_string())
            .replace("{session}", &id(5).to_string())
            .replace("{lease}", &id(6).to_string());
        let public = format!("{mount}{concrete}");
        let (selected, params) =
            lookup(mount, &routes, &public).unwrap_or_else(|| panic!("{concrete}"));
        assert_eq!(selected.path, route.path);
        if route.target == Target::CommissioningSession {
            assert_eq!(selected.methods, &["GET", "POST", "DELETE"]);
            assert_eq!(params.session, Some(id(5)));
        }
    }
    for bad in [
        "/api/v2/",
        "/api/v1/commissioning/{session}/",
        "/api/v1/profiles//",
        "/api/v1/profiles/Invalid/",
        "/api/v1/commissioning/invalid/",
    ] {
        assert!(lookup(mount, &routes, bad).is_none(), "{bad}");
    }
}

#[test]
fn public_identity_and_kind_roundtrip_without_echoing_invalid_ids() {
    let key = id(8);
    assert_eq!(ResourceId::from(key.uuid()), key);
    assert_eq!(
        "not-a-uuid".parse::<ResourceId>().unwrap_err().to_string(),
        "resource ID must be a UUID"
    );
    for kind in Kind::catalog() {
        assert_eq!(Kind::from_wire(kind.as_str()), Some(kind));
        let optional = matches!(kind.profile().1, Layout::Collection(_) | Layout::Protocol)
            || kind == Kind::EcholinkProxy;
        assert_eq!(kind.has_optional_presence(), optional, "{kind:?}");
    }
    assert_eq!(Kind::from_wire("Unknown"), None);
}
