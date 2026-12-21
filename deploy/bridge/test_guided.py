"""Synthetic account lifecycle against generated v3 Bridge protocol messages."""
import base64
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import AsyncMock

import bridge_pb2 as pb
from helper import Controller
from settings import Settings
from handoff import Handoff, RecoveryRequired


class GuidedLogin(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        home = Path(tmp.name)
        self.root = home / "mail"
        self.root.mkdir()
        self.api = AsyncMock()
        self.api.GetUserList.return_value = pb.UserListResponse()
        self.api.MailServerSettings.return_value = pb.ImapSmtpSettings(imapPort=1143, smtpPort=1025)
        self.helper = Controller(self.api, (), Handoff(home, self.root))
        self.helper.certificate = AsyncMock(return_value=b"synthetic exported certificate")
        self.user = pb.User(id="synthetic-id", username="synthetic", addresses=["user@example.invalid"],
                            state=pb.CONNECTED, password=b"local-test-password")

    async def test_configured_login_limits_and_rpc_timeout(self):
        self.helper.settings = Settings(password_max_bytes=4, username_max_bytes=3, rpc_timeout_seconds=2)
        await self.helper.refresh()
        self.assertEqual(self.api.GetUserList.await_args.kwargs["timeout"], 2)
        self.assertFalse(await self.helper.action({"action": "login", "username": "long", "password": "pass"}))
        self.assertFalse(await self.helper.action({"action": "login", "username": "abc", "password": "large"}))
        self.api.Login.assert_not_awaited()
        self.assertTrue(await self.helper.action({"action": "login", "username": "abc", "password": "pass"}))

    async def connected(self):
        await self.helper.refresh()
        self.assertTrue(await self.helper.action({"action": "login", "username": "synthetic", "password": "test"}))
        self.assertFalse(await self.helper.action({"action": "login", "username": "second", "password": "test"}))
        req = self.api.Login.await_args.args[0]
        self.assertEqual(req.password, base64.b64encode(b"test"))
        for field, action in [("tfaRequested", "totp"), ("twoPasswordRequested", "mailbox_password")]:
            event = pb.StreamEvent()
            getattr(event.login, field).username = "synthetic"
            await self.helper.event(event)
            self.assertEqual(self.helper.snapshot()["phase"], action)
            self.assertTrue(await self.helper.action({"action": action, "password": "synthetic-response"}))
        self.api.GetUserList.return_value = pb.UserListResponse(users=[self.user])
        event = pb.StreamEvent()
        event.login.finished.userID = self.user.id
        await self.helper.event(event)
        self.assertEqual(self.helper.snapshot()["account"], "connected")

    async def test_login_sync_logout_reconnect_and_rotation(self):
        await self.connected()
        old = os.readlink(self.root / "current")
        self.assertNotIn("local-test-password", str(self.helper.snapshot()))
        event = pb.StreamEvent()
        event.user.syncProgressEvent.userID = self.user.id
        event.user.syncProgressEvent.progress = .5
        await self.helper.event(event)
        self.assertEqual(self.helper.snapshot()["progress"], .5)
        self.assertTrue(await self.helper.action({"action": "logout"}))
        self.assertEqual(self.helper.phase, "logout")
        self.api.GetUserList.return_value = pb.UserListResponse()
        await self.helper.refresh()
        self.assertEqual(self.helper.snapshot()["account"], "signed_out")
        self.assertFalse(await self.helper.action({"action": "login", "username": "different", "password": "test"}))
        self.user.password = b"rotated-test-password"
        await self.connected()
        self.assertNotEqual(os.readlink(self.root / "current"), old)
        self.assertEqual(self.helper.snapshot()["notice"], "ready")
        self.assertFalse((self.root / old).exists())
        self.assertIn("rotated-test-password", (self.root / "current/credential.toml").read_text())

    async def test_smtp_port_and_sender_publish_atomically_and_tls_mode_is_required(self):
        await self.connected()
        original = os.readlink(self.root / "current")
        self.api.MailServerSettings.return_value.smtpPort = 2025
        self.user.addresses[0] = "sender@example.invalid"
        self.api.GetUserList.return_value = pb.UserListResponse(users=[self.user])
        await self.helper.refresh()
        published = json.loads((self.root / "current/mailbox.json").read_bytes())
        self.assertRegex(published["bridge_version"], r"^v[0-9]+\.[0-9]+\.[0-9]+$")
        self.assertEqual(published["smtp_port"], 2025)
        self.assertEqual(published["sender"], "sender@example.invalid")
        self.assertNotEqual(os.readlink(self.root / "current"), original)
        current = os.readlink(self.root / "current")
        self.api.MailServerSettings.return_value.useSSLForSmtp = True
        with self.assertRaisesRegex(RecoveryRequired, "settings"):
            await self.helper.refresh()
        self.assertEqual(os.readlink(self.root / "current"), current)

    async def test_owner_and_certificate_changes_preserve_previous_generation(self):
        await self.connected()
        previous = os.readlink(self.root / "current")
        handoff = Handoff(self.root.parent, self.root)
        with self.assertRaisesRegex(RecoveryRequired, "pin"):
            handoff.publish(self.user, 1143, b"unexpected certificate", 1025)
        self.user.id = "different"
        with self.assertRaisesRegex(RecoveryRequired, "conflict"):
            handoff.publish(self.user, 1143, b"synthetic exported certificate", 1025)
        self.assertEqual(os.readlink(self.root / "current"), previous)

    async def test_existing_account_requires_adoption_and_unsupported_challenges_abort(self):
        self.api.GetUserList.return_value = pb.UserListResponse(users=[self.user])
        await self.helper.refresh()
        self.assertEqual(self.helper.account, "existing")
        self.assertFalse((self.root / "current").exists())
        self.assertTrue(await self.helper.action({"action": "adopt"}))
        self.api.GetUserList.return_value = pb.UserListResponse()
        await self.helper.refresh()
        await self.helper.action({"action": "login", "username": "synthetic", "password": "test"})
        event = pb.StreamEvent()
        event.login.hvRequested.hvUrl = "https://example.invalid/synthetic-token"
        await self.helper.event(event)
        self.api.LoginAbort.assert_awaited_once()
        self.assertEqual(self.helper.snapshot()["notice"], "unsupported")
        self.assertNotIn("synthetic-token", str(self.helper.snapshot()))


if __name__ == "__main__":
    unittest.main()
