#!/usr/bin/env python3
"""Check repository links, examples, native Compose and release bundles without launching them."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
try:
    import tomllib
    import yaml  # Available to the Kubernetes checker in the same interpreter.
except ImportError:
    os.execvp("uv", ["uv", "--cache-dir", "/tmp/proton-mcp-uv-cache", "run", "--python", "3.13", "--with", "PyYAML==6.0.3", "python", *sys.argv])
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / ".github/scripts"))
import package_release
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
    plugin = ROOT / "plugins/proton"
    manifest = json.loads((plugin / "plugin.json").read_text())
    assert manifest in examples, "Plugin example out of date: plugin.json"
    assert any((plugin / "skills").glob("*/SKILL.md")), "Proton plugin has no skills"
    for name in ("mcp.json", ".mcp.json"):
        assert not (plugin / name).exists(), f"Skills-only plugin must not bundle {name}"
    print(f"Checked relative links, headings and JSON examples in {len(pages)} pages, skills-only plugin and Renovate JSON.")


def check_development_tools():
    manifest = json.loads((ROOT / "package.json").read_text())
    lock = json.loads((ROOT / "package-lock.json").read_text())
    package = lock["packages"][""]
    assert lock["name"] == manifest["name"], "npm lockfile package name is out of date"
    for field in ("name", "version", "dependencies", "devDependencies", "optionalDependencies", "engines"):
        assert manifest.get(field) == package.get(field), f"npm lockfile root metadata is out of date: {field}"
    print("Checked npm development-tool manifest and lockfile metadata consistency.")


def render_compose(root, route):
    files = ["compose.yaml"]
    if route == "tunnel":
        files.append("compose.tunnel.yaml")
    env = {k: v for k, v in os.environ.items() if not k.startswith("COMPOSE_")}
    command = ["docker", "compose", "--env-file", os.devnull]
    for name in files:
        command.extend(["-f", name])
    return json.loads(subprocess.check_output([*command, "config", "--format", "json"], cwd=root, env=env))


def check_compose(root, images=None):
    # Auth is read by the services from the mounted file. Render each installation
    # in isolation and ensure no choice changes Docker exposure or secret mounts.
    with tempfile.TemporaryDirectory() as directory:
        installation = Path(directory).resolve() / "deploy"
        installation.mkdir()
        for name in package_release.BUNDLE_FILES:
            if name.startswith("compose.") or name == "release.json":
                (installation / name).write_bytes((root / name).read_bytes())
        check_installation(installation, images)


def check_installation(root, images):
    fixture = (ROOT / "tests/fixtures/operator-config.toml").read_text()
    pin = json.loads((root / "release.json").read_text())["tunnel_image"]
    for route in ("direct", "tunnel"):
        models = []
        for mode in ("static-token", "oauth", "none"):
            text = fixture.replace('auth_mode = "static-token"', f'auth_mode = "{mode}"')
            text = text.replace('route = "direct"', f'route = "{route}"')
            if mode != "none":
                text += '\n[events]\nenabled = true\n'
            (root / "config.toml").write_text(text)
            config = tomllib.loads(text)
            assert config["auth_mode"] == mode and config["deployment"]["route"] == route
            models.append(render_compose(root, route))
        model = models[0]
        assert all(other == model for other in models)
        assert model["name"] == "proton-mcp"
        services = model["services"]
        tunnel = route == "tunnel"
        assert set(services) == {"bridge", "proton-mcp", "dashboard"} | (
            {"prepare-tunnel", "tunnel-client"} if tunnel else set())
        bridge, mcp, ui = services["bridge"], services["proton-mcp"], services["dashboard"]
        assert bridge["platform"] == "linux/amd64" and "10001" in bridge["group_add"]
        assert bridge["command"] == ["--dashboard"]
        assert mcp["network_mode"] == "service:bridge"
        assert mcp["command"] == ["serve", "--config", "/run/mcp-config.toml"]
        assert ui["command"] == ["dashboard", "--config", "/run/mcp-config.toml"]
        assert not ui.get("depends_on")
        assert set(bridge["networks"]) == {"default"}
        assert set(ui["networks"]) == {"admin"}
        ports = {(name, p["host_ip"], int(p["published"]), p["target"])
                 for name, service in services.items() for p in service.get("ports", [])}
        expected = [("dashboard", 8766)]
        if not tunnel:
            expected.append(("bridge", 8765))
        assert ports == {(name, "127.0.0.1", port, port) for name, port in expected}
        config = str(root / "config.toml")
        mounts = {
            "bridge": {config, "bridge-home", "dashboard-control", "guided-mail"},
            "dashboard": {config, "dashboard-control", "dashboard-token", "index-status"},
            "proton-mcp": {config, "guided-keys", "dashboard-token", "guided-mail", "send-receipts",
                           "mail-index", "index-status"},
        }
        if tunnel:
            mounts["prepare-tunnel"] = {config, "guided-keys", "tunnel-generated"}
            mounts["tunnel-client"] = {"tunnel-generated", str(root / "private/tunnel/runtime-key")}
            prep, client = services["prepare-tunnel"], services["tunnel-client"]
            assert prep["network_mode"] == "none" and prep["command"][0] == "prepare-tunnel"
            assert client["network_mode"] == "service:bridge" and client["image"] == pin
            assert client["user"] == "10001:10001"
            assert "exec /usr/bin/tunnel-client run" in client["command"][-1]
            for service in (mcp, client):
                assert service["depends_on"]["prepare-tunnel"]["condition"] == "service_completed_successfully"
        targets = {
            "bridge-home": "/home/bridge", "guided-mail": "/run/guided-mail",
            "guided-keys": "/etc/proton-mcp", "dashboard-control": "/run/bridge-control",
            "dashboard-token": "/run/dashboard-token", "index-status": "/run/index-status",
            "send-receipts": "/var/lib/proton-mcp/sends", "mail-index": "/var/lib/proton-mcp/index",
        }
        if tunnel:
            targets["tunnel-generated"] = "/run/tunnel-generated"
        assert set(model["volumes"]) == set(targets)
        assert all(v["name"] == "proton-mcp_" + key for key, v in model["volumes"].items())
        for name, service in services.items():
            assert not service.get("environment") and not service.get("env_file")
            assert {m["source"] for m in service["volumes"]} == mounts[name]
            for mount in service["volumes"]:
                readonly = (mount["type"] == "bind" or name in ("dashboard", "tunnel-client")
                            or (name == "proton-mcp" and mount["source"] == "guided-mail"))
                assert bool(mount.get("read_only")) == readonly
                if mount["type"] == "bind":
                    assert not mount.get("bind", {}).get("create_host_path")
                else:
                    assert mount["target"] == targets[mount["source"]]
                if mount["source"] == config:
                    assert mount["target"] == "/run/mcp-config.toml"
            if name != "bridge":
                assert "platform" not in service and service["read_only"]
                assert service["cap_drop"] == ["ALL"] and "no-new-privileges:true" in service["security_opt"]
            if images:
                field = {"bridge": "bridge_image", "tunnel-client": "tunnel_image"}.get(name, "mcp_image")
                assert service["image"] == images[field] and "build" not in service
        if not images:
            assert Path(bridge["build"]["context"]) == root / "bridge"
            assert Path(mcp["build"]["context"]) == root.parent
            assert bridge["image"] == "proton-bridge:local"
            assert all(services[name]["image"] == "proton-mcp:local" for name in services.keys() - {"bridge", "tunnel-client"})
        print(f"Checked Compose {route} with all three auth modes, release={bool(images)}.")


def check_release():
    with tempfile.TemporaryDirectory() as directory:
        output = Path(directory).resolve()
        for sha in ("c" * 40, "d" * 64):
            package_release.package("0.2.0", "Example/proton-mcp", sha,
                                    "sha256:" + "a" * 64, "sha256:" + "b" * 64, output)
            assert json.loads((output / "images.json").read_text())["source_sha"] == sha
        archive = output / package_release.ASSET
        checksum = (output / (archive.name + ".sha256")).read_text().split()[0]
        assert hashlib.sha256(archive.read_bytes()).hexdigest() == checksum
        with tarfile.open(archive) as tar:
            assert set(tar.getnames()) == {"deploy/" + name for name in package_release.BUNDLE_FILES}
            assert all(m.isfile() and "/private/" not in m.name and "/local/" not in m.name
                       and m.name != "deploy/config.toml" for m in tar)
            tar.extractall(output, filter="data")
        root = output / "deploy"
        images = json.loads((root / "images.json").read_text())["images"]
        assert all("@sha256:" in image for image in images.values())
        assert {file.name for file in root.glob("compose*.yaml")} == {"compose.yaml", "compose.tunnel.yaml"}
        check_compose(root, images)
        example = root / "kubernetes/example"
        with (example / "kustomization.yaml").open("a") as file:
            file.write("\ncomponents:\n  - ../components/tunnel\n  - ../components/monitoring\npatches:\n  - path: telemetry-secrets.example.yaml\n")
        rendered = subprocess.check_output(["kubectl", "kustomize", str(example)], text=True)
        assert "name: proton-mcp-metrics" in rendered and "secretName: proton-mcp-telemetry" in rendered
        assert set(re.findall(r"^\s*image: (.+)$", rendered, re.M)) == set(images.values())

        # A local version change must also update init containers and the dashboard.
        with (example / "kustomization.yaml").open("a") as file:
            file.write("images:\n")
            for component in ("proton-mcp", "proton-bridge"):
                file.write(f"  - name: ghcr.io/example/proton-mcp/{component}\n    newTag: 0.2.1\n")
        updated = subprocess.check_output(["kubectl", "kustomize", str(example)], text=True)
        assert set(re.findall(r"^\s*image: (.+)$", updated, re.M)) == {
            "ghcr.io/example/proton-mcp/proton-mcp:0.2.1",
            "ghcr.io/example/proton-mcp/proton-bridge:0.2.1", images["tunnel_image"]}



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
    check_compose(ROOT / "deploy")
    check_release()
    check_environment_templates()
    subprocess.run([sys.executable, str(ROOT / "deploy/kubernetes/check.py")], check=True)
    subprocess.run([sys.executable, "-m", "unittest", "discover", "-s",
                    str(ROOT / "deploy/kubernetes/tests"), "-p", "test_*.py"], check=True)
