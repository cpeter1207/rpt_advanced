#!/usr/bin/python3
"""Privilege-separated Linux account operations and one PAM assertion endpoint."""
import hmac
import grp
from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import pwd
import re
import secrets
import socket
import socketserver
import struct
import subprocess
import tempfile
from threading import Lock, Thread
from time import monotonic
from urllib.parse import parse_qs, urlencode, urlsplit

LOGIN = re.compile(r"[a-z_][a-z0-9_-]{0,31}")
PAM_SERVICE = "rpt-advanced-console"
PAM_DOMAIN = "rpt-advanced.invalid"
MAX_REQUEST = 4096
MIN_UID = 1000
MAX_UID = 60000
MAX_REGISTRY = 1024 * 1024
PRIVILEGED = {"root", "sudo", "adm", "wheel", "docker", "lxd", "disk", "shadow"}


class AccountError(Exception):
    """A value-free operation failure."""


def lookup(name):
    try:
        return pwd.getpwnam(name)
    except KeyError:
        return None


def has_root_role(name, primary):
    return any(grp.getgrgid(gid).gr_name in PRIVILEGED for gid in os.getgrouplist(name, primary))


def ordinary(row):
    return row is not None and MIN_UID <= row.pw_uid < MAX_UID


def command(program, args, body=None):
    subprocess.run(
        ["/usr/sbin/" + program, *args],
        input=body,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        cwd="/",
        env={"PATH": "/usr/sbin:/usr/bin", "LANG": "C.UTF-8"},
        timeout=10,
        check=True,
    )


class Accounts:
    def __init__(self, directory, owners):
        self.directory = directory
        self.path = directory / "managed.json"
        self.owners = frozenset(owners)
        self.lock = Lock()

    def roster(self):
        try:
            with self.path.open("rb") as source:
                data = source.read(MAX_REGISTRY + 1)
        except FileNotFoundError:
            return {}
        rows = json.loads(data) if len(data) <= MAX_REGISTRY else None
        if not isinstance(rows, dict) or any(
            LOGIN.fullmatch(name) is None or type(uid) is not int or not MIN_UID <= uid < MAX_UID
            for name, uid in rows.items()
        ):
            raise AccountError("unavailable")
        return rows

    def save(self, rows):
        data = json.dumps(rows, sort_keys=True).encode()
        if len(data) > MAX_REGISTRY:
            raise AccountError("unavailable")
        filename = None
        try:
            with tempfile.NamedTemporaryFile(dir=self.directory, prefix=".accounts-", delete=False) as target:
                filename = target.name
                target.write(data)
                target.flush()
                os.fsync(target.fileno())
            os.replace(filename, self.path)
            directory = os.open(self.directory, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
        finally:
            if filename is not None:
                Path(filename).unlink(missing_ok=True)

    def record(self, name, roster):
        row = lookup(name)
        if not ordinary(row):
            return None
        if name in self.owners:
            return {"username": name, "managed": False}
        if roster.get(name) == row.pw_uid and not has_root_role(name, row.pw_gid):
            return {"username": name, "managed": True}
        return None

    def perform(self, data):
        fields = {
            "list": {"op"},
            "get": {"op", "username"},
            "create": {"op", "username", "password"},
            "password": {"op", "username", "password"},
            "delete": {"op", "username"},
        }
        if not isinstance(data, dict) or not isinstance(data.get("op"), str):
            raise AccountError("invalid")
        operation = data["op"]
        if fields.get(operation) != data.keys():
            raise AccountError("invalid")
        name = data.get("username")
        if operation != "list" and (not isinstance(name, str) or LOGIN.fullmatch(name) is None):
            raise AccountError("invalid")
        password = data.get("password")
        if operation in {"create", "password"} and not valid_password(password):
            raise AccountError("invalid")
        with self.lock:
            rows = self.roster()
            if operation == "list":
                return [row for name in sorted(rows.keys() | self.owners) if (row := self.record(name, rows))]
            record = self.record(name, rows)
            if operation == "get":
                if record is None:
                    raise AccountError("missing")
                return record
            if operation == "create":
                return self.create(name, password, rows)
            if record is None or not record["managed"]:
                raise AccountError("protected")
            if operation == "password":
                set_password(name, password)
                return record
            command("userdel", ["--", name])
            rows.pop(name)
            self.save(rows)
            return {"deleted": True}

    def create(self, name, password, rows):
        if name in self.owners or lookup(name) is not None:
            raise AccountError("exists")
        command("useradd", ["--create-home", "--user-group", "--shell", "/bin/bash", "--", name])
        try:
            row = lookup(name)
            if not ordinary(row) or has_root_role(name, row.pw_gid):
                raise AccountError("unavailable")
            set_password(name, password)
            rows[name] = row.pw_uid
            self.save(rows)
        except (AccountError, OSError, subprocess.SubprocessError):
            command("userdel", ["--", name])
            raise
        return {"username": name, "managed": True}

    def authenticate(self, name, password):
        import pamela

        if LOGIN.fullmatch(name) is None or not valid_password(password):
            return False
        try:
            self.perform({"op": "get", "username": name})
            pamela.authenticate(name, password, service=PAM_SERVICE)
            pamela.check_account(name, service=PAM_SERVICE)
        except (pamela.PAMError, AccountError):
            return False
        return True


def valid_password(password):
    return isinstance(password, str) and 0 < len(password.encode()) <= 512 and not any(
        character in password for character in "\x00\r\n"
    )


def set_password(name, password):
    command("chpasswd", [], f"{name}:{password}\n".encode())


def peer_uid(connection):
    credentials = connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
    return struct.unpack("3i", credentials)[1]


class LocalServer(socketserver.UnixStreamServer):
    def __init__(self, path, handler, account, caller):
        self.accounts = account
        self.caller = caller.pw_uid
        path.unlink(missing_ok=True)
        super().__init__(str(path), handler)
        os.chown(path, 0, caller.pw_gid)
        path.chmod(0o660)

    def verify_request(self, request, _address):
        request.settimeout(3)
        return peer_uid(request) == self.caller


class AccountRequest(socketserver.StreamRequestHandler):
    def handle(self):
        try:
            body = self.rfile.read(MAX_REQUEST + 1)
            if len(body) > MAX_REQUEST:
                raise AccountError("invalid")
            result = {"result": self.server.accounts.perform(json.loads(body))}
        except AccountError as error:
            result = {"error": str(error)}
        except (UnicodeError, ValueError):
            result = {"error": "invalid"}
        except (OSError, subprocess.SubprocessError):
            result = {"error": "unavailable"}
        self.wfile.write(json.dumps(result).encode())


CALLBACK = "/oidc/callback/pam"
CSRF = "__Host-rpt-pam-csrf"
PROOF = "__Host-rpt-pam-proof"
OPAQUE = re.compile(r"[A-Za-z0-9_-]{43}")
STATE = re.compile(r"[A-Za-z0-9._~-]{1,512}")


class Proofs:
    def __init__(self):
        self.items = {}

    def create(self, state, name):
        now = monotonic()
        self.items = {key: proof for key, proof in self.items.items() if proof[2] > now}
        if len(self.items) >= 256:
            raise AccountError("unavailable")
        token = secrets.token_urlsafe(32)
        self.items[token] = state, name, now + 30
        return token

    def take(self, token, state):
        row = self.items.get(token)
        if row is None or row[0] != state or row[2] <= monotonic():
            return None
        del self.items[token]
        return row[1]


def cookie(headers, key):
    values = headers.get_all("Cookie", [])
    if len(values) != 1:
        return None
    pairs = [part.strip().partition("=") for part in values[0].split(";")]
    matches = [value for name, sep, value in pairs if name == key and sep]
    return matches[0] if len(matches) == 1 and OPAQUE.fullmatch(matches[0]) else None


def set_cookie(key, value, age):
    return f"{key}={value}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={age}"


def form_body(state, token, rejected):
    warning = '<p role="alert">Linux username or password was rejected.</p>' if rejected else ""
    return f"""<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Repeater sign-in</title></head>
<body><main>
<h1>Repeater sign-in</h1>
{warning}
<form method="post" action="{CALLBACK}?{urlencode({"state": state})}">
<p><label>Linux username <input name="username" autocomplete="username" required></label></p>
<p><label>Password <input type="password" name="password" autocomplete="current-password" required></label></p>
<input type="hidden" name="csrf" value="{token}">
<button type="submit">Sign in</button>
</form></main></body></html>
""".encode()


class PamRequest(BaseHTTPRequestHandler):
    def prepare(self, status, *, referrer_policy="no-referrer"):
        self.send_response(status)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", referrer_policy)
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Content-Security-Policy", "default-src 'none'; form-action 'self'; frame-ancestors 'none'")

    def state(self):
        path = urlsplit(self.path)
        params = parse_qs(path.query, max_num_fields=1)
        states = params.get("state", [])
        if path.path == CALLBACK and len(states) == 1 and STATE.fullmatch(states[0]):
            return states[0]
        return None

    def show(self, state, rejected=False):
        token = secrets.token_urlsafe(32)
        body = form_body(state, token, rejected)
        # Preserve the form POST Origin without sending the sign-in URL or state.
        self.prepare(200, referrer_policy="strict-origin")
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Set-Cookie", set_cookie(CSRF, token, 300))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):  # noqa: N802 - standard HTTP method dispatch
        if self.path == "/authenticate":
            state = self.headers.get("X-Rpt-Pam-State", "")
            token = cookie(self.headers, PROOF)
            name = self.server.proofs.take(token, state) if token else None
            self.prepare(204 if name else 401)
            if name:
                self.send_header("X-Rpt-Pam-Identity", f"{name}@{PAM_DOMAIN}")
            self.end_headers()
            return
        try:
            state = self.state()
        except ValueError:
            state = None
        if state is None:
            self.send_error(400)
            return
        self.show(state)

    def do_POST(self):  # noqa: N802 - standard HTTP method dispatch
        try:
            state = self.state()
            length = int(self.headers.get("Content-Length", ""))
            if state is None or not 0 < length <= MAX_REQUEST or (
                self.headers.get_content_type() != "application/x-www-form-urlencoded"
            ):
                raise ValueError
            fields = parse_qs(
                self.rfile.read(length).decode(), keep_blank_values=True, max_num_fields=3
            )
            if fields.keys() != {"username", "password", "csrf"} or any(
                len(values) != 1 for values in fields.values()
            ):
                raise ValueError
            token = cookie(self.headers, CSRF)
            provided = fields["csrf"][0]
            if token is None or OPAQUE.fullmatch(provided) is None or not hmac.compare_digest(token, provided):
                self.send_error(403)
                return
        except ValueError:
            self.send_error(400)
            return
        name, password = fields["username"][0], fields["password"][0]
        try:
            if not self.server.accounts.authenticate(name, password):
                self.show(state, rejected=True)
                return
            proof = self.server.proofs.create(state, name)
        except (AccountError, OSError, ValueError):
            self.send_error(503)
            return
        self.prepare(303)
        self.send_header("Location", f"{CALLBACK}/complete?{urlencode({'state': state})}")
        self.send_header("Set-Cookie", set_cookie(CSRF, "", 0))
        self.send_header("Set-Cookie", set_cookie(PROOF, proof, 30))
        self.end_headers()

    def log_message(self, _format, *_args):
        return

def main():
    if not os.geteuid() == 0:
        raise SystemExit("account helper must run under systemd")
    owners = os.environ.get("RPT_ADVANCED_ACCOUNT_OWNERS", "").split()
    if not owners or any(not LOGIN.fullmatch(name) or not ordinary(lookup(name)) for name in owners):
        raise SystemExit("configure an existing ordinary Linux account as the protected owner")
    state = Path(os.environ["STATE_DIRECTORY"])
    runtime = Path(os.environ["RUNTIME_DIRECTORY"])
    accounts = Accounts(state, owners)
    nginx = pwd.getpwnam(os.environ.get("RPT_ADVANCED_PAM_CALLER", "www-data"))
    controller = pwd.getpwnam("rpt-advanced")
    with LocalServer(runtime / "pam.sock", PamRequest, accounts, nginx) as pam:
        pam.proofs = Proofs()
        with LocalServer(runtime / "admin.sock", AccountRequest, accounts, controller) as admin:
            Thread(target=pam.serve_forever, daemon=True).start()
            admin.serve_forever()


if __name__ == "__main__":
    main()
