"""Synthetic release bundles and Docker calls; never touch a running stack."""

import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import compose
import upgrade

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT.parent / ".github/scripts"))
import package_release

def toml_dump(document):
    """Serialize the string/numeric/list/table types used by deployment configuration."""
    lines = []
    def scalar(value):
        if isinstance(value, bool):
            return "true" if value else "false"
        if isinstance(value, (str, int, float, list)):
            return json.dumps(value, ensure_ascii=False)
        raise ValueError("unsupported configuration value")
    def table(values, prefix):
        if prefix:
            lines.extend(["", "[" + ".".join(json.dumps(key) for key in prefix) + "]"])
        for key, value in values.items():
            if not isinstance(value, dict):
                lines.append(json.dumps(key) + " = " + scalar(value))
        for key, value in values.items():
            if isinstance(value, dict):
                table(value, [*prefix, key])
    table(document, [])
    return "\n".join(lines) + "\n"



class UpgradeTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.directory = Path(self.temporary.name).resolve()
        self.config = self.directory / "operator.toml"
        self.config.write_bytes((ROOT / "config.example.toml").read_bytes())
        self.original = self.config.read_bytes()
        self.output = self.directory / "release"
        package_release.package("0.2.0", "Example/proton-mcp", "c" * 40,
                                "sha256:" + "a" * 64, "sha256:" + "b" * 64, self.output)
        self.archive = (self.output / upgrade.ASSET).read_bytes()
        self.digest = hashlib.sha256(self.archive).hexdigest()
        self.state = upgrade.state_directory(self.config)
        self.state.mkdir()
        self.calls = []

    def docker(self, document, arguments, directory):
        self.calls.append((document, arguments))

    def install(self, docker=None):
        with patch.object(upgrade, "fetch_release", return_value=("v0.2.0", self.digest, self.archive)):
            upgrade.install(ROOT, self.config, "Example/proton-mcp", "v0.2.0", docker or self.docker)

    def configure(self, change):
        config = tomllib.loads(self.original.decode())
        change(config)
        self.config.write_text(toml_dump(config))

    def test_complete_upgrade_preserves_config_and_uses_release_images(self):
        self.install()
        self.assertEqual(self.config.read_bytes(), self.original)
        self.assertEqual([args[0] for _, args in self.calls], ["config", "pull", "down", "up", "ps"])
        document = self.calls[1][0]
        images = upgrade.manifest(self.output)["images"]
        self.assertEqual(document["services"]["proton-mcp"]["image"], images["mcp_image"])
        self.assertEqual(document["services"]["bridge"]["image"], images["bridge_image"])
        self.assertEqual(document["services"]["dashboard"]["image"], images["mcp_image"])
        self.assertFalse(any("build" in service for service in document["services"].values()))
        self.assertEqual(self.calls[2][1], ["down"])
        self.assertEqual(set(document["volumes"]), set(self.calls[2][0]["volumes"]))
        self.assertIn("--wait", self.calls[3][1])
        # A normal invocation of the original launcher follows the installed release.
        rendered = subprocess.check_output([sys.executable, str(ROOT / "compose/compose.py"),
                    "--config", str(self.config), "--render"], text=True)
        self.assertEqual(json.loads(rendered)["services"]["proton-mcp"]["image"], images["mcp_image"])

    def test_bundle_renders_all_six_variants_with_pinned_defaults(self):
        upgrade.unpack(self.archive, self.directory / "bundle")
        root = self.directory / "bundle/deploy"
        for route in ("direct", "tunnel"):
            for mode in ("none", "static-token", "oauth"):
                with self.subTest(route=route, mode=mode):
                    def change(config):
                        config["deployment"]["route"] = route
                        config["auth_mode"] = mode
                        config["listen_addr"] = "127.0.0.1:8765" if route == "tunnel" else "0.0.0.0:8765"
                    self.configure(change)
                    document = upgrade.render_release(root, self.config)
                    self.assertTrue(all("@sha256:" in service["image"] for service in document["services"].values()))
                    self.assertEqual("tunnel-client" in document["services"], route == "tunnel")

    def test_second_upgrade_uses_previous_release_for_shutdown(self):
        self.install()
        previous = upgrade.active_root(self.config)
        package_release.package("0.2.1", "Example/proton-mcp", "d" * 40,
                                "sha256:" + "e" * 64, "sha256:" + "f" * 64, self.output)
        archive = (self.output / upgrade.ASSET).read_bytes()
        digest = hashlib.sha256(archive).hexdigest()
        self.calls.clear()
        with patch.object(upgrade, "fetch_release", return_value=("v0.2.1", digest, archive)):
            upgrade.install(previous, self.config, "Example/proton-mcp", "v0.2.1", self.docker)
        self.assertIn(":0.2.0@", self.calls[2][0]["services"]["proton-mcp"]["image"])
        self.assertIn(":0.2.1@", self.calls[3][0]["services"]["proton-mcp"]["image"])
        rendered = subprocess.check_output([sys.executable, str(ROOT / "compose/compose.py"),
                    "--config", str(self.config), "--render"], text=True)
        self.assertIn(":0.2.1@", json.loads(rendered)["services"]["proton-mcp"]["image"])
        self.assertEqual(self.config.read_bytes(), self.original)

    def test_kubernetes_bundle_uses_release_images_for_every_container(self):
        from collections import Counter
        upgrade.unpack(self.archive, self.directory / "kubernetes-bundle")
        root = self.directory / "kubernetes-bundle/deploy/kubernetes"
        images = upgrade.manifest(self.output)["images"]
        example = root / "example"
        path = example / "kustomization.yaml"
        original = path.read_text()
        for tunnel in (False, True):
            path.write_text(original + "\ncomponents:\n  - ../components/monitoring\n" + ("  - ../components/tunnel\n" if tunnel else "")
                + "patches:\n  - path: telemetry-secrets.example.yaml\n")
            rendered = subprocess.check_output(["kubectl", "kustomize", str(example)], text=True)
            self.assertIn("name: proton-mcp-metrics", rendered)
            self.assertIn("secretName: proton-mcp-telemetry", rendered)
            actual = Counter(line.strip().split(": ", 1)[1] for line in rendered.splitlines()
                             if line.strip().startswith("image: "))
            expected = Counter({images["mcp_image"]: 4 if tunnel else 3, images["bridge_image"]: 2})
            if tunnel:
                expected[images["tunnel_image"]] = 1
            self.assertEqual(actual, expected)
            self.assertNotIn(":local", rendered)

    def test_explicit_overrides_survive_and_tunnel_is_pulled(self):
        def change(config):
            config["deployment"].update(route="tunnel", bridge_image="example.invalid/custom:1")
            config["listen_addr"] = "127.0.0.1:8765"
        self.configure(change)
        before = self.config.read_bytes()
        self.install()
        document, args = self.calls[1]
        self.assertIn("tunnel-client", args)
        self.assertEqual(document["services"]["bridge"]["image"], "example.invalid/custom:1")
        tunnel_mount = document["services"]["tunnel-client"]["volumes"][0]
        self.assertEqual(tunnel_mount["source"], str(self.config.parent / "private/tunnel"))
        for service in document["services"].values():
            config_mounts = [mount for mount in service["volumes"] if mount["target"] == "/run/mcp-config.toml"]
            for mount in config_mounts:
                self.assertEqual(mount["source"], str(self.config))
        self.assertEqual(self.config.read_bytes(), before)

    def test_local_override_is_inspected_not_pulled(self):
        self.configure(lambda config: config["deployment"].update(mcp_image="proton-mcp:local"))
        real_run = subprocess.run
        def run(args, **kwargs):
            if args[:3] == ["docker", "image", "inspect"]:
                return subprocess.CompletedProcess(args, 0)
            return real_run(args, **kwargs)
        with patch.object(upgrade.subprocess, "run", side_effect=run):
            self.install()
        self.assertNotIn("proton-mcp", self.calls[1][1])
        self.assertIn("bridge", self.calls[1][1])

    def test_pull_failure_never_stops_or_changes_active_release(self):
        def docker(document, arguments, directory):
            self.docker(document, arguments, directory)
            if arguments[0] == "pull":
                raise subprocess.CalledProcessError(1, "synthetic pull failure")
        with self.assertRaises(subprocess.CalledProcessError):
            self.install(docker)
        self.assertEqual([args[0] for _, args in self.calls], ["config", "pull"])
        self.assertIsNone(upgrade.active_root(self.config))
        self.assertEqual(self.config.read_bytes(), self.original)

    def test_config_error_precedes_docker_and_shutdown(self):
        self.configure(lambda config: config["deployment"].update(mcp_host="0.0.0.0"))
        with self.assertRaises(subprocess.CalledProcessError):
            self.install()
        self.assertEqual(self.calls, [])
        self.assertIsNone(upgrade.active_root(self.config))

    def test_startup_failure_keeps_new_launcher_for_recovery(self):
        def docker(document, arguments, directory):
            self.docker(document, arguments, directory)
            if arguments[0] == "up":
                raise subprocess.CalledProcessError(1, "synthetic startup failure")
        with self.assertRaises(subprocess.CalledProcessError):
            self.install(docker)
        self.assertIsNotNone(upgrade.active_root(self.config))
        self.assertEqual(self.calls[2][1], ["down"])
        self.assertEqual(self.config.read_bytes(), self.original)

    def test_configuration_edit_during_pull_aborts_before_stop(self):
        def docker(document, arguments, directory):
            self.docker(document, arguments, directory)
            if arguments[0] == "pull":
                self.config.write_bytes(self.original + b"\n# operator edit\n")
        with self.assertRaisesRegex(ValueError, "changed during"):
            self.install(docker)
        self.assertNotIn("down", [args[0] for _, args in self.calls])

    def test_wrong_repository_is_rejected_before_executing_bundle(self):
        with patch.object(upgrade, "fetch_release", return_value=("v0.2.0", self.digest, self.archive)):
            with self.assertRaisesRegex(ValueError, "does not match"):
                upgrade.install(ROOT, self.config, "Another/repo", None, self.docker)
        self.assertEqual(self.calls, [])

    def test_edited_cached_bundle_is_not_executed(self):
        self.install()
        root = upgrade.active_root(self.config)
        (root / "compose/compose.py").write_text("raise RuntimeError('modified bundle executed')")
        self.calls.clear()
        with self.assertRaisesRegex(ValueError, "Cached release has changed"):
            self.install()
        self.assertEqual(self.calls, [])

    def test_repository_is_taken_from_bundle_or_github_origin(self):
        self.assertEqual(upgrade.repository_for(self.output), "Example/proton-mcp")
        for origin in ("git@github.com:Example/proton-mcp.git", "https://github.com/Example/proton-mcp.git",
                       "ssh://git@github.com/Example/proton-mcp.git"):
            with patch.object(upgrade.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, origin)):
                self.assertEqual(upgrade.repository_for(ROOT), "Example/proton-mcp")
        with patch.object(upgrade.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "")):
            with self.assertRaisesRegex(ValueError, "--repository"):
                upgrade.repository_for(ROOT)

    def test_bundle_allowlist_excludes_secrets_and_rejects_unsafe_entries(self):
        with tarfile.open(fileobj=io.BytesIO(self.archive), mode="r:gz") as tar:
            names = set(tar.getnames())
        self.assertEqual(names, {"deploy/" + name for name in upgrade.BUNDLE_FILES})
        self.assertNotIn("deploy/config.toml", names)
        for name, kind in (("../escaped", tarfile.REGTYPE), ("deploy/compose/compose.py", tarfile.SYMTYPE)):
            data = io.BytesIO()
            with tarfile.open(fileobj=data, mode="w:gz") as tar:
                member = tarfile.TarInfo(name)
                member.type = kind
                member.linkname = "/tmp/synthetic"
                tar.addfile(member)
            with self.assertRaises(ValueError):
                upgrade.unpack(data.getvalue(), self.directory / "unsafe")

    def test_download_rejects_drafts_missing_assets_and_bad_checksum(self):
        release = {"tag_name": "v0.2.0", "draft": False, "prerelease": False,
                   "assets": [{"name": upgrade.ASSET}, {"name": upgrade.ASSET + ".sha256"}]}
        for modification in ({"draft": True}, {"prerelease": True}, {"assets": []}, {"tag_name": "proton-mcp-v0.2.0"}):
            with patch.object(upgrade, "download", return_value=json.dumps({**release, **modification}).encode()):
                with self.assertRaises(ValueError):
                    upgrade.fetch_release("Example/proton-mcp", None)
        with patch.object(upgrade, "download", side_effect=[json.dumps(release).encode(),
                          ("0" * 64 + "  " + upgrade.ASSET).encode(), self.archive]):
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                upgrade.fetch_release("Example/proton-mcp", "v0.2.0")

    def test_download_resolves_latest_to_exact_completed_release(self):
        release = {"tag_name": "v0.2.0", "draft": False, "prerelease": False,
                   "assets": [{"name": upgrade.ASSET}, {"name": upgrade.ASSET + ".sha256"}]}
        with patch.object(upgrade, "download", side_effect=[json.dumps(release).encode(),
                          (self.output / (upgrade.ASSET + ".sha256")).read_bytes(), self.archive]) as download:
            self.assertEqual(upgrade.fetch_release("Example/proton-mcp", None), ("v0.2.0", self.digest, self.archive))
        self.assertTrue(download.call_args_list[0].args[0].endswith("/latest"))
        self.assertIn("/v0.2.0/", download.call_args_list[1].args[0])


if __name__ == "__main__":
    unittest.main()
