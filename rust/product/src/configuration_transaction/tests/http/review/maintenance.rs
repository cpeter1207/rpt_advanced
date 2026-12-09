//! The actual authenticated HAL advertises connected, boot-scoped tuning ownership.
use super::*;

// This embedder publishes real Core port command owners but has no native mixer adapter.
fn admitted_ports(
    runtime: &RuntimeFixture,
    applications: usize,
) -> rpt_advanced_core::runtime::Runtime<()> {
    use rpt_advanced_core::runtime::{
        DeviceHandoff, GenerationSettings, PreparedAdapter, RuntimeClock,
    };
    struct Device;
    impl DeviceHandoff for Device {
        fn quiesce(&mut self) -> bool {
            true
        }
        fn close(&mut self) {}
        fn open(&mut self, _: &GenerationSettings) -> bool {
            true
        }
    }
    let selected = runtime.prepared_domain.lock().unwrap().upgrade().unwrap();
    let media = crate::media::NativeMediaPreparer::new(
        Path::new("/usr/bin/ffmpeg"),
        Path::new("/usr/bin/piper"),
        1000,
    )
    .unwrap();
    let clock = RuntimeClock {
        now_ms: 0,
        wall_seconds: 0,
        wall_subsecond_ms: 0,
        civil: None,
    };
    let mut core = rpt_advanced_core::runtime::Runtime::idle();
    for _ in 0..applications {
        let prepared = core
            .prepare_configuration(
                selected.clone(),
                &media,
                |_, _| {
                    Ok((
                        PreparedAdapter {
                            state: (),
                            control: (),
                            remote_commands: None,
                            receive_maximum: 960,
                            transmit_maximum: 960,
                        },
                        true,
                    ))
                },
                |_, _| Ok(Box::new(Device)),
                clock,
            )
            .unwrap();
        core.adopt_configuration(prepared, clock).unwrap();
        core.confirm_station_replacements(&selected).unwrap();
    }
    core
}

pub(super) fn read(client: &Client<'_>, runtime: &RuntimeFixture) {
    first_edit(
        client,
        "PATCH",
        SITE_PATH,
        json!([{"op":"replace","path":"/configuration/multiport","value":true}]),
    );
    let create_port = |key: &str| {
        edit(
            client,
            "POST",
            PORTS,
            json!({"key":key,"configuration":{"name":key,"inherit_from":"site","enabled":true}}),
        )
        .headers["location"]
            .clone()
    };
    let port = create_port("radio");
    let other = client.get(&create_port("second-radio")).body;
    let member = client.get(&port);
    assert_eq!(member.code, 200);
    let href = member.body["_links"]["rpt:maintenance"]["href"]
        .as_str()
        .expect("a port must advertise its actual maintenance lease collection");
    assert!(href.starts_with("/api/v1/maintenance/ports/"));
    let collection = client.get(href);
    assert_eq!(collection.code, 200);
    assert_eq!(collection.body["_links"]["item"], json!([]));
    assert_eq!(collection.body["_links"]["rpt:lease"]["templated"], true);
    let template = collection.body["_links"]["rpt:lease"]["href"]
        .as_str()
        .unwrap();
    assert!(template.starts_with(href) && template.ends_with("/{lease}/"));

    let station = member.body["id"]
        .as_str()
        .unwrap()
        .parse::<ResourceId>()
        .unwrap();
    let other_station = other["id"].as_str().unwrap().parse::<ResourceId>().unwrap();
    let mut core = admitted_ports(runtime, 1);
    let work = |core: &mut rpt_advanced_core::runtime::Runtime<()>, id: ResourceId| {
        core.node(&id.to_string()).unwrap().command_work().unwrap()
    };
    let first = work(&mut core, station);
    let second = work(&mut core, other_station);
    assert!(!Arc::ptr_eq(&first, &second));
    let (first_generation, second_generation) = (first.id(), second.id());
    runtime
        .maintenance_ports
        .lock()
        .unwrap()
        .extend([(station, first), (other_station, second)]);
    runtime.observed.lock().unwrap().owners.extend([
        (station, first_generation),
        (other_station, second_generation),
    ]);
    let revision = client.get(DESIRED).body["desired_revision"].clone();
    let new_lease = || {
        let id = rptadv_peer_support::working_files::transaction::new_identity().unwrap();
        template.replace("{lease}", &id.to_string())
    };
    let lease = new_lease();
    let request = json!({"configuration":{
        "active":true, "ttl_ms":30000, "expected_active_revision":revision
    }});
    let acquire = || client.send("PUT", &lease, Some(("If-None-Match", "*")), Some(&request));

    let mut stale = request.clone();
    stale["configuration"]["expected_active_revision"] = json!(
        rptadv_peer_support::working_files::transaction::new_identity()
            .unwrap()
            .to_string()
    );
    let rejected = client.send("PUT", &lease, Some(("If-None-Match", "*")), Some(&stale));
    assert_eq!(rejected.code, 409, "{}", rejected.body);
    assert_eq!(client.get(&lease).code, 404);

    runtime.saves_inhibited.store(true, Ordering::Release);
    let refused = acquire();
    assert_eq!(refused.code, 503, "{}", refused.body);
    assert_eq!(refused.body["error"], "unavailable");
    assert_eq!(client.get(&lease).code, 404);

    runtime.saves_inhibited.store(false, Ordering::Release);
    let mut replacement_core = admitted_ports(runtime, 2);
    let replacement = work(&mut replacement_core, station);
    let replacement_generation = replacement.id();
    assert_ne!(replacement_generation, first_generation);
    assert!(replacement.is_current());

    // Keep one TLS connection per grant. The two stale cases expire the grant
    // or replace the exact station owner while keeping the active revision.
    for case in ["current", "expired", "replaced"] {
        let mut request = request.clone();
        if case == "expired" {
            request["configuration"]["ttl_ms"] = json!(1500);
            runtime
                .operation_admission_delay_ms
                .store(1650, Ordering::Release);
        }
        if case == "replaced" {
            *runtime.maintenance_replacement.lock().unwrap() =
                Some((station, Arc::clone(&replacement)));
        }
        let managed = Command::new("python3")
        .args([
            "-c",
            r#"
import http.client
import json
import ssl
import sys
import uuid
from pathlib import Path

directory, port, lease, configuration, station, other_station, operation, case = sys.argv[1:]
directory = Path(directory)
tls = ssl.create_default_context(cafile=directory / "backend.pem")
tls.load_cert_chain(directory / "cli.pem", directory / "cli.key")
connection = http.client.HTTPSConnection("localhost", int(port), context=tls, timeout=5)
connection.request("PUT", lease, configuration,
                   {"If-None-Match": "*", "Content-Type": "application/hal+json"})
acquired = connection.getresponse()
assert acquired.status == 201, acquired.status
assert json.loads(acquired.read())["configuration"]["active"]
connection.request("GET", lease)
current = connection.getresponse()
assert current.status == 200, current.status
assert json.loads(current.read())["configuration"]["active"]
tag = current.getheader("ETag")
assert tag is not None
command = {"configuration": {
    "submitted": True, "targets": [station], "maintenance_lease": lease,
    "expected_active_revision": json.loads(configuration)["configuration"]["expected_active_revision"],
    "action": {"action": "radio_maintenance", "operation": "get_mixer", "target": "receive"},
}}
if case == "current":
    headers = {"If-None-Match": "*", "Content-Type": "application/hal+json"}
    revision = command["configuration"]["expected_active_revision"]
    lease_collection, boot, lease_id = lease.rstrip("/").rsplit("/", 2)
    other_boot = lease_collection + "/" + str(uuid.uuid4()) + "/" + lease_id + "/"
    for target, grant, expected in [
        (other_station, lease, revision),
        (station, lease_collection + "/", revision),
        (station, other_boot, revision),
        (station, lease, str(uuid.uuid4())),
    ]:
        refused_command = {"configuration": dict(
            command["configuration"], targets=[target], maintenance_lease=grant,
            expected_active_revision=expected,
        )}
        attempt = operation.rstrip("/").rsplit("/", 1)[0] + "/" + str(uuid.uuid4()) + "/"
        connection.request("PUT", attempt, json.dumps(refused_command), headers)
        refused = connection.getresponse()
        assert refused.status == 403, (grant, refused.status)
        assert json.loads(refused.read())["error"] == "forbidden"
    other = http.client.HTTPSConnection("localhost", int(port), context=tls, timeout=5)
    try:
        other.request("PUT", operation, json.dumps(command), headers)
        refused = other.getresponse()
        assert refused.status == 403, refused.status
        assert json.loads(refused.read())["error"] == "forbidden"
    finally:
        other.close()
connection.request("PUT", operation, json.dumps(command),
                   {"If-None-Match": "*", "Content-Type": "application/hal+json"})
response = connection.getresponse()
receipt = json.loads(response.read())["receipt"]
assert response.status == 200 and receipt["state"] == "rejected", receipt
assert receipt["outcomes"] == [{"target": station, "outcome": "rejected"}], receipt
connection.request("GET", lease)
still_held = connection.getresponse()
assert still_held.status == 200, still_held.status
assert json.loads(still_held.read())["configuration"]["active"] == (case == "current")
if case == "current":
    assert still_held.getheader("ETag") == tag
    renew = {"op": "replace", "path": "/configuration/ttl_ms", "value": 45000}
    headers = {"If-Match": tag, "Content-Type": "application/json-patch+json"}
    for patch, status, error in [
        (renew, 400, "malformed"),
        ([renew, {"op": "replace", "path": "/configuration/ttl", "value": 45000}],
         422, "invalid_resource"),
        ([renew, {"op": "test", "path": "/configuration/ttl_ms", "value": 30000}],
         409, "conflict"),
    ]:
        connection.request("PATCH", lease, json.dumps(patch), headers)
        refused = connection.getresponse()
        assert refused.status == status, (refused.status, status)
        assert json.loads(refused.read())["error"] == error
    connection.request("GET", lease)
    unchanged = connection.getresponse()
    original = json.loads(unchanged.read())
    assert unchanged.status == 200 and unchanged.getheader("ETag") == tag
    assert original["configuration"] == json.loads(configuration)["configuration"]
    connection.request("PATCH", lease, json.dumps([renew]), headers)
    renewed = connection.getresponse()
    updated = json.loads(renewed.read())
    assert renewed.status == 200 and updated["configuration"]["ttl_ms"] == 45000
    assert updated["meta"]["version"] == original["meta"]["version"] + 1
    connection.request("GET", lease)
    current = connection.getresponse()
    assert current.status == 200 and json.loads(current.read()) == updated
    new_tag = current.getheader("ETag")
    assert new_tag is not None and new_tag != tag
    connection.request("DELETE", lease, headers={"If-Match": new_tag})
    released = connection.getresponse()
    assert released.status == 200, released.status
    assert not json.loads(released.read())["configuration"]["active"]
connection.close()
"#,
        ])
        .arg(client.pki)
        .arg(client.port.to_string())
        .arg(new_lease())
        .arg(request.to_string())
        .arg(station.to_string())
        .arg(other_station.to_string())
        .arg(format!("/api/v1/operations/{}/{}/",
            client.get("/api/v1/operations/").body["boot_id"].as_str().unwrap(),
            rptadv_peer_support::working_files::transaction::new_identity().unwrap()))
        .arg(case)
        .output()
        .unwrap();
        assert!(
            managed.status.success(),
            "{}",
            String::from_utf8_lossy(&managed.stderr)
        );
        assert_eq!(runtime.maintenance_attempts.load(Ordering::Relaxed), 1);
    }
    assert!(runtime.maintenance_replacement.lock().unwrap().is_none());
    let observed = runtime.observed();
    assert_eq!(observed.owners.get(&station), Some(&replacement_generation));
    assert_eq!(observed.active_revision.as_deref(), revision.as_str());

    let created = acquire();
    assert_eq!(created.code, 201, "{}", created.body);
    assert_eq!(created.body["configuration"]["active"], true);
    assert_eq!(created.body["meta"]["generation"], replacement_generation);
    assert_eq!(created.body["meta"]["version"], 1);

    let other_href = other["_links"]["rpt:maintenance"]["href"].as_str().unwrap();
    let other_collection = client.get(other_href);
    assert_eq!(other_collection.code, 200);
    assert_eq!(other_collection.body["_links"]["item"], json!([]));
    let lease_id = lease.trim_end_matches('/').rsplit('/').next().unwrap();
    let other_lease = other_collection.body["_links"]["rpt:lease"]["href"]
        .as_str()
        .unwrap()
        .replace("{lease}", lease_id);
    assert_eq!(client.get(&other_lease).code, 404);
    let other_created = client.send(
        "PUT",
        &other_lease,
        Some(("If-None-Match", "*")),
        Some(&request),
    );
    assert_eq!(other_created.code, 201, "{}", other_created.body);
    assert_eq!(
        other_created.body["configuration"],
        created.body["configuration"]
    );
    assert_eq!(other_created.body["meta"]["generation"], second_generation);

    runtime.observed.lock().unwrap().owners.remove(&station);
    let detached = client.get(&lease);
    assert_eq!(detached.code, 200);
    assert_eq!(detached.body["configuration"]["active"], false);
    assert_eq!(detached.body["meta"], created.body["meta"]);
    assert_eq!(
        client.get(&other_lease).body["meta"],
        other_created.body["meta"]
    );

    let retired = client.edit("DELETE", &port, None);
    assert_eq!(retired.code, 202, "{}", retired.body);
    client.ready();
    assert_eq!(client.get(href).code, 404);
    assert_eq!(client.get(&new_lease()).code, 404);
    let retained = client.get(&lease);
    assert_eq!(retained.code, 200, "{}", retained.body);
    assert_eq!(retained.body["configuration"]["active"], false);
    assert_eq!(
        retained.body["configuration"]["expected_active_revision"],
        revision
    );
    assert_eq!(retained.body["meta"], created.body["meta"]);

    // Three persistent test sessions and two port-specific acquisitions
    // above each left a historical entry in this boot's lease book.
    check_boot_lease_capacity(client, other_href, 5);
}

fn check_boot_lease_capacity(client: &Client<'_>, collection: &str, already_booked: usize) {
    let links = client.get(collection);
    assert_eq!(links.code, 200);
    assert_eq!(links.body["_links"]["item"], json!([]));
    let template = links.body["_links"]["rpt:lease"]["href"].as_str().unwrap();
    let selected = client.get(DESIRED);
    let revision = selected.body["desired_revision"].as_str().unwrap();

    let request = Command::new("python3")
        .args([
            "-c",
            r#"
import http.client
import json
import socket
import ssl
import sys
import time
import uuid
from pathlib import Path

keys, port, collection, template, revision, remaining = sys.argv[1:]
keys = Path(keys)
tls = ssl.create_default_context(cafile=keys / "backend.pem")
tls.load_cert_chain(keys / "cli.pem", keys / "cli.key")
connection = http.client.HTTPSConnection("localhost", int(port), context=tls, timeout=5)
connection.connect()
transport = connection.sock
transport.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

def request(method, path, expected, body=None):
    headers = {}
    if body is not None:
        headers = {"If-None-Match": "*", "Content-Type": "application/hal+json"}
    connection.request(method, path, body, headers)
    response = connection.getresponse()
    doc = json.loads(response.read())
    assert response.status == expected, (method, path, response.status, doc)
    assert connection.sock is transport
    return doc

def lease():
    return template.replace("{lease}", str(uuid.uuid4()))

settings = {"active": True, "ttl_ms": 1, "expected_active_revision": revision}
body = json.dumps({"configuration": settings})
booked = [lease() for _ in range(int(remaining))]
for path in booked:
    request("PUT", path, 201, body)
    # Expiry is measured from admission, which happens before the response.
    time.sleep(0.001)

assert request("GET", collection, 200)["_links"]["item"] == []
for path in (booked[0], booked[-1]):
    record = request("GET", path, 200)["configuration"]
    assert record == dict(settings, active=False), record

settings["ttl_ms"] = 30000
overflow = lease()
refused = request("PUT", overflow, 409, json.dumps({"configuration": settings}))
assert refused["error"] == "conflict", refused
request("GET", overflow, 404)
connection.close()
"#,
        ])
        .arg(client.pki)
        .arg(client.port.to_string())
        .arg(collection)
        .arg(template)
        .arg(revision)
        .arg((1024 - already_booked).to_string())
        .output()
        .unwrap();
    assert!(
        request.status.success(),
        "{}",
        String::from_utf8_lossy(&request.stderr)
    );
}
