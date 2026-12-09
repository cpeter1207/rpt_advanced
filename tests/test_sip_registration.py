"""Independent synthetic SIP/UDP registrar for the registration adapter ABI."""

import ctypes as C
import hashlib
import os
import re
import socket
import sys
import threading
import time
from urllib.parse import quote


class Span(C.Structure):
    _fields_ = [("data", C.c_char_p), ("length", C.c_size_t)]


class Config(C.Structure):
    _fields_ = [
        ("struct_size", C.c_uint32),
        ("expires", C.c_uint32),
        ("generation", C.c_uint64),
    ] + [
        (name, Span)
        for name in (
            "bind",
            "next_hop",
            "registrar",
            "aor",
            "username",
            "password",
        )
    ]


class Status(C.Structure):
    _fields_ = [
        (name, kind)
        for name, kind in (
            ("struct_size", C.c_uint32),
            ("state", C.c_uint32),
            ("generation", C.c_uint64),
            ("sequence", C.c_uint64),
            ("sip_status", C.c_uint32),
            ("accepted_expires", C.c_uint32),
            ("registrations", C.c_uint32),
            ("events_dropped", C.c_uint32),
        )
    ]


PTR = C.c_void_p
CREATE = C.CFUNCTYPE(C.c_int, C.POINTER(Config), C.POINTER(PTR))
SERVICE = C.CFUNCTYPE(C.c_int, PTR, C.c_uint64)
READ = C.CFUNCTYPE(C.c_int, PTR, C.c_uint64, C.POINTER(Status))
ACTION = C.CFUNCTYPE(C.c_int, PTR, C.c_uint64)


class Descriptor(C.Structure):
    _fields_ = [
        ("struct_size", C.c_uint32),
        ("abi_version", C.c_uint32),
        ("capability", C.c_char * 16),
        ("create", CREATE),
        ("service", SERVICE),
        ("next_event", READ),
        ("status", READ),
        ("register", ACTION),
        ("unregister", ACTION),
        ("shutdown", ACTION),
        ("destroy", ACTION),
    ]


IDENTITY = ("synthetic", "synthetic-test-secret")


def aor(identity):
    user = quote(identity[0], safe="-._~")
    return f"sip:{user}@registrar.invalid"


def config(port, identity=IDENTITY):
    result = Config(C.sizeof(Config), 1, 7)
    # The nonresolvable SIP identity must never be confused with routing.
    values = (
        b"127.0.0.1:0",
        f"127.0.0.1:{port}".encode(),
        b"sip:registrar.invalid",
        aor(identity).encode(),
        identity[0].encode(),
        identity[1].encode(),
    )
    for (name, _), value in zip(Config._fields_[3:], values, strict=True):
        setattr(result, name, Span(value, len(value)))
    return result


def digest_ok(header, method, identity=IDENTITY, realm="fixture"):
    # Match only the synthetic credential; never print an auth header on failure.
    fields = {
        key: quoted or token
        for key, quoted, token in re.findall(r'(\w+)=(?:"([^"]*)"|([^, ]+))', header)
    }

    def md5(text):
        return hashlib.md5(text.encode(), usedforsecurity=False).hexdigest()

    first = md5(f"{identity[0]}:{realm}:{identity[1]}")
    last = md5(f"{method}:{fields.get('uri', '')}")
    if fields.get("qop"):
        value = f"{first}:fixture-nonce:{fields['nc']}:{fields['cnonce']}:auth:{last}"
    else:
        value = f"{first}:fixture-nonce:{last}"
    return (
        fields.get("username") == identity[0]
        and fields.get("realm") == realm
        and fields.get("response") == md5(value)
    )


def fixture(api, peer, ctx, mode="success", identity=IDENTITY):
    """Service one native turn then independently answer any loopback requests."""
    assert api.service(ctx, 7) == 0
    time.sleep(0.002)
    try:
        packet, address = peer.recvfrom(65536)
    except BlockingIOError:
        return None
    text = packet.decode("utf-8")
    first, *lines = text.split("\r\n")
    headers = {}
    for line in lines:
        if not line:
            break
        if ":" in line:
            key, value = line.split(":", 1)
            name = key.strip().lower()
            name = {"v": "via", "f": "from", "t": "to", "i": "call-id"}.get(name, name)
            headers[name] = value.strip()
    if first.startswith("OPTIONS "):
        assert first == f"OPTIONS {aor(identity)} SIP/2.0"
        reply = ["SIP/2.0 200 OK"]
        reply.extend(
            f"{name}: {headers[name]}"
            for name in ("via", "from", "to", "call-id", "cseq")
        )
        reply.extend(("Content-Length: 0", "", ""))
        peer.sendto("\r\n".join(reply).encode(), address)
        return headers
    assert first == "REGISTER sip:registrar.invalid SIP/2.0", "SIP authority lost"
    assert aor(identity) in headers["to"]
    auth = headers.get("authorization", "")
    realm = "refresh-fixture" if mode in ("reauth", "refresh-reject") else "fixture"
    valid = auth and digest_ok(auth, "REGISTER", identity, realm)
    if mode == "silent":
        return headers
    code, phrase = (
        (200, "OK")
        if valid and mode not in ("reject", "refresh-reject")
        else (401, "Unauthorized")
    )
    reply = [f"SIP/2.0 {code} {phrase}"]
    for name in ("via", "from", "to", "call-id", "cseq"):
        reply.append(f"{name}: {headers[name]}")
    if code == 401:
        reply.append(
            f'WWW-Authenticate: Digest realm="{realm}", nonce="fixture-nonce", algorithm=MD5, qop="auth"'
        )
    else:
        expiry = "0" if headers.get("expires") == "0" else "4"
        contact = re.sub(r";expires=\d+", "", headers["contact"])
        reply.append(f"Contact: {contact};expires={expiry}")
        reply.append(f"Expires: {expiry}")
    reply.extend(("Content-Length: 0", "", ""))
    peer.sendto("\r\n".join(reply).encode(), address)
    return headers


def snapshot(api, ctx):
    status = Status(struct_size=C.sizeof(Status))
    assert api.status(ctx, 7, C.byref(status)) == 0
    return status


def until(api, peer, ctx, predicate, mode="success", seconds=12, identity=IDENTITY):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        fixture(api, peer, ctx, mode, identity)
        status = snapshot(api, ctx)
        if predicate(status):
            return status
    raise AssertionError(
        f"bounded progress failed: state={status.state}, code={status.sip_status}"
    )


def run(path):
    library = C.CDLL(path)
    symbol = library.rptadv_sip_adapter_descriptor_v2
    symbol.restype = C.POINTER(Descriptor)
    api = symbol().contents
    assert api.struct_size >= C.sizeof(Descriptor)
    assert api.abi_version == 2 and api.capability == b"rptadv.sip"
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as peer:
        peer.bind(("127.0.0.1", 0))
        peer.setblocking(False)
        cfg = config(peer.getsockname()[1])
        ctx = PTR()
        assert api.create(C.byref(cfg), C.byref(ctx)) == 0, "account create unavailable"
        assert api.service(ctx, 8) == -2
        assert api.destroy(ctx, 7) == 1, "live context must retain native lease"
        assert snapshot(api, ctx).state == 0
        for _ in range(20):
            assert fixture(api, peer, ctx) is None, "prepare sent unauthorized REGISTER"
        assert api.register(ctx, 7) == 0
        assert api.register(ctx, 7) == -3
        status = until(api, peer, ctx, lambda s: s.registrations >= 2)
        assert status.state == 2 and status.accepted_expires == 4
        assert api.unregister(ctx, 7) == 0
        until(api, peer, ctx, lambda s: s.state == 4)
        assert api.shutdown(ctx, 7) == 0
        until(api, peer, ctx, lambda s: s.state == 7)
        assert api.destroy(ctx, 7) == 0
    print(
        "PASS independent REGISTER/Digest/accepted-expiry refresh/unregister/shutdown"
    )

    credential_profiles(api)
    reauthenticated_refresh(api)
    reauthenticated_refresh(api, remove=True)
    interrupted_refresh(api)
    failure_cases(api)


def failure_cases(api):
    invalid_inputs(api)
    for mode in ("reject", "silent"):
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as peer:
            peer.bind(("127.0.0.1", 0))
            peer.setblocking(False)
            cfg = config(peer.getsockname()[1])
            ctx = PTR()
            assert api.create(C.byref(cfg), C.byref(ctx)) == 0
            assert api.register(ctx, 7) == 0
            until(api, peer, ctx, lambda status: status.state == 5, mode, seconds=38)
            for _ in range(40):
                assert fixture(api, peer, ctx, mode) is None, (
                    "failed account kept sending"
                )
            assert api.shutdown(ctx, 7) == 0
            until(api, peer, ctx, lambda status: status.state == 7, mode)
            assert api.destroy(ctx, 7) == 0
        print(f"PASS bounded {mode} registration failure and cleanup")


def credential_profiles(api):
    """Existing configuration byte bounds do not impose new ASCII-only secrets."""
    password = ' päss " \\ #;'
    password += "x" * (4096 - len(password.encode()))
    identity = ("é" * 127 + "x", password)
    assert len(identity[0].encode()) == 255 and len(identity[1].encode()) == 4096
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as peer:
        peer.bind(("127.0.0.1", 0))
        peer.setblocking(False)
        cfg = config(peer.getsockname()[1], identity)
        ctx = PTR()
        assert api.create(C.byref(cfg), C.byref(ctx)) == 0, (
            "existing credential profile rejected"
        )
        assert api.register(ctx, 7) == 0
        until(api, peer, ctx, lambda status: status.state == 2, identity=identity)
        assert api.shutdown(ctx, 7) == 0
        until(api, peer, ctx, lambda status: status.state == 7, identity=identity)
        assert api.destroy(ctx, 7) == 0
    print("PASS existing UTF-8 username and literal secret bounds")


def reauthenticated_refresh(api, remove=False):
    """Only an actual changed-realm challenge starts a new authentication deadline."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as peer:
        peer.bind(("127.0.0.1", 0))
        peer.setblocking(False)
        cfg = config(peer.getsockname()[1])
        ctx = PTR()
        assert api.create(C.byref(cfg), C.byref(ctx)) == 0
        assert api.register(ctx, 7) == 0
        assert api.unregister(ctx, 7) == -3, (
            "never-registered authentication cannot remove"
        )
        prior = until(api, peer, ctx, lambda status: status.state == 2)
        pending = until(api, peer, ctx, lambda status: status.state == 1, "reauth")
        assert pending.registrations == prior.registrations
        assert pending.accepted_expires == prior.accepted_expires == 4
        assert pending.sip_status == 401
        if remove:
            assert api.unregister(ctx, 7) == 0, (
                "observed reauthentication rejected removal"
            )
            until(api, peer, ctx, lambda status: status.state == 4, "reauth")
        else:
            until(api, peer, ctx, lambda status: status.registrations == 2, "reauth")
        assert api.shutdown(ctx, 7) == 0
        until(api, peer, ctx, lambda status: status.state == 7, "reauth")
        assert api.destroy(ctx, 7) == 0
    print(
        "PASS removal after observed reauthentication"
        if remove
        else "PASS observed reauthentication preserves accepted binding metadata"
    )


def interrupted_refresh(api):
    """A challenged refresh cannot strand a queued removal in credential wait."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as peer:
        peer.bind(("127.0.0.1", 0))
        peer.setblocking(False)
        cfg = config(peer.getsockname()[1])
        ctx = PTR()
        assert api.create(C.byref(cfg), C.byref(ctx)) == 0
        assert api.register(ctx, 7) == 0
        until(api, peer, ctx, lambda status: status.state == 2)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            request = fixture(api, peer, ctx, "refresh-reject")
            if request and request["cseq"].endswith("REGISTER"):
                break
        else:
            raise AssertionError("automatic refresh never reached registrar")
        # The peer's new-realm challenge is pending delivery to the adapter.
        assert api.unregister(ctx, 7) == 0
        status = until(
            api, peer, ctx, lambda status: status.state == 5, "refresh-reject"
        )
        assert status.sip_status == 401
        assert api.shutdown(ctx, 7) == 0
        until(api, peer, ctx, lambda status: status.state == 7, "refresh-reject")
        assert api.destroy(ctx, 7) == 0
    print("PASS exhausted refresh challenge terminates queued removal and cleans up")


def invalid_inputs(api):
    cfg = config(9)
    ctx = PTR(1)
    assert api.create(None, C.byref(ctx)) == -1 and not ctx
    assert api.create(C.byref(cfg), None) == -1
    for name, value in (
        ("struct_size", 4),
        ("generation", 0),
        ("expires", 0),
        ("expires", 65536),
    ):
        candidate = config(9)
        setattr(candidate, name, value)
        assert api.create(C.byref(candidate), C.byref(ctx)) == -1 and not ctx
    for name, value in (
        ("bind", None),
        ("bind", b""),
        ("bind", b"hostname.invalid:5060"),
        ("next_hop", b"127.0.0.1:0"),
        ("next_hop", b"224.0.0.1:5060"),
        ("next_hop", b"0.0.0.0:5060"),
        ("next_hop", b"[::1]:5060"),
        ("registrar", b"sip:registrar.invalid?Subject=unwanted"),
        ("aor", b"sip:synthetic@registrar.invalid\r\nVia: injected"),
        ("password", b"invalid\0secret"),
        ("password", b"colon:secret"),
        ("password", b"x" * 4097),
        ("username", b"x" * 256),
        ("username", b'quoted"user'),
        ("username", b"back\\slash"),
        ("username", b"colon:user"),
        ("username", b"space user"),
        ("username", b"control\x01user"),
    ):
        candidate = config(9)
        setattr(candidate, name, Span(value, 1 if value is None else len(value)))
        assert api.create(C.byref(candidate), C.byref(ctx)) == -1 and not ctx
    os.environ["TPORT_LOG"] = "1"
    try:
        assert api.create(C.byref(cfg), C.byref(ctx)) == -4 and not ctx
    finally:
        del os.environ["TPORT_LOG"]
    assert api.create(C.byref(cfg), C.byref(ctx)) == 0
    assert api.service(None, 7) == -1
    for operation in (
        api.register,
        api.unregister,
        api.service,
        api.shutdown,
        api.destroy,
    ):
        assert operation(ctx, 8) == -2
    small = Status(struct_size=4)
    assert api.status(ctx, 7, None) == -1
    assert api.status(ctx, 7, C.byref(small)) == -1
    assert api.next_event(ctx, 7, C.byref(small)) == -1
    assert api.unregister(ctx, 7) == -3
    event = Status(struct_size=C.sizeof(Status))
    returned = []
    worker = threading.Thread(
        target=lambda: returned.append(api.status(ctx, 7, C.byref(event)))
    )
    worker.start()
    worker.join()
    assert returned == [-3], "only the creating thread may read native account state"
    assert api.next_event(ctx, 7, C.byref(event)) == 1
    assert api.register(ctx, 7) == 0
    assert api.next_event(ctx, 7, C.byref(event)) == 0
    assert (event.generation, event.state, event.sequence) == (7, 1, 1)
    assert api.next_event(ctx, 7, C.byref(event)) == 1
    close_prepared(api, ctx)
    print("PASS input refusal, preactivation cleanup and generation fences")


def close_prepared(api, ctx):
    """Retire a local account that has sent no registration."""
    assert api.shutdown(ctx, 7) == 0
    assert api.shutdown(ctx, 7) == 0
    for _ in range(1000):
        assert api.service(ctx, 7) == 0
        if snapshot(api, ctx).state == 7:
            break
        time.sleep(0.002)
    assert snapshot(api, ctx).state == 7
    assert api.destroy(ctx, 7) == 0


if __name__ == "__main__":
    run(sys.argv[1])
