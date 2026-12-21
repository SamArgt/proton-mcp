#!/usr/bin/env python3
"""Package only deployment code and public image pins, never operator files."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import re
import tarfile

import yaml

ROOT = Path(__file__).resolve().parents[2]
ASSET = "proton-mcp-deploy.tar.gz"
BUNDLE_FILES = (
    "compose.yaml", "compose.tunnel.yaml", "release.json", "config.example.toml",
    "images.json",
    "kubernetes/base/kustomization.yaml", "kubernetes/base/statefulset.yaml",
    "kubernetes/base/services.yaml", "kubernetes/components/tunnel/kustomization.yaml",
    "kubernetes/components/tunnel/patch.yaml",
    "kubernetes/components/monitoring/kustomization.yaml", "kubernetes/components/monitoring/service.yaml",
    "kubernetes/example/kustomization.yaml",
    "kubernetes/example/telemetry-secrets.example.yaml",
    "kubernetes/example/config.toml", "kubernetes/check.py",
)


def package(version, repository, sha, mcp_digest, bridge_digest, output):
    if not (re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", version)
            and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*", repository)
            and re.fullmatch(r"(?:[a-f0-9]{40}|[a-f0-9]{64})", sha)):
        raise ValueError("Invalid release metadata")
    for digest in (mcp_digest, bridge_digest):
        if not re.fullmatch(r"sha256:[a-f0-9]{64}", digest):
            raise ValueError("Invalid published image digest")
    release = json.loads((ROOT / "deploy/release.json").read_text())
    if not re.fullmatch(r"ghcr\.io/openai/tunnel-client:v[0-9.]+@sha256:[a-f0-9]{64}", release["tunnel_image"]):
        raise ValueError("Invalid tunnel image pin")
    images = {
        "version": version, "repository": repository, "source_sha": sha,
        "images": {
            "mcp_image": f"ghcr.io/{repository.lower()}/proton-mcp:{version}@{mcp_digest}",
            "bridge_image": f"ghcr.io/{repository.lower()}/proton-bridge:{version}@{bridge_digest}",
            "tunnel_image": release["tunnel_image"],
        },
    }
    output.mkdir(parents=True, exist_ok=True)
    encoded = (json.dumps(images, indent=2) + "\n").encode()
    (output / "images.json").write_bytes(encoded)
    archive = output / ASSET
    with tarfile.open(archive, "w:gz") as tar:
        for name in BUNDLE_FILES:
            data = encoded if name == "images.json" else (ROOT / "deploy" / name).read_bytes()
            if name == "kubernetes/example/kustomization.yaml":
                # In the bundle the base and tunnel component own the digest pins.
                # Preserve the commented installation options above the image overrides.
                expected = yaml.safe_load(data)
                del expected["images"]
                data = data.partition(b"\nimages:\n")[0]
                if yaml.safe_load(data) != expected:
                    raise ValueError("Keep source image overrides last in the Kubernetes example")
            if name == "compose.yaml":
                document = yaml.safe_load(data)
                for service, field in (("bridge", "bridge_image"), ("proton-mcp", "mcp_image"),
                                       ("dashboard", "mcp_image")):
                    definition = document["services"][service]
                    definition.pop("build", None)
                    definition["image"] = images["images"][field]
                data = yaml.safe_dump(document, sort_keys=False).encode()
            if name == "compose.tunnel.yaml":
                # Preserve Compose's !reset tag and shell escaping verbatim.
                if data.count(b"image: proton-mcp:local") != 1 or release["tunnel_image"].encode() not in data:
                    raise ValueError("Unexpected tunnel images")
                data = data.replace(b"image: proton-mcp:local", b"image: " + images["images"]["mcp_image"].encode())
            if name in ("kubernetes/base/kustomization.yaml", "kubernetes/components/tunnel/kustomization.yaml"):
                document = json.loads(data)
                fields = {"proton-mcp": "mcp_image", "proton-bridge": "bridge_image",
                          "ghcr.io/openai/tunnel-client": "tunnel_image"}
                for entry in document["images"]:
                    image, digest = images["images"][fields[entry["name"]]].split("@")
                    repository_name, tag = image.rsplit(":", 1)
                    entry.update(newName=repository_name, newTag=tag, digest=digest)
                data = (json.dumps(document, indent=2) + "\n").encode()
            info = tarfile.TarInfo("deploy/" + name)
            info.size, info.mode = len(data), 0o644
            tar.addfile(info, io.BytesIO(data))
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    (output / (ASSET + ".sha256")).write_text(f"{digest}  {ASSET}\n")
    notes = [f"Stack v{version}", "", f"Source: https://github.com/{repository}/commit/{sha}", "",
             "Images (linux/amd64 for MCP and Bridge):", ""]
    notes.extend(f"- {name}: `{image}`" for name, image in images["images"].items())
    notes.extend(["", "Verify the archive checksum and extract it into a fresh directory.",
                  f"[Compose installation](https://github.com/{repository}/blob/v{version}/docs/deployment-compose.md)", "",
                  "Kubernetes: copy deploy/kubernetes/example to deploy/kubernetes/local, then follow docs/deployment-kubernetes.md at this source tag.", "",
                  "Image checks and synthetic deployment tests do not establish live Proton or hosted-tunnel compatibility.", ""])
    (output / "release-notes.md").write_text("\n".join(notes))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("version", "repository", "sha", "mcp-digest", "bridge-digest"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    package(args.version, args.repository, args.sha, args.mcp_digest, args.bridge_digest, args.output)


if __name__ == "__main__":
    main()
