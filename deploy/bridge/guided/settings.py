"""Non-secret operator settings shared with the deployment's TOML configuration."""
from dataclasses import dataclass, fields
from pathlib import Path
import math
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
        values = document.get("bridge_helper", {})
        derived = {"health_host", "health_port", "credential_field_bytes"}
        allowed = {f.name: f.type for f in fields(cls) if f.name not in derived}
        if not isinstance(values, dict) or set(values) - allowed.keys():
            raise ValueError("invalid bridge_helper settings")
        for name, value in values.items():
            if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value <= 0:
                raise ValueError("bridge_helper limits must be positive finite numbers")
            if allowed[name] is int and not isinstance(value, int):
                raise ValueError("bridge_helper counts must be integers")
            maximum = 86400 if name.endswith("_seconds") else 2**31 - 1
            if value > maximum:
                raise ValueError("bridge_helper limits exceed supported bounds")
        settings = cls(**values)
        if settings.control_timeout_seconds <= settings.rpc_timeout_seconds:
            raise ValueError("bridge_helper control timeout must exceed RPC timeout")
        mail = document.get("mail", {})
        if not isinstance(mail, dict):
            raise ValueError("invalid mail settings")
        credential_field_bytes = mail.get("credential_field_bytes", settings.credential_field_bytes)
        if type(credential_field_bytes) is not int or not 0 < credential_field_bytes <= 2**31 - 1:
            raise ValueError("mail.credential_field_bytes must be a positive bounded integer")
        address = document.get("listen_addr", "127.0.0.1:8765")
        host, port = address.rsplit(":", 1)
        host = host.strip("[]")
        if host in ("0.0.0.0", "::"):
            host = "127.0.0.1" if host == "0.0.0.0" else "::1"
        if not 0 < int(port) < 65536:
            raise ValueError("invalid MCP health port")
        return cls(**values, health_host=host, health_port=int(port), credential_field_bytes=credential_field_bytes)

    @classmethod
    def load(cls, path=Path("/run/mcp-config.toml")):
        if not path.exists():
            return cls()  # Standalone offline wrapper checks use the documented defaults.
        with path.open("rb") as stream:
            return cls.from_document(tomllib.load(stream))
