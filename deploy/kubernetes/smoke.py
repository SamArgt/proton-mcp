#!/usr/bin/env python3
"""Create and destroy a private kind cluster; use fresh volumes and synthetic mail only."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid
try:
    import yaml
except ImportError:
    os.execvp("uv", ["uv", "run", "--cache-dir", "/tmp/proton-mcp-uv-cache", "--python", "3.13",
                     "--with", "PyYAML==6.0.3", "python", *sys.argv])

from platforms import load_images, native_platform, require_image

ROOT = Path(__file__).resolve().parent
NODE_IMAGE = "kindest/node:v1.35.0@sha256:452d707d4862f52530247495d180205e029056831160e22870e37e3f6c1ac31f"


def run(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs).strip()


@contextlib.contextmanager
def forward(kube, resource, remote):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    process = subprocess.Popen([*kube, "port-forward", "--address", "127.0.0.1", resource, f"{port}:{remote}"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(100):
            if process.poll() is not None:
                raise AssertionError("port-forward exited")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=.2):
                    break
            except OSError:
                time.sleep(.1)
        else:
            raise AssertionError("port-forward unavailable")
        yield f"http://127.0.0.1:{port}"
    finally:
        process.terminate()
        process.wait(timeout=10)


def http(url, path="/", body=None, token=None, host="localhost"):
    headers = {"Host": host}
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers.update({"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                        "MCP-Protocol-Version": "2025-03-26"})
    if token:
        headers["Authorization"] = "Bearer " + token
    try:
        with urllib.request.urlopen(urllib.request.Request(url + path, data=data, headers=headers), timeout=10) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mcp-image", default="proton-mcp:local")
    parser.add_argument("--bridge-image", default="proton-bridge:local")
    args = parser.parse_args()
    platform = native_platform()
    require_image(args.mcp_image, platform)
    require_image(args.bridge_image, "linux/amd64")
    # kind must create a native node even if the caller normally forces amd64.
    os.environ.pop("DOCKER_DEFAULT_PLATFORM", None)
    subprocess.run(["docker", "run", "--rm", "--platform", "linux/amd64",
                    "--network", "none", "--entrypoint", "uname", args.bridge_image, "-m"], check=True)
    print(f"Local tests: MCP/dashboard and fixtures {platform}; Bridge linux/amd64.", flush=True)
    name = "proton-smoke-" + uuid.uuid4().hex[:8]
    fixture_image = name + "-fixtures:local"
    with tempfile.TemporaryDirectory(prefix="proton-smoke-") as temporary:
        temp = Path(temporary)
        kubeconfig = temp / "kubeconfig"
        # Never read or modify the operator's current kubeconfig/context.
        kubectl = ["kubectl", "--kubeconfig", str(kubeconfig), "--context", "kind-" + name]
        kube = [*kubectl, "-n", "proton-mcp"]
        try:
            subprocess.run(["docker", "build", "--platform", platform, "-t", fixture_image,
                            str(ROOT / "tests")], check=True)
            subprocess.run(["kind", "create", "cluster", "--name", name, "--kubeconfig", str(kubeconfig),
                            "--image", NODE_IMAGE, "--wait", "180s"], check=True)
            nodes = json.loads(run(*kubectl, "get", "nodes", "-o", "json"))
            arch = nodes["items"][0]["metadata"]["labels"]["kubernetes.io/arch"]
            if f"linux/{arch}" != platform:
                raise SystemExit(f"Smoke node must use native {platform}; got linux/{arch}")
            load_images(name, temp, [(args.mcp_image, platform),
                                    (args.bridge_image, "linux/amd64"), (fixture_image, platform)])
            for directory in ("base", "components", "example"):
                shutil.copytree(ROOT / directory, temp / directory)
            local = temp / "example"
            kp = local / "kustomization.yaml"
            k = yaml.safe_load(kp.read_text())
            k["images"] = [{"name": name, "newName": image.rsplit(":", 1)[0], "newTag": image.rsplit(":", 1)[1]}
                           for name, image in (("proton-mcp", args.mcp_image), ("proton-bridge", args.bridge_image))]
            k["components"] = ["../components/monitoring"]
            config = (local / "config.toml").read_text()
            config = config.replace('[events]\nenabled = false', '[events]\nenabled = true')
            config = config.replace('[observability.metrics]\nenabled = false', '[observability.metrics]\nenabled = true')
            config = config.replace('[observability.traces]\nenabled = false', '[observability.traces]\nenabled = true\nendpoint = "http://synthetic-collector:4318/v1/traces"')
            (local / "config.toml").write_text(config)
            if arch != "amd64":
                k["patches"] = [{"target": {"kind": "StatefulSet", "name": "proton-mcp"},
                                  "patch": json.dumps([{"op": "replace", "path": "/spec/template/spec/nodeSelector/kubernetes.io~1arch", "value": arch}])}]
            kp.write_text(yaml.safe_dump(k))
            run(*kubectl, "create", "namespace", "proton-mcp")
            run(*kube, "create", "configmap", "synthetic-collector", "--from-file=collector.py=" + str(ROOT / "tests/collector.py"))
            collector = {"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "synthetic-collector", "labels": {"app": "synthetic-collector"}},
                "spec": {"automountServiceAccountToken": False, "containers": [{"name": "collector", "image": fixture_image,
                "imagePullPolicy": "Never", "command": ["python3", "-u", "/run/synthetic/collector.py"],
                "volumeMounts": [{"name": "script", "mountPath": "/run/synthetic", "readOnly": True}]}],
                "volumes": [{"name": "script", "configMap": {"name": "synthetic-collector"}}]}}
            run(*kube, "apply", "-f", "-", input=json.dumps(collector))
            run(*kube, "expose", "pod", "synthetic-collector", "--port=4318")
            run(*kube, "wait", "--for=condition=Ready", "pod/synthetic-collector", "--timeout=120s")
            run(*kube, "apply", "-k", str(local))
            run(*kube, "wait", "--for=create", "pod/proton-mcp-0", "--timeout=60s")
            run(*kube, "wait", "--for=jsonpath={.status.phase}=Running", "pod/proton-mcp-0", "--timeout=240s")
            # Dashboard via Service must work before guided setup, regardless of MCP readiness.
            with forward(kube, "service/proton-mcp-dashboard", 8766) as address:
                for _ in range(60):
                    try:
                        if http(address, host="127.0.0.1:8766")[0] == 200:
                            break
                    except OSError:
                        pass
                    time.sleep(1)
                else:
                    raise AssertionError("dashboard unavailable before login")
                status, script = http(address, "/dashboard.js", host="127.0.0.1:8766")
                assert status == 200 and b"compose.py" not in script and b"/etc/proton-mcp" not in script
                assert b"{{mcp_url}}" not in script
                status, page = http(address, host="127.0.0.1:8766")
                assert status == 200 and b"Account dashboard" in page
                for asset in (b"/dashboard.js", b"/dashboard.css"):
                    assert asset in page
                    status, content = http(address, asset.decode(), host="127.0.0.1:8766")
                    assert status == 200 and content, asset
            time.sleep(12)
            pod = json.loads(run(*kube, "get", "pod", "proton-mcp-0", "-o", "json"))
            statuses = {c["name"]: c for c in pod["status"]["containerStatuses"]}
            assert not statuses["proton-mcp"]["ready"] and statuses["proton-mcp"]["restartCount"] == 0
            # Test actual ClusterIP routing from within the Pod, including its Host restriction.
            probe = 'import urllib.request; r=urllib.request.Request("http://proton-mcp-dashboard:8766/", headers={"Host":"127.0.0.1:8766"}); assert urllib.request.urlopen(r).status == 200'
            run(*kube, "exec", "proton-mcp-0", "-c", "bridge", "--", "python3", "-c", probe)
            print("Checked first boot: dashboard Service and port-forward work; MCP waits without restarting.", flush=True)
            for remote in (9464, 9465):
                with forward(kube, "service/proton-mcp-metrics", remote) as address:
                    status, data = http(address, "/metrics")
                    assert status == 200 and b"proton_mcp_status" in data
                    if remote == 9464:
                        assert b'state="waiting_for_mailbox"} 1' in data
            probe = 'import urllib.request; assert b"proton_mcp_status" in urllib.request.urlopen("http://proton-mcp-metrics:9464/metrics").read()'
            run(*kube, "exec", "proton-mcp-0", "-c", "bridge", "--", "python3", "-c", probe)
            print("Checked metrics Service routing before MCP readiness.", flush=True)
            token = run(*kube, "exec", "proton-mcp-0", "-c", "proton-mcp", "--", "cat", "/etc/proton-mcp/data/mcp-token")
            keys = run(*kube, "exec", "proton-mcp-0", "-c", "proton-mcp", "--", "sha256sum", "/etc/proton-mcp/data/reference-key", "/etc/proton-mcp/data/mcp-token")
            assert token == run(*kube, "exec", "proton-mcp-0", "-c", "dashboard", "--", "cat", "/run/dashboard-token/data/mcp-token")
            check_state = """set -eu
                umask 077
                for dir in /etc/proton-mcp /var/lib/proton-mcp/state /var/lib/proton-mcp/index /run/dashboard-token /run/index-status; do
                    test "$(stat -c %u:%a "$dir/data")" = 10001:700
                done
                printf synthetic > /var/lib/proton-mcp/state/data/smoke-marker
                printf synthetic > /var/lib/proton-mcp/index/data/smoke-marker"""
            run(*kube, "exec", "proton-mcp-0", "-c", "proton-mcp", "--", "sh", "-c", check_state)
            bridge = """set -eu
                test "$(stat -c %u:%a /home/bridge/data)" = 10002:700
                for dir in /run/guided-mail /run/bridge-control; do
                    test "$(stat -c %u:%g:%a "$dir/data")" = 10002:10001:2750
                done"""
            run(*kube, "exec", "proton-mcp-0", "-c", "bridge", "--", "sh", "-c", bridge)
            run(*kube, "exec", "proton-mcp-0", "-c", "dashboard", "--", "sh", "-c",
                "timeout 90 sh -c 'until test -S /run/bridge-control/data/control.sock; do sleep 1; done'")
            print("Checked private state, dashboard token and shared Bridge directories and socket.", flush=True)
            # Replace only the isolated test Bridge command with a synthetic STARTTLS peer.
            shutil.copyfile(ROOT / "tests/bridge.py", local / "bridge.py")
            for module in ("handoff.py", "settings.py", "volumes.py"):
                shutil.copyfile(ROOT.parent / "bridge/guided" / module, local / module)
            k["configMapGenerator"].append({"name": "smoke-peer", "files": ["bridge.py", "handoff.py", "settings.py", "volumes.py"]})
            patch = {"apiVersion": "apps/v1", "kind": "StatefulSet", "metadata": {"name": "proton-mcp"},
                     "spec": {"template": {"spec": {"containers": [{"name": "bridge", "image": fixture_image, "command": ["python3", "-u", "/run/smoke/bridge.py"], "args": [],
                     "volumeMounts": [{"name": "smoke-peer", "mountPath": "/run/smoke", "readOnly": True}]}],
                     "volumes": [{"name": "smoke-peer", "configMap": {"name": "smoke-peer"}}]}}}}
            k.setdefault("patches", []).append({"patch": yaml.safe_dump(patch)})
            kp.write_text(yaml.safe_dump(k))
            # An unready StatefulSet needs its existing Pod removed to unblock replacement.
            run(*kube, "apply", "-k", str(local))
            run(*kube, "delete", "pod", "proton-mcp-0", "--wait=true")
            run(*kube, "rollout", "status", "statefulset/proton-mcp", "--timeout=240s")
            request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "mail_list_folders", "arguments": {}}}
            with forward(kube, "service/proton-mcp", 8765) as address:
                assert http(address, "/mcp", request)[0] == 401
                status, data = http(address, "/mcp", request, token)
                result = json.loads(data)
                assert status == 200 and not result["result"].get("isError", False), result
                assert b"INBOX" in data
                status, data = http(address, "/mcp", {"jsonrpc": "2.0", "id": 2, "method": "events/list", "params": {}}, token)
                assert status == 200 and json.loads(data)["result"]["events"][0]["name"] == "mail.received"
            state_files = [*kube, "exec", "proton-mcp-0", "-c", "proton-mcp", "--", "sha256sum",
                           "/etc/proton-mcp/data/state-key", "/var/lib/proton-mcp/state/data/state.db"]
            stored_state = run(*state_files)
            for _ in range(40):
                if "trace_received" in run(*kube, "logs", "synthetic-collector"):
                    break
                time.sleep(.25)
            else:
                raise AssertionError("no OTLP export received")
            run(*kube, "delete", "pod", "synthetic-collector", "--wait=true")
            with forward(kube, "service/proton-mcp", 8765) as address:
                assert http(address, "/mcp", request, token)[0] == 200
            with forward(kube, "service/proton-mcp-metrics", 9464) as address:
                for _ in range(40):
                    data = http(address, "/metrics")[1]
                    if b'operation="trace_export",workload="foreground",outcome="error"' in data:
                        break
                    time.sleep(.25)
                else:
                    raise AssertionError("collector outage was not reported")
                assert b'operation="mail_list_folders"' in data
            print("Checked OTLP export and mail availability during collector outage.", flush=True)
            # Hold a direct Pod forward while the Service loses its ready endpoint.
            bridge_exec = [*kube, "exec", "proton-mcp-0", "-c", "bridge", "--"]
            offline = "/home/bridge/data/offline"
            with forward(kube, "pod/proton-mcp-0", 8765) as address:
                assert http(address, "/readyz")[0] == 200
                run(*bridge_exec, "touch", offline)
                run(*kube, "wait", "--for=condition=Ready=false", "pod/proton-mcp-0", "--timeout=75s")
                assert http(address, "/healthz")[0] == 200
                assert http(address, "/readyz")[0] == 503
                run(*bridge_exec, "mv", offline, offline + ".resolved")
                run(*kube, "wait", "--for=condition=Ready", "pod/proton-mcp-0", "--timeout=45s")
                assert http(address, "/readyz")[0] == 200
            print("Checked mailbox outage and readiness recovery with HTTP still live.", flush=True)
            # PVC identity and contents must survive Pod recreation and configuration rollout.
            pvcs = json.loads(run(*kube, "get", "pvc", "-o", "json"))
            ids = {p["metadata"]["name"]: p["metadata"]["uid"] for p in pvcs["items"]}
            run(*kube, "delete", "pod", "proton-mcp-0", "--wait=true")
            run(*kube, "wait", "--for=create", "pod/proton-mcp-0", "--timeout=60s")
            run(*kube, "wait", "--for=condition=Ready", "pod/proton-mcp-0", "--timeout=240s")
            before = json.loads(run(*kube, "get", "pod", "proton-mcp-0", "-o", "json"))["metadata"]["uid"]
            with (local / "config.toml").open("a") as config:
                config.write("\n# smoke configuration rollout\n")
            run(*kube, "apply", "-k", str(local))
            run(*kube, "rollout", "status", "statefulset/proton-mcp", "--timeout=240s")
            after = json.loads(run(*kube, "get", "pod", "proton-mcp-0", "-o", "json"))["metadata"]["uid"]
            assert before != after
            assert stored_state == run(*state_files)
            print("Checked MCP Events discovery and persistent encrypted storage across Pod replacement.", flush=True)
            assert keys == run(*kube, "exec", "proton-mcp-0", "-c", "proton-mcp", "--", "sha256sum", "/etc/proton-mcp/data/reference-key", "/etc/proton-mcp/data/mcp-token")
            assert run(*kube, "exec", "proton-mcp-0", "-c", "proton-mcp", "--", "cat", "/var/lib/proton-mcp/state/data/smoke-marker") == "synthetic"
            assert run(*kube, "exec", "proton-mcp-0", "-c", "proton-mcp", "--", "cat", "/var/lib/proton-mcp/index/data/smoke-marker") == "synthetic"
            assert ids == {p["metadata"]["name"]: p["metadata"]["uid"] for p in json.loads(run(*kube, "get", "pvc", "-o", "json"))["items"]}
            print("Checked synthetic mailbox calls, private operational state, Pod replacement and configuration rollout with retained state.", flush=True)
            config = (local / "config.toml").read_text().replace('auth_mode = "static-token"', 'auth_mode = "none"')
            config = config.replace('[events]\nenabled = true', '[events]\nenabled = false')
            (local / "config.toml").write_text(config)
            run(*kube, "apply", "-k", str(local))
            run(*kube, "rollout", "status", "statefulset/proton-mcp", "--timeout=240s")
            with forward(kube, "service/proton-mcp", 8765) as address:
                status, data = http(address, "/mcp", request)
                assert status == 200 and b"INBOX" in data
            print("Checked no-auth direct access through the same Service and port-forward.", flush=True)
            run(*kube, "scale", "statefulset/proton-mcp", "--replicas=0")
            run(*kube, "wait", "--for=delete", "pod/proton-mcp-0", "--timeout=180s")
            run(*kube, "delete", "-k", str(local))
            assert ids == {p["metadata"]["name"]: p["metadata"]["uid"] for p in json.loads(run(*kube, "get", "pvc", "-o", "json"))["items"]}
            print("Checked uninstall retains PVCs. Live Proton and hosted-tunnel acceptance remain separate.", flush=True)
        except BaseException:
            if kubeconfig.exists():
                subprocess.run([*kube, "get", "pods,pvc"], check=False)
                subprocess.run([*kube, "get", "events", "--sort-by=.lastTimestamp"], check=False)
            raise
        finally:
            subprocess.run(["kind", "delete", "cluster", "--name", name], check=False)
            subprocess.run(["docker", "image", "rm", fixture_image], check=False, stdout=subprocess.DEVNULL)


if __name__ == "__main__":
    main()
