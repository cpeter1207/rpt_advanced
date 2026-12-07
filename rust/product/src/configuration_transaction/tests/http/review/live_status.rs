//! Status is joined to the running port, independently of the authored account and its ETag.
use super::*;

pub(super) fn read(client: &Client<'_>, runtime: &RuntimeFixture) {
    status_schema_scopes(client);
    let port = port(client);
    let station: ResourceId = port
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let account = edit(
        client,
        "POST",
        &format!("{port}protocols/allstarlink/"),
        json!({"configuration":{"node_number":716701,"iax":{"registration_url":""}}}),
    )
    .headers["location"]
        .clone();
    let public = client.get(&account);
    assert_eq!(public.code, 200);
    let account_status = public.body["_links"]["rpt:status"]["href"]
        .as_str()
        .unwrap();
    assert_ne!(public.body["id"], station.to_string());
    runtime.observed.lock().unwrap().owners.insert(station, 37);
    let port_status = port.replacen("/configuration/", "/status/", 1);
    let station_doc = client.get(&port_status);
    assert_eq!(station_doc.code, 200);
    assert_eq!(station_doc.body["status"]["owner_generation"], 37);
    let selected = client.get(account_status);
    assert_eq!(selected.code, 200);
    assert_eq!(
        selected.body["status"]["active_revision"],
        station_doc.body["status"]["active_revision"]
    );
    assert_eq!(
        selected.body["status"]["owner_generation"], 37,
        "account status must use the generation of its actual port owner"
    );
    assert_eq!(
        selected.body["status"]["registration"]["state"],
        "unavailable"
    );
    for relation in ["rpt:peers", "rpt:calls"] {
        let href = station_doc.body["_links"][relation]["href"]
            .as_str()
            .unwrap();
        let page = client.get(&format!("{href}?offset=0&limit=1"));
        assert_eq!(page.code, 200);
        assert_eq!(page.body["_embedded"]["item"], json!([]));
    }
    use crate::management::live::{Domain, Meter, Port, Receive};
    let rx = Meter {
        timestamp_ms: 100,
        samples: 480,
        peak: 0.5,
        rms: 0.25,
        clipped_samples: 0,
        dropped_snapshots: 0,
    };
    let tx = Meter {
        timestamp_ms: 110,
        samples: 960,
        peak: 1.0,
        rms: 0.5,
        clipped_samples: 2,
        dropped_snapshots: 1,
    };
    let receiver = Receive {
        muted: false,
        active: true,
    };
    let sections = [
        ("rpt:rx-audio", "meter", json!(rx)),
        ("rpt:tx-audio", "meter", json!(tx)),
        ("rpt:rx-signaling", "receiver", json!(receiver)),
        ("rpt:tx-signaling", "transmit_key_requested", json!(false)),
    ];
    let read_sections = |observed: bool| {
        for (rel, field, expected) in &sections {
            let href = station_doc.body["_links"][*rel]["href"].as_str().unwrap();
            let response = client.get(href);
            assert_eq!(response.code, 200, "{href}: {}", response.body);
            let status = &response.body["status"];
            assert_eq!(status["owner_generation"], 37);
            assert_eq!(
                status.get(*field),
                Some(if observed { expected } else { &Value::Null }),
                "{href}"
            );
        }
    };
    read_sections(false);
    {
        let mut observed = runtime.observed.lock().unwrap();
        observed.status_ready = true;
        observed.domain = Arc::new(Domain {
            ports: BTreeMap::from([(
                station,
                Port {
                    receiver: Some(receiver),
                    meters: [Some(rx), Some(tx)],
                    transmit_key_requested: Some(false),
                    allstarlink_permanent_paused: true,
                    ..Port::default()
                },
            )]),
            ..Domain::default()
        });
    }
    read_sections(true);
    let registration_id = public.body["id"].as_str().unwrap();
    let snapshot = format!("/api/v1/status/snapshot/?port={station}&topics=links");
    assert!(wait_for(client, &snapshot, |body| {
        body["status"]["ports"][station.to_string()]["link_registrations"]["registrations"]
            [registration_id]["permanent_links_paused"]
            == true
    }));
    for href in [&port_status, &snapshot] {
        let rejected = client.send("GET", href, Some(("Accept", "text/html")), None);
        assert_eq!(rejected.code, 406, "{href}: {}", rejected.body);
        assert_eq!(rejected.body["error"], "not_acceptable");
    }
    let read_only = client.send("DELETE", &snapshot, None, None);
    assert_eq!(read_only.code, 405, "{}", read_only.body);
    assert_eq!(read_only.headers["allow"], "GET");
    assert_eq!(read_only.body["error"], "method_not_allowed");

    let peers = station_doc.body["_links"]["rpt:peers"]["href"]
        .as_str()
        .unwrap();
    for href in [
        format!("{port_status}?limit=1"),
        format!("{peers}?limit=unbounded"),
        format!("{peers}?offset=0&offset=1"),
    ] {
        let rejected = client.get(&href);
        assert_eq!(rejected.code, 400, "{href}: {}", rejected.body);
        assert_eq!(rejected.body["error"], "malformed");
    }

    let captured = client.get(&snapshot);
    assert_eq!(captured.code, 200, "{}", captured.body);
    let stream = client.get(
        captured.body["_links"]["rpt:status-stream"]["href"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(stream.code, 426, "{}", stream.body);
    let schema_href = "/api/v1/schemas/status-snapshot-response/";
    for (response, subprotocol) in [(&captured, None), (&stream, Some("rptadv.status.v1"))] {
        let href = response.body["_links"]["profile"]["href"].as_str().unwrap();
        let profile = client.get(href);
        assert_eq!(profile.code, 200, "{}", profile.body);
        let selection = &profile.body["status_selection"];
        assert_eq!(selection["default_scope"], "site");
        assert_eq!(selection["meters_opt_in"], true);
        assert_eq!(selection["subprotocol"].as_str(), subprotocol);
        let links = &profile.body["_links"];
        assert_eq!(
            links["rpt:status-snapshot"]["href"],
            "/api/v1/status/snapshot/"
        );
        assert_eq!(links["rpt:status-stream"]["href"], "/api/v1/status/stream/");
        assert_eq!(links["describedby"]["href"], schema_href);
    }
    let schema = client.get(schema_href);
    assert_eq!(schema.code, 200, "{}", schema.body);
    assert_eq!(schema.body["properties"]["selection"]["type"], "object");
    assert_eq!(
        client.get(account_status).body["status"]["registration"]["permanent_links_paused"],
        true
    );
    physical_transmit_readback(client, runtime, station);
    physical_audio_levels(client, runtime, station);
    read_sections(false);
    runtime.observed.lock().unwrap().owners.remove(&station);
    let withdrawn = client.get(account_status);
    assert_eq!(withdrawn.code, 200);
    assert!(withdrawn.body["status"]["owner_generation"].is_null());
    assert_ne!(withdrawn.headers["etag"], selected.headers["etag"]);
    assert_eq!(client.get(&account).headers["etag"], public.headers["etag"]);
}

fn physical_transmit_readback(client: &Client<'_>, runtime: &RuntimeFixture, station: ResourceId) {
    use crate::{
        management::live::{Domain, Port},
        radio_feedback::PhysicalTransmit,
    };

    let path = format!("/api/v1/status/snapshot/?port={station}&topics=radio");
    let radio = format!("/status/ports/{station}/radio");
    for (at_ms, readback, quality) in [
        (110, Some(false), "valid"),
        (120, None, "unavailable"),
        (130, Some(true), "valid"),
    ] {
        runtime.observed.lock().unwrap().domain = Arc::new(Domain {
            ports: BTreeMap::from([(
                station,
                Port {
                    transmit_key_requested: Some(true),
                    physical_transmit: Some(PhysicalTransmit {
                        at_ms,
                        rendered: Some(true),
                        serviced: Some(true),
                        observed: readback,
                    }),
                    ..Port::default()
                },
            )]),
            ..Domain::default()
        });
        let stamp = at_ms.to_string();
        assert!(wait_for(client, &path, |body| {
            body.pointer(&radio)
                .is_some_and(|row| row["feedback"]["monotonic_ms"] == stamp)
        }));
        let snapshot = client.get(&path).body;
        let row = snapshot.pointer(&radio).unwrap();
        let feedback = &row["feedback"];
        assert_eq!(row["transmit_key_requested"], true);
        assert_eq!(feedback["rendered_ptt"], true);
        assert_eq!(feedback["serviced_ptt"], true);
        assert_eq!(row.get("physical_ptt"), Some(&json!(readback)));
        assert_eq!(feedback.get("observed_ptt"), Some(&json!(readback)));
        assert_eq!(feedback["quality"], quality);
    }
}

fn status_schema_scopes(client: &Client<'_>) {
    let openapi = client.get("/api/v1/openapi.json");
    assert_eq!(openapi.code, 200);
    for (profile, site_path, port_path, observation) in [
        ("radio", "radio/", "radio/", "receiver"),
        ("rx-audio", "rx/audio/", "rx/audio/", "meter"),
        ("tx-audio", "tx/audio/", "tx/audio/", "meter"),
        ("rx-signaling", "rx/signaling/", "rx/signaling/", "receiver"),
        (
            "tx-signaling",
            "tx/signaling/",
            "tx/signaling/",
            "transmit_key_requested",
        ),
        (
            "allstarlink",
            "protocol-defaults/allstarlink/",
            "protocols/allstarlink/{member}/",
            "registration",
        ),
        (
            "echolink",
            "protocol-defaults/echolink/",
            "protocols/echolink/{member}/",
            "registration",
        ),
        (
            "phone-patch",
            "protocol-defaults/phone-patch/",
            "protocols/phone-patch/{member}/",
            "registration",
        ),
    ] {
        for (scope, tail, prefix) in [
            ("site", site_path, "status-site"),
            ("ports/{port}", port_path, "status"),
        ] {
            let path = format!("/status/{scope}/{tail}");
            let href = openapi.body["paths"][&path]["get"]["responses"]["200"]["content"]
                ["application/hal+json"]["schema"]["$ref"]
                .as_str()
                .unwrap_or_else(|| panic!("missing schema for {path}"));
            assert_eq!(
                href,
                format!("/api/v1/schemas/{prefix}-{profile}-response/")
            );
            let response = client.get(href);
            assert_eq!(response.code, 200, "{href}");
            let fields = &response.body["properties"]["status"]["properties"];
            assert_eq!(
                fields["owner_generation"]["type"],
                json!(["integer", "null"])
            );
            assert_eq!(fields.get(observation).is_some(), scope != "site", "{href}");
        }
    }
}

fn physical_audio_levels(client: &Client<'_>, runtime: &RuntimeFixture, station: ResourceId) {
    use crate::{
        management::{
            live::{Domain, Port},
            status::edges::{Edge, Payload, RadioSignal},
        },
        radio_feedback::{
            FRESH_MS, Level, PhysicalReceive, PhysicalStatus, ReceiveLevels, TransmitLevels,
        },
    };
    use rpt_advanced_core::runtime::RuntimeClock;

    let level = |peak, rms| Some(Level { peak, rms });
    let sample = PhysicalStatus {
        at_ms: 1000,
        receiver: Some(PhysicalReceive {
            at_ms: 1000,
            carrier_detected: true,
            subaudible_detected: true,
            qualified: true,
            ctcss_decode_index: Some(5),
            dcs_valid: false,
        }),
        rx: Some(ReceiveLevels {
            input: level(0.75, 0.5),
            output: level(0.5, 0.25),
            input_rails: 11,
            output_rails: 12,
            device_clips: 13,
        }),
        tx: Some(TransmitLevels {
            program: level(0.25, 0.125),
            output: level(0.125, 0.0625),
            device_clips: 14,
        }),
    };
    let publish = |elapsed: u16, sample: PhysicalStatus| {
        let mut observed = runtime.observed.lock().unwrap();
        observed.clock = Some(RuntimeClock {
            now_ms: sample.at_ms + u64::from(elapsed),
            wall_seconds: 1_795_586_400,
            wall_subsecond_ms: elapsed,
            civil: None,
        });
        observed.domain = Arc::new(Domain {
            ports: BTreeMap::from([(
                station,
                Port {
                    receive_sample_ms: Some(sample.at_ms),
                    physical_status: Some(sample),
                    ..Port::default()
                },
            )]),
            ..Domain::default()
        });
    };
    let path = format!("/api/v1/status/snapshot/?port={station}&topics=radio");
    let physical = format!("/status/ports/{station}/radio/physical_audio");
    publish(0, sample);
    assert!(wait_for(client, &path, |body| {
        body.pointer(&physical)
            .is_some_and(|audio| audio["quality"] == "valid")
    }));
    let fresh = client.get(&path).body;
    let audio = fresh.pointer(&physical).unwrap();
    assert_eq!(audio["observed_at"], "2026-11-25T06:00:00.000Z");
    assert_eq!(audio["monotonic_ms"], "1000");
    assert_eq!(audio["rx_input"], json!({"peak":0.75,"rms":0.5}));
    assert_eq!(audio["rx_output"], json!({"peak":0.5,"rms":0.25}));
    assert_eq!(audio["tx_program"], json!({"peak":0.25,"rms":0.125}));
    assert_eq!(audio["tx_output"], json!({"peak":0.125,"rms":0.0625}));
    assert_eq!(audio["rx_input_rail_samples"], "11");
    assert_eq!(audio["rx_output_rail_samples"], "12");
    assert_eq!(audio["device_input_clip_sample_count"], "13");
    assert_eq!(audio["device_output_clip_sample_count"], "14");
    let signaling = format!("/status/ports/{station}/radio/receiver_signaling");
    let receiver = fresh.pointer(&signaling).unwrap();
    assert_eq!(receiver["qualified"], true);
    assert_eq!(receiver["ctcss_decode_index"], 5);

    {
        let mut observed = runtime.observed.lock().unwrap();
        let generation = observed.owners[&station];
        let edges = observed.status_edges.get_or_insert_default();
        for signal in [RadioSignal::Fault, RadioSignal::ReceiveUnknown] {
            edges.push(Edge {
                port: station,
                generation,
                at_ms: sample.at_ms,
                payload: Payload::Radio(signal),
            });
        }
    }
    let signals = format!("/status/ports/{station}/radio_signals");
    assert!(wait_for(client, &path, |body| {
        body.pointer(&signals).is_some_and(|rows| {
            rows["source"]["quality"] == "fault" && rows["admission"]["quality"] == "unavailable"
        })
    }));

    let stale = u16::try_from(FRESH_MS + 1).unwrap();
    publish(stale, sample.with_callbacks(true, false).unwrap());
    assert!(wait_for(client, &path, |body| {
        body.pointer(&physical)
            .is_some_and(|audio| audio["quality"] == "stale")
    }));
    let expired = client.get(&path).body;
    let rows = expired.pointer(&signals).unwrap();
    assert_eq!(rows["source"]["quality"], "fault");
    assert_eq!(rows["source"].get("raw_keyed"), Some(&Value::Null));
    assert_eq!(rows["admission"]["quality"], "unavailable");
    assert_eq!(rows["admission"]["reason"], "receive_path_unavailable");
    assert_eq!(rows["admission"].get("qualified"), Some(&Value::Null));
    let reading = expired.pointer(&physical).unwrap();
    assert_eq!(reading["observed_at"], audio["observed_at"]);
    assert_eq!(reading["rx_input"], audio["rx_input"]);
    assert_eq!(reading.get("tx_program"), Some(&Value::Null));
    assert_eq!(reading.get("tx_output"), Some(&Value::Null));
    assert_eq!(
        reading.get("device_output_clip_sample_count"),
        Some(&Value::Null)
    );
}

pub(super) fn paging(client: &Client<'_>, runtime: &RuntimeFixture) {
    use crate::management::live::{Domain, Peer, Port, Receive};

    let port = port(client);
    let station = port.trim_end_matches('/').rsplit('/').next().unwrap();
    let station_id = station.parse::<ResourceId>().unwrap();
    let publish = |mut graph: Port, generation| {
        graph.audio_generation = Some(generation);
        let mut observed = runtime.observed.lock().unwrap();
        observed.owners.insert(station_id, generation);
        observed.status_ready = true;
        observed.domain = Arc::new(Domain {
            ports: BTreeMap::from([(station_id, graph)]),
            ..Domain::default()
        });
    };
    let mut populated = Port::default();
    for node in 700_001u64..=700_025 {
        populated.peers.push(Peer {
            kind: "allstarlink",
            node: Some(node.to_string()),
            call_id: None,
            media_binding: None,
            connection: Some(node),
            connection_generation: Some(node.to_string()),
            direction: Some("outbound"),
            mode: None,
            permanent: Some(false),
            group_selected: None,
            state: "connected",
            quality: "valid",
            transmit_keyed: Some(false),
            // Force a single port over the HTTP response budget in the held fixture.
            media: Some(json!({"fixture":"x".repeat(256 * 1024)})),
            receive: Receive {
                muted: false,
                active: false,
            },
        });
    }
    publish(populated, 17);
    let read_as = |path, principal| client.send_as("GET", path, None, None, Some(principal));
    let target = format!("/api/v1/status/snapshot/?port={station}&topics=links,meters");
    assert!(wait_for(client, &target, |body| body["complete"] == false));
    let mut first = read_as(&target, "first");
    assert_eq!(first.code, 200);
    assert_eq!(first.body["complete"], false);
    let old_cursor = first.body["_links"]["next"]["href"]
        .as_str()
        .unwrap()
        .to_owned();
    // Six captures at just over 6 MiB each exceed the byte budget before the capture count limit.
    for _ in 0..5 {
        first = read_as(&target, "first");
        assert_eq!(first.code, 200);
        assert_eq!(first.body["complete"], false);
    }
    let evicted = read_as(&old_cursor, "first");
    assert_eq!(evicted.code, 410);
    assert_eq!(evicted.body["error"], "expired_snapshot");
    let first_port = &first.body["status"]["ports"][station];
    let first_peers = first_port["links"].as_object().unwrap().len();
    let next = first.body["_links"]["next"]["href"].as_str().unwrap();
    assert_eq!(read_as(next, "another").code, 404);
    assert_eq!(client.get(next).code, 404);

    publish(Port::default(), 18);
    put(
        client,
        &port,
        json!({"name":"Renamed Radio","inherit_from":"site","enabled":false}),
    );
    assert!(wait_for(client, &target, |body| {
        body["status"]["ports"][station]["graphs"]["local_rx"]["graph_generation"] == "18"
            && body["status"]["ports"][station].get("links").is_none()
            && body["active_revision"] != first.body["active_revision"]
    }));
    let second = read_as(next, "first");
    assert_eq!(second.code, 200);
    for field in [
        "snapshot_id",
        "observed_at",
        "boot_id",
        "active_revision",
        "state_cursor",
        "selection",
    ] {
        assert_eq!(second.body[field], first.body[field], "{field}");
    }
    assert_eq!(second.body["page_index"], 1);
    assert_eq!(second.body["complete"], true);
    let second_port = &second.body["status"]["ports"][station];
    assert_eq!(second_port["graphs"]["local_rx"]["graph_generation"], "17");
    let remaining_peers = second_port["links"].as_object().unwrap().len();
    assert_eq!(first_peers + remaining_peers, 25);
    let missing = format!("{target}&cursor=361c602c-7664-4600-990d-6bd6cae4b32c&page=1");
    let expired = read_as(&missing, "first");
    assert_eq!(expired.code, 410);
    assert_eq!(expired.body["error"], "expired_snapshot");
    let fresh = expired.body["_links"]["rpt:status-snapshot"]["href"]
        .as_str()
        .unwrap();
    assert_eq!(read_as(fresh, "first").code, 200);
}

/// Gather an observation without unwinding the foreground before its teardown checks.
pub(super) fn wait_for(client: &Client<'_>, path: &str, matches: impl Fn(&Value) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let reply = client.get(path);
        if reply.code == 200 && matches(&reply.body) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
}
