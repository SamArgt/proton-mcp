#!/usr/bin/env python3
"""Exercise the wrapper on an isolated volume, offline and without Proton login."""
import json
from pathlib import Path
import re
import subprocess
import sys
import time
import uuid

image = sys.argv[1] if len(sys.argv) > 1 else "proton-bridge:local"
name = "proton-bridge-check-" + uuid.uuid4().hex[:12]
volume = name + "-home"


def docker(*args, **kwargs):
    return subprocess.run(["docker", *args], check=True, capture_output=True,
                          text=True, timeout=90, **kwargs).stdout.strip()


def run(*args, **kwargs):
    return docker("run", "--rm", "--platform", "linux/amd64", "--network", "none",
                  "-v", volume + ":/home/bridge", *args, **kwargs)


try:
    docker("volume", "create", volume)
    dockerfile = Path(__file__).with_name("Dockerfile").read_text()
    expected_version = re.search(r"^ARG BRIDGE_VERSION=v(\d+\.\d+\.\d+)$", dockerfile, re.M).group(1)
    assert re.search(r"(?<![\d.])" + re.escape(expected_version) + r"(?![\d.])", run(image, "--version"))
    assert run(image, "--check-keychain") == "Bridge keychain ready"
    first = run("--entrypoint", "sh", image, "-c", 'cat "$PASSWORD_STORE_DIR/.gpg-id"')
    run("--entrypoint", "sh", image, "-c",
        'printf "synthetic-value\\n" | pass insert --multiline synthetic-check >/dev/null')
    # Fresh container, no shared gpg-agent process or passphrase cache.
    assert run(image, "--check-keychain") == "Bridge keychain ready"
    assert run("--entrypoint", "sh", image, "-c", 'cat "$PASSWORD_STORE_DIR/.gpg-id"') == first
    assert run("--entrypoint", "sh", image, "-c", 'pass show synthetic-check') == "synthetic-value"
    output = run("-i", image, "--cli", input="cert export\n/home/bridge/export\nquit\n")
    assert "TLS certificate exported" in output
    assert run(image, "--export-cert").startswith("-----BEGIN CERTIFICATE-----")
    assert run("--entrypoint", "id", image, "-u") == "10002"
    docker("run", "-d", "--name", name, "--init", "--platform", "linux/amd64",
           "--network", "none", "-v", volume + ":/home/bridge", image)
    time.sleep(3)
    state = json.loads(docker("inspect", name))[0]
    assert state["State"]["Running"], "daemon did not stay running"
    conflict = subprocess.run(["docker", "run", "--rm", "--platform", "linux/amd64",
        "--network", "none", "-v", volume + ":/home/bridge", image, "--check-keychain"],
        capture_output=True, text=True, timeout=30)
    assert conflict.returncode != 0 and "already in use" in conflict.stderr
    docker("stop", "-t", "10", name)
    assert json.loads(docker("inspect", name))[0]["State"]["ExitCode"] != 137, "daemon needed SIGKILL"
    assert run(image, "--check-keychain") == "Bridge keychain ready"
    # Exercise the actual pinned Linux gRPC handshake with an empty offline mailbox.
    docker("rm", name)
    check_file = Path(__file__).with_name("test_guided.py").resolve()
    run("-e", "PYTHONPATH=/opt/proton-dashboard", "-v", str(check_file) + ":/tmp/test_guided.py:ro",
        "--entrypoint", "python3", image, "-B", "/tmp/test_guided.py")
    settings_test = Path(__file__).with_name("test_settings.py").resolve()
    run("-e", "PYTHONPATH=/opt/proton-dashboard", "-v", str(settings_test) + ":/tmp/test_settings.py:ro",
        "--entrypoint", "python3", image, "-B", "/tmp/test_settings.py")
    docker("run", "-d", "--name", name, "--init", "--platform", "linux/amd64",
           "--network", "none", "-v", volume + ":/home/bridge", image, "--dashboard")
    probe = (
        "import json,socket; s=socket.socket(socket.AF_UNIX); s.settimeout(3); "
        "s.connect('/run/bridge-control/control.sock'); s.sendall(b'{\"action\":\"status\"}\\n'); "
        "print(json.loads(s.makefile().readline())['status']['account'])"
    )
    for _ in range(60):
        result = subprocess.run(["docker", "exec", "--user", "10001:10001", name,
                                 "python3", "-c", probe], capture_output=True, text=True, timeout=6)
        if result.returncode == 0 and result.stdout.strip() == "signed_out":
            break
        if docker("inspect", "-f", "{{.State.Running}}", name) != "true":
            raise AssertionError("guided Bridge exited before the desktop handshake completed")
        time.sleep(1)
    else:
        raise AssertionError("guided Bridge did not expose signed-out status to dashboard UID")
    docker("stop", "-t", "15", name)
    # Deliberately break only this disposable test volume; startup must fail closed.
    run("--entrypoint", "sh", image, "-c", 'rm -f "$GNUPGHOME"/private-keys-v1.d/*')
    broken = subprocess.run(["docker", "run", "--rm", "--platform", "linux/amd64",
        "--network", "none", "-v", volume + ":/home/bridge", image, "--check-keychain"],
        capture_output=True, text=True, timeout=30)
    assert broken.returncode != 0 and "private key is missing" in broken.stderr
    print("Bridge image: version/signature build, non-root startup, pass cold restart, certificate export, volume lock, shutdown and missing-key rejection checked.")
finally:
    subprocess.run(["docker", "rm", "-f", name], capture_output=True)
    subprocess.run(["docker", "volume", "rm", volume], capture_output=True)
