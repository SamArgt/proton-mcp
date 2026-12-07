"""Manual, staged upgrades from a completed public GitHub stack release."""

import argparse
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import urllib.request

ASSET = "proton-mcp-deploy.tar.gz"
BUNDLE_FILES = (
    "compose/compose.py", "compose/upgrade.py", "release.json", "config.example.toml",
    "configuration.py", "config.standalone.toml", "images.json",
    "kubernetes/base/kustomization.yaml", "kubernetes/base/statefulset.yaml",
    "kubernetes/base/services.yaml", "kubernetes/components/tunnel/kustomization.yaml",
    "kubernetes/components/tunnel/patch.yaml", "kubernetes/components/tunnel/prepare.json",
    "kubernetes/components/monitoring/kustomization.yaml", "kubernetes/components/monitoring/service.yaml",
    "kubernetes/example/kustomization.yaml",
    "kubernetes/example/telemetry-secrets.example.yaml",
    "kubernetes/example/config.toml", "kubernetes/check.py",
)
IMAGE_FIELDS = {"mcp_image", "bridge_image", "tunnel_image"}
TAG = r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
REPOSITORY = r"[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*"
MAX_DOWNLOAD = 8 * 1024 * 1024


def manifest(root):
    value = json.loads((root / "images.json").read_text())
    if (set(value) != {"version", "repository", "source_sha", "images"}
            or not re.fullmatch(TAG, "v" + value["version"])
            or not re.fullmatch(REPOSITORY, value["repository"])
            or not re.fullmatch(r"[a-f0-9]{40}", value["source_sha"])
            or set(value["images"]) != IMAGE_FIELDS):
        raise ValueError("Invalid stack image manifest")
    for field, image in value["images"].items():
        if not isinstance(image, str) or not re.fullmatch(r"[^\s@]+@sha256:[a-f0-9]{64}", image):
            raise ValueError("Release images must be pinned by digest")
        if field != "tunnel_image":
            component = "proton-mcp" if field == "mcp_image" else "proton-bridge"
            prefix = f"ghcr.io/{value['repository'].lower()}/{component}:{value['version']}@"
            if not image.startswith(prefix):
                raise ValueError("Image does not belong to this stack release")
    return value


def image_defaults(root):
    if (root / "images.json").exists():
        return manifest(root)["images"]
    return {"mcp_image": "proton-mcp:local", "bridge_image": "proton-bridge:local",
            "tunnel_image": json.loads((root / "release.json").read_text())["tunnel_image"]}


def state_directory(config):
    return config.parent / f".{config.name}.releases"


def active_root(config):
    state = state_directory(config)
    if not (state / "current").exists():
        return None
    digest = (state / "current").read_text().strip()
    if not re.fullmatch(r"[a-f0-9]{64}", digest):
        raise ValueError("Invalid active release pointer")
    root = state / digest / "deploy"
    manifest(root)
    if not (root / "compose/compose.py").is_file():
        raise ValueError("Active release launcher is missing")
    return root


def repository_for(root):
    if (root / "images.json").exists():
        return manifest(root)["repository"]
    result = subprocess.run(["git", "-C", str(root), "remote", "get-url", "origin"],
                            capture_output=True, text=True, check=False)
    match = re.fullmatch(r"(?:https://github\.com/|git@github\.com:|ssh://git@github\.com/)(.+?)(?:\.git)?", result.stdout.strip())
    if not match or not re.fullmatch(REPOSITORY, match[1]):
        raise ValueError("No GitHub origin found; supply upgrade --repository OWNER/REPO")
    return match[1]


class HTTPSRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if not newurl.startswith("https://"):
            raise ValueError("Release download redirected outside HTTPS")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def download(url, limit=MAX_DOWNLOAD):
    request = urllib.request.Request(url, headers={"User-Agent": "proton-mcp-upgrade"})
    with urllib.request.build_opener(HTTPSRedirect()).open(request, timeout=30) as response:
        data = response.read(limit + 1)
    if len(data) > limit:
        raise ValueError("Release download exceeds its size limit")
    return data


def fetch_release(repository, tag):
    endpoint = "latest" if tag is None else "tags/" + tag
    release = json.loads(download(f"https://api.github.com/repos/{repository}/releases/{endpoint}"))
    actual = release.get("tag_name", "")
    if (release.get("draft", True) or release.get("prerelease", True)
            or not re.fullmatch(TAG, actual) or (tag is not None and actual != tag)):
        raise ValueError("Select a completed stable stack release (vMAJOR.MINOR.PATCH)")
    assets = {asset["name"] for asset in release.get("assets", [])}
    if not {ASSET, ASSET + ".sha256"} <= assets:
        raise ValueError("Release is incomplete: deployment bundle/checksum missing")
    base = f"https://github.com/{repository}/releases/download/{actual}/"
    checksum = download(base + ASSET + ".sha256", 256).decode().strip()
    if not re.fullmatch(r"[a-f0-9]{64}  " + re.escape(ASSET), checksum):
        raise ValueError("Invalid deployment bundle checksum")
    archive = download(base + ASSET)
    digest = hashlib.sha256(archive).hexdigest()
    if digest != checksum[:64]:
        raise ValueError("Deployment bundle checksum mismatch")
    return actual, digest, archive


def unpack(archive, destination):
    # Exact file allowlist: never extract links, devices, paths or arbitrary code
    # outside the deployment bundle, even if an archive is malformed.
    expected = {"deploy/" + name for name in BUNDLE_FILES}
    seen = set()
    total = 0
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
        for member in tar:
            total += member.size
            if (member.name not in expected or member.name in seen or not member.isfile()
                    or member.size > MAX_DOWNLOAD or total > MAX_DOWNLOAD):
                raise ValueError("Invalid deployment bundle entry")
            seen.add(member.name)
            target = destination / member.name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(tar.extractfile(member).read())
    if seen != expected:
        raise ValueError("Incomplete deployment bundle")


def render_release(root, config):
    result = subprocess.run([sys.executable, str(root / "compose/compose.py"), "--local", "--config",
                             str(config), "--render"], check=True, capture_output=True, text=True)
    return json.loads(result.stdout)


def activate(state, digest):
    with tempfile.NamedTemporaryFile(mode="w", dir=state, delete=False) as file:
        file.write(digest + "\n")
        file.flush()
        os.fsync(file.fileno())
        temporary = file.name
    os.replace(temporary, state / "current")


def install(root, config, repository, tag, compose):
    """All downloads, validation and pulls finish before the first stop."""
    tag, digest, archive = fetch_release(repository, tag)
    state = state_directory(config)
    destination = state / digest
    with tempfile.TemporaryDirectory(dir=state) as directory:
        staged = Path(directory)
        unpack(archive, staged)
        selected = manifest(staged / "deploy")
        if selected["repository"].lower() != repository.lower() or "v" + selected["version"] != tag:
            raise ValueError("Bundle does not match the requested repository/release")
        if not destination.exists():
            os.replace(staged, destination)
        else:
            for name in BUNDLE_FILES:
                if (destination / "deploy" / name).read_bytes() != (staged / "deploy" / name).read_bytes():
                    raise ValueError("Cached release has changed; remove it before retrying")
    candidate = destination / "deploy"
    before = config.read_bytes()
    old_document = render_release(root, config)
    document = render_release(candidate, config)
    if document["name"] != old_document["name"]:
        raise ValueError("Upgrade cannot change the Compose project/volume namespace")
    print(f"Installing {repository} {tag}", flush=True)
    import tomllib
    overrides = tomllib.loads(before.decode())["deployment"]
    for service, field in (("proton-mcp", "mcp_image"), ("bridge", "bridge_image"), ("tunnel-client", "tunnel_image")):
        if service in document["services"]:
            suffix = " (operator override)" if field in overrides else ""
            print(f"  {service}: {document['services'][service]['image']}{suffix}", flush=True)
    compose(document, ["config", "--quiet"], config.parent)
    services = [name for name in document["services"] if name != "dashboard"]
    # :local overrides deliberately use an existing local build. Missing local
    # images fail before shutdown; other explicit overrides are pulled normally.
    pull = []
    for name in services:
        image = document["services"][name]["image"]
        if image.endswith(":local"):
            subprocess.run(["docker", "image", "inspect", image], check=True, stdout=subprocess.DEVNULL)
        else:
            pull.append(name)
    if pull:
        compose(document, ["pull", *pull], config.parent)
    if config.read_bytes() != before:
        raise ValueError("Configuration changed during preparation; retry the upgrade")
    compose(old_document, ["down"], config.parent)
    # Select the new launcher before startup so failed starts can be inspected
    # and retried through the usual command. Never roll back persistent data.
    activate(state, digest)
    try:
        compose(document, ["up", "-d", "--no-build", "--pull", "never", "--wait", "--wait-timeout", "120"], config.parent)
    except subprocess.CalledProcessError:
        print("New release selected, but startup failed. Inspect with compose.py ps/logs; retry with compose.py up -d --no-build. Volumes were retained.", file=sys.stderr)
        raise
    compose(document, ["ps"], config.parent)
    print(f"Installed {tag}. Containers started; check mailbox readiness in the dashboard.", flush=True)


def run(arguments, config, root, compose):
    parser = argparse.ArgumentParser(prog="compose.py upgrade", description=__doc__)
    choice = parser.add_mutually_exclusive_group(required=True)
    choice.add_argument("--release", help="completed stack release, for example v0.2.0")
    choice.add_argument("--latest", action="store_true", help="explicitly select the latest stable release")
    parser.add_argument("--repository", help="public GitHub OWNER/REPO; defaults to installed release or git origin")
    args = parser.parse_args(arguments)
    repository = args.repository or repository_for(root)
    if not re.fullmatch(REPOSITORY, repository) or (args.release and not re.fullmatch(TAG, args.release)):
        raise ValueError("Invalid repository or release; use OWNER/REPO and vMAJOR.MINOR.PATCH")
    state = state_directory(config)
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (state / "upgrade.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise ValueError("Another upgrade is already running") from None
        install(root, config, repository, args.release, compose)
