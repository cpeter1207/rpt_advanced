"""Isolated account-helper privilege and lifecycle checks."""

import base64
import importlib.util
import json
import os
import socket
import tempfile
import unittest
from io import BytesIO
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location(
    "accounts", ROOT / "debian/accounts/service.py"
)
ACCOUNTS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ACCOUNTS)


def dex_subject(principal, connector=b"pam"):
    user_id = (principal + "@rpt-advanced.invalid").encode("ascii")
    wire = bytes((10, len(user_id))) + user_id + bytes((18, len(connector))) + connector
    return base64.urlsafe_b64encode(wire).rstrip(b"=").decode("ascii")


class ManagedAccounts(unittest.TestCase):
    def setUp(self):
        fixture = tempfile.TemporaryDirectory()
        self.addCleanup(fixture.cleanup)
        self.accounts = ACCOUNTS.Accounts(Path(fixture.name), {"owner"})
        self.users = {"owner": SimpleNamespace(pw_uid=1000, pw_gid=1000)}
        fixtures = (
            patch.object(ACCOUNTS, "lookup", self.users.get),
            patch.object(
                ACCOUNTS, "has_root_role", lambda name, _gid: name == "promoted"
            ),
        )
        test_groups = {}
        group = patch.object(
            ACCOUNTS, "in_group", lambda name, label: (name, label) in test_groups
        )
        set_group = patch.object(
            ACCOUNTS,
            "set_group",
            lambda name, label, member: (
                test_groups.update({(name, label): True})
                if member
                else test_groups.pop((name, label), None)
            ),
        )
        group.start()
        set_group.start()
        self.addCleanup(group.stop)
        self.addCleanup(set_group.stop)
        self.test_groups = test_groups
        self.lookup = fixtures[0].start()
        fixtures[1].start()
        self.addCleanup(fixtures[0].stop)
        self.addCleanup(fixtures[1].stop)

    def command(self, program, args, body=None):
        if program == "useradd":
            self.users[args[-1]] = SimpleNamespace(
                pw_uid=1001, pw_gid=1001, pw_gecos=args[args.index("--comment") + 1]
            )
        elif program == "userdel":
            self.users.pop(args[-1])
        else:
            self.assertEqual(program, "chpasswd")
            self.assertIn(b":", body)

    def test_create_reset_delete_without_touching_protected_accounts(self):
        with patch.object(ACCOUNTS, "command", self.command):
            self.assertEqual(
                self.accounts.perform({"op": "get", "username": "owner"})["managed"],
                False,
            )
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "protected"):
                self.accounts.perform({"op": "user-delete", "username": "owner"})
            created = self.accounts.perform(
                {
                    "op": "user-create",
                    "username": "operator",
                    "value": {"password": "test-only"},
                }
            )
            self.assertEqual(created["username"], "operator")
            self.assertTrue(created["managed"])
            self.assertIn(("operator", ACCOUNTS.SSH_DENY_GROUP), self.test_groups)
            updated = self.accounts.perform(
                {
                    "op": "user-edit",
                    "username": "operator",
                    "revision": created["revision"],
                    "value": {"password": "test-reset"},
                }
            )
            self.assertNotEqual(created["revision"], updated["revision"])
            self.accounts.perform(
                {
                    "op": "user-delete",
                    "username": "operator",
                    "revision": updated["revision"],
                }
            )
            self.assertIsNone(self.users.get("operator"))
            self.assertEqual(
                [row["username"] for row in self.accounts.perform({"op": "list"})],
                ["owner"],
            )

    def test_host_owner_can_edit_named_profile_and_assignments_including_its_own(self):
        with patch.object(ACCOUNTS, "command", self.command):
            owner = self.accounts.perform({"op": "get", "username": "owner"})
            self.assertNotIn("first_name", owner)
            actor = owner["account_id"]
            role = self.accounts.perform(
                {
                    "op": "policy-create",
                    "kind": "roles",
                    "actor": actor,
                    "value": {
                        "name": "Mailbox operator",
                        "grants": [{"permission": "voice_messaging"}],
                    },
                }
            )
            group = self.accounts.perform(
                {
                    "op": "policy-create",
                    "kind": "role_groups",
                    "actor": actor,
                    "value": {"name": "Radio operators", "roles": [role["id"]]},
                }
            )
            owner = self.accounts.perform({"op": "get", "username": "owner"})
            edit = {
                "op": "user-edit",
                "username": "owner",
                "actor": actor,
                "revision": owner["revision"],
                "account_id": actor,
            }
            self.assertEqual(
                self.accounts.perform(
                    {
                        **edit,
                        "validate_only": True,
                        "value": {
                            "first_name": "Chris",
                            "roles": [role["id"]],
                            "role_groups": [group["id"]],
                        },
                    }
                ),
                {"valid": True},
            )
            self.assertEqual(
                self.accounts.perform({"op": "get", "username": "owner"}), owner
            )
            updated = self.accounts.perform(
                {
                    **edit,
                    "value": {
                        "first_name": "Chris",
                        "roles": [role["id"]],
                        "role_groups": [group["id"]],
                    },
                }
            )
            self.assertEqual(updated["first_name"], "Chris")
            self.assertEqual(updated["username"], "owner")
            self.assertEqual(updated["account_id"], actor)
            self.assertEqual(updated["roles"], [role["id"]])
            self.assertEqual(updated["role_groups"], [group["id"]])
            self.assertEqual(updated["effective_grants"], owner["effective_grants"])
            cleared = self.accounts.perform(
                {
                    **edit,
                    "revision": updated["revision"],
                    "value": {"first_name": ""},
                }
            )
            self.assertEqual(cleared["first_name"], "")
            self.assertEqual(cleared["roles"], [role["id"]])
            self.assertEqual(cleared["role_groups"], [group["id"]])
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "protected"):
                self.accounts.perform(
                    {
                        **edit,
                        "revision": cleared["revision"],
                        "value": {"enabled": False},
                    }
                )

    def test_duplicate_and_last_account_deletion_report_distinct_conflicts(self):
        accounts = ACCOUNTS.Accounts(self.accounts.directory, set())
        with patch.object(ACCOUNTS, "command", self.command):
            create = {
                "op": "user-create",
                "username": "operator",
                "value": {"first_name": "Ada", "password": "test-only"},
            }
            user = accounts.perform(create)
            self.assertEqual(user["first_name"], "Ada")
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "^exists$"):
                accounts.perform(create)
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "^last_account$"):
                accounts.perform(
                    {
                        "op": "user-delete",
                        "username": "operator",
                        "revision": user["revision"],
                    }
                )
            self.assertEqual(
                accounts.perform({"op": "get", "username": "operator"}), user
            )

    def test_named_roles_merge_without_granting_protected_permissions(self):
        with patch.object(ACCOUNTS, "command", self.command):
            owner = self.accounts.perform({"op": "get", "username": "owner"})
            actor = owner["account_id"]
            role = self.accounts.perform(
                {
                    "op": "policy-create",
                    "kind": "roles",
                    "actor": actor,
                    "value": {
                        "name": "Manage accounts",
                        "grants": [{"permission": "account_administration"}],
                    },
                }
            )
            group = self.accounts.perform(
                {
                    "op": "policy-create",
                    "kind": "role_groups",
                    "actor": actor,
                    "value": {"name": "Night shift", "roles": [role["id"]]},
                }
            )
            helper = self.accounts.perform(
                {
                    "op": "user-create",
                    "actor": actor,
                    "username": "helper",
                    "value": {"password": "test-only", "role_groups": [group["id"]]},
                }
            )
            self.assertIn(
                {"permission": "account_administration"}, helper["effective_grants"]
            )
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "protected"):
                self.accounts.perform(
                    {
                        "op": "user-edit",
                        "actor": helper["account_id"],
                        "username": "helper",
                        "revision": helper["revision"],
                        "value": {"password": "other-password"},
                    }
                )

    def test_group_user_editor_updates_the_same_memberships_and_rejects_protected_targets(
        self,
    ):
        with patch.object(ACCOUNTS, "command", self.command):
            owner = self.accounts.perform({"op": "get", "username": "owner"})
            actor = owner["account_id"]

            def role(name, grant):
                return self.accounts.perform(
                    {
                        "op": "policy-create",
                        "kind": "roles",
                        "actor": actor,
                        "value": {"name": name, "grants": [{"permission": grant}]},
                    }
                )["id"]

            admin = role("Account admin", "account_administration")
            voice = role("Voice", "voice_messaging")
            radio = role("Listen", "radio_listen")

            def user(name, roles):
                return self.accounts.perform(
                    {
                        "op": "user-create",
                        "username": name,
                        "actor": actor,
                        "value": {"password": "test-only", "roles": roles},
                    }
                )["account_id"]

            one = user("one", [])
            two = user("two", [])
            delegated = user("delegate", [admin])
            create = {"op": "policy-create", "kind": "role_groups", "actor": actor}
            body = {"name": "On-air operators", "roles": [voice, radio]}
            group = self.accounts.perform(
                {**create, "value": {**body, "users": [one, two]}}
            )
            self.assertEqual(group["users"], sorted([one, two]))

            def get_user(name):
                return self.accounts.perform({"op": "get", "username": name})

            self.assertIn(
                {"permission": "voice_messaging"}, get_user("one")["effective_grants"]
            )
            self.assertEqual(get_user("two")["role_groups"], [group["id"]])

            edit = {**create, "op": "policy-edit", "id": group["id"]}
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "protected"):
                self.accounts.perform(
                    {
                        **edit,
                        "actor": delegated,
                        "revision": group["revision"],
                        "value": {**body, "users": [one, actor]},
                    }
                )
            unchanged = self.accounts.perform(
                {
                    **edit,
                    "revision": group["revision"],
                    "value": body,
                }
            )
            self.assertEqual(unchanged["users"], sorted([one, two]))

            updated = self.accounts.perform(
                {
                    **edit,
                    "revision": unchanged["revision"],
                    "value": {**body, "users": [two]},
                }
            )
            self.assertEqual(updated["users"], [two])
            self.assertEqual(get_user("one")["role_groups"], [])
            self.accounts.perform(
                {
                    "op": "user-edit",
                    "username": "one",
                    "actor": actor,
                    "revision": updated["revision"],
                    "value": {"role_groups": [group["id"]]},
                }
            )
            readback = self.accounts.perform(
                {"op": "policy-get", "kind": "role_groups", "id": group["id"]}
            )
            self.assertEqual(readback["users"], sorted([one, two]))
            cleared = self.accounts.perform(
                {
                    **edit,
                    "revision": readback["revision"],
                    "value": {**body, "users": []},
                }
            )
            self.assertEqual(cleared["users"], [])
            self.assertEqual(get_user("two")["role_groups"], [])

    def test_full_sudo_and_ssh_grants_are_applied_and_revoked(self):
        with patch.object(ACCOUNTS, "command", self.command):
            owner = self.accounts.perform({"op": "get", "username": "owner"})
            privileged = self.accounts.perform(
                {
                    "op": "policy-create",
                    "kind": "roles",
                    "actor": owner["account_id"],
                    "value": {
                        "name": "Linux administrator",
                        "grants": [{"permission": "ssh"}, {"permission": "sudo"}],
                    },
                }
            )
            pending = {
                "op": "user-create",
                "username": "operator",
                "actor": owner["account_id"],
                "value": {"password": "test-only", "roles": [privileged["id"]]},
            }
            self.assertEqual(
                self.accounts.perform({**pending, "validate_only": True}),
                {"valid": True},
            )
            self.assertNotIn("operator", self.users)
            created = self.accounts.perform(pending)
            self.assertIn(("operator", "sudo"), self.test_groups)
            self.assertNotIn(("operator", ACCOUNTS.SSH_DENY_GROUP), self.test_groups)
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "stale"):
                self.accounts.perform(
                    {
                        "op": "user-edit",
                        "username": "operator",
                        "actor": owner["account_id"],
                        "revision": owner["revision"],
                        "value": {"enabled": False},
                    }
                )
            self.accounts.perform(
                {
                    "op": "user-edit",
                    "username": "operator",
                    "actor": owner["account_id"],
                    "revision": created["revision"],
                    "value": {"enabled": False},
                }
            )
            self.assertNotIn(("operator", "sudo"), self.test_groups)
            self.assertIn(("operator", ACCOUNTS.SSH_DENY_GROUP), self.test_groups)
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "missing"):
                self.accounts.perform({"op": "authority", "id": created["account_id"]})

    def test_factory_roles_upgrade_once_without_reassigning_existing_accounts(self):
        owner_id = "d80ee419-aca8-4694-80bb-fc0034cd968f"
        custom_id = "61609c82-2bbe-4d05-8f2f-d661e3238082"
        prior_role = {
            "name": "Local administrator",
            "grants": [
                {"permission": "account_administration"},
                {"permission": "site_administration"},
            ],
        }
        rows = {
            "version": 2,
            "users": {
                "owner": {
                    "id": owner_id,
                    "uid": 1000,
                    "owner": True,
                    "legacy": False,
                    "enabled": True,
                    "marker": None,
                    "roles": [custom_id],
                    "role_groups": [],
                },
            },
            "roles": {custom_id: prior_role},
            "role_groups": {},
        }
        self.accounts.path.write_bytes(ACCOUNTS.encoded(rows))
        read = {"op": "policy-list", "kind": "roles"}
        roles = {r["name"]: r for r in self.accounts.perform(read)}
        expected = {
            "User",
            "Control Operator",
            "Controller Administrator",
            "Site Administrator",
            "System Administrator",
            "Local administrator",
        }
        self.assertEqual(set(roles), expected)
        custom = roles["Local administrator"]
        self.assertEqual(custom["id"], custom_id)
        self.assertEqual(
            ACCOUNTS.permissions(custom["grants"]),
            {
                "account_administration",
                "account_lifecycle",
                "site_administration",
                "port_management",
            },
        )
        owner = self.accounts.perform({"op": "get", "username": "owner"})
        self.assertEqual(owner["roles"], [custom_id])
        self.assertEqual(owner["account_id"], owner_id)
        self.assertEqual(self.test_groups, {})
        self.assertEqual(
            set(ACCOUNTS.permissions(roles["User"]["grants"])),
            {
                "web_console",
                "voice_messaging",
                "radio_listen",
                "radio_ptt",
                "radio_dtmf",
            },
        )
        self.assertIn(
            "port_management",
            ACCOUNTS.permissions(roles["Controller Administrator"]["grants"]),
        )
        self.assertNotIn(
            "port_management", ACCOUNTS.permissions(roles["Control Operator"]["grants"])
        )
        removed = roles["User"]["id"]
        self.accounts.perform(
            {
                "op": "policy-delete",
                "kind": "roles",
                "actor": owner_id,
                "id": removed,
                "revision": roles["User"]["revision"],
            }
        )
        reopened = ACCOUNTS.Accounts(self.accounts.directory, {"owner"})
        reread = {r["name"]: r["id"] for r in reopened.perform(read)}
        self.assertEqual(
            reread, {name: r["id"] for name, r in roles.items() if r["id"] != removed}
        )

    def test_factory_account_roles_enforce_lifecycle_credential_and_sudo_boundaries(
        self,
    ):
        with patch.object(ACCOUNTS, "command", self.command):
            service = self.accounts
            owner = service.perform({"op": "get", "username": "owner"})["account_id"]
            roles = {
                role["name"]: role["id"]
                for role in service.perform({"op": "policy-list", "kind": "roles"})
            }

            def create(actor, username, role, *, validate_only=False):
                return service.perform(
                    {
                        "op": "user-create",
                        "actor": actor,
                        "username": username,
                        "validate_only": validate_only,
                        "value": {"password": "fixture-only", "roles": [roles[role]]},
                    }
                )

            def edit(actor, username, value):
                person = service.perform({"op": "get", "username": username})
                return service.perform(
                    {
                        "op": "user-edit",
                        "actor": actor,
                        "username": username,
                        "revision": person["revision"],
                        "value": value,
                    }
                )

            system = create(owner, "system_admin", "System Administrator")["account_id"]
            site = create(system, "site_admin", "Site Administrator")["account_id"]
            controller = create(site, "controller", "Controller Administrator")[
                "account_id"
            ]
            ordinary = create(site, "ordinary", "User")
            self.assertIn(("system_admin", "sudo"), self.test_groups)
            self.assertNotIn(("site_admin", "sudo"), self.test_groups)
            self.assertIn(("ordinary", ACCOUNTS.SSH_DENY_GROUP), self.test_groups)
            updated = edit(
                controller,
                "ordinary",
                {"first_name": "Keira", "password": "fixture-reset"},
            )
            self.assertEqual(updated["first_name"], "Keira")
            self.assertNotEqual(updated["revision"], ordinary["revision"])
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "^protected$"):
                create(controller, "new_user", "User", validate_only=True)
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "^protected$"):
                service.perform(
                    {
                        "op": "user-delete",
                        "actor": controller,
                        "username": "ordinary",
                        "revision": updated["revision"],
                    }
                )
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "^protected$"):
                edit(controller, "site_admin", {"password": "fixture-reset"})
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "^protected$"):
                edit(site, "system_admin", {"password": "fixture-reset"})
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "^protected$"):
                edit(site, "ordinary", {"roles": [roles["System Administrator"]]})
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "^protected$"):
                service.perform(
                    {
                        "op": "policy-create",
                        "kind": "role_groups",
                        "actor": site,
                        "value": {
                            "name": "Admins",
                            "roles": [roles["System Administrator"]],
                            "users": [ordinary["account_id"]],
                        },
                    }
                )
            service.perform(
                {
                    "op": "policy-create",
                    "kind": "role_groups",
                    "actor": system,
                    "value": {
                        "name": "Admins",
                        "roles": [roles["System Administrator"]],
                        "users": [ordinary["account_id"]],
                    },
                }
            )
            self.assertIn(("ordinary", "sudo"), self.test_groups)
            self.assertNotIn(("ordinary", ACCOUNTS.SSH_DENY_GROUP), self.test_groups)
            self.assertIn(
                "system_administration",
                ACCOUNTS.permissions(
                    service.perform(
                        {
                            "op": "authority",
                            "id": ordinary["account_id"],
                        }
                    )["effective_grants"]
                ),
            )
            edit(system, "ordinary", {"enabled": False})
            self.assertNotIn(("ordinary", "sudo"), self.test_groups)
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "^protected$"):
                edit(site, "ordinary", {"password": "fixture-reset"})

    def test_recreated_linux_login_does_not_reuse_identity(self):
        with patch.object(ACCOUNTS, "command", self.command):
            owner = self.accounts.perform({"op": "get", "username": "owner"})
            created = self.accounts.perform(
                {
                    "op": "user-create",
                    "actor": owner["account_id"],
                    "username": "operator",
                    "value": {"password": "test-only"},
                }
            )
            self.test_groups[("operator", "sudo")] = True
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "missing"):
                self.accounts.perform({"op": "get", "username": "operator"})
            self.test_groups.pop(("operator", "sudo"))
            self.users["operator"] = SimpleNamespace(
                pw_uid=1001, pw_gid=1001, pw_gecos=""
            )
            with self.assertRaisesRegex(ACCOUNTS.AccountError, "missing"):
                self.accounts.perform({"op": "authority", "id": created["account_id"]})

    def test_invalid_target_and_preexisting_user_never_run_command(self):
        self.users["ordinary"] = SimpleNamespace(pw_uid=1002, pw_gid=1002)
        with patch.object(ACCOUNTS, "command") as runner:
            for name in ["root", "-option", "ordinary", "operator\n"]:
                with self.assertRaises(ACCOUNTS.AccountError):
                    self.accounts.perform({"op": "user-delete", "username": name})
            runner.assert_not_called()

    def test_management_authorization_rechecks_the_current_unscoped_grants(self):
        issuer = "https://accounts.example/oidc"
        account_id = "2d76665b-2362-4951-ac1f-864480adecfe"
        role_id = "51c435a5-6d25-4061-b781-da94b450c6ca"
        marker = "managed fixture"
        self.users["operator"] = SimpleNamespace(
            pw_uid=1001, pw_gid=1001, pw_gecos=marker
        )
        rows = self.accounts.roster()
        account = ACCOUNTS.entry(1001, marker=marker, identity=account_id)
        account["roles"] = [role_id]
        rows["users"]["operator"] = account
        request = {
            "op": "authorize",
            "issuer": issuer,
            "subject": (
                "CkJvcGVyYXRvcisyZDc2NjY1Yi0yMzYyLTQ5NTEtYWMxZi04NjQ0"
                "ODBhZGVjZmVAcnB0LWFkdmFuY2VkLmludmFsaWQSA3BhbQ"
            ),
            "principal": f"operator+{account_id}",
        }
        web = {"permission": "web_console"}
        system = {"permission": "system_administration"}
        for enabled, grants, authorized in (
            (True, [web, system], True),
            (True, [web], False),
            (True, [system], False),
            (True, [{**web, "port": role_id}, system], False),
            (True, [web, {**system, "port": role_id}], False),
            (False, [web, system], False),
        ):
            with self.subTest(enabled=enabled, grants=grants):
                account["enabled"] = enabled
                rows["roles"][role_id] = {"name": "Appliance access", "grants": grants}
                self.accounts.save(rows)
                original = self.accounts.path.read_bytes()
                if authorized:
                    self.assertEqual(
                        self.accounts.authorize_management(request, issuer),
                        {"account_id": account_id},
                    )
                else:
                    with self.assertRaisesRegex(ACCOUNTS.AccountError, "^protected$"):
                        self.accounts.authorize_management(request, issuer)
                self.assertEqual(self.accounts.path.read_bytes(), original)

    def test_management_authorization_rejects_unbound_and_malformed_claims(self):
        issuer = "https://accounts.example/oidc"
        owner = self.accounts.perform({"op": "get", "username": "owner"})["account_id"]
        request = {
            "op": "authorize",
            "issuer": issuer,
            "subject": dex_subject(f"owner+{owner}"),
            "principal": f"owner+{owner}",
        }
        retired = "owner+2d76665b-2362-4951-ac1f-864480adecfe"
        unknown = f"ordinary+{owner}"
        for changes, error in (
            ({"op": "policy-delete"}, "invalid"),
            ({"username": "owner"}, "invalid"),
            ({"issuer": "https://wrong.example"}, "protected"),
            ({"subject": ""}, "invalid"),
            ({"subject": None}, "invalid"),
            ({"subject": "not a subject"}, "invalid"),
            ({"subject": "\N{LATIN SMALL LETTER E WITH ACUTE}"}, "invalid"),
            ({"subject": "x" * 256}, "invalid"),
            ({"subject": "opaque-subject"}, "protected"),
            ({"subject": dex_subject(f"ordinary+{owner}")}, "protected"),
            ({"subject": dex_subject(f"owner+{owner}", b"local")}, "protected"),
            ({"principal": None}, "invalid"),
            ({"principal": "owner"}, "invalid"),
            ({"principal": "owner+2D76665B-2362-4951-AC1F-864480ADECFE"}, "invalid"),
            ({"principal": retired, "subject": dex_subject(retired)}, "protected"),
            ({"principal": unknown, "subject": dex_subject(unknown)}, "protected"),
        ):
            with (
                self.subTest(changes=changes),
                self.assertRaisesRegex(ACCOUNTS.AccountError, f"^{error}$"),
            ):
                self.accounts.authorize_management({**request, **changes}, issuer)

    def test_management_authorization_does_not_bootstrap_the_roster(self):
        issuer = "https://accounts.example/oidc"
        principal = "owner+2d76665b-2362-4951-ac1f-864480adecfe"
        request = {
            "op": "authorize",
            "issuer": issuer,
            "subject": dex_subject(principal),
            "principal": principal,
        }
        with self.assertRaisesRegex(ACCOUNTS.AccountError, "^unavailable$"):
            self.accounts.authorize_management(request, issuer)
        self.assertFalse(self.accounts.path.exists())

    def test_management_socket_is_optional_and_checks_the_dedicated_peer_uid(self):
        issuer = "https://accounts.example/oidc"
        issuer_env = "RPT_ADVANCED_MANAGEMENT_ISSUER"
        socket_path = self.accounts.directory / "management.sock"
        caller_uid = os.getuid() or 998
        caller = SimpleNamespace(pw_uid=caller_uid, pw_gid=os.getgid())

        def listener():
            return ACCOUNTS.management_server(
                self.accounts.directory, self.accounts, pam_uid=997, controller_uid=996
            )

        owner_id = self.accounts.perform({"op": "get", "username": "owner"})[
            "account_id"
        ]
        principal = f"owner+{owner_id}"
        request = {
            "op": "authorize",
            "issuer": issuer,
            "subject": dex_subject(principal),
            "principal": principal,
        }
        self.addCleanup(socket_path.unlink, missing_ok=True)
        with patch.dict(os.environ, {issuer_env: issuer}):
            self.assertIsNone(listener())
            self.users["rpt-advanced-management"] = SimpleNamespace(
                pw_uid=996, pw_gid=0
            )
            self.assertIsNone(listener())
            self.users["rpt-advanced-management"] = caller
            for invalid in (
                "",
                "http://accounts.example",
                "https://user@accounts.example",
                "https://accounts.example:bad",
            ):
                with (
                    self.subTest(issuer=invalid),
                    patch.dict(os.environ, {issuer_env: invalid}),
                ):
                    self.assertIsNone(listener())
            self.assertFalse(socket_path.exists())
            with patch.object(ACCOUNTS.os, "chown") as owner, listener() as server:
                self.assertEqual(socket_path.stat().st_mode & 0o777, 0o660)
                owner.assert_called_once_with(socket_path, 0, caller.pw_gid)
                self.assertIs(server.RequestHandlerClass, ACCOUNTS.ManagementRequest)
                local, remote = socket.socketpair()
                with local, remote:
                    self.assertEqual(ACCOUNTS.peer_uid(local), os.getuid())
                    self.assertEqual(
                        server.verify_request(local, None), os.getuid() == caller_uid
                    )
                    with patch.object(ACCOUNTS, "peer_uid", return_value=996):
                        self.assertFalse(server.verify_request(local, None))
                for document, expected in (
                    (request, {"result": {"account_id": owner_id}}),
                    ({"op": "list"}, {"error": "invalid"}),
                ):
                    handler = ACCOUNTS.ManagementRequest.__new__(
                        ACCOUNTS.ManagementRequest
                    )
                    handler.server = server
                    handler.rfile = BytesIO(json.dumps(document).encode())
                    handler.wfile = BytesIO()
                    handler.handle()
                    self.assertEqual(json.loads(handler.wfile.getvalue()), expected)

    def test_pam_proof_is_bound_to_one_attempt_and_can_only_be_used_once(self):
        proofs = ACCOUNTS.Proofs()
        token = proofs.create("matching-state", "operator")
        self.assertIsNone(proofs.take(token, "other-state"))
        self.assertEqual(proofs.take(token, "matching-state"), "operator")
        self.assertIsNone(proofs.take(token, "matching-state"))

    def test_each_sign_in_serves_a_fresh_password_form(self):
        handler = ACCOUNTS.PamRequest.__new__(ACCOUNTS.PamRequest)
        handler.request_version = "HTTP/1.1"
        handler.requestline = "GET /oidc/callback/pam HTTP/1.1"
        handler.wfile = BytesIO()
        with patch.object(ACCOUNTS.secrets, "token_urlsafe", return_value="csrf-test"):
            handler.show("sign-in-state")
        headers, _, form = handler.wfile.getvalue().decode().partition("\r\n\r\n")
        self.assertIn("Referrer-Policy: strict-origin", headers.splitlines())
        self.assertIn('<label>Username <input name="username"', form)
        self.assertIn('name="password" autocomplete="current-password"', form)
        self.assertIn('name="csrf" value="csrf-test"', form)
        self.assertNotIn("Authorization", form)


if __name__ == "__main__":
    unittest.main()
