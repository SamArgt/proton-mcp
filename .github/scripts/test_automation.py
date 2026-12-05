"""Exercise path selection, release history and plugin updates with synthetic Git repositories."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from automation import (IMAGE_PATHS, PLUGIN_MANIFEST, VERSION_FILE, changed_paths,
                        check_plugin, check_version_floors, classify, release_plan, version)

SCRIPT = Path(__file__).with_name("automation.py").resolve()


class SelectionTests(unittest.TestCase):
    def test_docs_and_nonimage_configuration_do_not_build_images(self):
        for path in ("docs/deployment.md", "deploy/compose.py", "deploy/config.example.toml",
                     "package.json", "package-lock.json"):
            with self.subTest(path=path):
                result = classify([path])
                self.assertTrue(result["docs"])
                self.assertFalse(result["rust"])
                self.assertFalse(result["has_images"])
                self.assertFalse(result["plugin"])

    def test_source_selects_only_server(self):
        result = classify(["src/mail/mime.rs"])
        self.assertTrue(result["rust"])
        self.assertEqual(result["images"]["include"], [{"component": "proton-mcp"}])

    def test_tests_do_not_rebuild_server(self):
        result = classify(["tests/imap.rs"])
        self.assertTrue(result["rust"])
        self.assertFalse(result["has_images"])

    def test_bridge_test_selects_only_bridge(self):
        result = classify(["deploy/bridge/test_settings.py"])
        self.assertFalse(result["rust"])
        self.assertEqual(result["images"]["include"], [{"component": "proton-bridge"}])

    def test_plugin_changes_select_version_check_without_builds(self):
        result = classify(["plugins/proton/skills/search-mail/SKILL.md"])
        self.assertTrue(result["plugin"])
        self.assertTrue(result["docs"])
        self.assertFalse(result["has_images"])

    def test_workflow_changes_exercise_all_checks(self):
        result = classify([".github/workflows/ci.yml"])
        self.assertTrue(all(result[name] for name in ("rust", "docs", "plugin", "automation")))
        self.assertEqual(len(result["images"]["include"]), 2)

    def test_empty_change_runs_no_expensive_checks(self):
        self.assertFalse(classify([])["has_images"])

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
        self.write(VERSION_FILE, json.dumps({name: "0.1.0" for name in IMAGE_PATHS}))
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
        return self.git("rev-parse", "HEAD")

    def release(self, component="proton-mcp", value="0.1.0", sha=None, draft=False):
        sha = sha or self.base
        tag = f"{component}-v{value}"
        if not draft:
            self.git("tag", tag, sha)
        return {"tag_name": tag, "draft": draft, "target_commitish": sha, "prerelease": False}

    def plan(self, component="proton-mcp", releases=(), head="HEAD"):
        return release_plan(component, head, "Example/Proton-MCP", releases)

    def test_first_release_bootstraps_independent_versions(self):
        for component in IMAGE_PATHS:
            plan = self.plan(component)
            self.assertEqual(plan["version"], "0.1.0")
            self.assertEqual(plan["image"], f"ghcr.io/example/proton-mcp/{component}")

    def test_docs_only_commit_does_not_release_either_image(self):
        releases = [self.release(name) for name in IMAGE_PATHS]
        self.write("docs/deployment.md", "Only documentation.")
        self.commit()
        for component in IMAGE_PATHS:
            self.assertFalse(self.plan(component, releases)["changed"])

    def test_failed_release_is_recovered_from_last_published_image(self):
        releases = [self.release(name) for name in IMAGE_PATHS]
        self.write("src/main.rs", "// changed server\n")
        self.commit()  # No release was completed for this commit.
        self.write("docs/deployment.md", "Later merge.")
        self.commit()
        self.assertEqual(self.plan(releases=releases)["version"], "0.1.1")
        self.assertFalse(self.plan("proton-bridge", releases)["changed"])

    def test_bridge_check_changes_do_not_publish(self):
        release = self.release("proton-bridge")
        self.write("deploy/bridge/check.py", "# test only")
        self.commit()
        self.assertFalse(self.plan("proton-bridge", [release])["changed"])

    def test_shared_build_configuration_releases_both_images(self):
        releases = [self.release(name) for name in IMAGE_PATHS]
        self.write(".github/actions/build-image/action.yml", "# changed build configuration")
        self.commit()
        for component in IMAGE_PATHS:
            self.assertEqual(self.plan(component, releases)["version"], "0.1.1")

    def test_deletion_is_a_relevant_image_change(self):
        release = self.release()
        Path("src/main.rs").unlink()
        self.commit()
        self.assertEqual(self.plan(releases=[release])["version"], "0.1.1")

    def test_rename_detects_both_paths(self):
        Path("src/main.rs").rename("outside.rs")
        head = self.commit()
        self.assertEqual(set(changed_paths(self.base, head)), {"src/main.rs", "outside.rs"})

    def test_image_floor_only_releases_its_own_component(self):
        releases = [self.release(name) for name in IMAGE_PATHS]
        self.write(VERSION_FILE, json.dumps({"proton-mcp": "0.1.0", "proton-bridge": "1.0.0"}))
        self.commit()
        self.assertFalse(self.plan(releases=releases)["changed"])
        self.assertEqual(self.plan("proton-bridge", releases)["version"], "1.0.0")

    def test_draft_retry_reuses_reserved_version(self):
        release = self.release()
        self.write("src/main.rs", "// changed")
        head = self.commit()
        draft = self.release(value="0.1.1", sha=head, draft=True)
        plan = self.plan(releases=[release, draft])
        self.assertTrue(plan["draft_exists"])
        self.assertEqual(plan["version"], "0.1.1")

    def test_another_commit_cannot_reuse_a_draft_version(self):
        release = self.release()
        draft = self.release(value="0.1.1", draft=True)
        self.write("src/main.rs", "// changed")
        self.commit()
        self.assertEqual(self.plan(releases=[release, draft])["version"], "0.1.2")

    def test_published_retry_and_older_queued_run_are_noops(self):
        self.write("src/main.rs", "// changed")
        head = self.commit()
        release = self.release(value="0.1.1", sha=head)
        self.assertFalse(self.plan(releases=[release])["changed"])
        self.assertFalse(self.plan(releases=[release], head=self.base)["changed"])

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

    def test_missing_component_floor_fails_validation(self):
        self.write(VERSION_FILE, '{"proton-mcp":"0.1.0"}')
        with self.assertRaises(ValueError):
            check_version_floors()

    def test_unrelated_published_history_is_rejected(self):
        release = self.release()
        self.git("checkout", "--orphan", "different-history")
        self.write("src/main.rs", "// independent root commit")
        head = self.commit()
        with self.assertRaisesRegex(ValueError, "not an ancestor"):
            self.plan(releases=[release], head=head)

    def test_cli_writes_workflow_booleans_and_matrix(self):
        self.write("src/main.rs", "// server change")
        head = self.commit()
        output = Path(self.directory.name) / "outputs"
        subprocess.run([os.sys.executable, str(SCRIPT), "changes", "--base", self.base,
                        "--head", head], env=dict(os.environ, GITHUB_OUTPUT=str(output)),
                       check=True, capture_output=True, text=True)
        values = dict(line.split("=", 1) for line in output.read_text().splitlines())
        self.assertEqual(values["rust"], "true")
        self.assertEqual(values["plugin"], "false")
        self.assertEqual(json.loads(values["images"]), {"include": [{"component": "proton-mcp"}]})

    def test_cli_reads_paginated_release_history(self):
        release = self.release()
        self.write("src/main.rs", "// server change")
        head = self.commit()
        self.write("releases.json", json.dumps([[release], []]))
        result = subprocess.run([os.sys.executable, str(SCRIPT), "plan", "--component", "proton-mcp",
                                 "--head", head, "--repository", "Example/Proton-MCP",
                                 "--releases", "releases.json"],
                                check=True, capture_output=True, text=True)
        self.assertEqual(json.loads(result.stdout)["tag"], "proton-mcp-v0.1.1")


if __name__ == "__main__":
    unittest.main()
