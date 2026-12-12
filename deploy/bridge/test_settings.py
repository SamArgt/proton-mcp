"""Configuration validation without Bridge, gRPC or mailbox credentials."""
import sys
from pathlib import Path
import unittest
import tempfile
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).parent / "guided"))
from settings import Settings
from handoff import Handoff, RecoveryRequired
from volumes import prepare


class VolumeTests(unittest.TestCase):
    def test_existing_bridge_home_must_be_private_and_not_a_link(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "data"
            prepare(home)
            marker = home / "marker"
            marker.write_text("retained")
            prepare(home)
            self.assertEqual(marker.read_text(), "retained")
            link = home.with_name("link")
            link.symlink_to(home)
            with self.assertRaises(SystemExit):
                prepare(link)
            home.chmod(0o750)
            with self.assertRaises(SystemExit):
                prepare(home)
            self.assertEqual(home.stat().st_mode & 0o7777, 0o750)


class SettingsTests(unittest.TestCase):
    def test_defaults_and_route(self):
        for route in ("direct", "tunnel"):
            s = Settings.from_document({"deployment": {"route": route}})
            self.assertEqual((s.health_host, s.health_port), ("127.0.0.1", 8765))
            self.assertEqual(s.password_max_bytes, 4096)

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
        settings = Settings.from_document({})
        user = SimpleNamespace(id="synthetic", username="synthetic", addresses=["test@example.invalid"],
                               password=b"x" * settings.credential_field_bytes)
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
