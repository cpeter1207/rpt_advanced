"""Read authenticated fixture status, optionally watching for browser revocation."""

import base64
import json
import os
import socket
import ssl
import sys
from pathlib import Path


def first_status_frame(
    keys: Path,
    port: int,
    target: str,
    meter_chain: str | None = None,
    watch_user: str | None = None,
) -> dict:
    tls = ssl.create_default_context(cafile=keys / "backend.pem")
    service = "nginx" if watch_user else "cli"
    tls.load_cert_chain(keys / f"{service}.pem", keys / f"{service}.key")
    identity = ""
    if watch_user:
        identity = (
            "Origin: https://console.local\r\n"
            "X-Rpt-Advanced-Oidc-Issuer: https://fixture.local/realms/test\r\n"
            "X-Rpt-Advanced-Oidc-Subject: console-departing\r\n"
            f"X-Rpt-Advanced-Linux-Username: {watch_user}\r\n"
        )
    with (
        socket.create_connection(("127.0.0.1", port), timeout=5) as raw,
        tls.wrap_socket(raw, server_hostname="localhost") as client,
    ):
        nonce = base64.b64encode(os.urandom(16)).decode("ascii")
        client.sendall(
            (
                f"GET {target} HTTP/1.1\r\n"
                f"Host: localhost:{port}\r\n"
                f"{identity}"
                "Connection: Upgrade\r\n"
                "Upgrade: websocket\r\n"
                "Sec-WebSocket-Version: 13\r\n"
                f"Sec-WebSocket-Key: {nonce}\r\n"
                "Sec-WebSocket-Protocol: rptadv.status.v1\r\n\r\n"
            ).encode("ascii")
        )
        with client.makefile("rb") as source:
            status = source.readline(4096)
            assert status.startswith(b"HTTP/1.1 101 "), status
            for _ in range(32):
                if source.readline(4096) == b"\r\n":
                    break
            for sequence in range(1, 101):
                first, length = source.read(2)
                if watch_user and first == 0x88:
                    assert sequence > 1 and length <= 125
                    assert source.read(length) == b"\x03\xe9publisher_stopped"
                    return {"closed": True}
                assert first == 0x81 and length < 128
                if length in (126, 127):
                    length = int.from_bytes(
                        source.read(2 if length == 126 else 8), "big"
                    )
                assert 0 < length <= 4 * 1024 * 1024
                frame = json.loads(source.read(length))
                assert frame["seq"] == str(sequence)
                if watch_user:
                    if sequence == 1:
                        assert frame["type"] == "snapshot"
                        print("ready", flush=True)
                    continue
                if meter_chain is None:
                    return frame
                if frame["type"] != "meters":
                    continue
                for meter in frame["data"]:
                    correlation = meter.get("media_correlation", {})
                    if (
                        meter["chain_id"] == meter_chain
                        and correlation.get("quality") == "valid"
                    ):
                        return meter
    raise AssertionError("no current correlated meter in the fixture stream")


if __name__ == "__main__":
    print(
        json.dumps(
            first_status_frame(Path(sys.argv[1]), int(sys.argv[2]), *sys.argv[3:])
        )
    )
