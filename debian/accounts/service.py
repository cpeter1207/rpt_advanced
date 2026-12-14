#!/usr/bin/python3
"""Privilege-separated Linux account, appliance access, and PAM endpoints."""
import base64
import grp
import hashlib
import hmac
import json
import os
import pwd
import re
import secrets
import socket
import socketserver
import struct
import subprocess
import tempfile
import unicodedata
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler
from pathlib import Path
from threading import Lock, Thread
from time import monotonic
from urllib.parse import parse_qs, urlencode, urlsplit
from uuid import UUID, uuid4

LOGIN = re.compile(r"[a-z_][a-z0-9_-]{0,31}")
PAM_SERVICE = "rpt-advanced-console"
PAM_DOMAIN = "rpt-advanced.invalid"
MANAGEMENT_USER = "rpt-advanced-management"
MAX_REQUEST = 1024 * 1024
MAX_FORM = 4096
MIN_UID = 1000
MAX_UID = 60000
MAX_REGISTRY = 1024 * 1024
PRIVILEGED = {"root", "adm", "wheel", "docker", "lxd", "disk", "shadow"}
SSH_DENY_GROUP = "rpt-no-ssh"
GLOBAL_PERMISSIONS = {
    "ssh",
    "sudo",
    "web_console",
    "account_administration",
    "account_lifecycle",
    "site_administration",
    "port_management",
    "system_administration",
    "voice_messaging",
}
PORT_PERMISSIONS = {
    "port_configuration",
    "link_control",
    "radio_listen",
    "radio_ptt",
    "radio_dtmf",
    "announcement_management",
}
PROTECTED_DELEGATION = {"sudo", "system_administration"}
FACTORY_ROSTER_VERSION = 3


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


def in_group(name, group_name):
    try:
        return name in grp.getgrnam(group_name).gr_mem
    except KeyError:
        return False


def set_group(name, group_name, member):
    if member and group_name == SSH_DENY_GROUP:
        try:
            grp.getgrnam(group_name)
        except KeyError:
            command("groupadd", ["--system", group_name])
    command("gpasswd", ["--add" if member else "--delete", name, group_name])


def is_uuid(value):
    if not isinstance(value, str):
        return False
    try:
        return str(UUID(value)) == value
    except ValueError:
        return False


def dex_pam_subject(principal):
    """Encode the Dex subject for a checked canonical appliance principal."""
    # The appliance passes its PAM identity as the connector's user ID.
    # Dex wraps user_id (field 1) and conn_id (field 2) in unpadded base64url.
    # The bounded ASCII username and UUID keep the user_id length below 128.
    user_id = f"{principal}@{PAM_DOMAIN}".encode("ascii")
    wire = bytes((0x0A, len(user_id))) + user_id + b"\x12\x03pam"
    return base64.urlsafe_b64encode(wire).rstrip(b"=").decode("ascii")


def entry(uid, *, owner=False, legacy=False, marker=None, identity=None):
    return {"id": identity or str(uuid4()), "uid": uid, "owner": owner, "legacy": legacy,
            "enabled": True, "marker": marker, "roles": [], "role_groups": []}


def encoded(rows):
    return json.dumps(rows, sort_keys=True).encode()


def revision(rows):
    return hashlib.sha256(encoded(rows)).hexdigest()


def references(value, table):
    if not isinstance(value, list) or not all(is_uuid(item) and item in table for item in value):
        raise AccountError("invalid")
    if len(set(value)) != len(value):
        raise AccountError("invalid")
    return value


def grant_pairs(values):
    return {(grant["permission"], grant.get("port")) for grant in values}


def grant_records(values):
    return [
        {"permission": permission, **({"port": port} if port else {})}
        for permission, port in sorted(
            values, key=lambda item: (item[0], item[1] or "")
        )
    ]


def assigned_grants(item, rows):
    """Resolve assignments even when an account is currently disabled."""
    if item["owner"]:
        return {
            (permission, None) for permission in GLOBAL_PERMISSIONS | PORT_PERMISSIONS
        }
    roles = set(item["roles"])
    for group in item["role_groups"]:
        roles.update(rows["role_groups"][group]["roles"])
    values = set()
    for role in roles:
        values.update(grant_pairs(rows["roles"][role]["grants"]))
    if item["legacy"]:
        values.update({("ssh", None), ("web_console", None)})
    return values


def grants(item, rows):
    return grant_records(assigned_grants(item, rows)) if item["enabled"] else []


def permissions(values):
    return {grant["permission"] for grant in values}


def require_covered(actor, values):
    """Only system administrators can delegate system administration or sudo."""
    if ("system_administration", None) in actor:
        return
    for permission, port in values:
        if permission in PROTECTED_DELEGATION or not (
            (permission, port) in actor or (permission, None) in actor
        ):
            raise AccountError("protected")


def require_account_control(actor, item, rows):
    values = assigned_grants(item, rows)
    if ("account_administration", None) in values and (
        "account_lifecycle",
        None,
    ) not in actor:
        raise AccountError("protected")
    require_covered(actor, values)


def policy_grants(kind, item, rows):
    if kind == "roles":
        return grant_pairs(item["grants"])
    return {
        pair
        for role in item["roles"]
        for pair in grant_pairs(rows["roles"][role]["grants"])
    }


def migrate_factory_roles(rows):
    """Seed unassigned role definitions and carry forward existing grants once."""
    for role in rows["roles"].values():
        values = grant_pairs(role["grants"])
        for previous, extended in (
            ("account_administration", "account_lifecycle"),
            ("site_administration", "port_management"),
        ):
            if (previous, None) in values and (extended, None) not in values:
                role["grants"].append({"permission": extended})

    user = {"web_console", "voice_messaging", "radio_listen", "radio_ptt", "radio_dtmf"}
    operator = user | {
        "ssh",
        "account_administration",
        "site_administration",
        "port_configuration",
        "link_control",
        "announcement_management",
    }
    controller = operator | {"port_management"}
    site = controller | {"account_lifecycle"}
    for identity, name, values in (
        ("02265f01-36bb-5718-96c7-dbbc8269f605", "User", user),
        ("c281892a-8053-54cb-9394-2d93e6acbbe0", "Control Operator", operator),
        (
            "759df44d-39c4-5aa5-87aa-0e14eab65787",
            "Controller Administrator",
            controller,
        ),
        ("73f4c848-f55c-5e6c-b4a7-21764ba70044", "Site Administrator", site),
        (
            "8ef54328-937e-52e3-b114-0bd4da07adcd",
            "System Administrator",
            GLOBAL_PERMISSIONS | PORT_PERMISSIONS,
        ),
    ):
        rows["roles"].setdefault(
            identity,
            {
                "name": name,
                "grants": grant_records({(permission, None) for permission in values}),
            },
        )
    rows["version"] = FACTORY_ROSTER_VERSION


def validate_policy(kind, value, rows):
    if not isinstance(value, dict):
        raise AccountError("invalid")
    name = value.get("name")
    if not isinstance(name, str) or not name.strip() or len(name.strip()) > 80 or not name.isprintable():
        raise AccountError("invalid")
    if kind == "role_groups":
        if not {"name", "roles"} <= value.keys() <= {"name", "roles", "users"}:
            raise AccountError("invalid")
        return {"name": name.strip(), "roles": references(value["roles"], rows["roles"])}
    if value.keys() != {"name", "grants"} or not isinstance(value["grants"], list):
        raise AccountError("invalid")
    seen = set()
    for grant in value["grants"]:
        if not isinstance(grant, dict):
            raise AccountError("invalid")
        permission = grant.get("permission")
        if not isinstance(permission, str):
            raise AccountError("invalid")
        if grant.keys() == {"permission"} and permission in GLOBAL_PERMISSIONS | PORT_PERMISSIONS:
            pass
        elif grant.keys() != {"permission", "port"} or permission not in PORT_PERMISSIONS or not is_uuid(grant["port"]):
            raise AccountError("invalid")
        key = (permission, grant.get("port"))
        if key in seen:
            raise AccountError("invalid")
        seen.add(key)
    return {"name": name.strip(), "grants": value["grants"]}


class Accounts:
    def __init__(self, directory, owners):
        self.directory = directory
        self.path = directory / "managed.json"
        self.owners = frozenset(owners)
        self.lock = Lock()

    def roster(self, *, read_only=False):
        try:
            with self.path.open("rb") as source:
                data = source.read(MAX_REGISTRY + 1)
        except FileNotFoundError:
            data = b"{}"
        rows = json.loads(data) if len(data) <= MAX_REGISTRY else None
        if not isinstance(rows, dict):
            raise AccountError("unavailable")
        migrated = rows.keys() != {"version", "users", "roles", "role_groups"}
        if migrated:
            if any(LOGIN.fullmatch(name) is None or type(uid) is not int or not MIN_UID <= uid < MAX_UID
                   for name, uid in rows.items()):
                raise AccountError("unavailable")
            users = {}
            for name, uid in rows.items():
                row = lookup(name)
                if (ordinary(row) and row.pw_uid == uid and not has_root_role(name, row.pw_gid)
                        and not in_group(name, "sudo")):
                    users[name] = entry(uid, legacy=True, marker=getattr(row, "pw_gecos", ""))
            rows = {"version": 2, "users": users, "roles": {}, "role_groups": {}}
        if rows["version"] not in (2, FACTORY_ROSTER_VERSION) or not all(
            isinstance(rows[k], dict) for k in ("users", "roles", "role_groups")
        ):
            raise AccountError("unavailable")
        if rows["version"] == 2:
            migrate_factory_roles(rows)
            migrated = True
        for name in self.owners:
            row = lookup(name)
            if ordinary(row) and name not in rows["users"]:
                rows["users"][name] = entry(row.pw_uid, owner=True)
                migrated = True
        if migrated:
            if read_only:
                raise AccountError("unavailable")
            self.save(rows)
        return rows

    def save(self, rows):
        data = encoded(rows)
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

    def same_linux_account(self, name, item):
        row = lookup(name)
        owner = name in self.owners
        return (ordinary(row) and row.pw_uid == item["uid"] and owner == item["owner"]
                and (owner or (getattr(row, "pw_gecos", "") == item["marker"]
                               and not has_root_role(name, row.pw_gid))))

    def record(self, name, rows):
        item = rows["users"].get(name)
        if item is None or not self.same_linux_account(name, item):
            return None
        active = grants(item, rows)
        if not item["owner"] and in_group(name, "sudo") and "sudo" not in permissions(active):
            return None
        return {"username": name, "managed": not item["owner"], "account_id": item["id"],
                **({"first_name": item["first_name"]} if "first_name" in item else {}),
                "roles": item["roles"], "role_groups": item["role_groups"], "enabled": item["enabled"],
                "effective_grants": active, "revision": revision(rows)}

    def authority(self, identity, rows):
        if not is_uuid(identity):
            raise AccountError("invalid")
        for name, item in rows["users"].items():
            if item["id"] == identity:
                record = self.record(name, rows)
                if record is not None and record["enabled"]:
                    return record
                break
        raise AccountError("missing")

    def authorize_management(self, data, issuer):
        """Resolve an authenticated browser assertion against the live account."""
        if (
            not isinstance(data, dict)
            or data.keys() != {"op", "issuer", "subject", "principal"}
            or data["op"] != "authorize"
        ):
            raise AccountError("invalid")
        if data["issuer"] != issuer:
            raise AccountError("protected")
        subject, principal = data["subject"], data["principal"]
        if (
            not isinstance(subject, str)
            or re.fullmatch(r"[!-~]{1,255}", subject) is None
            or not isinstance(principal, str)
        ):
            raise AccountError("invalid")
        name, _, identity = principal.partition("+")
        if LOGIN.fullmatch(name) is None or not is_uuid(identity):
            raise AccountError("invalid")
        if subject != dex_pam_subject(principal):
            raise AccountError("protected")
        with self.lock:
            record = self.record(name, self.roster(read_only=True))
            required = {("web_console", None), ("system_administration", None)}
            if (
                record is None
                or record["account_id"] != identity
                or not required <= grant_pairs(record["effective_grants"])
            ):
                raise AccountError("protected")
        return {"account_id": identity}

    def actor_grants(self, actor, rows):
        if actor is None:
            # The locally authorized CLI retains ordinary account administration.
            return {
                (permission, None)
                for permission in GLOBAL_PERMISSIONS | PORT_PERMISSIONS
                if permission not in PROTECTED_DELEGATION | {"account_administration"}
            }
        values = grant_pairs(self.authority(actor, rows)["effective_grants"])
        if ("account_administration", None) not in values:
            raise AccountError("protected")
        return values

    def perform(self, data):
        if not isinstance(data, dict) or not isinstance(data.get("op"), str):
            raise AccountError("invalid")
        operation = data["op"]
        with self.lock:
            rows = self.roster()
            if operation == "list" and data.keys() == {"op"}:
                return [row for name in sorted(rows["users"]) if (row := self.record(name, rows))]
            if operation == "authority" and data.keys() == {"op", "id"}:
                return self.authority(data["id"], rows)
            if operation.startswith("policy-"):
                return self.policy(operation.removeprefix("policy-"), data, rows)
            name = data.get("username")
            if not isinstance(name, str) or LOGIN.fullmatch(name) is None:
                raise AccountError("invalid")
            person = self.record(name, rows)
            if operation == "get" and data.keys() == {"op", "username"}:
                if person is None:
                    raise AccountError("missing")
                return person
            if operation in {"user-create", "user-edit", "user-delete"}:
                return self.user_operation(operation.removeprefix("user-"), name, data, rows, person)
            raise AccountError("invalid")

    def policy(self, operation, data, rows):
        kind = data.get("kind")
        if kind not in ("roles", "role_groups"):
            raise AccountError("invalid")
        table = rows[kind]
        identity = data.get("id")

        def public(key):
            item = {"id": key, **table[key], "revision": revision(rows)}
            if kind == "role_groups":
                item["users"] = sorted(
                    user["id"] for user in rows["users"].values() if key in user["role_groups"]
                )
            return item

        if operation == "list":
            return [public(key) for key in sorted(table)]
        if operation != "create" and (not is_uuid(identity) or identity not in table):
            raise AccountError("missing")
        if operation == "get":
            return public(identity)
        actor = self.actor_grants(data.get("actor"), rows)
        if operation not in {"create", "edit", "delete"}:
            raise AccountError("invalid")
        if operation != "create" and data.get("revision") != revision(rows):
            raise AccountError("stale")
        old = table.get(identity)
        value = data.get("value")
        new = None if operation == "delete" else validate_policy(kind, value, rows)
        for item in (old, new):
            if item is not None:
                require_covered(actor, policy_grants(kind, item, rows))
        old_rows = json.loads(encoded(rows))
        if operation == "delete":
            if any(identity in user[kind] for user in rows["users"].values()) or (
                kind == "roles" and any(identity in group["roles"] for group in rows["role_groups"].values())
            ):
                raise AccountError("referenced")
            del table[identity]
        else:
            if operation == "create":
                identity = str(uuid4())
            table[identity] = new
            if kind == "role_groups" and "users" in value:
                self.assign_group_users(identity, value["users"], rows)
        for name, item in rows["users"].items():
            prior = old_rows["users"][name]
            if item != prior or assigned_grants(item, rows) != assigned_grants(prior, old_rows):
                require_account_control(actor, prior, old_rows)
                require_account_control(actor, item, rows)
        self.publish(rows, old_rows)
        return {"deleted": True} if operation == "delete" else public(identity)

    @staticmethod
    def assign_group_users(identity, requested, rows):
        users = {user["id"]: user for user in rows["users"].values()}
        assigned = set(references(requested, users))
        for key, user in users.items():
            desired = key in assigned
            groups = user["role_groups"]
            if desired == (identity in groups):
                continue
            if desired:
                groups.append(identity)
            else:
                groups.remove(identity)
            user["legacy"] = False

    def user_operation(self, operation, name, data, rows, person):
        actor = self.actor_grants(data.get("actor"), rows)
        created = operation == "create"
        if operation in {"create", "delete"} and ("account_lifecycle", None) not in actor:
            raise AccountError("protected")
        if created:
            if name in rows["users"] or lookup(name) is not None:
                raise AccountError("exists")
        else:
            if person is None:
                raise AccountError("protected")
            require_account_control(actor, rows["users"][name], rows)
            if data.get("revision") != revision(rows):
                raise AccountError("stale")
        old_rows = json.loads(encoded(rows))
        if operation == "delete":
            if not any(other != name and self.record(other, rows) for other in rows["users"]):
                raise AccountError("last_account")
            if not person["managed"]:
                raise AccountError("protected")
            command("userdel", ["--", name])
            del rows["users"][name]
            self.save(rows)
            return {"deleted": True}

        value = data.get("value")
        fields = {"first_name", "roles", "role_groups", "enabled", "password"}
        if not isinstance(value, dict) or not value.keys() <= fields:
            raise AccountError("invalid")
        password = value.get("password")
        if (created or "password" in value) and not valid_password(password):
            raise AccountError("invalid")
        if "enabled" in value and type(value["enabled"]) is not bool:
            raise AccountError("invalid")
        identity = data.get("account_id") or (str(uuid4()) if created else person["account_id"])
        if not is_uuid(identity) or (not created and identity != person["account_id"]) or (
            created and any(item["id"] == identity for item in rows["users"].values())
        ):
            raise AccountError("invalid")
        marker = "rpt-advanced-" + identity
        current = entry(None, marker=marker, identity=identity) if created else rows["users"][name]
        if "first_name" in value:
            first_name = value["first_name"]
            if not isinstance(first_name, str) or len(first_name) > 64 or any(
                unicodedata.category(character) == "Cc" for character in first_name
            ):
                raise AccountError("invalid")
            current["first_name"] = first_name.strip()
        for kind in ("roles", "role_groups"):
            if kind in value:
                assigned = references(value[kind], rows[kind])
                if assigned != current[kind]:
                    current["legacy"] = False
                current[kind] = assigned
        if "enabled" in value:
            if current["owner"] and not value["enabled"]:
                raise AccountError("protected")
            current["enabled"] = value["enabled"]
        require_account_control(actor, current, rows)
        if data.get("validate_only") is True:
            return {"valid": True}
        if password is not None:
            # Rotate the public validator without hashing or retaining the password.
            current["password_revision"] = str(uuid4())
        if created:
            command("useradd", ["--create-home", "--user-group", "--shell", "/bin/bash",
                                "--comment", marker, "--", name])
        try:
            row = lookup(name)
            if not ordinary(row) or (not current["owner"] and has_root_role(name, row.pw_gid)):
                raise AccountError("unavailable")
            if created:
                if getattr(row, "pw_gecos", "") != marker or in_group(name, "sudo"):
                    raise AccountError("unavailable")
                current["uid"] = row.pw_uid
            rows["users"][name] = current
            self.publish(rows, old_rows, (name, password) if password is not None else None)
        except (AccountError, OSError, subprocess.SubprocessError):
            if created:
                command("userdel", ["--", name])
            raise
        return self.record(name, rows)

    def publish(self, rows, old_rows, credential=None):
        adjusted = []
        try:
            for name, item in rows["users"].items():
                if item["owner"] or not self.same_linux_account(name, item):
                    continue
                current = permissions(grants(item, rows))
                prior = old_rows["users"].get(name)
                previous = permissions(grants(prior, old_rows)) if prior else set()
                for permission, group, inverse in (("ssh", SSH_DENY_GROUP, True), ("sudo", "sudo", False)):
                    desired = (permission in current) != inverse
                    if prior is not None and (permission in current) == (permission in previous):
                        continue
                    actual = in_group(name, group)
                    if desired != actual:
                        set_group(name, group, desired)
                        adjusted.append((name, group, actual))
            if credential is not None:
                set_password(*credential)
            self.save(rows)
        except (AccountError, OSError, subprocess.SubprocessError):
            for name, group, member in reversed(adjusted):
                set_group(name, group, member)
            raise

    def authenticate(self, name, password):
        import pamela

        if LOGIN.fullmatch(name) is None or not valid_password(password):
            return None
        try:
            before = self.perform({"op": "get", "username": name})
            if "web_console" not in permissions(before["effective_grants"]):
                return None
            pamela.authenticate(name, password, service=PAM_SERVICE)
            pamela.check_account(name, service=PAM_SERVICE)
            after = self.perform({"op": "authority", "id": before["account_id"]})
            if "web_console" in permissions(after["effective_grants"]):
                return f"{name}+{after['account_id']}"
        except (pamela.PAMError, AccountError):
            return None
        return None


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
    def perform(self, data):
        return self.server.accounts.perform(data)

    def handle(self):
        try:
            body = self.rfile.read(MAX_REQUEST + 1)
            if len(body) > MAX_REQUEST:
                raise AccountError("invalid")
            result = {"result": self.perform(json.loads(body))}
        except AccountError as error:
            result = {"error": str(error)}
        except (UnicodeError, ValueError):
            result = {"error": "invalid"}
        except (OSError, subprocess.SubprocessError):
            result = {"error": "unavailable"}
        self.wfile.write(json.dumps(result).encode())


class ManagementRequest(AccountRequest):
    def perform(self, data):
        return self.server.accounts.authorize_management(data, self.server.issuer)


def management_server(runtime, accounts, *, pam_uid, controller_uid):
    """Add the read-only socket after the separate service user is provisioned."""
    caller = lookup(MANAGEMENT_USER)
    issuer = os.environ.get("RPT_ADVANCED_MANAGEMENT_ISSUER", "")
    if (
        caller is None
        or caller.pw_uid in {0, pam_uid, controller_uid}
        or not issuer.startswith("https://")
        or re.fullmatch(r"[!-~]{1,2048}", issuer) is None
        or "?" in issuer
        or "#" in issuer
    ):
        return None
    try:
        parsed = urlsplit(issuer)
        if not parsed.hostname or parsed.username is not None or parsed.port == 0:
            return None
    except ValueError:
        return None
    server = LocalServer(runtime / "management.sock", ManagementRequest, accounts, caller)
    server.issuer = issuer
    return server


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
<p><label>Username <input name="username" autocomplete="username" required></label></p>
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
            if state is None or not 0 < length <= MAX_FORM or (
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
            identity = self.server.accounts.authenticate(name, password)
            if identity is None:
                self.show(state, rejected=True)
                return
            proof = self.server.proofs.create(state, identity)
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
    with ExitStack() as servers:
        pam = servers.enter_context(
            LocalServer(runtime / "pam.sock", PamRequest, accounts, nginx)
        )
        pam.proofs = Proofs()
        admin = servers.enter_context(
            LocalServer(runtime / "admin.sock", AccountRequest, accounts, controller)
        )
        management = management_server(
            runtime, accounts, pam_uid=nginx.pw_uid, controller_uid=controller.pw_uid
        )
        if management is not None:
            servers.enter_context(management)
            Thread(target=management.serve_forever, daemon=True).start()
        Thread(target=pam.serve_forever, daemon=True).start()
        admin.serve_forever()


if __name__ == "__main__":
    main()
