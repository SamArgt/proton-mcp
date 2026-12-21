#!/usr/bin/env python3
"""Render all six Kubernetes variants locally; never contact a cluster or mailbox."""
import copy
import itertools
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
try:
    import tomllib
    import yaml
except ImportError:
    os.execvp("uv", ["uv", "run", "--cache-dir", "/tmp/proton-mcp-uv-cache", "--python", "3.13",
                     "--with", "PyYAML==6.0.3", "python", *sys.argv])

ROOT = Path(__file__).resolve().parent


def build(directory):
    rendered = subprocess.check_output(["kubectl", "kustomize", str(directory)], text=True)
    return list(yaml.safe_load_all(rendered))


def verify(objects, route, mode, monitored=False):
    assert all(o["metadata"].get("namespace") == "proton-mcp" for o in objects)
    assert {o["kind"] for o in objects} == {"ConfigMap", "Service", "StatefulSet"}
    services = {o["metadata"]["name"]: o["spec"] for o in objects if o["kind"] == "Service"}
    assert set(services) == {"proton-mcp-dashboard", "proton-mcp-headless"} | ({"proton-mcp"} if route == "direct" else set()) | ({"proton-mcp-metrics"} if monitored else set())
    assert all(s["type"] == "ClusterIP" for s in services.values())
    assert services["proton-mcp-dashboard"]["publishNotReadyAddresses"] is True
    assert all(not s.get("publishNotReadyAddresses", False) for name, s in services.items() if name not in ("proton-mcp-dashboard", "proton-mcp-metrics"))
    if monitored:
        assert services["proton-mcp-metrics"]["publishNotReadyAddresses"]
        assert {p["port"] for p in services["proton-mcp-metrics"]["ports"]} == {9464, 9465}
    configmap, = [o for o in objects if o["kind"] == "ConfigMap"]
    assert configmap["metadata"]["name"].startswith("proton-mcp-config-")
    config = tomllib.loads(configmap["data"]["config.toml"])
    assert config["auth_mode"] == mode and config["deployment"]["route"] == route
    assert config["events"]["enabled"] == (mode != "none" and monitored)
    assert config["observability"]["metrics"]["enabled"] is monitored
    assert "listen_addr" not in config and "bridge" not in config
    statefulset, = [o for o in objects if o["kind"] == "StatefulSet"]
    spec = statefulset["spec"]
    assert spec["replicas"] == 1
    assert spec["persistentVolumeClaimRetentionPolicy"] == {"whenDeleted": "Retain", "whenScaled": "Retain"}
    assert {v["metadata"]["name"]: v["spec"]["resources"]["requests"]["storage"] for v in spec["volumeClaimTemplates"]} == {
        "bridge-home": "10Gi", "guided-keys": "1Gi", "mcp-state": "1Gi", "mail-index": "2Gi"}
    assert all(v["spec"]["accessModes"] == ["ReadWriteOnce"] for v in spec["volumeClaimTemplates"])
    pod = spec["template"]["spec"]
    assert pod["nodeSelector"] == {"kubernetes.io/os": "linux", "kubernetes.io/arch": "amd64"}
    assert pod["automountServiceAccountToken"] is False
    assert not pod.get("hostNetwork")
    assert pod["securityContext"]["fsGroupChangePolicy"] == "OnRootMismatch"
    volumes = {v["name"]: v for v in pod["volumes"]}
    assert volumes["config"]["configMap"]["name"] == configmap["metadata"]["name"]
    assert not any("hostPath" in v for v in volumes.values())
    containers = {c["name"]: c for c in pod["containers"]}
    assert set(containers) == {"bridge", "proton-mcp", "dashboard"} | ({"tunnel-client"} if route == "tunnel" else set())
    if not (ROOT.parent / "images.json").exists():
        assert containers["proton-mcp"]["image"] == "ghcr.io/samargt/proton-mcp/proton-mcp:latest"
        assert containers["bridge"]["image"] == "ghcr.io/samargt/proton-mcp/proton-bridge:latest"
    assert containers["dashboard"]["image"] == containers["proton-mcp"]["image"]
    assert "livenessProbe" not in containers["proton-mcp"] and "startupProbe" not in containers["proton-mcp"]
    assert containers["proton-mcp"]["readinessProbe"]["exec"]["command"][-1] == "mcp"
    assert containers["dashboard"]["livenessProbe"]["exec"]["command"][-1] == "dashboard"
    expected_mounts = {
        "bridge": {"config", "bridge-home", "guided-mail", "dashboard-control", "bridge-tmp"},
        "dashboard": {"config", "dashboard-control", "dashboard-token", "index-status"},
        "proton-mcp": {"config", "guided-keys", "guided-mail", "dashboard-token", "mcp-state", "mail-index", "index-status", "mcp-tmp"},
        "tunnel-client": {"tunnel-generated", "tunnel-secrets", "tunnel-tmp"},
    }
    for name, c in containers.items():
        expected = expected_mounts[name] | ({"telemetry-secrets"} if monitored and name in ("proton-mcp", "dashboard") else set())
        assert {m["name"] for m in c["volumeMounts"]} == expected
        security = c["securityContext"]
        assert security["runAsUser"] == (10002 if name == "bridge" else 10001)
        assert security["readOnlyRootFilesystem"] and not security["allowPrivilegeEscalation"]
        assert security["capabilities"]["drop"] == ["ALL"]
        assert not any("hostPort" in p for p in c.get("ports", []))
    assert all(m.get("readOnly") for m in containers["dashboard"]["volumeMounts"])
    initializers = pod.get("initContainers", [])
    assert [c["name"] for c in initializers] == (["prepare-tunnel"] if route == "tunnel" else [])
    for c in [*containers.values(), *initializers]:
        if c["name"] != "tunnel-client":
            assert {"name": "PROTON_MCP_KUBERNETES", "value": "1"} in c["env"]
            assert all("subPath" not in m for m in c["volumeMounts"] if m["name"] != "config")
    if monitored:
        assert volumes["telemetry-secrets"]["secret"]["secretName"] == "proton-mcp-telemetry"
        for name in ("proton-mcp", "dashboard"):
            assert next(m for m in containers[name]["volumeMounts"] if m["name"] == "telemetry-secrets")["readOnly"]
        assert not any(m["name"] == "telemetry-secrets" for c in initializers for m in c["volumeMounts"])
    assert next(m for m in containers["proton-mcp"]["volumeMounts"] if m["name"] == "guided-mail")["readOnly"]
    if route == "tunnel":
        tunnel = containers["tunnel-client"]
        assert tunnel["image"] == json.loads((ROOT.parent / "release.json").read_text())["tunnel_image"]
        assert "wget" in tunnel["command"][-1] and "exec /usr/bin/tunnel-client run" in tunnel["command"][-1]
        assert all(m.get("readOnly") for m in tunnel["volumeMounts"] if m["name"] != "tunnel-tmp")
        assert volumes["tunnel-secrets"]["secret"]["secretName"] == "proton-mcp-tunnel"
        assert sum(any(m["name"] == "tunnel-secrets" for m in c["volumeMounts"]) for c in [*pod["containers"], *initializers]) == 1
        prep, = initializers
        assert prep["args"][0] == "prepare-tunnel"
        assert prep["image"] == containers["proton-mcp"]["image"]
        assert {m["name"] for m in prep["volumeMounts"]} == {"config", "guided-keys", "tunnel-generated"}


def check():
    # Copy only source manifests, never local/ or operator files.
    with tempfile.TemporaryDirectory(prefix="proton-kustomize-") as temporary:
        root = Path(temporary)
        for name in ("base", "components", "example"):
            shutil.copytree(ROOT / name, root / name)
        original = (root / "example/config.toml").read_text()
        original_kustomization = yaml.safe_load((root / "example/kustomization.yaml").read_text())
        for route in ("direct", "tunnel"):
            for mode, monitored in itertools.product(("oauth", "static-token", "none"), (False, True)):
                config = original.replace('auth_mode = "static-token"', f'auth_mode = "{mode}"')
                config += '\n[oauth]\nissuer = "https://auth.example.com"\nsubject = "synthetic-owner"\nresource = "https://proton.example.com/mcp"\n'
                kustomization = copy.deepcopy(original_kustomization)
                if route == "tunnel":
                    config = config.replace('route = "direct"', 'tunnel_id = "tunnel_synthetic"\noauth_trusted_origins = "https://auth.example.com"\nroute = "tunnel"')
                    kustomization["components"] = ["../components/tunnel"]
                if monitored:
                    if mode != "none":
                        config = config.replace('[events]\nenabled = false', '[events]\nenabled = true')
                    config = config.replace('[observability.metrics]\nenabled = false', '[observability.metrics]\nenabled = true')
                    config = config.replace('[observability.traces]\nenabled = false', '[observability.traces]\nenabled = true\nendpoint = "https://collector.example.internal/v1/traces"')
                    config = config.replace('bearer_token = false', 'bearer_token = true')
                    config = config.replace('custom_ca = false', 'custom_ca = true')
                    kustomization.setdefault("components", []).append("../components/monitoring")
                    kustomization["patches"] = [{"path": "telemetry-secrets.example.yaml"}]
                (root / "example/config.toml").write_text(config)
                (root / "example/kustomization.yaml").write_text(yaml.safe_dump(kustomization))
                objects = build(root / "example")
                verify(objects, route, mode, monitored)
                print(f"Checked Kubernetes {route} + {mode}, telemetry={monitored}: Services, configuration, probes, state and credential boundaries.")
        before = next(o["metadata"]["name"] for o in objects if o["kind"] == "ConfigMap")
        (root / "example/config.toml").write_text(config + '\n# configuration revision\n')
        after_objects = build(root / "example")
        after = next(o["metadata"]["name"] for o in after_objects if o["kind"] == "ConfigMap")
        assert before != after
        assert after in json.dumps(next(o for o in after_objects if o["kind"] == "StatefulSet")["spec"]["template"])


if __name__ == "__main__":
    check()
