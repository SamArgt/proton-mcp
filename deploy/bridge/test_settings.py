"""Configuration validation without Bridge, gRPC or mailbox credentials."""
import sys
from pathlib import Path
import unittest
import tempfile
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).parent / "guided"))
from settings import Settings
from handoff import Handoff, RecoveryRequired


class SettingsTests(unittest.TestCase):
    def test_defaults_and_overrides(self):
        s = Settings.from_document({"listen_addr": "0.0.0.0:9000", "bridge_helper": {
            "rpc_timeout_seconds": 2, "control_timeout_seconds": 4, "password_max_bytes": 64}})
        self.assertEqual((s.health_host, s.health_port), ("127.0.0.1", 9000))
        self.assertEqual(s.password_max_bytes, 64)
        self.assertEqual(Settings.from_document({"listen_addr": "[::]:9001"}).health_host, "::1")

    def test_invalid_configuration_fails(self):
        for fields in ({"unknown": 1}, {"control_concurrency": 1.5}, {"rpc_timeout_seconds": 0},
                       {"rpc_timeout_seconds": float('inf')}, {"rpc_timeout_seconds": True},
                       {"rpc_timeout_seconds": 10}, {"password_max_bytes": -1},
                       {"startup_timeout_seconds": 86401}, {"control_request_max_bytes": 2**31}):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                Settings.from_document({"bridge_helper": fields})

    def test_mail_credential_limit_is_shared_and_validated(self):
        for value in (0, -1, 1.5, True, 2**31):
            with self.subTest(value=value), self.assertRaises(ValueError):
                Settings.from_document({"mail": {"credential_field_bytes": value}})
        with self.assertRaises(ValueError):
            Settings.from_document({"bridge_helper": {"credential_field_bytes": 8192}})
        settings = Settings.from_document({"mail": {"credential_field_bytes": 4100}})
        user = SimpleNamespace(id="synthetic", username="synthetic", addresses=["test@example.invalid"],
                               password=b"x" * 4100)
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            output = home / "mail"
            output.mkdir()
            handoff = Handoff(home, output, settings)
            handoff.publish(user, 1143, b"synthetic certificate", 1025)
            current = (output / "current").readlink()
            user.password += b"x"
            with self.assertRaisesRegex(RecoveryRequired, "settings"):
                handoff.publish(user, 1143, b"synthetic certificate", 1025)
            self.assertEqual((output / "current").readlink(), current)


if __name__ == '__main__':
    unittest.main()
