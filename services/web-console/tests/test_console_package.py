#!/usr/bin/env python3
"""Check the standalone console Debian package and its nginx static site."""

import argparse
from http.client import HTTPConnection
from os import environ
from pathlib import Path
import re
import socket
import subprocess
from tempfile import TemporaryDirectory
from time import monotonic, sleep


PACKAGE = "rpt-advanced-console"
SHARE = Path("/usr/share") / PACKAGE


def check_package(artifact: Path | None, staging: Path) -> Path:
    """Verify the live or extracted package's runtime metadata and assets."""
    if artifact is None:
        fields = subprocess.check_output(
            [
                "dpkg-query",
                "-W",
                "-f=${Package}\n${Architecture}\n${Depends}\n",
                PACKAGE,
            ],
            text=True,
        ).splitlines()
        share = SHARE
        assert Path("/usr/share/doc/rpt-advanced-doc/index.html").is_file()
    else:
        fields = [
            subprocess.check_output(["dpkg-deb", "-f", artifact, name], text=True).strip()
            for name in ("Package", "Architecture", "Depends")
        ]
        subprocess.run(["dpkg-deb", "-x", artifact, staging], check=True)
        share = staging / SHARE.relative_to("/")
    assert fields == [PACKAGE, "all", "nginx, rpt-advanced-doc"], fields
    assert {path.name for path in (share / "www").iterdir()} == {
        "assets",
        "index.html",
        "licenses.md",
    }
    licenses = (share / "www/licenses.md").read_text()
    for bundled in ("@fluent/bundle", "lucide-react", "react", "react-dom", "scheduler"):
        assert f"## {bundled} - " in licenses, bundled
    assert "GNU GENERAL PUBLIC LICENSE" in licenses
    assert "Version 3, 29 June 2007" in licenses
    assert "TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION" in licenses
    assert "@fluent/bundle upstream notices" in licenses
    if source_url := environ.get("RPT_CONSOLE_SOURCE_URL"):
        assert f"[Download the corresponding source]({source_url})" in licenses
    assert (share / "nginx/separate-console-site.conf").is_file()
    return share


def request(
    endpoint: Path,
    target: str,
    headers: dict[str, str] | None = None,
    *,
    method: str = "GET",
    body: bytes | None = None,
) -> tuple[int, dict[str, str], bytes]:
    """Make an HTTP request on the fixture-only nginx Unix socket."""
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(str(endpoint))
        connection = HTTPConnection("console.example.invalid")
        connection.sock = client
        connection.request(method, target, body=body, headers=headers or {})
        with connection.getresponse() as response:
            return response.status, dict(response.getheaders()), response.read()


def check_nginx(share: Path, work: Path) -> None:
    """Serve the shipped console and its forwarded API over fixture-only sockets."""
    config = work / "nginx.conf"
    endpoint = work / "http.sock"
    upstream = work / "api.sock"
    static = (share / "nginx/console-static.conf").read_text()
    static = static.replace(f"root {SHARE}/www;", f"root {share}/www;")
    manual = work / "manual"
    manual.mkdir()
    static = static.replace("/usr/share/doc/rpt-advanced-doc/", f"{manual}/")
    site = (share / "nginx/separate-console-site.conf").read_text()
    site = "\n".join(line for line in site.splitlines() if not line.lstrip().startswith(("ssl_", "proxy_ssl_")))
    site = site.replace("listen 443 ssl;", f"listen unix:{endpoint};")
    site = site.replace(f"include {SHARE}/nginx/console-static.conf;", static)
    site = site.replace("https://controller-ingress.example.invalid:8444", f"http://unix:{upstream}:")
    config.write_text(
        f"""daemon off;
master_process off;
pid {work}/nginx.pid;
error_log stderr;
events {{ worker_connections 16; }}
http {{
    types {{ text/html html; text/css css; application/javascript js; }}
    access_log off;
    client_body_temp_path {work}/body;
    proxy_temp_path {work}/proxy;
    fastcgi_temp_path {work}/fastcgi;
    uwsgi_temp_path {work}/uwsgi;
    scgi_temp_path {work}/scgi;
    {site}
    server {{
        listen unix:{upstream};
        location = /api/v1/voice-messaging/announcements/ {{
            client_max_body_size 6m;
            return 201 $http_x_csrf_token;
        }}
        location / {{
            default_type application/hal+json;
            return 200 '{{"fixture":true}}';
        }}
    }}
}}
"""
    )
    with subprocess.Popen(["nginx", "-p", work, "-c", config]) as nginx:
        try:
            deadline = monotonic() + 5
            while not endpoint.exists() and nginx.poll() is None:
                assert monotonic() < deadline, "nginx did not start"
                sleep(0.01)
            status, headers, html = request(endpoint, "/?view=diagnostics")
            assert status == 200 and headers["Content-Type"] == "text/html"
            assert headers["Cache-Control"] == "no-cache"
            # Two reproducible builds can produce equally long HTML with the same file timestamp.
            assert "ETag" not in headers, "console HTML cannot use an mtime-and-length cache validator"
            conditional = {"If-Modified-Since": headers["Last-Modified"]}
            status, _, revalidated = request(endpoint, "/?view=diagnostics", conditional)
            assert status == 200 and revalidated == html
            assert b'<meta name="rpt-api-root" content="/api/v1/">' in html

            (manual / "index.html").write_bytes(b"guide")
            chapter = manual / "install.html"
            chapter.write_bytes(b"first")
            assert request(endpoint, "/help/")[2] == b"guide"
            status, headers, contents = request(endpoint, "/help/install.html")
            assert status == 200 and contents == b"first" and "ETag" not in headers
            chapter.write_bytes(b"later")
            status, _, contents = request(endpoint, "/help/install.html",
                                          {"If-Modified-Since": headers["Last-Modified"]})
            assert status == 200 and contents == b"later"
            assert request(endpoint, "/help/absent.html")[0] == 404

            assets = re.findall(rb'(?:src|href)="\./(assets/[^"/]+)"', html)
            assert {Path(asset.decode()).suffix for asset in assets} == {".js", ".css"}
            for asset in assets:
                name = asset.decode()
                status, headers, contents = request(endpoint, "/" + name)
                assert status == 200 and contents == (share / "www" / name).read_bytes()
                assert headers["Cache-Control"] == "max-age=31536000"
                media_type = "css" if name.endswith(".css") else "javascript"
                assert headers["Content-Type"].endswith("/" + media_type)

            status, headers, contents = request(endpoint, "/api/v1/")
            assert status == 200 and contents == b'{"fixture":true}'
            assert headers["Content-Type"] == "application/hal+json"
            assert request(endpoint, "/assets/missing.js")[0] == 404
            assert request(endpoint, "/node_modules/react/package.json")[0] == 404
            announcement = "/api/v1/voice-messaging/announcements/"
            clip = b'{"pcm_s16le_48000":"' + b"A" * 5_760_000 + b'"}'
            status, _, contents = request(
                endpoint, announcement, {"Content-Type": "application/json", "X-CSRF-Token": "fixture-token"},
                method="POST", body=clip,
            )
            assert status == 201 and contents == b"fixture-token", status
            for nearby in ("/api/v1/voice-messaging/deposits/", announcement + "other/", "/oauth2/callback"):
                assert request(endpoint, nearby, {"Content-Length": str(len(clip))}, method="POST")[0] == 413
            assert request(endpoint, announcement, {"Content-Length": str(6 * 1024 * 1024 + 1)},
                           method="POST")[0] == 413
        finally:
            nginx.terminate()
            nginx.wait(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("artifact", nargs="?", type=Path)
    source.add_argument("--installed", action="store_true")
    args = parser.parse_args()
    with TemporaryDirectory(prefix="rpt-console-") as directory:
        work = Path(directory)
        check_nginx(check_package(args.artifact, work / "stage"), work)
    print("Console Debian metadata and nginx static ingress passed")
