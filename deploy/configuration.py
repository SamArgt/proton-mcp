"""Resolve operator choices for Compose; internal paths/ports are not TOML options."""
from copy import deepcopy

FIELDS = {
    "": {"auth_mode", "deployment", "dashboard", "index", "write", "observability", "oauth", "allowed_hosts", "allowed_origins"},
    "deployment": {"route", "project_name", "mcp_image", "bridge_image", "tunnel_image", "dashboard_host", "dashboard_port", "mcp_host", "mcp_port", "tunnel_id", "tunnel_secrets_directory", "oauth_trusted_origins", "monitoring_network", "metrics_host", "mcp_metrics_port", "dashboard_metrics_port", "telemetry_secrets_directory"},
    "dashboard": {"origin", "mcp_url"},
    "index": {"enabled", "rebuild_generation", "max_database_bytes"},
    "write": {"permissions", "max_receipts", "writes_per_minute", "sends_per_minute"},
    "write.permissions": {"write", "read_state", "send"},
    "oauth": {"issuer", "subject", "resource", "metadata_url"},
    "observability": {"metrics", "traces"},
    "observability.metrics": {"enabled"},
    "observability.traces": {"enabled", "endpoint", "sample_ratio", "bearer_token", "custom_ca"},
}


def resolve(document):
    def check(value, section):
        if not isinstance(value, dict) or set(value) - FIELDS[section]:
            raise ValueError(f"unknown settings in {section or 'root'}")
        for key, child in value.items():
            path = f"{section}.{key}" if section else key
            if path in FIELDS:
                check(child, path)
    check(document, "")
    config = deepcopy(document)
    if config.get("auth_mode") not in ("oauth", "static-token", "none"):
        raise ValueError("auth_mode must be explicitly selected")
    d = {"route": "direct", "project_name": "proton-mcp", "dashboard_host": "127.0.0.1", "dashboard_port": 8766,
         "mcp_host": "127.0.0.1", "mcp_port": 8765, "tunnel_secrets_directory": "private/tunnel",
         "tunnel_id": "", "oauth_trusted_origins": "", **config.get("deployment", {})}
    d["bridge_platform"] = "linux/amd64"
    d["tunnel_health_listen_addr"] = "127.0.0.1:8080"
    config["deployment"] = d
    config["listen_addr"] = "127.0.0.1:8765" if d["route"] == "tunnel" else "0.0.0.0:8765"
    config["dashboard"] = {**config.get("dashboard", {}), "listen_addr": "0.0.0.0:8766"}
    permissions = config.get("write", {}).get("permissions", {})
    if config["auth_mode"] == "none" and any(permissions.values()):
        raise ValueError("no-auth mode is read-only")
    if config["auth_mode"] == "oauth" and not all(config.get("oauth", {}).get(key) for key in ("issuer", "subject", "resource")):
        raise ValueError("OAuth requires issuer, subject and resource")
    metrics = config.setdefault("observability", {}).setdefault("metrics", {})
    metrics.update(mcp_listen_addr="0.0.0.0:9464", dashboard_listen_addr="0.0.0.0:9465")
    traces = config["observability"].setdefault("traces", {})
    for key in ("enabled", "bearer_token", "custom_ca"):
        if key in traces and type(traces[key]) is not bool:
            raise ValueError("trace switches must be booleans")
    if traces.get("enabled") and not traces.get("endpoint"):
        raise ValueError("trace export requires an endpoint")
    if traces.get("bearer_token"):
        if traces.get("enabled") and not traces.get("endpoint", "").startswith("https://"):
            raise ValueError("trace bearer authentication requires HTTPS")
        traces["bearer_token_file"] = "/run/telemetry-secrets/bearer-token"
    if traces.get("custom_ca"):
        traces["ca_certificate_file"] = "/run/telemetry-secrets/ca.pem"
    return config
