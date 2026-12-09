"""Exercise temporary controls only on the product harness's synthetic radio."""

import http.client
import json
import ssl
import subprocess
import sys
import time
import uuid
from pathlib import Path

binary, keys, listener, port, blocked_clear = sys.argv[1:]
keys = Path(keys)
api = "/api/v1"
op_port = port.rstrip("/").split("/")[-1]
url = f"https://localhost:{listener}{api}/"
cli = [
    binary,
    "--url",
    url,
    "--ca",
    str(keys / "backend.pem"),
    "--cert",
    str(keys / "cli.pem"),
    "--key",
    str(keys / "cli.key"),
]
words = [index * 257 for index in range(64)]
actions = [
    {"operation": "get_mixer", "target": "receive"},
    {"operation": "get_mixer", "target": "transmit_a"},
    {"operation": "get_mixer", "target": "transmit_b"},
    {"operation": "read_eeprom"},
    {"operation": "status"},
    {"operation": "active_configuration"},
    {"operation": "set_test_tone", "enabled": True},
    {"operation": "set_ctcss_inhibit", "enabled": True},
    {"operation": "set_subaudible_override", "enabled": True},
    {"operation": "transmit", "keyed": True},
    {"operation": "transmit", "keyed": False},
    {"operation": "set_mixer", "target": "transmit_a", "level": 614},
    {"operation": "get_mixer", "target": "transmit_a"},
    {"operation": "write_eeprom", "words": words},
    {"operation": "save_tuning_eeprom"},
    {"operation": "read_eeprom"},
    {"operation": "clear_manual"},
    {"operation": "get_mixer", "target": "receive"},
]
# A committed RX gain preview owns the physical radio until its author restores it.
preview_read = subprocess.run(
    cli + ["tune", port],
    input=json.dumps(actions[0]) + "\nquit\n",
    text=True,
    check=False,
    capture_output=True,
    timeout=24,
)
assert preview_read.returncode != 0, preview_read.stdout
receipt = json.loads(preview_read.stdout)["receipt"]
assert receipt["state"] == "rejected"
assert receipt["outcomes"] == [{"target": op_port, "outcome": "rejected"}]
print("preview mixer refused", flush=True)
assert sys.stdin.readline() == "restored\n"

session = subprocess.run(
    cli + ["tune", port],
    input="".join(json.dumps(a) + "\n" for a in actions) + "quit\n",
    text=True,
    check=False,
    capture_output=True,
    timeout=24,
)
assert session.returncode == 0, session.stderr
docs = [json.loads(line) for line in session.stdout.splitlines()]
levels = [d["receipt"]["outcomes"][0]["result"]["level"] for d in docs[:3]]
assert levels == [317, 442, 999]
assert docs[3]["receipt"]["outcomes"][0]["result"]["words"] == [0] * 63 + [925]
assert all(d["receipt"]["state"] == "completed" for d in docs[: len(actions)])
assert docs[len(actions) - 6]["receipt"]["outcomes"][0]["result"]["level"] == 614
assert docs[len(actions) - 3]["receipt"]["outcomes"][0]["result"]["words"] == words
cleared, read_after_clear = docs[len(actions) - 2 : len(actions)]
assert cleared["receipt"]["outcomes"] == [{"target": op_port, "outcome": "admitted"}]
assert read_after_clear["receipt"]["outcomes"][0]["result"]["level"] == 317
ctx = ssl.create_default_context(cafile=str(keys / "backend.pem"))
ctx.load_cert_chain(keys / "cli.pem", keys / "cli.key")


def connect():
    return http.client.HTTPSConnection(
        "localhost", int(listener), context=ctx, timeout=7
    )


def request(c, method, path, status, body=None, conditional=None):
    headers = {"Accept": "application/hal+json", "Host": "localhost"}
    if body is not None:
        headers["Content-Type"] = (
            "application/json-patch+json"
            if method == "PATCH"
            else "application/hal+json"
        )
    if conditional:
        headers[conditional[0]] = conditional[1]
    deadline = time.monotonic() + 3
    operation = method == "PUT" and path.startswith(api + "/operations/")
    while True:
        c.request(method, path, json.dumps(body) if body is not None else None, headers)
        out = c.getresponse()
        doc = json.loads(out.read())
        if out.status == status:
            return doc, out.getheader("ETag")
        # A busy writer can defer an operation. Its request identity makes this replay safe.
        assert (
            operation
            and out.status == 503
            and doc.get("error") == "unavailable"
            and time.monotonic() < deadline
        ), (method, path, status, out.status, doc)
        time.sleep(0.02)


one, two = connect(), connect()
for doc, view in zip(docs[4:6], ("status", "effective"), strict=True):
    result = doc["receipt"]["outcomes"][0]["result"]
    assert result == {"href": f"{api}/{view}/ports/{op_port}/"}
    projected, _ = request(one, "GET", result["href"], 200)
    assert projected["_links"]["self"]["href"] == result["href"]

revision = request(one, "GET", api + "/status/active/", 200)[0]["active_revision"]
collection = request(one, "GET", port, 200)[0]["_links"]["rpt:maintenance"]["href"]
template = request(one, "GET", collection, 200)[0]["_links"]["rpt:lease"]["href"]
op = request(one, "GET", api + "/operations/", 200)[0]["_links"]["rpt:request"]["href"]
create = ("If-None-Match", "*")


def maintenance_command(lease, **action):
    return {
        "configuration": {
            "submitted": True,
            "expected_active_revision": revision,
            "targets": [op_port],
            "action": {"action": "radio_maintenance", **action},
            "maintenance_lease": lease,
        }
    }


# Check request admission against an unused lease before any synthetic radio operation.
lease = template.replace("{lease}", str(uuid.uuid4()))
configuration = {"active": True, "expected_active_revision": revision}
body = {"configuration": configuration}
request(one, "PUT", lease, 412, body, ("If-None-Match", '"previous"'))
for override, status in (
    ({"ttl_ms": 0}, 422),
    ({"ttl_ms": 60001}, 422),
    ({"ttl_ms": "30000"}, 422),
    ({"active": False}, 422),
    ({"expected_active_revision": "previous"}, 409),
):
    request(
        one, "PUT", lease, status, {"configuration": configuration | override}, create
    )
request(one, "GET", lease, 404)
lease_collection, _, lease_id = lease.rstrip("/").rsplit("/", 2)
previous_boot = f"{lease_collection}/{uuid.uuid4()}/{lease_id}/"
request(one, "GET", previous_boot, 410)
created, _ = request(one, "PUT", lease, 201, body, create)
assert created["configuration"] == configuration | {"ttl_ms": 30000}
assert created["meta"]["version"] == 1
current, tag = request(one, "GET", lease, 200)
assert tag is not None
# Listings are scoped to the authenticated service, even on a fresh connection.
assert request(two, "GET", collection, 200)[0]["_links"]["item"] == [{"href": lease}]
apache = ssl.create_default_context(cafile=str(keys / "backend.pem"))
apache.load_cert_chain(keys / "apache.pem", keys / "apache.key")
other_actor = http.client.HTTPSConnection(
    "localhost", int(listener), context=apache, timeout=7
)
try:
    assert request(other_actor, "GET", collection, 200)[0]["_links"]["item"] == []
    request(other_actor, "GET", lease, 403)
    attempt = op.replace("{request}", str(uuid.uuid4()))
    command = maintenance_command(lease, operation="get_mixer", target="receive")
    refused, _ = request(other_actor, "PUT", attempt, 403, command, create)
    assert refused["error"] == "forbidden"
    request(one, "GET", attempt, 404)
finally:
    other_actor.close()
assert request(one, "GET", lease, 200) == (current, tag)
request(one, "PUT", lease, 412, body, create)
contender = template.replace("{lease}", str(uuid.uuid4()))
request(one, "PUT", contender, 409, body, create)
request(
    one,
    "PATCH",
    lease,
    409,
    [{"op": "test", "path": "/configuration/ttl_ms", "value": 29999}],
    ("If-Match", tag),
)
assert request(one, "GET", lease, 200) == (current, tag)
request(
    one,
    "PATCH",
    lease,
    409,
    [{"op": "replace", "path": "/configuration/expected_active_revision", "value": "previous"}],
    ("If-Match", tag),
)
assert request(one, "GET", lease, 200) == (current, tag)
cancelled, _ = request(one, "DELETE", lease, 200, conditional=("If-Match", tag))
assert cancelled["configuration"] == configuration | {"active": False, "ttl_ms": 30000}
assert request(one, "GET", collection, 200)[0]["_links"]["item"] == []
terminal, terminal_tag = request(one, "GET", lease, 200)
assert terminal == cancelled and terminal_tag is not None
request(
    one,
    "PATCH",
    lease,
    409,
    [{"op": "replace", "path": "/configuration/active", "value": True}],
    ("If-Match", terminal_tag),
)
assert request(one, "GET", lease, 200) == (terminal, terminal_tag)


# The fixture pauses the writer only after that request passes its first deadline check.
expiring = template.replace("{lease}", str(uuid.uuid4()))
print("renew within deadline", flush=True)
assert sys.stdin.readline() == "renew\n"
request(one, "PUT", expiring, 201, {"configuration": configuration | {"ttl_ms": 1000}}, create)
_, expiring_tag = request(one, "GET", expiring, 200)
assert expiring_tag is not None
request(
    one,
    "PATCH",
    expiring,
    409,
    [{"op": "replace", "path": "/configuration/ttl_ms", "value": 30000}],
    ("If-Match", expiring_tag),
)
expired, _ = request(one, "GET", expiring, 200)
assert expired["configuration"] == configuration | {"active": False, "ttl_ms": 1000}
assert expired["meta"]["version"] == 1
print("renewal was refused after expiry", flush=True)


def maintenance_outcome(connection, lease, **action):
    path = op.replace("{request}", str(uuid.uuid4()))
    command = maintenance_command(lease, **action)
    receipt = request(connection, "PUT", path, 200, command, create)[0]["receipt"]
    (outcome,) = receipt["outcomes"]
    assert outcome["target"] == op_port
    return outcome


# Revoking a lease is immediate even when the radio cannot clear its manual state.
# A successor may acquire a lease, but its first query must wait for physical cleanup.
old = template.replace("{lease}", str(uuid.uuid4()))
successor = template.replace("{lease}", str(uuid.uuid4()))
request(one, "PUT", old, 201, body, create)
assert (
    maintenance_outcome(one, old, operation="set_ctcss_inhibit", enabled=True)[
        "outcome"
    ]
    == "admitted"
)
blocked = Path(blocked_clear)
blocked.touch(exist_ok=False)
try:
    assert (
        maintenance_outcome(one, old, operation="clear_manual")["outcome"]
        == "indeterminate"
    )
    _, tag = request(one, "GET", old, 200)
    request(one, "DELETE", old, 503, conditional=("If-Match", tag))
    assert not request(one, "GET", old, 200)[0]["configuration"]["active"]
    print("manual clear refused", old.rstrip("/").rsplit("/", 1)[-1], flush=True)
    assert sys.stdin.readline() == "resume\n"
    request(two, "PUT", successor, 201, body, create)
    query = {"operation": "get_mixer", "target": "receive"}
    assert maintenance_outcome(two, successor, **query)["outcome"] == "rejected"
    print("cancel during clear", successor.rstrip("/").rsplit("/", 1)[-1], flush=True)
    assert sys.stdin.readline() == "cancelled\n"
finally:
    blocked.unlink(missing_ok=True)
assert not request(two, "GET", successor, 200)[0]["configuration"]["active"]
successor = template.replace("{lease}", str(uuid.uuid4()))
request(two, "PUT", successor, 201, body, create)
assert maintenance_outcome(two, successor, **query) == {
    "target": op_port,
    "outcome": "admitted",
    "result": {"level": 317},
}
for target in ("transmit_a", "transmit_b"):
    assert maintenance_outcome(two, successor, operation="get_mixer", target=target) == {
        "target": op_port,
        "outcome": "indeterminate",
    }
_, tag = request(two, "GET", successor, 200)
request(two, "DELETE", successor, 200, conditional=("If-Match", tag))

# Both a new site revision and a new command generation at the same revision
# retire manual settings without disconnecting this client or replacing the radio.
def reapply():
    _, desired_tag = request(two, "GET", api + "/status/desired/", 200)
    apply = {
        "submitted": True,
        "action": {"action": "apply_configuration"},
        "desired_etag": desired_tag,
    }
    applied, _ = request(
        two, "PUT", op.replace("{request}", str(uuid.uuid4())), 200,
        {"configuration": apply}, create,
    )
    assert applied["receipt"]["state"] == "completed"


for change in ("rename", "reapply"):
    held = template.replace("{lease}", str(uuid.uuid4()))
    cfg = {"configuration": {"active": True, "expected_active_revision": revision}}
    acquired, _ = request(one, "PUT", held, 201, cfg, create)
    outcome = maintenance_outcome(one, held, operation="set_ctcss_inhibit", enabled=True)
    assert outcome == {"target": op_port, "outcome": "admitted"}
    if change == "rename":
        site = api + "/configuration/site/"
        metadata, tag = request(two, "GET", site, 200)
        saved, _ = request(
            two,
            "PUT",
            site,
            202,
            {"configuration": metadata["configuration"] | {"name": "Maintenance handoff"}},
            ("If-Match", tag),
        )
        assert saved["desired_revision"] != revision
        revision = saved["desired_revision"]
    else:
        reapply()

    print(change, flush=True)
    assert sys.stdin.readline() == "cleared\n"
    until = time.monotonic() + 8
    while True:
        health = request(two, "GET", api + "/health/", 200)[0]["status"]
        if health["historical_activation"] == "confirmed" and health["active_revision"] == revision:
            break
        assert time.monotonic() < until, change
        time.sleep(0.02)
    if change == "rename":
        print("previous revision", held.rstrip("/").rsplit("/", 1)[-1], flush=True)
        assert sys.stdin.readline() == "rejected\n"
    assert not request(one, "GET", held, 200)[0]["configuration"]["active"]
    fresh = template.replace("{lease}", str(uuid.uuid4()))
    cfg["configuration"]["expected_active_revision"] = revision
    current, _ = request(one, "PUT", fresh, 201, cfg, create)
    assert current["meta"]["generation"] != acquired["meta"]["generation"]
    if change == "reapply":
        # Keep this lease unused and connected as its command owner is replaced again.
        # Let the physical owner see it before a fresh HTTP read refreshes the lease.
        print("before reapply", fresh.rstrip("/").rsplit("/", 1)[-1], flush=True)
        assert sys.stdin.readline() == "admitted\n"
        reapply()
        print("previous generation", fresh.rstrip("/").rsplit("/", 1)[-1], flush=True)
        assert sys.stdin.readline() == "retired\n"
        assert not request(one, "GET", fresh, 200)[0]["configuration"]["active"]
    _, tag = request(one, "GET", fresh, 200)
    request(one, "DELETE", fresh, 200, conditional=("If-Match", tag))

# Keep the TLS connection open while the controller detects a storage fault.
lease = template.replace("{lease}", str(uuid.uuid4()))
cfg = {"configuration": {"active": True, "expected_active_revision": revision}}
request(one, "PUT", lease, 201, cfg, create)
assert maintenance_outcome(one, lease, operation="status")["outcome"] == "admitted"
print("storage fault", lease.rstrip("/").rsplit("/", 1)[-1], flush=True)
assert sys.stdin.readline() == "inhibited\n"
assert not request(one, "GET", lease, 200)[0]["configuration"]["active"]
reapply()


def wait_for_activation(expected, failure):
    until = time.monotonic() + 8
    while True:
        health = request(two, "GET", api + "/health/", 200)[0]["status"]
        if (
            health["historical_activation"] == "confirmed"
            and health["active_revision"] == expected
        ):
            return
        assert time.monotonic() < until, failure
        time.sleep(0.02)


for ending in ("expiry", "disconnect", "inactive", "disable"):
    lease = template.replace("{lease}", str(uuid.uuid4()))
    cfg = {
        "configuration": {
            "active": True,
            "expected_active_revision": revision,
            "ttl_ms": 30000,
        }
    }
    request(one, "PUT", lease, 428, cfg)
    request(one, "PUT", lease, 201, cfg, create)
    _, tag = request(one, "GET", lease, 200)
    request(two, "DELETE", lease, 403, conditional=("If-Match", tag))
    request(
        one,
        "PATCH",
        lease,
        412,
        [{"op": "replace", "path": "/configuration/ttl_ms", "value": 30000}],
        ("If-Match", '"stale"'),
    )
    request(
        one,
        "PATCH",
        lease,
        200,
        [{"op": "replace", "path": "/configuration/ttl_ms", "value": 30000}],
        ("If-Match", tag),
    )
    command = maintenance_command(lease, operation="transmit", keyed=True)
    attempt = op.replace("{request}", str(uuid.uuid4()))
    request(two, "PUT", attempt, 403, command, create)
    assert (
        request(one, "PUT", attempt, 200, command, create)[0]["receipt"]["state"]
        == "completed"
    )
    assert (
        request(one, "PUT", attempt, 200, command, create)[0]["receipt"]["state"]
        == "completed"
    )
    if ending == "disconnect":
        one.close()
        one = connect()
    elif ending == "disable":
        retiring = blocked.with_suffix(".retiring")
        refused = blocked.with_suffix(".refused")
        retiring.touch(exist_ok=False)
        try:
            _, tag = request(two, "GET", port, 200)
            saved, _ = request(
                two,
                "PUT",
                port,
                202,
                {
                    "configuration": {
                        "name": "Radio",
                        "inherit_from": "site",
                        "enabled": False,
                    }
                },
                ("If-Match", tag),
            )
            until = time.monotonic() + 8
            while not refused.is_file():
                assert time.monotonic() < until, (
                    "provider never received the retiring clear"
                )
                time.sleep(0.02)
            health = request(two, "GET", api + "/health/", 200)[0]["status"]
            assert saved["desired_revision"] != revision
            assert health["active_revision"] == revision
            assert not request(one, "GET", lease, 200)[0]["configuration"]["active"]
        finally:
            retiring.unlink(missing_ok=True)
            refused.unlink(missing_ok=True)
        wait_for_activation(saved["desired_revision"], "disable must confirm after physical clear")
    else:
        _, tag = request(one, "GET", lease, 200)
        leaf, value = ("active", False) if ending == "inactive" else ("ttl_ms", 50)
        request(
            one,
            "PATCH",
            lease,
            200,
            [{"op": "replace", "path": "/configuration/" + leaf, "value": value}],
            ("If-Match", tag),
        )
    until = time.monotonic() + 4
    while request(two, "GET", lease, 200)[0]["configuration"]["active"]:
        assert time.monotonic() < until, "terminal lease must be visible"
        time.sleep(0.02)
    request(
        one, "PUT", op.replace("{request}", str(uuid.uuid4())), 403, command, create
    )

# Give the last physical shutdown its own enabled port and read-only lease.
disabled, tag = request(two, "GET", port, 200)
enabled, _ = request(
    two, "PUT", port, 202,
    {"configuration": disabled["configuration"] | {"enabled": True}},
    ("If-Match", tag),
)
revision = enabled["desired_revision"]
wait_for_activation(revision, "re-enabled port must have an active worker")
lease = template.replace("{lease}", str(uuid.uuid4()))
cfg = {"configuration": {"active": True, "expected_active_revision": revision}}
request(one, "PUT", lease, 201, cfg, create)
assert maintenance_outcome(one, lease, operation="status")["outcome"] == "admitted"
print("worker close", lease.rstrip("/").rsplit("/", 1)[-1], flush=True)
assert sys.stdin.readline() == "worker closed\n"
assert request(one, "GET", lease, 200)[0]["configuration"]["active"]
one.close()
two.close()
print(
    "MAINTENANCE_SESSION cli_queries=true socket_bound=true stale_etag=true replay=true expired=true disconnected=true cancelled=true retired=true"
)
