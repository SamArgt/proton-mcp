"""Application-owned helper bounds; TOML selects only the deployment route."""
from dataclasses import dataclass
from pathlib import Path
import tomllib


@dataclass(frozen=True)
class Settings:
    rpc_timeout_seconds: float = 5
    sync_stale_seconds: float = 120
    certificate_poll_attempts: int = 50
    certificate_poll_seconds: float = 0.1
    certificate_max_bytes: int = 65536
    logout_timeout_seconds: float = 60
    login_timeout_seconds: float = 120
    challenge_timeout_seconds: float = 180
    password_max_bytes: int = 4096
    username_max_bytes: int = 320
    monitor_interval_seconds: float = 3
    health_timeout_seconds: float = 1
    health_response_max_bytes: int = 1024
    control_concurrency: int = 12
    control_timeout_seconds: float = 7
    control_request_max_bytes: int = 16384
    startup_timeout_seconds: float = 90
    startup_poll_seconds: float = 0.2
    shutdown_timeout_seconds: float = 8
    credential_field_bytes: int = 4096
    health_host: str = "127.0.0.1"
    health_port: int = 8765

    @classmethod
    def from_document(cls, document):
        if "bridge_helper" in document or "mail" in document:
            raise ValueError("Bridge helper limits are owned by the application")
        route = document.get("deployment", {}).get("route", "direct")
        if route not in ("direct", "tunnel"):
            raise ValueError("invalid deployment route")
        return cls()  # Health probes always use the fixed private MCP port.

    @classmethod
    def load(cls, path=Path("/run/mcp-config.toml")):
        if not path.exists():
            return cls()  # Standalone offline wrapper checks use the documented defaults.
        with path.open("rb") as stream:
            return cls.from_document(tomllib.load(stream))
