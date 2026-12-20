"""Exercise path selection, release history and plugin updates with synthetic Git repositories."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from automation import (PLUGIN_MANIFEST, RELEASE_CONFIG, changed_paths,
                        check_plugin, check_release_config, classify, next_tag, release_plan, version)

SCRIPT = Path(__file__).with_name("automation.py").resolve()


class SelectionTests(unittest.TestCase):
    def test_docs_and_nonimage_configuration_do_not_build_images(self):
        for path in ("docs/deployment.md", "deploy/compose.yaml", "deploy/compose.tunnel.yaml", "deploy/config.example.toml",
                     "package.json", "package-lock.json"):
            with self.subTest(path=path):
                result = classify([path])
                self.assertTrue(result["docs"])
                self.assertFalse(result["rust"])
                self.assertFalse(result["kubernetes"] or result["bridge_only"])
                self.assertFalse(result["plugin"])

    def test_source_selects_kubernetes(self):
        result = classify(["src/mail/mime.rs"])
        self.assertTrue(result["rust"])
        self.assertTrue(result["kubernetes"])
        self.assertFalse(result["bridge_only"])

    def test_tests_do_not_rebuild_server(self):
        result = classify(["tests/imap.rs"])
        self.assertTrue(result["rust"])
        self.assertFalse(result["kubernetes"] or result["bridge_only"])

    def test_bridge_test_selects_only_bridge(self):
        result = classify(["deploy/bridge/test_settings.py"])
        self.assertFalse(result["rust"])
        self.assertTrue(result["bridge_only"])
        self.assertFalse(result["kubernetes"])

    def test_kubernetes_covers_bridge_checks(self):
        for path in ("Dockerfile", "deploy/bridge/Dockerfile", "deploy/kubernetes/smoke.py"):
            with self.subTest(path=path):
                result = classify([path, "deploy/bridge/check.py"])
                self.assertTrue(result["kubernetes"])
                self.assertFalse(result["bridge_only"])

    def test_plugin_changes_select_version_check_without_builds(self):
        result = classify(["plugins/proton/skills/search-mail/SKILL.md"])
        self.assertTrue(result["plugin"])
        self.assertTrue(result["docs"])
        self.assertFalse(result["kubernetes"] or result["bridge_only"])

    def test_workflow_changes_exercise_all_checks(self):
        result = classify([".github/workflows/ci.yml"])
        self.assertTrue(all(result[name] for name in ("rust", "docs", "plugin", "automation")))
        self.assertTrue(result["kubernetes"])
        self.assertFalse(result["bridge_only"])

    def test_integration_selection(self):
        for path, suites in {
            "docs/development.md": "", "tests/http.rs": "",
            "src/dashboard/dashboard.js": "dashboard", "src/mail/bridge.rs": "mail oauth sdk",
            "integration/package-lock.json": "dashboard sdk", "integration/oauth.py": "oauth",
            "integration/fixture.py": "dashboard mail oauth sdk",
            "integration/requirements.txt": "dashboard mail oauth sdk",
            "integration/prepare.py": "dashboard mail oauth sdk",
        }.items():
            with self.subTest(path=path):
                self.assertEqual(classify([path])["integration"], suites)
        result = classify(["deploy/tests/compose_smoke.py"])
        self.assertTrue(result["compose"])
        self.assertFalse(result["kubernetes"] or result["rust"])
        self.assertTrue(classify(["src/mail/bridge.rs"])["compose"])

    def test_empty_change_runs_no_expensive_checks(self):
        self.assertFalse(any(classify([]).values()))

    def test_stable_versions_only(self):
        for value in ("1.2", "1.2.3-beta", "v1.2.3", "01.2.3", 123):
            with self.subTest(value=value), self.assertRaises(ValueError):
                version(value)


class GitTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.original = Path.cwd()
        os.chdir(self.directory.name)
        self.addCleanup(self.cleanup)
        self.git("init", "-q")
        self.git("config", "user.name", "Synthetic test")
        self.git("config", "user.email", "test@example.invalid")
        self.write(RELEASE_CONFIG, json.dumps({"tunnel_image": "ghcr.io/openai/tunnel-client:v1.0.0@sha256:" + "a" * 64}))
        self.write("src/main.rs", "// synthetic server\n")
        self.write("deploy/bridge/entrypoint.sh", "# synthetic wrapper\n")
        self.write(PLUGIN_MANIFEST, json.dumps({"name": "proton", "version": "0.1.0"}))
        self.write("plugins/proton/mcp.json", "{}")
        self.base = self.commit()

    def cleanup(self):
        os.chdir(self.original)
        self.directory.cleanup()

    def git(self, *args):
        return subprocess.check_output(["git", *args], text=True, stderr=subprocess.PIPE).strip()

    def write(self, name, content):
        path = Path(name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)

    def commit(self):
        self.git("add", ".")
        self.git("-c", "commit.gpgsign=false", "commit", "-qm", "Synthetic change")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")
        return self.git("rev-parse", "HEAD")

    def plan(self, tag, *releases, head="HEAD"):
        return release_plan(tag, head, "Example/Proton-MCP", releases)

    def test_initial_manual_tag_and_explicit_version(self):
        with self.assertRaisesRegex(ValueError, "first stable"):
            next_tag(self.base)
        self.git("tag", "-a", "v2.0.0", "-m", "Release")
        plan = self.plan("v2.0.0")
        self.assertTrue(plan["publish"] and plan["latest"])
        self.assertEqual(plan["version"], "2.0.0")
        self.assertEqual(plan["registry"], "ghcr.io/example/proton-mcp")
        self.assertEqual(next_tag(self.base), {"tag": "v2.0.0", "create": False})

    def test_release_cache_is_shared_across_tags_and_separate_from_images(self):
        self.git("tag", "v1.0.0")
        self.write("change", "Next release")
        self.git("tag", "v1.0.1", self.commit())
        for tag in ("v1.0.0", "v1.0.1"):
            plan = self.plan(tag, head=tag)
            self.assertEqual(plan["mcp_cache"], "ghcr.io/example/proton-mcp/buildcache-mcp:latest")

    def test_manual_minor_resets_patch_and_ignores_prereleases(self):
        for tag in ("v0.9.9", "v0.10.0", "v1.0.0-rc.1", "plugin-v2.0.0"):
            self.git("tag", tag)
        self.write("docs/deployment.md", "Documentation only.")
        merge = self.commit()
        self.write("later", "Later unrelated merge")
        self.commit()
        self.assertEqual(next_tag(merge), {"tag": "v0.10.1", "create": True})
        self.git("tag", "v0.10.1", merge)
        self.assertEqual(next_tag(merge), {"tag": "v0.10.1", "create": False})
        self.assertTrue(self.plan("v0.10.1", head=merge)["publish"])
        self.assertEqual(next_tag("HEAD")["tag"], "v0.10.2")

    def test_dispatch_retry_recovers_original_tag_after_newer_release(self):
        self.git("tag", "v0.2.0")
        self.write("change", "First merge")
        merge = self.commit()
        tag = next_tag(merge)["tag"]
        self.git("tag", tag, merge)
        self.write("change", "Next merge")
        self.git("tag", "v0.2.2", self.commit())
        self.assertEqual(next_tag(merge), {"tag": "v0.2.1", "create": False})
        self.assertTrue(self.plan(tag, head=merge)["publish"])
        self.git("tag", "v0.3.0", merge)
        with self.assertRaisesRegex(ValueError, "Multiple stable tags"):
            next_tag(merge)

    def test_late_merge_and_mismatched_sha(self):
        self.write("later", "Newer merge")
        self.commit()
        self.git("tag", "v0.2.0")
        self.assertFalse(next_tag(self.base)["tag"])
        with self.assertRaisesRegex(ValueError, "workflow commit"):
            self.plan("v0.2.0", head=self.base)

    def test_only_stable_tag_versions_can_publish(self):
        for tag in ("v0.2.0-rc.1", "0.2.0", "v0.2.00", "v1.2.3.4", "v1.2.x"):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                self.plan(tag)

    def test_reject_unmerged_commits_for_both_paths(self):
        self.write("branch", "Unmerged work")
        head = self.commit()
        self.git("tag", "v0.2.0")
        self.git("update-ref", "refs/remotes/origin/main", self.base)
        with self.assertRaisesRegex(ValueError, "on main"):
            self.plan("v0.2.0")
        with self.assertRaisesRegex(ValueError, "on main"):
            next_tag(head)

    def test_draft_retry_checks_target_and_never_republishes(self):
        self.git("tag", "v0.2.0")
        draft = {"tag_name": "v0.2.0", "draft": True, "target_commitish": self.base}
        self.assertTrue(self.plan("v0.2.0", draft)["draft_exists"])
        with self.assertRaisesRegex(ValueError, "draft"):
            self.plan("v0.2.0", dict(draft, target_commitish="other"))
        self.assertFalse(self.plan("v0.2.0", dict(draft, draft=False))["publish"])

    def test_older_retry_keeps_latest_release(self):
        self.git("tag", "v1.9.0")
        newer = {"tag_name": "v1.10.0", "draft": False}
        self.assertFalse(self.plan("v1.9.0", newer)["latest"])

    def test_rename_detects_both_paths(self):
        Path("src/main.rs").rename("outside.rs")
        head = self.commit()
        self.assertEqual(set(changed_paths(self.base, head)), {"src/main.rs", "outside.rs"})

    def test_plugin_payload_requires_bump(self):
        self.write("plugins/proton/mcp.json", '{"changed":true}')
        head = self.commit()
        with self.assertRaisesRegex(ValueError, "version increment"):
            check_plugin(self.base, head)
        self.write(PLUGIN_MANIFEST, '{"name":"proton","version":"0.1.1"}')
        check_plugin(self.base, self.commit())

    def test_plugin_manifest_metadata_requires_bump(self):
        self.write(PLUGIN_MANIFEST, '{"name":"proton","version":"0.1.0","description":"Changed"}')
        with self.assertRaisesRegex(ValueError, "version increment"):
            check_plugin(self.base, self.commit())

    def test_plugin_file_deletion_requires_bump(self):
        Path("plugins/proton/mcp.json").unlink()
        with self.assertRaisesRegex(ValueError, "version increment"):
            check_plugin(self.base, self.commit())

    def test_version_only_regression_fails(self):
        self.write(PLUGIN_MANIFEST, '{"name":"proton","version":"0.0.9"}')
        with self.assertRaises(ValueError):
            check_plugin(self.base, self.commit())

    def test_plugin_does_not_need_bump_for_external_docs(self):
        self.write("docs/codex-plugin.md", "Documentation only.")
        check_plugin(self.base, self.commit())

    def test_initial_plugin_needs_valid_version_but_not_a_bump(self):
        self.git("rm", "-qr", "plugins")
        without_plugin = self.commit()
        check_plugin(without_plugin, self.base)

    def test_numeric_version_order(self):
        self.write(PLUGIN_MANIFEST, '{"name":"proton","version":"0.1.9"}')
        old = self.commit()
        self.write(PLUGIN_MANIFEST, '{"name":"proton","version":"0.1.10"}')
        check_plugin(old, self.commit())

    def test_invalid_release_config_fails_validation(self):
        self.write(RELEASE_CONFIG, '{"proton-mcp":"0.1.0"}')
        with self.assertRaises(ValueError):
            check_release_config()

    def test_cli_writes_workflow_booleans(self):
        self.write("src/main.rs", "// server change")
        head = self.commit()
        output = Path(self.directory.name) / "outputs"
        subprocess.run([os.sys.executable, str(SCRIPT), "changes", "--base", self.base,
                        "--head", head], env=dict(os.environ, GITHUB_OUTPUT=str(output)),
                       check=True, capture_output=True, text=True)
        values = dict(line.split("=", 1) for line in output.read_text().splitlines())
        self.assertEqual(values["rust"], "true")
        self.assertEqual(values["plugin"], "false")
        self.assertEqual(values["kubernetes"], "true")
        self.assertEqual(values["bridge_only"], "false")

    def test_cli_reads_paginated_release_history(self):
        release = {"tag_name": "v0.1.0", "draft": False}
        self.write("src/main.rs", "// server change")
        head = self.commit()
        self.git("tag", "v0.1.1")
        self.write("releases.json", json.dumps([[], [release]]))
        result = subprocess.run([os.sys.executable, str(SCRIPT), "plan", "--tag", "v0.1.1",
                                 "--head", head, "--repository", "Example/Proton-MCP",
                                 "--releases", "releases.json"],
                                check=True, capture_output=True, text=True)
        self.assertEqual(json.loads(result.stdout)["tag"], "v0.1.1")


if __name__ == "__main__":
    unittest.main()
