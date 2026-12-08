#!/usr/bin/env python3
"""Check repository links/JSON and all six Compose variants without launching them."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import copy
import unittest
try:
    import tomllib
    import yaml  # Available to the Kubernetes checker in the same interpreter.
except ImportError:
    os.execvp("uv", ["uv", "--cache-dir", "/tmp/proton-mcp-uv-cache", "run", "--python", "3.13", "--with", "PyYAML==6.0.3", "python", *sys.argv])
sys.path.insert(0, str(Path(__file__).resolve().parent / "compose"))
import compose
from urllib.parse import unquote, urlsplit


ROOT = Path(__file__).resolve().parent.parent


def heading_anchors(text):
    text = re.sub(r"```.*?```", "", text, flags=re.S)
    anchors = set()
    for heading in re.findall(r"^#{1,6}\s+(.+?)\s*#*\s*$", text, re.M):
        slug = re.sub(r"[^\w\- ]", "", heading.lower()).replace(" ", "-")
        anchor, suffix = slug, 0
        while anchor in anchors:
            suffix += 1
            anchor = f"{slug}-{suffix}"
        anchors.add(anchor)
    return anchors


def check_documents():
    pages = sorted([*ROOT.glob("*.md"), *ROOT.glob("docs/**/*.md"),
                    *ROOT.glob("plugins/**/*.md"), *ROOT.glob("tests/**/*.md")])
    for page in pages:
        text = page.read_text()
        for value in re.findall(r"```json\s*\n(.*?)\n```", text, re.S):
            json.loads(value)
        for link in re.findall(r"\[[^\]]*\]\(([^\s)]+)\)", text):
            parsed = urlsplit(link)
            if parsed.scheme:
                continue
            target = (page.parent / unquote(parsed.path)).resolve() if parsed.path else page
            assert target.is_relative_to(ROOT), f"Link leaves repository: {page}: {link}"
            assert target.exists(), f"Broken link: {page}: {link}"
            current = ROOT
            for part in target.relative_to(ROOT).parts:
                assert part in {entry.name for entry in current.iterdir()}, f"Wrong filename case: {link}"
                current /= part
            if parsed.fragment and target.suffix == ".md":
                assert unquote(parsed.fragment) in heading_anchors(target.read_text()), f"Broken heading link: {page}: {link}"
    for path in [*ROOT.glob("plugins/**/*.json"), ROOT / ".agents/plugins/marketplace.json",
                 ROOT / ".github/renovate.json"]:
        json.loads(path.read_text())
    examples = [json.loads(value) for value in re.findall(
        r"```json\s*\n(.*?)\n```", (ROOT / "docs/codex-plugin.md").read_text(), re.S)]
    for name in ("plugin.json", "mcp.json"):
        manifest = json.loads((ROOT / "plugins/proton" / name).read_text())
        assert manifest in examples, f"Plugin example out of date: {name}"
    print(f"Checked relative links, headings, filename case and JSON examples in {len(pages)} pages; plugin examples match manifests; Renovate JSON parsed.")


def check_development_tools():
    manifest = json.loads((ROOT / "package.json").read_text())
    lock = json.loads((ROOT / "package-lock.json").read_text())
    package = lock["packages"][""]
    assert lock["name"] == manifest["name"], "npm lockfile package name is out of date"
    for field in ("name", "version", "dependencies", "devDependencies", "optionalDependencies", "engines"):
        assert manifest.get(field) == package.get(field), f"npm lockfile root metadata is out of date: {field}"
    print("Checked npm development-tool manifest and lockfile metadata consistency.")


def check_compose():
    example = ROOT / "tests/fixtures/operator-config.toml"
    original = tomllib.loads(example.read_text())
    env = {key: value for key, value in os.environ.items() if not key.startswith("COMPOSE_")}
    env["COMPOSE_DISABLE_ENV_FILE"] = "1"
    for route in ("direct", "tunnel"):
        for mode in ("oauth", "static-token", "none"):
            config = copy.deepcopy(original)
            config["auth_mode"] = mode
            config["deployment"]["route"] = route
            document = compose.render(config, example)
            result = subprocess.run(["docker", "compose", "--env-file", os.devnull, "-f", "-", "config", "--format", "json"],
                input=compose.compose_json(document), cwd=ROOT / "deploy", env=env,
                check=True, capture_output=True, text=True)
            rendered = json.loads(result.stdout)
            services = rendered["services"]
            assert set(services) == ({"bridge", "proton-mcp", "dashboard"} if route == "direct" else
                                     {"bridge", "proton-mcp", "dashboard", "tunnel-client"})
            assert set(rendered["volumes"]) == {"bridge-home", "dashboard-control", "guided-mail", "guided-keys", "dashboard-token", "mail-index", "index-status", "send-receipts"}
            bridge, mcp, ui = services["bridge"], services["proton-mcp"], services["dashboard"]
            assert ui["image"] == mcp["image"]
            assert ui["command"] == ["dashboard", "--config", "/run/mcp-config.toml"] and ui["read_only"]
            assert set(ui["networks"]) == {"admin"} and not ui.get("depends_on")
            assert [(p["host_ip"], p["target"], str(p["published"])) for p in ui["ports"]] == [("127.0.0.1", 8766, "8766")]
            assert all(v.get("read_only") for v in ui["volumes"])
            assert {v["target"] for v in ui["volumes"]} == {"/run/mcp-config.toml", "/run/bridge-control", "/run/dashboard-token", "/run/index-status"}
            assert bridge["command"] == ["--dashboard"] and "10001" in bridge["group_add"]
            assert bridge["platform"] == "linux/amd64"
            assert "platform" not in mcp and "platform" not in ui
            if route == "tunnel":
                assert "platform" not in services["tunnel-client"]
            assert Path(bridge["build"]["context"]) == ROOT / "deploy/bridge"
            assert Path(mcp["build"]["context"]) == ROOT
            assert mcp["network_mode"] == "service:bridge" and not mcp.get("ports")
            assert mcp["command"] == ["serve", "--config", "/run/mcp-config.toml"]
            mounts = {v["target"]: v for v in mcp["volumes"]}
            assert not mounts["/var/lib/proton-mcp/index"].get("read_only")
            assert mounts["/run/guided-mail"]["read_only"]
            assert not mounts["/var/lib/proton-mcp/sends"].get("read_only")
            assert all("/var/lib/proton-mcp/sends" not in {v["target"] for v in service["volumes"]} for name, service in services.items() if name != "proton-mcp")
            assert set(bridge["networks"]) == {"default"}
            assert not any(service.get("environment") or service.get("env_file") for service in services.values())
            assert all("/var/lib/proton-mcp/index" not in {v["target"] for v in service["volumes"]}
                       for name, service in services.items() if name != "proton-mcp")
            if route == "direct":
                port, = bridge["ports"]
                assert (port["host_ip"], port["target"], str(port["published"])) == ("127.0.0.1", 8765, "8765")
            else:
                assert not bridge.get("ports")
                tunnel = services["tunnel-client"]
                assert not tunnel.get("ports") and tunnel["network_mode"] == "service:bridge"
                assert [v["target"] for v in tunnel["volumes"]] == ["/run/tunnel-secrets"]
                assert all(v.get("read_only") for v in tunnel["volumes"])
                command = tunnel["command"]
                assert "--mcp.server-url=http://127.0.0.1:8765/mcp" in command
                assert "--mcp.oauth-discovery=" + ("auto" if mode == "oauth" else "disabled") in command
                assert any(v.startswith("--mcp.extra-headers=") for v in command) == (mode == "static-token")
                assert any(v.startswith("--mcp.oauth-trusted-origin=") for v in command) == (mode == "oauth")
            print(f"Checked {route} + {mode}: TOML settings, dashboard, listener, networks, ports and credential mounts.")
            monitored = copy.deepcopy(config)
            monitored["deployment"].update(monitoring_network="synthetic-monitoring", mcp_metrics_port=9464, dashboard_metrics_port=9465)
            monitored["observability"]["metrics"]["enabled"] = True
            monitored["observability"]["traces"].update(enabled=True, endpoint="https://collector.example.invalid/v1/traces",
                bearer_token=True, custom_ca=True)
            document = compose.render(monitored, example)
            rendered = json.loads(subprocess.check_output(["docker", "compose", "--env-file", os.devnull, "-f", "-", "config", "--format", "json"],
                input=compose.compose_json(document), cwd=ROOT / "deploy", env=env, text=True))
            monitored_services = rendered["services"]
            assert set(monitored_services) == set(services), "monitoring must not add collectors/backends"
            assert rendered["networks"]["monitoring"]["external"]
            for name in ("bridge", "dashboard"):
                assert "monitoring" in monitored_services[name]["networks"]
                assert all(p["host_ip"] == "127.0.0.1" for p in monitored_services[name]["ports"])
            assert monitored_services["proton-mcp"]["network_mode"] == "service:bridge"
            assert any(p["target"] == 9464 for p in monitored_services["bridge"]["ports"])
            assert any(p["target"] == 9465 for p in monitored_services["dashboard"]["ports"])
            for name, service in monitored_services.items():
                mounts = [v for v in service["volumes"] if v["target"].startswith("/run/telemetry-secrets/")]
                assert len(mounts) == (2 if name in ("proton-mcp", "dashboard") else 0)
                assert all(v.get("read_only") for v in mounts)
            print(f"Checked monitored {route} + {mode}: private scrapes, shared network and exporter-only secrets.")
    # External bindings remain configurable; container listeners are derived.
    minimal = tomllib.loads((ROOT / "deploy/config.example.toml").read_text())
    document = compose.render(minimal, example)
    assert document["services"]["bridge"]["ports"][0]["target"] == 8765
    modified = copy.deepcopy(minimal)
    modified["deployment"].update(mcp_host="::1", mcp_port=9876, dashboard_port=9877)
    document = compose.render(modified, example)
    assert document["services"]["bridge"]["ports"][0] == {"host_ip": "::1", "published": "9876", "target": 8765}
    for key, value in (("listen_addr", "0.0.0.0:9999"), ("reference_key_file", "/tmp/key"), ("mail", {})):
        invalid = copy.deepcopy(minimal)
        invalid[key] = value
        try:
            compose.render(invalid, example)
            raise AssertionError("internal parameter accepted")
        except ValueError:
            pass
    for path in ("/var/lib/proton-mcp/custom-sends", "/run/index-status", "/etc/proton-mcp", "relative-sends"):
        modified = copy.deepcopy(original)
        modified["write"]["permissions"]["send"] = True
        modified["write"]["receipt_directory"] = path
        try:
            compose.render(modified, example)
            raise AssertionError("receipt path outside its dedicated volume accepted")
        except ValueError:
            pass
    modified = copy.deepcopy(original)
    del modified["write"]
    compose.render(modified, example)  # Omitted settings use the server's default receipt path.
    for settings in ({"metrics_host": "0.0.0.0"}, {"mcp_metrics_port": 9464}, {"monitoring_network": "invalid network"}):
        invalid = copy.deepcopy(original)
        invalid["deployment"].update(settings)
        try:
            compose.render(invalid, example)
            raise AssertionError("unsafe/disabled metrics configuration accepted")
        except ValueError:
            pass


def check_environment_templates():
    tracked_env = subprocess.check_output(["git", "ls-files", "deploy"], cwd=ROOT, text=True).splitlines()
    for name in tracked_env:
        path = ROOT / name
        if path.exists() and (path.suffix == ".env" or path.name == ".env.example"):
            assert not re.search(r"^\s*[A-Za-z_][A-Za-z0-9_]*=", path.read_text(), re.M), f"nonsecret env configuration: {name}"
    print("Checked secrets-only environment templates.")


if __name__ == "__main__":
    check_documents()
    check_development_tools()
    check_compose()
    check_environment_templates()
    subprocess.run([sys.executable, str(ROOT / "deploy/kubernetes/check.py")], check=True)
    subprocess.run([sys.executable, "-m", "unittest", "discover", "-s",
                    str(ROOT / "deploy/kubernetes/tests"), "-p", "test_*.py"], check=True)
    suite = unittest.defaultTestLoader.discover(str(ROOT / "deploy/compose"), pattern="test_*.py")
    if not unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful():
        sys.exit(1)
