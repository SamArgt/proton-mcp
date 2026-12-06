#!/usr/bin/env python3
"""Package only deployment code and public image pins, never operator files."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import re
import sys
import tarfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "deploy/compose"))
from upgrade import ASSET, BUNDLE_FILES, manifest


def package(version, repository, sha, mcp_digest, bridge_digest, output):
    for digest in (mcp_digest, bridge_digest):
        if not re.fullmatch(r"sha256:[a-f0-9]{64}", digest):
            raise ValueError("Invalid published image digest")
    release = json.loads((ROOT / "deploy/release.json").read_text())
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
    manifest(output)
    archive = output / ASSET
    with tarfile.open(archive, "w:gz") as tar:
        for name in BUNDLE_FILES:
            data = encoded if name == "images.json" else (ROOT / "deploy" / name).read_bytes()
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
    notes.extend(["", "Manual upgrade:", "", "```sh",
                  f"python3 deploy/compose/compose.py upgrade --release v{version}", "```", "",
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
