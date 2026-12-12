#!/usr/bin/env python3
"""Validate generated configuration with the pinned upstream image, offline."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from platforms import native_platform, require_image


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mcp-image", default="proton-mcp:local")
    args = parser.parse_args()
    platform = native_platform()
    require_image(args.mcp_image, platform)
    component = json.loads((ROOT / "components/tunnel/kustomization.yaml").read_text())
    pin = next(image for image in component["images"] if image["name"] == "ghcr.io/openai/tunnel-client")
    image = f"{pin['name']}:{pin['newTag']}@{pin['digest']}"
    source = (ROOT.parents[1] / "tests/fixtures/operator-config.toml").read_text()
    with tempfile.TemporaryDirectory(prefix="proton-tunnel-offline-") as name:
        root = Path(name)
        root.chmod(0o755)
        # Writable bind-mount roots for the non-root container; generated files
        # themselves remain owner-only. All credentials here are synthetic.
        for sub in ("keys", "output", "secrets"):
            (root / sub).mkdir()
            (root / sub).chmod(0o777)
        (root / "secrets/runtime-key").write_text("synthetic-offline-runtime-key\n")
        common = ["docker", "run", "--rm", "--platform", platform, "--network", "none", "--user", "10001:10001",
                  "--read-only", "--cap-drop", "ALL", "-v", f"{root}:/test",
                  "-v", f"{root}/output:/run/tunnel-generated",
                  "-v", f"{root}/keys:/etc/proton-mcp",
                  "-v", f"{root}/secrets:/run/tunnel-secrets:ro"]
        for mode in ("static-token", "oauth", "none"):
            config = source.replace('auth_mode = "static-token"', f'auth_mode = "{mode}"')
            config = config.replace('route = "direct"', 'route = "tunnel"')
            config = config.replace("tunnel_your_id", "tunnel_" + "0" * 32)
            (root / "config.toml").write_text(config)
            subprocess.run([*common, "-e", "PROTON_MCP_KUBERNETES=1", args.mcp_image, "prepare-tunnel",
                            "--config", "/test/config.toml", "--output-dir", "/run/tunnel-generated"],
                           check=True, capture_output=True, timeout=30)
            if mode == "static-token":
                assert (root / "keys/data/mcp-token").is_file()
            result = subprocess.run([*common, "--entrypoint", "/usr/bin/tunnel-client", image, "doctor",
                                     "--config", "/run/tunnel-generated/config.yaml",
                                     "--control-plane.base-url", "http://127.0.0.1:9", "--json"],
                                    text=True, capture_output=True, timeout=60)
            checks = {check["id"]: check for check in json.loads(result.stdout)["checks"]}
            required = {"profile_load", "tunnel_id", "control_plane_api_key", "mcp_target", "health_listener"}
            assert all(checks[name]["status"] == "PASS" for name in required), checks
            # There is deliberately no MCP server or reachable control plane.
            failures = {name for name, check in checks.items() if check["status"] == "FAIL"}
            expected = {"mcp_server_reachable"} | ({"oauth_metadata"} if mode == "oauth" else set())
            assert failures == expected and result.returncode == 2, checks
            print(f"Checked official tunnel configuration for {mode}; networking disabled.")


if __name__ == "__main__":
    main()
