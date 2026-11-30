"""Isolated account-helper privilege and lifecycle checks."""

import importlib.util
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
        self.lookup = fixtures[0].start()
        fixtures[1].start()
        self.addCleanup(fixtures[0].stop)
        self.addCleanup(fixtures[1].stop)

    def command(self, program, args, body=None):
        if program == "useradd":
            self.users[args[-1]] = SimpleNamespace(pw_uid=1001, pw_gid=1001)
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
                self.accounts.perform({"op": "delete", "username": "owner"})
            created = self.accounts.perform(
                {"op": "create", "username": "operator", "password": "test-only"}
            )
            self.assertEqual(created, {"username": "operator", "managed": True})
            self.accounts.perform(
                {"op": "password", "username": "operator", "password": "test-reset"}
            )
            self.accounts.perform({"op": "delete", "username": "operator"})
            self.assertIsNone(self.users.get("operator"))
            self.assertEqual(
                self.accounts.perform({"op": "list"}),
                [{"username": "owner", "managed": False}],
            )

    def test_invalid_target_and_preexisting_user_never_run_command(self):
        self.users["ordinary"] = SimpleNamespace(pw_uid=1002, pw_gid=1002)
        with patch.object(ACCOUNTS, "command") as runner:
            for name in ["root", "-option", "ordinary", "operator\n"]:
                with self.assertRaises(ACCOUNTS.AccountError):
                    self.accounts.perform({"op": "delete", "username": name})
            runner.assert_not_called()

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
