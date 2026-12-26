"""Independent signed companion media scenario; no production/provider substitutions.

Called only by the separately reviewed loopback-only companion launcher. The
launcher owns normal systemd station/media/speech lifecycle and actual package
identity checks. This scenario owns a disposable station store, mTLS public
operator requests and genuine telemetry completion evidence from the documented
Network Hub backend. Local PCM and PTT are intentionally discarded by that backend;
this case does not claim a physical waveform or PTT observation.
"""
import base64
import io
import json
import math
import os
import pwd
import struct
import select
import socket
import ssl
import sys
from contextlib import contextmanager
import subprocess
import time
import uuid
import wave
from pathlib import Path


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def until(predicate, seconds, message):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = predicate()
        if result:
            return result
        time.sleep(0.025)
    raise TimeoutError(message)


def ordinary_wave():
    data = io.BytesIO()
    rate = 22050
    with wave.open(data, "wb") as wav:
        wav.setparams((1, 2, rate, 0, "NONE", "not compressed"))
        for frequency in (410, 730):
            samples = (
                round(10000 * math.sin(2 * math.pi * frequency * n / rate))
                for n in range(rate // 5)
            )
            wav.writeframes(b"".join(struct.pack("<h", value) for value in samples))
    return data.getvalue()


class StationClient:
    def __init__(self, profile, account, work):
        self.directory = profile.parent
        self.account = account
        self.work = work
        self.profile = json.loads(profile.read_text())
        host, port = self.profile["listen"].rsplit(":", 1)
        require(host == "127.0.0.1" and port.isdecimal() and
                0 < int(port) < 65536, "expected paired local API")
        self.url = f"https://localhost:{port}"

    def command(self, argv, data=None, environment=None):
        return subprocess.run(
            argv, input=data, check=True, capture_output=True, timeout=15,
            cwd=self.work, user=self.account.pw_uid, group=self.account.pw_gid,
            extra_groups=(), env={"PATH": "/usr/sbin:/usr/bin:/sbin:/bin",
                                  "HOME": str(self.work), "LC_ALL": "C.UTF-8",
                                  **(environment or {})},
        ).stdout

    def request(self, method, path, data=None, etag=None, create=False):
        require(path.startswith("/api/v1/") and not path.startswith("//"),
                "expected local management API path")
        args = [
            "/usr/bin/curl", "--silent", "--show-error", "--noproxy", "*",
            "--proto", "=https", "--max-time", "10", "--http1.1",
            "--dump-header", "-", "--request", method, "--header", "Host: localhost",
            "--cacert", str(self.directory / "backend.pem"),
            "--cert", str(self.directory / "cli.pem"),
            "--key", str(self.directory / "cli.key"),
        ]
        if etag is not None:
            args += ["--header", f"If-Match: {etag}"]
        if create:
            args += ["--header", "If-None-Match: *"]
        payload = None
        if data is not None:
            args += ["--header", "Content-Type: application/hal+json",
                     "--data-binary", "@-"]
            payload = json.dumps(data).encode()
        raw = self.command(args + [self.url + path], payload)
        head, body = raw.split(b"\r\n\r\n", 1)
        status, *headers = head.decode().splitlines()
        code = int(status.split()[1])
        fields = {key.lower(): value.strip() for key, value in
                  (line.split(":", 1) for line in headers)}
        return code, fields, json.loads(body) if body else None

    def get(self, path):
        code, headers, body = self.request("GET", path)
        require(code == 200, f"GET {path}: HTTP {code}")
        return headers, body

    def wait_api(self):
        def reachable():
            try:
                return self.get("/api/v1/health/")[1]
            except (subprocess.CalledProcessError, RuntimeError):
                return None
        return until(reachable, 12, "management not ready")

    @contextmanager
    def announcement_observer(self, owner):
        process = subprocess.Popen(
            ["/usr/bin/python3", "-B", str(Path(__file__).resolve()),
             "--observe", str(self.directory), self.profile["listen"], owner],
            cwd=self.work, user=self.account.pw_uid, group=self.account.pw_gid,
            extra_groups=(), stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env={"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C.UTF-8"},
        )
        try:
            require(select.select([process.stdout], [], [], 12)[0],
                    "telemetry observer did not subscribe")
            require(process.stdout.readline() == b"ready\n",
                    "telemetry observer failed to subscribe")
            def finished():
                stdout, stderr = process.communicate(timeout=25)
                require(process.returncode == 0,
                        f"telemetry observer failed: {stderr.decode(errors='replace')}")
                receipt = json.loads(stdout)
                require(receipt["finished"]["phase"] == "finished" and
                        receipt["finished"]["reason"] is None,
                        "announcement did not finish normally")
                return receipt
            yield finished
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)

    def ready(self, revision=None):
        def confirmed():
            status = self.get("/api/v1/health/")[1]["status"]
            if (status["historical_activation"] == "confirmed" and
                    status["desired_revision"] == status["active_revision"] and
                    (revision is None or status["active_revision"] == revision)):
                return status
            return None
        return until(confirmed, 12, "station did not confirm desired revision")

    def apply_initial(self):
        operations = self.get("/api/v1/operations/")[1]
        boot = operations["boot_id"]
        desired = self.get("/api/v1/status/desired/")[0]["etag"]
        code, _, receipt = self.request(
            "PUT", f"/api/v1/operations/{boot}/{uuid.uuid4()}/",
            {"configuration": {"submitted": True,
                               "action": {"action": "apply_configuration"},
                               "desired_etag": desired}}, create=True,
        )
        require(code == 200 and receipt["receipt"]["state"] == "completed",
                "initial selected zero-port site did not apply")
        self.ready()

    def edit(self, method, path, body):
        tag = self.get(path)[0]["etag"]
        code, headers, reply = self.request(method, path, body, tag)
        require(code == (201 if method == "POST" else 202),
                f"{method} {path}: HTTP {code}")
        self.ready(reply.get("desired_revision"))
        return headers, reply

    def put(self, path, fields):
        return self.edit("PUT", path, {"configuration": fields})

    def create(self, collection, key, fields):
        headers, _ = self.edit("POST", collection, {
            "key": key, "configuration": fields,
        })
        return headers["location"]

    def write_fixture(self, path, data):
        # This is a newly created disposable station-owned file, not an
        # installed credential or service file.
        require(path.parent == self.work or path.parent == self.work / "keys",
                "unexpected fixture file location")
        self.command(["/usr/bin/python3", "-c",
                      "import os,sys; f=os.open(sys.argv[1],"
                      "os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600); "
                      "with_open=os.fdopen(f,'wb'); "
                      "with_open.write(sys.stdin.buffer.read()); with_open.close()",
                      str(path)], data)


def provision(client, work):
    store = work / "store"
    keys = work / "keys"
    identity = str(uuid.uuid4())
    for path in (store, keys):
        client.command(["/usr/bin/mkdir", "-m", "700", str(path)])

    for name in ("client", "cli"):
        value = client.command(["/usr/bin/openssl", "x509", "-outform", "DER",
                                "-in", str(client.directory / f"{name}.pem")])
        path = keys / f"rpt-advanced.tls.{name}"
        client.write_fixture(path, value)
        client.command(["/usr/bin/chmod", "400", str(path)])
    # Only a fresh synthetic key for this new fixture store; no production key.
    store_key = keys / "rpt-advanced.aead.example"
    client.write_fixture(store_key, os.urandom(32))
    client.command(["/usr/bin/chmod", "400", str(store_key)])
    client.command(["/usr/bin/chmod", "500", str(keys)])
    # doc/install.md: initialize the protected empty site using its real credential.
    client.command(["/usr/bin/rpt-advanced-store", "init", str(store),
                    identity, "example"], environment={"CREDENTIALS_DIRECTORY": str(keys)})
    document = work / "service.json"
    settings = dict(client.profile, store_path=str(store), store_uuid=identity,
                    write_key_id="example")
    client.write_fixture(document, json.dumps(settings).encode())
    return document, keys


def validate_playback(stage, receipt):
    """Require software playback duration, not a physical waveform witness."""
    started, finished = receipt["started"], receipt["finished"]
    require(started["id"] == finished["id"] and started["phase"] == "playing" and
            finished["phase"] == "finished" and finished["quality"] == "valid" and
            finished["reason"] is None, f"{stage}: mismatched or failed playback")
    samples = int(finished["sample_position"]) - int(started["sample_position"])
    elapsed = receipt["elapsed_seconds"]
    # Network Hub audio advances at actual 48 kHz callback cadence. The WAV is
    # 400 ms at its own 22.05 kHz rate, so its 48 kHz playout must be about
    # 19,200 samples, excluding queue time and allowing two 20 ms blocks.
    if stage in ("file", "upload"):
        require(abs(samples - 19200) <= 1920,
                f"{stage}: wrong software playback duration: {samples} samples")
    else:
        require(4800 <= samples <= 48000 * 15,
                f"{stage}: no sustained decoded speech playback: {samples} samples")
    # Public status delivery is asynchronous; compare observed elapsed time
    # conservatively, not as a precision audio-edge latency measurement.
    require(elapsed >= max(0.0, samples / 48000 - 0.20),
            f"{stage}: playback advanced faster than real elapsed time")
    return samples, elapsed


def observe(directory, listen, owner):
    """Actual read-only status stream, matching the existing mTLS test protocol."""
    require(sorted(os.listdir("/sys/class/net")) == ["lo"], "loopback-only observer")
    host, port = listen.rsplit(":", 1)
    require(host == "127.0.0.1" and port.isdecimal(), "local API required")
    uuid.UUID(owner)
    tls = ssl.create_default_context(cafile=directory / "backend.pem")
    tls.load_cert_chain(directory / "cli.pem", directory / "cli.key")
    with socket.create_connection((host, int(port)), timeout=20) as raw:
        with tls.wrap_socket(raw, server_hostname="localhost") as client:
            nonce = base64.b64encode(os.urandom(16)).decode("ascii")
            request = (
                f"GET /api/v1/status/stream/?port={owner}&topics=telemetry HTTP/1.1\r\n"
                f"Host: localhost:{port}\r\n"
                "Connection: Upgrade\r\nUpgrade: websocket\r\n"
                "Sec-WebSocket-Version: 13\r\n"
                f"Sec-WebSocket-Key: {nonce}\r\n"
                "Sec-WebSocket-Protocol: rptadv.status.v1\r\n\r\n"
            )
            client.sendall(request.encode("ascii"))
            with client.makefile("rb") as incoming:
                require(incoming.readline(4096).startswith(b"HTTP/1.1 101 "),
                        "status stream upgrade refused")
                for _ in range(32):
                    if incoming.readline(4096) == b"\r\n":
                        break
                else:
                    raise RuntimeError("incomplete status handshake")
                playing = {}
                for sequence in range(1, 101):
                    first, length = incoming.read(2)
                    require(first == 0x81 and length < 128, "unexpected status frame")
                    if length in (126, 127):
                        length = int.from_bytes(incoming.read(2 if length == 126 else 8),
                                                "big")
                    require(0 < length <= 4 * 1024 * 1024, "invalid status frame size")
                    frame = json.loads(incoming.read(length))
                    require(frame["seq"] == str(sequence), "status sequence changed")
                    if sequence == 1:
                        require(frame["type"] == "snapshot", "initial status cut missing")
                        print("ready", flush=True)
                        continue
                    require(frame["type"] != "resync_required", "status stream lost events")
                    if frame["type"] != "event" or frame.get("scope") != {"port_id": owner}:
                        continue
                    data = frame["data"]
                    if data.get("category") != "announcement":
                        continue
                    require(frame["kind"] not in ("telemetry.failed", "telemetry.cancelled"),
                            "selected announcement failed or was cancelled")
                    generation = frame["subject"]["generation"]
                    if frame["kind"] == "telemetry.started":
                        require(not playing, "overlapping announcement playback")
                        playing[(data["id"], generation)] = (data, time.monotonic())
                    if frame["kind"] == "telemetry.finished":
                        started, at = playing[(data["id"], generation)]
                        print(json.dumps({
                            "started": started, "finished": data,
                            "generation": generation,
                            "elapsed_seconds": time.monotonic() - at,
                        }), flush=True)
                        return
    raise RuntimeError("missing selected announcement termination")


def run(work, operator_profile, control_runtime, standalone, providers, voice,
        launch_station):
    """Run from the root-owned launcher with its ordinary station-account API client.

    launch_station(document, environment) must be a context manager for the
    actual packaged/target standalone in the normal systemd peer context. It
    must use the real installed media/speech services and validate its clean
    retirement, never synthesize a speech receipt or replace providers.
    """
    work, operator_profile, voice = map(Path, (work, operator_profile, voice))
    require(os.geteuid() == 0 and os.readlink("/proc/self/ns/net") !=
            os.environ["RPTADV_TEST_PARENT_NETNS"], "isolated launcher required")
    require(sorted(os.listdir("/sys/class/net")) == ["lo"], "loopback-only fixture")
    require(voice.is_file() and voice.name == "amy-low.sherpa.onnx" and
            voice.is_absolute(), "real packaged amy-low voice required")
    station = pwd.getpwnam("rpt-advanced")
    require(station.pw_uid != 0 and work.stat().st_uid == station.pw_uid,
            "disposable station-owned workspace required")
    require(subprocess.check_output(["/usr/bin/dpkg-query", "-S",
                                    "/usr/bin/rpt-advanced-store"], text=True).strip() ==
            "rpt-advanced-management: /usr/bin/rpt-advanced-store",
            "expected signed companion stage store package owner")
    client = StationClient(operator_profile, station, work)
    document, keys = provision(client, work)
    wav = ordinary_wave()
    wav_path = work / "ordinary.wav"
    client.write_fixture(wav_path, wav)
    environment = {
        "CREDENTIALS_DIRECTORY": str(keys),
        "RPT_ADVANCED_STATION_RUNTIME_DIRECTORY": str(control_runtime),
    }
    # The ordinary documented Network Hub needs no physical radio or substitute
    # audio/GPIO provider. Its 20 ms software clock advances the real controller.
    with launch_station(document, environment):
        client.wait_api()
        client.apply_initial()
        ports = "/api/v1/configuration/ports/"
        hub = client.create(ports, "companion-hub", {
            "name": "Companion Network Hub", "inherit_from": "site",
            "enabled": False, "factory_profile": "network-hub",
        })
        interface = client.get(hub + "interface/")[1]["configuration"]
        require(interface["audio"]["backend"] == "network_hub",
                "normal Network Hub factory profile not selected")
        client.put(hub + "telemetry/settings/", {"speech": {"voice": str(voice)}})
        client.put(hub, {
            "name": "Companion Network Hub", "inherit_from": "site", "enabled": True,
        })
        owner = hub.rstrip("/").rsplit("/", 1)[-1]
        require(client.ready()["owners"][owner] > 0, "hub owner not active")
        catalogue = hub + "telemetry/announcements/"
        for stage, source in (
            ("file", {"file": str(wav_path)}),
            ("upload", {"file_contents": base64.b64encode(wav).decode()}),
            ("speech", {"speech": {"text": "This is the signed companion test.",
                                   "model": str(voice), "level_db": 0}}),
        ):
            fields = dict(source, enabled=True, timing={"interval_ms": 3000})
            with client.announcement_observer(owner) as finished:
                path = client.create(catalogue, "signed-" + stage, fields)
                receipt = finished()
            samples, elapsed = validate_playback(stage, receipt)
            status = client.ready()
            require(str(status["owners"][owner]) == str(receipt["generation"]),
                    f"{stage} playback did not belong to the active hub generation")
            # End the previous periodic announcement before activating the next.
            client.put(path, dict(fields, enabled=False))
            print(f"COMPANION_MEDIA_{stage.upper()}_NETWORK_HUB_PASS "
                  f"event={receipt['finished']['id']} generation={receipt['generation']} "
                  f"software_samples={samples} elapsed_seconds={elapsed:.3f}",
                  flush=True)
        client.put(hub, {"name": "Companion Network Hub", "inherit_from": "site",
                         "enabled": False})
        require(owner not in client.ready()["owners"], "hub owner did not retire")
    print("COMPANION_MEDIA_NETWORK_HUB_RETIRE_PASS", flush=True)


if __name__ == "__main__":
    require(len(sys.argv) == 5 and sys.argv[1] == "--observe",
            "invoke through the isolated companion launcher")
    observe(Path(sys.argv[2]), sys.argv[3], sys.argv[4])
