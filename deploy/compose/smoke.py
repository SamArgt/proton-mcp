#!/usr/bin/env python3
"""Exercise shared monitoring with disposable Compose resources and synthetic mail."""
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import sys
try:
    import tomllib
except ImportError:
    os.execvp("uv", ["uv", "run", "--cache-dir", "/tmp/proton-mcp-uv-cache", "--python", "3.13", "python", *sys.argv])
import urllib.request
import uuid
import compose

ROOT = Path(__file__).resolve().parents[2]


def run(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs).strip()


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def get(port, path="/metrics"):
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=3) as reply:
        return reply.read().decode()


def until(check):
    for _ in range(120):
        try:
            if check():
                return
        except OSError:
            pass
        time.sleep(.5)
    raise AssertionError("smoke condition timed out")


def main():
    name = "proton-observability-" + uuid.uuid4().hex[:8]
    network, collector = name + "-monitoring", name + "-collector"
    with tempfile.TemporaryDirectory(prefix=name) as temporary:
        temp = Path(temporary)
        config_path = temp / "config.toml"
        mcp, dashboard, metrics, ui_metrics = [port() for _ in range(4)]
        text = (ROOT / "deploy/config.example.toml").read_text()
        for before, after in (
            ('project_name = "proton-mcp"', f'project_name = "{name}"\nmonitoring_network = "{network}"\nmcp_metrics_port = {metrics}\ndashboard_metrics_port = {ui_metrics}'),
            ("mcp_port = 8765", f"mcp_port = {mcp}"),
            ("dashboard_port = 8766", f"dashboard_port = {dashboard}"),
            ('[observability.metrics]\nenabled = false', '[observability.metrics]\nenabled = true'),
            ('[observability.traces]\nenabled = false', '[observability.traces]\nenabled = true'),
            ("collector.example.internal", collector),
            ("export_timeout_ms = 3000", "export_timeout_ms = 200"),
        ):
            assert before in text
            text = text.replace(before, after)
        config_path.write_text(text)
        document = compose.render(tomllib.loads(text), config_path)
        compose_path = temp / "compose.json"
        compose_path.write_text(compose.compose_json(document))
        command = ["docker", "compose", "--env-file", os.devnull, "-f", str(compose_path)]
        env = {k: v for k, v in os.environ.items() if not k.startswith("COMPOSE_")}
        env["COMPOSE_DISABLE_ENV_FILE"] = "1"

        def dc(*args):
            return run(*command, *args, env=env)

        try:
            run("docker", "network", "create", network)
            run("docker", "run", "-d", "--name", collector, "--platform", "linux/amd64", "--network", network,
                "-v", str(ROOT / "deploy/kubernetes/tests/collector.py") + ":/tmp/collector.py:ro",
                "--entrypoint", "python3", "proton-bridge:local", "-u", "/tmp/collector.py")
            dc("up", "-d", "--no-build")
            until(lambda: 'state="waiting_for_mailbox"} 1' in get(metrics))
            until(lambda: 'component="helper",state="reachable"} 1' in get(ui_metrics))
            # Scrape from the separate monitoring network, not the application namespace.
            probe = 'import urllib.request; assert b"proton_mcp_status" in urllib.request.urlopen("http://bridge:9464/metrics").read(); assert b"proton_mcp_status" in urllib.request.urlopen("http://dashboard:9465/metrics").read()'
            run("docker", "exec", collector, "python3", "-c", probe)
            print("Checked Compose private metrics, shared monitoring network and pre-login helper status.", flush=True)
            dc("down")
            document["services"]["bridge"]["entrypoint"] = ["python3", "-u"]
            document["services"]["bridge"]["command"] = ["/tmp/synthetic-bridge.py"]
            document["services"]["bridge"]["volumes"].append({"type": "bind", "source": str(ROOT / "deploy/kubernetes/tests/bridge.py"),
                "target": "/tmp/synthetic-bridge.py", "read_only": True})
            compose_path.write_text(compose.compose_json(document))
            dc("up", "-d", "--no-build")
            until(lambda: 'state="serving"} 1' in get(metrics))
            token = dc("exec", "-T", "proton-mcp", "cat", "/etc/proton-mcp/mcp-token")

            def call():
                request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "mail_list_folders", "arguments": {}}}
                headers = {"Host": "localhost", "Authorization": "Bearer " + token, "Content-Type": "application/json",
                    "Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2025-03-26"}
                with urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{mcp}/mcp", data=json.dumps(request).encode(), headers=headers), timeout=5) as response:
                    result = json.load(response)
                assert not result["result"].get("isError", False) and result["result"]["structuredContent"]["folders"][0]["name"] == "INBOX"

            call()
            until(lambda: "trace_received" in run("docker", "logs", collector))
            run("docker", "stop", collector)
            call()
            until(lambda: 'operation="trace_export",workload="foreground",outcome="error"' in get(metrics))
            logs = dc("logs", "--no-log-prefix", "--no-color", "proton-mcp", "dashboard")
            for line in logs.splitlines():
                json.loads(line)
            assert all(value not in logs + get(metrics) for value in (token, "synthetic-imap-password", "synthetic@example.test", "synthetic-smoke-account"))
            print("Checked synthetic mail, JSON logs, OTLP export and availability during collector outage.", flush=True)
        finally:
            subprocess.run([*command, "down", "--volumes", "--remove-orphans"], env=env, check=False)
            subprocess.run(["docker", "rm", "-f", collector], capture_output=True, check=False)
            subprocess.run(["docker", "network", "rm", network], capture_output=True, check=False)


if __name__ == "__main__":
    main()
