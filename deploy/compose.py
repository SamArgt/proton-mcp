#!/usr/bin/env python3
"""Render/run the six Compose variants from one TOML file; never load .env."""
import argparse
import ipaddress
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
try:
    import tomllib
except ImportError:
    os.execvp("uv", ["uv", "--cache-dir", "/tmp/proton-mcp-uv-cache", "run", "--python", "3.13", "python", *sys.argv])

ROOT = Path(__file__).resolve().parent
DEPLOYMENT_FIELDS = {
    "route", "project_name", "mcp_image", "bridge_image", "bridge_platform", "tunnel_image",
    "dashboard_host", "dashboard_port", "mcp_host", "mcp_port", "tunnel_id",
    "tunnel_secrets_directory", "tunnel_health_listen_addr", "oauth_trusted_origins",
}


def address(value):
    host, sep, port = value.rpartition(":")
    if not sep or not port.isdecimal() or not 1 <= int(port) <= 65535:
        raise ValueError("invalid listener address")
    ipaddress.ip_address(host.strip("[]"))
    return host.strip("[]"), int(port)


def render(config, path):
    """Produce a Compose document. Only topology is fixed; operator values are TOML."""
    d = config["deployment"]
    if set(d) != DEPLOYMENT_FIELDS:
        raise ValueError("deployment must contain exactly the fields in config.example.toml")
    import importlib.util
    spec = importlib.util.spec_from_file_location("bridge_helper_settings", ROOT / "bridge/guided/settings.py")
    settings = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(settings)
    settings.Settings.from_document(config)
    mode, route = config["auth_mode"], d["route"]
    if mode not in ("oauth", "static-token", "none") or route not in ("direct", "tunnel"):
        raise ValueError("invalid auth mode or deployment route")
    if not re.fullmatch(r"[a-z0-9][a-z0-9_-]*", d["project_name"]):
        raise ValueError("invalid Compose project name")
    for key in ("mcp_image", "bridge_image", "bridge_platform", "tunnel_image"):
        if not isinstance(d[key], str) or not d[key] or any(c.isspace() for c in d[key]):
            raise ValueError(f"invalid deployment.{key}")
    for key in ("mcp_port", "dashboard_port"):
        if type(d[key]) is not int or not 1 <= d[key] <= 65535:
            raise ValueError(f"invalid deployment.{key}")
    for key in ("mcp_host", "dashboard_host"):
        if not ipaddress.ip_address(d[key]).is_loopback:
            raise ValueError(f"deployment.{key} must remain loopback; use an HTTPS proxy for remote access")
    listen_host, listen_port = address(config["listen_addr"])
    dashboard_host, dashboard_port = address(config["dashboard"]["listen_addr"])
    if route == "direct" and listen_host not in ("0.0.0.0", "::"):
        raise ValueError("direct route requires a wildcard MCP listener inside the container")
    if route == "tunnel" and not ipaddress.ip_address(listen_host).is_loopback:
        raise ValueError("tunnel route requires a loopback MCP listener")
    if dashboard_host not in ("0.0.0.0", "::"):
        raise ValueError("dashboard requires a wildcard listener inside its container")
    # Container paths are part of the deployment contract; standalone paths may differ.
    fixed_paths = {
        "guided_mailbox": "/run/guided-mail", "dashboard_token_file": "/run/dashboard-token/mcp-token",
    }
    if any(config[key] != value for key, value in fixed_paths.items()):
        raise ValueError("unsupported Compose runtime paths")
    if config["dashboard"]["socket"] != "/run/bridge-control/control.sock" or config["dashboard"]["token_file"] != config["dashboard_token_file"]:
        raise ValueError("unsupported dashboard paths")
    if config.get("write", {}).get("receipt_directory", "/var/lib/proton-mcp/sends") != "/var/lib/proton-mcp/sends":
        raise ValueError("Compose send receipts must use their dedicated volume")
    for value, root in ((config["reference_key_file"], "/etc/proton-mcp"),
                        (config["static_token"]["token_file"], "/etc/proton-mcp"),
                        (config["index"]["key_file"], "/etc/proton-mcp"),
                        (config["index"]["database_file"], "/var/lib/proton-mcp/index"),
                        (config["index"]["status_file"], "/run/index-status")):
        if Path(value).parent != Path(root):
            raise ValueError("Compose file paths must reside directly in the dedicated volume")
    if len({config["reference_key_file"], config["static_token"]["token_file"], config["index"]["key_file"]}) != 3:
        raise ValueError("persistent keys must use separate files")
    bind = {"type": "bind", "source": str(path.resolve()), "target": "/run/mcp-config.toml",
            "read_only": True, "bind": {"create_host_path": False}}
    def volume(source, target, readonly=False, nocopy=False):
        value = {"type": "volume", "source": source, "target": target, "read_only": readonly}
        if nocopy:
            value["volume"] = {"nocopy": True}
        return value
    hardened = {"restart": "unless-stopped", "read_only": True,
                "cap_drop": ["ALL"], "security_opt": ["no-new-privileges:true"]}
    services = {
        "dashboard": {**hardened, "image": d["mcp_image"], "pull_policy": "never",
            "command": ["dashboard", "--config", "/run/mcp-config.toml"],
            "ports": [{"host_ip": d["dashboard_host"], "published": str(d["dashboard_port"]), "target": dashboard_port}],
            "networks": ["admin"], "volumes": [bind,
                volume("dashboard-control", "/run/bridge-control", True, True),
                volume("dashboard-token", "/run/dashboard-token", True),
                volume("index-status", "/run/index-status", True)]},
        "bridge": {"image": d["bridge_image"], "platform": d["bridge_platform"],
            "build": {"context": str(ROOT / "bridge")}, "init": True, "command": ["--dashboard"],
            "group_add": ["10001"], "restart": "unless-stopped", "volumes": [bind,
                volume("bridge-home", "/home/bridge"), volume("dashboard-control", "/run/bridge-control"),
                volume("guided-mail", "/run/guided-mail")]},
        "proton-mcp": {**hardened, "image": d["mcp_image"], "build": {"context": str(ROOT.parent)},
            "network_mode": "service:bridge", "command": ["serve", "--config", "/run/mcp-config.toml"],
            "volumes": [bind, volume("guided-keys", "/etc/proton-mcp"),
                volume("dashboard-token", "/run/dashboard-token"), volume("guided-mail", "/run/guided-mail", True, True),
                volume("send-receipts", "/var/lib/proton-mcp/sends"), volume("mail-index", "/var/lib/proton-mcp/index"), volume("index-status", "/run/index-status")]},
    }
    if route == "direct":
        services["bridge"]["ports"] = [{"host_ip": d["mcp_host"], "published": str(d["mcp_port"]), "target": listen_port}]
    else:
        if not isinstance(d["tunnel_id"], str) or not re.fullmatch(r"[A-Za-z0-9_-]+", d["tunnel_id"]):
            raise ValueError("tunnel route requires deployment.tunnel_id")
        address(d["tunnel_health_listen_addr"])
        if not ipaddress.ip_address(address(d["tunnel_health_listen_addr"])[0]).is_loopback:
            raise ValueError("tunnel health listener must remain loopback")
        url_host = "[" + listen_host + "]" if ":" in listen_host else listen_host
        command = ["--control-plane.api-key=file:/run/tunnel-secrets/runtime-key",
            f"--control-plane.tunnel-id={d['tunnel_id']}",
            f"--mcp.server-url=http://{url_host}:{listen_port}/mcp",
            f"--health.listen-addr={d['tunnel_health_listen_addr']}",
            f"--mcp.oauth-discovery={'auto' if mode == 'oauth' else 'disabled'}"]
        if mode == "static-token":
            command.append("--mcp.extra-headers=Authorization: file:/run/tunnel-secrets/mcp-authorization")
        if mode == "oauth":
            if not isinstance(d["oauth_trusted_origins"], str) or not d["oauth_trusted_origins"]:
                raise ValueError("OAuth tunnel requires deployment.oauth_trusted_origins")
            command.extend(f"--mcp.oauth-trusted-origin={origin}" for origin in d["oauth_trusted_origins"].splitlines() if origin)
        secret_path = Path(d["tunnel_secrets_directory"])
        if not secret_path.is_absolute():
            secret_path = path.parent / secret_path
        services["tunnel-client"] = {"image": d["tunnel_image"], "network_mode": "service:bridge",
            "depends_on": ["proton-mcp"], "restart": "unless-stopped", "command": command,
            "volumes": [{"type": "bind", "source": str(secret_path.resolve()), "target": "/run/tunnel-secrets",
                         "read_only": True, "bind": {"create_host_path": False}}]}
    return {"name": d["project_name"], "services": services, "networks": {"admin": {}},
            "volumes": {name: {} for name in ("bridge-home", "dashboard-control", "guided-mail", "guided-keys",
                                               "dashboard-token", "mail-index", "index-status", "send-receipts")}}


def compose_json(document):
    # Compose interpolates all strings; configuration values must stay literal.
    return json.dumps(document, indent=2).replace("$", "$$")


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


def migrate_env(path, env_path):
    """Move only known nonsecret settings; retain unknown lines verbatim."""
    import shlex
    original = env_path.read_text() if env_path.exists() else ""
    known = {"COMPOSE_FILE", "MCP_AUTH_MODE", "DASHBOARD_CONFIG", "DASHBOARD_ORIGIN",
             "MCP_IMAGE", "BRIDGE_IMAGE", "TUNNEL_IMAGE", "TUNNEL_ID", "OAUTH_TRUSTED_ORIGINS"}
    settings, retained = {}, []
    for line in original.splitlines(keepends=True):
        match = re.match(r"^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=(.*)$", line.rstrip("\r\n"))
        if not match or match[1] not in known:
            retained.append(line)
            continue
        tokens = shlex.split(match[2], comments=True)
        if len(tokens) > 1 or (tokens and "$" in tokens[0]):
            raise ValueError("legacy settings must use literal values")
        settings[match[1]] = tokens[0] if tokens else ""
    document = tomllib.loads((ROOT / "config.example.toml").read_text())
    def merge(target, source):
        for key, value in source.items():
            if isinstance(value, dict) and isinstance(target.get(key), dict):
                merge(target[key], value)
            else:
                target[key] = value
    if path.exists():
        merge(document, tomllib.loads(path.read_text()))
    elif settings.get("DASHBOARD_CONFIG"):
        previous = Path(settings["DASHBOARD_CONFIG"])
        if not previous.is_absolute():
            previous = env_path.parent / previous
        merge(document, tomllib.loads(previous.read_text()))
    route = document["deployment"]["route"]
    if "COMPOSE_FILE" in settings:
        files = settings["COMPOSE_FILE"].split(":")
        supported = {"compose.yaml", "compose.direct.yaml", "compose.tunnel.yaml", "compose.dashboard.yaml"}
        if set(files) - supported or "compose.yaml" not in files:
            raise ValueError("custom Compose overlays require manual migration")
        direct = any(Path(name).name == "compose.direct.yaml" for name in files)
        tunnel = any(Path(name).name == "compose.tunnel.yaml" for name in files)
        if direct == tunnel:
            raise ValueError("legacy COMPOSE_FILE must select exactly one route")
        route = "tunnel" if tunnel else "direct"
        document["deployment"]["route"] = route
        document["listen_addr"] = "127.0.0.1:8765" if tunnel else "0.0.0.0:8765"
    if "MCP_AUTH_MODE" in settings:
        document["auth_mode"] = settings["MCP_AUTH_MODE"]
    if "DASHBOARD_ORIGIN" in settings:
        document["dashboard"]["origin"] = settings["DASHBOARD_ORIGIN"]
    for old, new in (("MCP_IMAGE", "mcp_image"), ("BRIDGE_IMAGE", "bridge_image"),
                     ("TUNNEL_IMAGE", "tunnel_image"), ("TUNNEL_ID", "tunnel_id"),
                     ("OAUTH_TRUSTED_ORIGINS", "oauth_trusted_origins")):
        if old in settings:
            document["deployment"][new] = settings[old]
    render(document, path)  # Validate before touching either input.
    def replace(destination, value, mode):
        destination.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(mode="w", dir=destination.parent, delete=False) as file:
            temporary = Path(file.name)
            os.chmod(temporary, mode)
            file.write(value)
            file.flush()
            os.fsync(file.fileno())
        os.replace(temporary, destination)
    replace(path, toml_dump(document), 0o644)
    if env_path.exists():
        replace(env_path, "".join(retained), 0o600)
    return len(settings)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, default=ROOT / "config.toml")
    parser.add_argument("--migrate-env", type=Path, help="move known nonsecret settings from a legacy .env into TOML")
    parser.add_argument("--render", action="store_true", help="print Compose JSON without starting services")
    parser.add_argument("args", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    try:
        if args.migrate_env is not None:
            count = migrate_env(args.config, args.migrate_env)
            print(f"Migrated {count} nonsecret settings to TOML; retained other environment lines without displaying values.")
            return
        config = tomllib.loads(args.config.read_text())
        document = render(config, args.config)
    except (OSError, ValueError, KeyError, TypeError):
        parser.error("invalid deployment configuration; compare with deploy/config.example.toml")
    serialized = compose_json(document)
    if args.render:
        print(serialized)
        return
    if not args.args:
        parser.error("provide a Compose command, for example: up -d")
    env = {key: value for key, value in os.environ.items() if not key.startswith("COMPOSE_")}
    env["COMPOSE_DISABLE_ENV_FILE"] = "1"
    # A temporary config file leaves stdin available for interactive `exec` and `run`.
    with tempfile.NamedTemporaryFile(mode="w", suffix=".json", prefix="proton-compose-") as file:
        file.write(serialized)
        file.flush()
        result = subprocess.run(["docker", "compose", "--project-directory", str(ROOT), "--env-file", os.devnull,
                                 "-f", file.name, *args.args], env=env)
    sys.exit(result.returncode)


if __name__ == "__main__":
    main()
