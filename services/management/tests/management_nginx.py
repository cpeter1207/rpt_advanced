# SPDX-License-Identifier: GPL-2.0-or-later
"""Replay the installed nginx routes against disposable OAuth and mTLS peers."""

import argparse
import contextlib
import http.client
import http.server
import json
import re
import socket
import ssl
import subprocess
import tempfile
import threading
import time
from pathlib import Path

ROOT = "/api/v1/management/"
USER = "operator+aa338338-b1ca-4f1e-a9d9-3c2c508bdb93"
SESSION = {"Cookie": "session=valid"}
MACHINE = {"Authorization": "Bearer rptadv_abc"}
ORIGIN = "https://console.example.invalid"
ISSUER = "https://issuer.example.invalid/oidc"


def certificates(root):
    """Share the controller fixture and the management listener's pinned leaf."""
    subprocess.run(
        ["sh", Path(__file__).with_name("https-pki.sh"), root],
        check=True,
        capture_output=True,
        timeout=20,
    )
    for target, source in (
        ("appliance-ca.pem", "backend.pem"),
        ("management-ca.pem", "backend.pem"),
        ("management-client.pem", "cli.pem"),
        ("management-client.key", "cli.key"),
        ("appliance-client.pem", "nginx.pem"),
        ("appliance-client.key", "nginx.key"),
    ):
        (root / target).symlink_to(root / source)


class Backend(http.server.BaseHTTPRequestHandler):
    """Only the dedicated mTLS proxy may reach the management side."""

    def log_message(self, *args):
        pass

    def do_GET(self):
        headers = {k.lower(): v for k, v in self.headers.items()}
        body = self.rfile.read(int(headers.get("content-length", 0)))
        if self.connection.getpeercert(True) != self.server.proxy:
            self.send_error(403)
            return
        self.send_response(200)
        self.send_header("Set-Cookie", "untrusted=value")
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("ETag", '"verified"')
        self.end_headers()
        self.wfile.write(json.dumps([self.path, headers, len(body)]).encode())

    do_PUT = do_PATCH = do_GET


@contextlib.contextmanager
def backend(root):
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Backend)
    with server:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(root / "appliance.pem", root / "appliance.key")
        context.load_verify_locations(root / "client.pem")
        context.verify_mode = ssl.CERT_REQUIRED
        server.proxy = (root / "nginx.der").read_bytes()
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            yield server.server_port, context
        finally:
            server.shutdown()
            thread.join()


def configure(root, args, port, auth, closed, upstream):
    """Isolate the shipped API locations as in controller tests/fixtures/https-nginx-controller.conf."""
    controller = args.controller_root / "usr/share/rpt-advanced/nginx"
    management = args.stage / "usr/share/rpt-advanced-management/nginx"
    for directory, names in [
        (
            controller,
            ("controller-http", "controller-server", "controller-api-location"),
        ),
        (management, ("http", "server")),
    ]:
        for name in names:
            file = name + ".conf"
            snippet = (directory / file).read_text()
            for old, new in (
                ("/usr/share/rpt-advanced/nginx", root),
                ("/etc/rpt-advanced/nginx", root),
                ("127.0.0.1:4180", f"127.0.0.1:{auth}"),
                ("127.0.0.1:8443", f"127.0.0.1:{closed}"),
                ("127.0.0.1:8445", f"127.0.0.1:{upstream}"),
            ):
                snippet = snippet.replace(old, str(new))
            (root / file).write_text(snippet)
    (root / "nginx.conf").write_text(f"""
daemon off;
master_process off;
pid {root}/nginx.pid;
error_log stderr crit;
events {{ worker_connections 64; }}
http {{
    access_log off;
    client_body_temp_path {root}/body;
    proxy_temp_path {root}/proxy;
    fastcgi_temp_path {root}/fcgi;
    scgi_temp_path {root}/scgi;
    uwsgi_temp_path {root}/uwsgi;
    include {root}/controller-http.conf;
    include {root}/http.conf;
    server {{
        listen 127.0.0.1:{port} ssl;
        ssl_certificate {root}/server.pem;
        ssl_certificate_key {root}/server.key;
        set $rpt_browser_host console.example.invalid;
        set $rpt_browser_origin {ORIGIN};
        set $rpt_oidc_issuer {ISSUER};
        include {root}/controller-server.conf;
        include {root}/server.conf;
    }}
    server {{
        listen 127.0.0.1:{auth};
        location = /oauth2/auth {{
            if ($http_authorization != "") {{ return 403; }}
            if ($http_x_rpt_advanced_oidc_subject != "") {{ return 403; }}
            if ($http_cookie !~ "(^|; )session=valid(;|$)") {{ return 401; }}
            add_header X-Auth-Request-User subject always;
            add_header X-Auth-Request-Email {USER}@rpt-advanced.invalid always;
            return 202;
        }}
    }}
}}
""")


def exercise(port, root, backend_context, credential):
    tls = ssl.create_default_context(cafile=root / "appliance-ca.pem")

    def request(expected, path=ROOT, headers=None, method="GET", body=None):
        conn = http.client.HTTPSConnection("localhost", port, context=tls, timeout=5)
        with contextlib.closing(conn):
            conn.request(
                method,
                path,
                body,
                {"Host": "console.example.invalid", **(headers or {})},
            )
            reply = conn.getresponse()
            data = reply.read()
            assert reply.status == expected, (method, path, reply.status, expected)
            if expected == 200:
                assert not reply.getheader("Access-Control-Allow-Origin")
                assert reply.getheader("ETag") == '"verified"'
                return reply.getheader("Set-Cookie"), json.loads(data)

    if credential != "appliance-client":
        request(403 if credential == "management-client" else 502, headers=SESSION)
        return
    request(502, "/api/v1/", SESSION)
    request(401, headers=MACHINE)
    request(401, ROOT + "health/")
    request(401, ROOT + "openapi.json", MACHINE)
    request(401, ROOT + "operations/", MACHINE)
    request(401, ROOT + "logs/", MACHINE)
    request(
        403,
        ROOT + "logs/?path=YWJj",
        {**SESSION, "Origin": "https://other.example.invalid"},
    )
    request(403, headers={**SESSION, "Origin": "https://other.example.invalid"})
    request(421, headers={**SESSION, "Host": "other.example.invalid"})
    supplied = {
        **SESSION,
        **MACHINE,
        "X-Rpt-Advanced-Oidc-Subject": "forged",
        "X-Rpt-Advanced-Oidc-Issuer": "forged",
        "X-Rpt-Advanced-Linux-Username": "forged",
        "X-Auth-Request-User": "forged",
    }
    cookie, (path, headers, length) = request(200, headers=supplied)
    assert (path, length) == (ROOT, 0)
    assert headers["host"] == "localhost:8445"
    assert headers["x-rpt-advanced-oidc-subject"] == "subject"
    assert headers["x-rpt-advanced-oidc-issuer"] == ISSUER
    assert headers["x-rpt-advanced-linux-username"] == USER
    assert not headers.keys() & {"authorization", "cookie", "x-auth-request-user"}
    token = re.fullmatch(
        r"__Host-rpt-csrf=([0-9a-f]{32}); Path=/; Secure; SameSite=Strict", cookie
    ).group(1)
    session = {"Cookie": f"session=valid; __Host-rpt-csrf={token}"}
    assert request(200, headers=session)[0] is None
    cursor = ROOT + "packages/?cursor=abc%2F123"
    assert request(200, cursor, SESSION)[1][0] == cursor
    chunk = ROOT + "logs/?path=YXB0L2hpc3RvcnkubG9n&at=123.2000000-1048576"
    assert request(200, chunk, SESSION)[1][0] == chunk
    op = ROOT + "operations/"
    write = {**session, "Origin": ORIGIN, "Content-Type": "application/hal+json"}
    request(403, op, {**write, **MACHINE}, "PUT", b"{}")
    write.update({"X-CSRF-Token": token, "If-None-Match": "*"})
    request(403, op, {**write, "Origin": ""}, "PUT", b"{}")
    request(415, op, {**write, "Content-Type": "text/plain"}, "PUT", b"{}")
    request(405, op, write, "DELETE")
    request(415, op, {**write, "Content-Encoding": "gzip"}, "PUT", b"{}")
    request(403, op, {**write, "X-CSRF-Token": "f" * 32}, "PUT", b"{}")
    request(413, op, write, "PUT", b"x" * 65537)
    _, (_, headers, length) = request(200, op, write, "PUT", b"x" * 65536)
    assert headers["if-none-match"] == "*" and length == 65536
    patch = {
        **session,
        "Origin": ORIGIN,
        "Content-Type": "application/json-patch+json",
        "X-CSRF-Token": token,
        "If-Match": '"v1"',
    }
    _, (_, headers, length) = request(200, op, patch, "PATCH", [b"[", b"]"])
    assert headers["if-match"] == '"v1"' and length == 2
    assert "transfer-encoding" not in headers
    backend_context.load_cert_chain(root / "server.pem", root / "server.key")
    request(502, headers=SESSION)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage", type=Path, default=Path("packaging/root"))
    parser.add_argument("--controller-root", type=Path, default=Path("/"))
    parser.add_argument("--nginx", default="/usr/sbin/nginx")
    args = parser.parse_args()
    with (
        tempfile.TemporaryDirectory(prefix="management-nginx-") as tmp,
        contextlib.ExitStack() as stack,
    ):
        root = Path(tmp)
        certificates(root)
        upstream, context = stack.enter_context(backend(root))
        # Reserve the controller's port without listening. Release the other
        # two sockets immediately before launching each isolated test site.
        closed = stack.enter_context(socket.socket())
        closed.bind(("127.0.0.1", 0))
        for credential in (
            "",
            "wrong",
            "stranger",
            "expired",
            "management-client",
            "appliance-client",
        ):
            with socket.socket() as site, socket.socket() as auth:
                site.bind(("127.0.0.1", 0))
                auth.bind(("127.0.0.1", 0))
                port = site.getsockname()[1]
                configure(
                    root,
                    args,
                    port,
                    auth.getsockname()[1],
                    closed.getsockname()[1],
                    upstream,
                )
            snippet = root / "server.conf"
            original = snippet.read_text()
            if credential:
                snippet.write_text(original.replace("appliance-client", credential))
            else:
                snippet.write_text(
                    "\n".join(
                        line
                        for line in original.splitlines()
                        if "proxy_ssl_certificate" not in line
                    )
                )
            command = [
                Path(args.nginx).resolve(),
                "-e",
                "stderr",
                "-p",
                tmp,
                "-c",
                root / "nginx.conf",
            ]
            with subprocess.Popen(command) as process:
                try:
                    for _ in range(120):
                        if process.poll() is not None:
                            raise AssertionError("nginx exited during startup")
                        if (root / "nginx.pid").exists():
                            break
                        time.sleep(0.025)
                    exercise(port, root, context, credential)
                finally:
                    process.terminate()
                    process.wait(timeout=5)


if __name__ == "__main__":
    main()
