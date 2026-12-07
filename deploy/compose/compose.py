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

import upgrade

ROOT = Path(__file__).resolve().parent.parent
OPTIONAL_FIELDS = {"monitoring_network", "metrics_host", "mcp_metrics_port", "dashboard_metrics_port", "telemetry_secrets_directory"}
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
    provided = config["deployment"]
    if set(provided) - DEPLOYMENT_FIELDS - OPTIONAL_FIELDS or DEPLOYMENT_FIELDS - upgrade.IMAGE_FIELDS - set(provided):
        raise ValueError("deployment must contain the fields in config.example.toml; image overrides are optional")
    d = {**upgrade.image_defaults(ROOT), **provided}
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
            "build": {"context": str(ROOT / "bridge")}, "command": ["--dashboard"],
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
    networks = {"admin": {}}
    telemetry = config.get("observability", {})
    metrics = telemetry.get("metrics", {})
    monitoring_network = d.get("monitoring_network", "")
    if monitoring_network:
        if not isinstance(monitoring_network, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", monitoring_network):
            raise ValueError("invalid deployment.monitoring_network")
        networks.update({"default": {}, "monitoring": {"external": True, "name": monitoring_network}})
        services["bridge"]["networks"] = ["default", "monitoring"]
        services["dashboard"]["networks"].append("monitoring")
    metrics_host = d.get("metrics_host", "127.0.0.1")
    if not ipaddress.ip_address(metrics_host).is_loopback:
        raise ValueError("deployment.metrics_host must remain loopback")
    published = []
    for component, owner, default in (("mcp", "bridge", 9464), ("dashboard", "dashboard", 9465)):
        port = d.get(component + "_metrics_port", 0)
        if type(port) is not int or not 0 <= port <= 65535:
            raise ValueError("invalid metrics host port")
        if port and not metrics.get("enabled", False):
            raise ValueError("metrics port publishing requires observability.metrics.enabled")
        if metrics.get("enabled", False):
            host, target = address(metrics.get(component + "_listen_addr", f"127.0.0.1:{default}"))
            if (monitoring_network or port) and host not in ("0.0.0.0", "::"):
                raise ValueError("network-accessible metrics require wildcard metrics listeners inside containers")
            if target in (listen_port, dashboard_port) or target in published:
                raise ValueError("metrics and application listener ports must differ")
            published.append(target)
            if port:
                if port in (d["mcp_port"], d["dashboard_port"]) or port == d.get(("dashboard" if component == "mcp" else "mcp") + "_metrics_port", 0):
                    raise ValueError("metrics host ports must be distinct")
                services[owner].setdefault("ports", []).append({"host_ip": metrics_host, "published": str(port), "target": target})
    traces = telemetry.get("traces", {})
    if traces.get("enabled", False):
        directory = Path(d.get("telemetry_secrets_directory", "private/telemetry"))
        if not directory.is_absolute():
            directory = path.parent / directory
        for key, filename in (("bearer_token_file", "bearer-token"), ("ca_certificate_file", "ca.pem")):
            target = traces.get(key)
            if target is not None:
                if target != "/run/telemetry-secrets/" + filename:
                    raise ValueError("unsupported Compose telemetry secret path")
                mount = {"type": "bind", "source": str((directory / filename).resolve()), "target": target,
                         "read_only": True, "bind": {"create_host_path": False}}
                for name in ("proton-mcp", "dashboard"):
                    services[name]["volumes"].append(mount.copy())
    if (ROOT / "images.json").exists():
        for service in services.values():
            service.pop("build", None)
    return {"name": d["project_name"], "services": services, "networks": networks,
            "volumes": {name: {} for name in ("bridge-home", "dashboard-control", "guided-mail", "guided-keys",
                                               "dashboard-token", "mail-index", "index-status", "send-receipts")}}


def compose_json(document):
    # Compose interpolates all strings; configuration values must stay literal.
    return json.dumps(document, indent=2).replace("$", "$$")


def run_compose(document, arguments, directory):
    env = {key: value for key, value in os.environ.items() if not key.startswith("COMPOSE_")}
    env["COMPOSE_DISABLE_ENV_FILE"] = "1"
    with tempfile.NamedTemporaryFile(mode="w", suffix=".json", prefix="proton-compose-") as file:
        file.write(compose_json(document))
        file.flush()
        return subprocess.run(["docker", "compose", "--project-directory", str(directory), "--env-file", os.devnull,
                               "-f", file.name, *arguments], env=env, check=True)


def main():
    parser = argparse.ArgumentParser(
        description="Manage the Proton MCP stack from one TOML file, including the account dashboard.",
        usage="%(prog)s [-h] [--config CONFIG] [--local] [--render] [COMMAND [ARG ...]]",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""Common commands (forwarded to Docker Compose):
  build bridge proton-mcp       Build both images; the dashboard shares the MCP image
  up -d                        Start the enabled services in the background
  up -d --force-recreate        Recreate services after image or TOML changes
  ps                           Show container status
  logs -f [SERVICE ...]         Follow logs for all or selected services
  down                         Stop and remove containers, retaining named volumes
  config                       Validate and print the Compose configuration
  exec SERVICE COMMAND ...     Run a command in a running service

Services: bridge, proton-mcp, dashboard, and tunnel-client when the tunnel route is enabled.
Put launcher options (--config, --local, --render) before the command.
Arguments after the command are passed through to Docker Compose, except for upgrade.

Local development (run from the source checkout root):
  # Create the operator configuration once, then edit it for your deployment.
  test -f deploy/config.toml || cp deploy/config.example.toml deploy/config.toml
  python3 deploy/compose/compose.py --local build bridge proton-mcp
  python3 deploy/compose/compose.py --local up -d --force-recreate
  python3 deploy/compose/compose.py --local ps
  python3 deploy/compose/compose.py --local logs -f proton-mcp dashboard

  --local bypasses the selected release for this invocation only. Repeat it for
  subsequent local commands, including down. It does not build images itself.
  Source checkouts default to local image tags; explicit TOML image overrides
  still apply. Downloaded release bundles have no source build contexts.

Manual upgrades (run from the checkout or extracted release bundle root):
  python3 deploy/compose/compose.py upgrade --latest
  python3 deploy/compose/compose.py upgrade --release vMAJOR.MINOR.PATCH
  Add --repository OWNER/REPO after upgrade if no installed release or git origin
  identifies the public GitHub repository. Later commands use the selected release
  unless --local is supplied.

Configuration and more help:
  python3 deploy/compose/compose.py --config /absolute/path/config.toml --render
  python3 deploy/compose/compose.py upgrade --help
  docker compose --help
  docker compose build --help

  Nonsecret settings belong in TOML; the launcher never loads .env.
  See docs/deployment-compose.md for setup, tunnel secrets, upgrades and recovery.
""")
    parser.add_argument("--config", type=Path, default=ROOT / "config.toml",
        help="operator TOML file (default: %(default)s)")
    parser.add_argument("--render", action="store_true", help="print Compose JSON without starting services")
    parser.add_argument("--local", action="store_true",
        help="use this checkout/bundle instead of the selected release for this invocation")
    parser.add_argument("args", nargs=argparse.REMAINDER, metavar="COMMAND",
        help="Compose command and arguments, or upgrade (see examples below)")
    args = parser.parse_args()
    args.config = args.config.resolve()
    try:
        active = None if args.local else upgrade.active_root(args.config)
        if active and active.resolve() != ROOT:
            forwarded = ["--config", str(args.config)]
            if args.render:
                forwarded.append("--render")
            os.execv(sys.executable, [sys.executable, str(active / "compose/compose.py"), *forwarded, *args.args])
        if args.args and args.args[0] == "upgrade":
            upgrade.run(args.args[1:], args.config, ROOT, run_compose)
            return
        config = tomllib.loads(args.config.read_text())
        document = render(config, args.config)
    except subprocess.CalledProcessError as error:
        parser.exit(error.returncode, "Deployment command failed; the active release and persistent volumes are retained.\n")
    except (OSError, ValueError, KeyError, TypeError) as error:
        if args.args and args.args[0] == "upgrade":
            parser.exit(1, f"Upgrade failed: {error}\n")
        parser.error("invalid deployment configuration; compare with deploy/config.example.toml")
    serialized = compose_json(document)
    if args.render:
        print(serialized)
        return
    if not args.args:
        parser.error("provide a Compose command, for example: up -d")
    try:
        run_compose(document, args.args, args.config.parent)
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode)


if __name__ == "__main__":
    main()
