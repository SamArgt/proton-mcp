#!/usr/bin/env python3
"""Check repository links/JSON and all six Compose variants without launching them."""

import json
import os
from pathlib import Path
import re
import subprocess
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


def check_compose():
    env = dict(os.environ, COMPOSE_DISABLE_ENV_FILE="1", BRIDGE_IMAGE="bridge:test",
               MCP_IMAGE="proton-mcp:test", TUNNEL_IMAGE="tunnel-client:test",
               DASHBOARD_ORIGIN="http://127.0.0.1:8766", DASHBOARD_CONFIG="./config.example.toml",
               TUNNEL_ID="tunnel_synthetic", OAUTH_TRUSTED_ORIGINS="https://auth.example.com")
    for route in ("direct", "tunnel"):
        for mode in ("oauth", "static-token", "none"):
            env["MCP_AUTH_MODE"] = mode
            command = ["docker", "compose", "--env-file", os.devnull, "-f", "compose.yaml",
                       "-f", f"compose.{route}.yaml"]
            result = subprocess.run([*command, "config", "--format", "json"],
                cwd=ROOT / "deploy", env=env, check=True, capture_output=True, text=True)
            config = json.loads(result.stdout)
            services = config["services"]
            assert set(services) == ({"bridge", "proton-mcp", "dashboard"} if route == "direct" else
                                     {"bridge", "proton-mcp", "dashboard", "tunnel-client"})
            assert set(config["volumes"]) == {"bridge-home", "dashboard-control", "guided-mail", "guided-keys", "dashboard-token"}
            bridge, mcp, ui = services["bridge"], services["proton-mcp"], services["dashboard"]
            assert ui["image"] == mcp["image"]
            assert ui["command"] == ["dashboard"] and ui["read_only"]
            assert set(ui["networks"]) == {"admin"} and not ui.get("depends_on")
            assert [(p["host_ip"], p["target"], str(p["published"])) for p in ui["ports"]] == [
                ("127.0.0.1", 8766, "8766")]
            assert ui["environment"]["MCP_AUTH_MODE"] == mode
            assert [(v["source"], v["target"], v["read_only"]) for v in ui["volumes"]] == [
                ("dashboard-control", "/run/bridge-control", True),
                ("dashboard-token", "/run/dashboard-token", True)]
            assert ui["volumes"][1].get("volume", {}).get("nocopy") is not True
            assert mcp["environment"]["DASHBOARD_TOKEN_FILE"] == "/run/dashboard-token/mcp-token"
            assert bridge["command"] == ["--dashboard"]
            assert "10001" in bridge["group_add"]
            assert bridge["platform"] == "linux/amd64"
            assert bridge["init"] is True
            assert Path(bridge["build"]["context"]) == ROOT / "deploy/bridge"
            assert Path(mcp["build"]["context"]) == ROOT
            assert mcp["network_mode"] == "service:bridge"
            assert mcp["command"] == ["serve", "--config", "/run/mcp-config.toml",
                                      "--guided-mailbox", "/run/guided-mail", "--auth-mode", mode]
            assert mcp["environment"]["PROTON_MCP_LISTEN_ADDR"] == (
                "0.0.0.0:8765" if route == "direct" else "127.0.0.1:8765")
            assert not mcp.get("ports")
            assert {(v["source"], v["target"], v.get("read_only", False)) for v in mcp["volumes"]} == {
                ("guided-keys", "/etc/proton-mcp", False),
                ("dashboard-token", "/run/dashboard-token", False),
                (str(ROOT / "deploy/config.example.toml"), "/run/mcp-config.toml", True),
                ("guided-mail", "/run/guided-mail", True)}
            assert {(v["source"], v["target"]) for v in bridge["volumes"]} == {
                ("bridge-home", "/home/bridge"), ("guided-mail", "/run/guided-mail"),
                ("dashboard-control", "/run/bridge-control")}
            assert set(bridge["networks"]) == {"default"}
            if route == "direct":
                assert len(bridge["ports"]) == 1
                port = bridge["ports"][0]
                assert port["host_ip"] == "127.0.0.1" and port["target"] == 8765
                assert str(port["published"]) == "8765"
            else:
                assert not bridge.get("ports")
                tunnel = services["tunnel-client"]
                assert not tunnel.get("ports")
                assert tunnel["network_mode"] == "service:bridge"
                assert [v["target"] for v in tunnel["volumes"]] == ["/run/tunnel-secrets"]
                assert all(v.get("read_only") for v in tunnel["volumes"])
                settings = tunnel["environment"]
                assert settings["MCP_SERVER_URL"] == "http://127.0.0.1:8765/mcp"
                assert settings["MCP_OAUTH_DISCOVERY"] == ("auto" if mode == "oauth" else "disabled")
                assert ("MCP_EXTRA_HEADERS" in settings) == (mode == "static-token")
                assert ("MCP_OAUTH_TRUSTED_ORIGINS" in settings) == (mode == "oauth")
            print(f"Checked {route} + {mode}: dashboard, listener, networks, ports and credential mounts.")


if __name__ == "__main__":
    check_documents()
    check_compose()
