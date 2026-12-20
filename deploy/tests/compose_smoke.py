#!/usr/bin/env python3
"""Exercise shared monitoring with disposable Compose resources and synthetic mail."""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid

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
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mcp-image", default="proton-mcp:local")
    parser.add_argument("--bridge-image", default="proton-bridge:local")
    args = parser.parse_args()
    name = "proton-observability-" + uuid.uuid4().hex[:8]
    network, collector = name + "-monitoring", name + "-collector"
    with tempfile.TemporaryDirectory(prefix=name) as temporary:
        temp = Path(temporary)
        config_path = temp / "config.toml"
        mcp, dashboard, metrics, ui_metrics = [port() for _ in range(4)]
        config_path.write_text(f"""auth_mode = "static-token"
[dashboard]
origin = "http://127.0.0.1:{dashboard}"
mcp_url = "http://127.0.0.1:{mcp}/mcp"
[events]
enabled = true
[write.permissions]
send = true
[observability.metrics]
enabled = true
[observability.traces]
enabled = true
endpoint = "http://{collector}:4318/v1/traces"
""")
        base = temp / "compose.yaml"
        text = (ROOT / "deploy/compose.yaml").read_text().replace("proton-mcp:local", args.mcp_image)
        text = text.replace("proton-bridge:local", args.bridge_image)
        base.write_text(text.replace("127.0.0.1:8765:", f"127.0.0.1:{mcp}:")
                            .replace("127.0.0.1:8766:", f"127.0.0.1:{dashboard}:"))
        # The disposable collector owns its own network and scrape ports.
        scrape = temp / "scrape.json"
        scrape.write_text(json.dumps({
            "networks": {"probe": {"external": True, "name": network}},
            "services": {
                "bridge": {"networks": ["default", "probe"], "ports": [f"127.0.0.1:{metrics}:9464"]},
                "dashboard": {"networks": ["probe"], "ports": [f"127.0.0.1:{ui_metrics}:9465"]},
            },
        }))
        command = ["docker", "compose", "--env-file", os.devnull, "-p", name, "-f", str(base), "-f", str(scrape)]
        env = {k: v for k, v in os.environ.items() if not k.startswith("COMPOSE_")}
        env["COMPOSE_DISABLE_ENV_FILE"] = "1"

        def dc(*args):
            return run(*command, *args, env=env)

        try:
            run("docker", "network", "create", network)
            run("docker", "run", "-d", "--name", collector, "--platform", "linux/amd64", "--network", network,
                "-v", str(ROOT / "deploy/kubernetes/tests/collector.py") + ":/tmp/collector.py:ro",
                "--entrypoint", "python3", args.bridge_image, "-u", "/tmp/collector.py")
            dc("up", "-d", "--no-build", "--pull", "never")
            until(lambda: 'state="waiting_for_mailbox"} 1' in get(metrics))
            until(lambda: 'component="helper",state="reachable"} 1' in get(ui_metrics))
            # Scrape from the separate monitoring network, not the application namespace.
            probe = 'import urllib.request; assert b"proton_mcp_status" in urllib.request.urlopen("http://bridge:9464/metrics").read(); assert b"proton_mcp_status" in urllib.request.urlopen("http://dashboard:9465/metrics").read()'
            run("docker", "exec", collector, "python3", "-c", probe)
            print("Checked Compose private metrics, shared monitoring network and pre-login helper status.", flush=True)
            dc("down")
            synthetic = temp / "synthetic.json"
            synthetic.write_text(json.dumps({"services": {"bridge": {
                "entrypoint": ["python3", "-u"], "command": ["/tmp/synthetic-bridge.py"],
                "environment": {"PYTHONPATH": "/opt/proton-dashboard"},
                "volumes": [f"{ROOT}/deploy/kubernetes/tests/bridge.py:/tmp/synthetic-bridge.py:ro"],
            }}}))
            command.extend(["-f", str(synthetic)])
            dc("up", "-d", "--no-build", "--pull", "never")
            until(lambda: 'state="serving"} 1' in get(metrics))
            token = dc("exec", "-T", "proton-mcp", "cat", "/etc/proton-mcp/mcp-token")

            def call(events=False, bearer=token, starting=False):
                request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "mail_list_folders", "arguments": {}}}
                if events:
                    request = {"jsonrpc": "2.0", "id": 2, "method": "events/list", "params": {}}
                headers = {"Host": "localhost", "Content-Type": "application/json",
                    "Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2025-03-26"}
                if bearer:
                    headers["Authorization"] = "Bearer " + bearer
                with urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{mcp}/mcp", data=json.dumps(request).encode(), headers=headers), timeout=5) as response:
                    result = json.load(response)
                if events:
                    assert result["result"]["events"][0]["name"] == "mail.received"
                else:
                    tool = result["result"]
                    if starting and tool.get("isError") and json.loads(tool["content"][0]["text"])["code"] == "mail_unavailable":
                        return False
                    assert not tool.get("isError") and tool["structuredContent"]["folders"][0]["name"] == "INBOX", tool
                    return True

            try:
                call(bearer=None)
            except urllib.error.HTTPError as error:
                assert error.code == 401
            else:
                raise AssertionError("MCP accepted a request without the static token")
            call(events=True)
            state_files = ("exec", "-T", "proton-mcp", "sha256sum", "/etc/proton-mcp/state-key",
                           "/var/lib/proton-mcp/state/state.db")
            before = dc(*state_files)
            dc("restart", "proton-mcp")
            until(lambda: 'state="serving"} 1' in get(metrics))
            call(events=True)
            assert before == dc(*state_files)
            assert 'component="receipts",state="count"} 0' in get(metrics)
            print("Checked Events and sending share persistent encrypted state after restart.", flush=True)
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
            # Recreate the disposable containers with retained volumes. Verify
            # that switching authentication clears the dashboard token copy.
            dc("down")
            config_path.write_text(config_path.read_text()
                .replace('auth_mode = "static-token"', 'auth_mode = "none"')
                .replace("[events]\nenabled = true", "[events]\nenabled = false")
                .replace("send = true", "send = false"))
            dc("up", "-d", "--no-build", "--pull", "never")
            until(lambda: 'state="serving"} 1' in get(metrics))
            # Retained settings can activate MCP before the synthetic IMAP
            # listener is ready. Only retry temporary mailbox unavailability.
            until(lambda: call(bearer=None, starting=True))
            dc("exec", "-T", "proton-mcp", "sh", "-c", "test ! -e /run/dashboard-token/mcp-token")
            assert token == dc("exec", "-T", "proton-mcp", "cat", "/etc/proton-mcp/mcp-token")
            assert before == dc(*state_files)
            print("Checked cold restart, retained state and read-only no-auth reconfiguration.", flush=True)
        finally:
            subprocess.run([*command, "down", "--volumes", "--remove-orphans"], env=env, check=False)
            subprocess.run(["docker", "rm", "-f", collector], capture_output=True, check=False)
            subprocess.run(["docker", "network", "rm", network], capture_output=True, check=False)


if __name__ == "__main__":
    main()
