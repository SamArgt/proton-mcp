#!/usr/bin/env python3
"""Check repository links/JSON and all six Compose variants without launching them."""

import json
import os
from pathlib import Path
import re
import subprocess
from urllib.parse import unquote, urlsplit


ROOT = Path(__file__).resolve().parent.parent


def check_documents():
    pages = [ROOT / "README.md", ROOT / "AGENTS.md", *sorted((ROOT / "docs").glob("*.md"))]
    for page in pages:
        text = page.read_text()
        for value in re.findall(r"```json\s*\n(.*?)\n```", text, re.S):
            json.loads(value)
        for link in re.findall(r"\[[^\]]*\]\(([^\s)]+)\)", text):
            parsed = urlsplit(link)
            if parsed.scheme or not parsed.path:
                continue
            target = (page.parent / unquote(parsed.path)).resolve()
            assert target.is_relative_to(ROOT), f"Link leaves repository: {page}: {link}"
            assert target.exists(), f"Broken link: {page}: {link}"
            current = ROOT
            for part in target.relative_to(ROOT).parts:
                assert part in {entry.name for entry in current.iterdir()}, f"Wrong filename case: {link}"
                current /= part
    for path in [*ROOT.glob("plugins/**/*.json"), ROOT / ".agents/plugins/marketplace.json",
                 ROOT / ".github/renovate.json"]:
        json.loads(path.read_text())
    print(f"Checked relative links, filename case and JSON examples in {len(pages)} pages; plugin and Renovate JSON parsed.")


def check_compose():
    env = dict(os.environ, COMPOSE_DISABLE_ENV_FILE="1", BRIDGE_IMAGE="bridge:test",
               MCP_IMAGE="proton-mcp:test", TUNNEL_IMAGE="tunnel-client:test",
               TUNNEL_ID="tunnel_synthetic", OAUTH_TRUSTED_ORIGINS="https://auth.example.com")
    for route in ("direct", "tunnel"):
        for mode in ("oauth", "static-token", "none"):
            env["MCP_AUTH_MODE"] = mode
            command = ["docker", "compose", "--env-file", os.devnull, "-f", "compose.yaml",
                       "-f", f"compose.{route}.yaml"]
            def render(extra):
                result = subprocess.run([*command, *extra, "config", "--format", "json"],
                    cwd=ROOT / "deploy", env=env, check=True, capture_output=True, text=True)
                return json.loads(result.stdout)
            guided = render(["-f", "compose.dashboard.yaml"])["services"]
            ui = guided["dashboard"]
            assert ui["image"] == guided["proton-mcp"]["image"]
            assert ui["command"] == ["dashboard"] and ui["read_only"]
            assert set(ui["networks"]) == {"admin"} and not ui.get("depends_on")
            assert [(p["host_ip"], p["target"]) for p in ui["ports"]] == [("127.0.0.1", 8766)]
            assert ui["environment"]["MCP_AUTH_MODE"] == mode
            assert [(v["source"], v["read_only"]) for v in ui["volumes"]] == [("dashboard-control", True)]
            assert guided["bridge"]["command"] == ["--dashboard"]
            assert {v["source"] for v in guided["bridge"]["volumes"]} == {"bridge-home", "guided-mail", "dashboard-control"}
            mcp = guided["proton-mcp"]
            assert mcp["command"][-2:] == ["--auth-mode", mode] and "--guided-mailbox" in mcp["command"]
            assert mcp["network_mode"] == "service:bridge" and not mcp.get("ports")
            assert [(v["target"], v.get("read_only", False)) for v in mcp["volumes"]] == [
                ("/etc/proton-mcp", False), ("/run/mcp-config.toml", True), ("/run/guided-mail", True)]
            admin_ports = guided["bridge"].get("ports", [])
            assert [p["target"] for p in admin_ports] == ([8765] if route == "direct" else [])
            if route == "tunnel":
                assert [v["target"] for v in guided["tunnel-client"]["volumes"]] == ["/run/tunnel-secrets"]
            print(f"Checked dashboard + {route} + {mode}: admin network, ports and credential mounts.")
            config = render([])
            services = config["services"]
            assert set(services) == ({"bridge", "proton-mcp"} if route == "direct" else
                                     {"bridge", "proton-mcp", "tunnel-client"})
            bridge, mcp = services["bridge"], services["proton-mcp"]
            assert bridge["platform"] == "linux/amd64"
            assert bridge["init"] is True
            assert Path(bridge["build"]["context"]) == ROOT / "deploy/bridge"
            assert Path(mcp["build"]["context"]) == ROOT
            assert mcp["network_mode"] == "service:bridge"
            assert mcp["command"][-2:] == ["--auth-mode", mode]
            assert mcp["environment"]["PROTON_MCP_LISTEN_ADDR"] == (
                "0.0.0.0:8765" if route == "direct" else "127.0.0.1:8765")
            assert not mcp.get("ports")
            assert [v["target"] for v in mcp["volumes"]] == ["/etc/proton-mcp"]
            assert all(v.get("read_only") for v in mcp["volumes"])
            assert [v["target"] for v in bridge["volumes"]] == ["/home/bridge"]
            if route == "direct":
                assert len(bridge["ports"]) == 1
                port = bridge["ports"][0]
                assert port["host_ip"] == "127.0.0.1" and port["target"] == 8765
                assert str(port["published"]) == "8765"
            else:
                assert all(not service.get("ports") for service in services.values())
                tunnel = services["tunnel-client"]
                assert tunnel["network_mode"] == "service:bridge"
                assert [v["target"] for v in tunnel["volumes"]] == ["/run/tunnel-secrets"]
                assert all(v.get("read_only") for v in tunnel["volumes"])
                settings = tunnel["environment"]
                assert settings["MCP_SERVER_URL"] == "http://127.0.0.1:8765/mcp"
                assert settings["MCP_OAUTH_DISCOVERY"] == ("auto" if mode == "oauth" else "disabled")
                assert ("MCP_EXTRA_HEADERS" in settings) == (mode == "static-token")
                assert ("MCP_OAUTH_TRUSTED_ORIGINS" in settings) == (mode == "oauth")
            print(f"Checked {route} + {mode}: listener, ports, services and credential mounts.")


if __name__ == "__main__":
    check_documents()
    check_compose()
