#!/usr/bin/env python3
"""Select PR checks and plan one stack release using only the stdlib."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess


# Keep these aligned with COPY instructions and .dockerignore in each context.
IMAGE_PATHS = {
    "proton-mcp": ("Dockerfile", ".dockerignore", "Cargo.toml", "Cargo.lock", "src/",
                   ".github/actions/build-image/"),
    "proton-bridge": ("deploy/bridge/Dockerfile", "deploy/bridge/.dockerignore",
                      "deploy/bridge/entrypoint.sh", "deploy/bridge/guided/", ".github/actions/build-image/"),
}
VERSION_FILE = "deploy/release.json"
# Keep these aligned with release.yml push.paths, including the shipped launcher.
STACK_PATHS = tuple(dict.fromkeys(p for paths in IMAGE_PATHS.values() for p in paths)) + (
    VERSION_FILE, "deploy/compose/compose.py", "deploy/compose/upgrade.py", "deploy/config.example.toml", "deploy/config.standalone.toml", "deploy/configuration.py", "deploy/kubernetes/",
    ".github/workflows/release.yml", ".github/scripts/automation.py", ".github/scripts/package_release.py",
)
PLUGIN_MANIFEST = "plugins/proton/plugin.json"
SEMVER = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def matches(path, patterns):
    return any(path.startswith(p) if p.endswith("/") else path == p for p in patterns)


def changed_paths(base, head, *, pull_request=False):
    revision = f"{base}...{head}" if pull_request else f"{base}..{head}"
    # Disabling rename detection includes both the old and new paths; -z handles
    # spaces and newlines without turning filenames into workflow commands.
    output = subprocess.check_output(["git", "diff", "--name-only", "--no-renames", "-z", revision])
    return [os.fsdecode(path) for path in output.split(b"\0") if path]


def classify(paths):
    automation = any(p.startswith(".github/") or p == VERSION_FILE for p in paths)
    rust = automation or any(matches(p, ("src/", "tests/", "benches/", "examples/",
        "Cargo.toml", "Cargo.lock", "build.rs", ".cargo/", "rust-toolchain.toml",
        "rust-toolchain", "rustfmt.toml", ".rustfmt.toml", "clippy.toml")) for p in paths)
    docs = automation or any(matches(p, ("docs/", "deploy/", "plugins/", ".agents/",
        "README.md", "AGENTS.md", "Dockerfile", ".dockerignore", "package.json",
        "package-lock.json")) for p in paths)
    images = [name for name, patterns in IMAGE_PATHS.items()
              if automation or any(matches(p, patterns) for p in paths)
              or (name == "proton-bridge" and any(p in paths for p in ("deploy/bridge/check.py", "deploy/bridge/test_guided.py", "deploy/bridge/test_settings.py")))]
    kubernetes = automation or any(matches(p, ("deploy/kubernetes/", *IMAGE_PATHS["proton-mcp"], *IMAGE_PATHS["proton-bridge"])) for p in paths)
    return {"rust": rust, "docs": docs, "automation": automation, "kubernetes": kubernetes,
            "plugin": automation or any(p.startswith("plugins/") for p in paths),
            "images": {"include": [{"component": name} for name in images]},
            "has_images": bool(images)}


def version(value):
    if not isinstance(value, str) or not SEMVER.fullmatch(value):
        raise ValueError(f"Expected a stable major.minor.patch version, got {value!r}")
    return tuple(map(int, value.split(".")))


def release_floor(commit):
    return version(json.loads(git("show", f"{commit}:{VERSION_FILE}"))["version"])


def check_release_config():
    config = json.loads(Path(VERSION_FILE).read_text())
    if set(config) != {"version", "tunnel_image"}:
        raise ValueError(f"{VERSION_FILE} must define version and tunnel_image")
    version(config["version"])
    if not re.fullmatch(r"ghcr\.io/openai/tunnel-client:v[0-9.]+@sha256:[a-f0-9]{64}", config["tunnel_image"]):
        raise ValueError("Tunnel image must have an upstream version and SHA-256 digest")
    print("Stack version floor and tunnel pin are valid.")


def ancestor(base, head):
    result = subprocess.run(["git", "merge-base", "--is-ancestor", base, head], check=False)
    if result.returncode not in (0, 1):
        raise RuntimeError("Cannot determine release ancestry")
    return result.returncode == 0


def release_plan(head, repository, releases):
    head = git("rev-parse", f"{head}^{{commit}}")
    floor = release_floor(head)
    prefix = "v"
    history = []
    for release in releases:
        tag = release["tag_name"]
        if tag.startswith(prefix) and SEMVER.fullmatch(tag[len(prefix):]):
            if release.get("prerelease"):
                raise ValueError(f"Reserved stable tag is marked as a prerelease: {tag}")
            history.append((version(tag[len(prefix):]), release))
    history.sort(key=lambda item: item[0], reverse=True)
    published = next((r for _, r in history if not r["draft"]), None)
    previous = ""
    if published:
        previous = published["tag_name"]
        published_head = git("rev-parse", f"{previous}^{{commit}}")
        # A late/retried older run must not publish old code over a newer release.
        if ancestor(head, published_head):
            return {"changed": False}
        if not ancestor(published_head, head):
            raise ValueError("Published release is not an ancestor; inspect main's history")
        paths = changed_paths(published_head, head)
        if not any(matches(p, STACK_PATHS) for p in paths):
            return {"changed": False}

    # A draft reserves a version before the build. Reruns of that commit reuse it.
    published_version = version(previous[len(prefix):]) if previous else None
    draft = next((r for v, r in history if r["draft"] and r["target_commitish"] == head
                  and (published_version is None or v > published_version)), None)
    if draft:
        tag = draft["tag_name"]
        value = tag[len(prefix):]
    else:
        highest = history[0][0] if history else None
        chosen = floor if highest is None or floor > highest else (*highest[:2], highest[2] + 1)
        value = ".".join(map(str, chosen))
        tag = prefix + value
    return {"changed": True, "version": value, "tag": tag,
            "sha": head, "registry": f"ghcr.io/{repository.lower()}",
            "previous": previous, "draft_exists": draft is not None}


def check_plugin(base, head):
    current = json.loads(git("show", f"{head}:{PLUGIN_MANIFEST}"))
    current_version = version(current.pop("version"))
    old_files = git("ls-tree", "-r", "--name-only", base, "--", "plugins/proton/").splitlines()
    if PLUGIN_MANIFEST not in old_files:
        if old_files:
            raise ValueError("Existing plugin package has no base manifest")
        print("New plugin package has a valid initial version.")
        return
    old = json.loads(git("show", f"{base}:{PLUGIN_MANIFEST}"))
    old_version = version(old.pop("version"))
    payload_changed = current != old or any(
        path.startswith("plugins/proton/") and path != PLUGIN_MANIFEST
        for path in changed_paths(base, head))
    if current_version < old_version or (payload_changed and current_version == old_version):
        raise ValueError("Plugin package changed without a version increment: bump "
                         f"{PLUGIN_MANIFEST} above {'.'.join(map(str, old_version))} "
                         "and synchronize the example in docs/codex-plugin.md")
    print("Plugin version is valid and incremented when its package changes.")


def emit(values):
    encoded = {key: json.dumps(value, separators=(",", ":")) if not isinstance(value, str)
               else value for key, value in values.items()}
    print(json.dumps(values, indent=2))
    if os.environ.get("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            for key, value in encoded.items():
                if "\n" in value or "\r" in value:
                    raise ValueError("Multiline workflow output is not allowed")
                output.write(f"{key}={value}\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("validate")
    changes = commands.add_parser("changes")
    changes.add_argument("--base", required=True)
    changes.add_argument("--head", required=True)
    plugin = commands.add_parser("plugin")
    plugin.add_argument("--base", required=True)
    plugin.add_argument("--head", required=True)
    plan = commands.add_parser("plan")
    plan.add_argument("--head", required=True)
    plan.add_argument("--repository", required=True)
    plan.add_argument("--releases", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "validate":
        check_release_config()
    elif args.command == "changes":
        emit(classify(changed_paths(args.base, args.head, pull_request=True)))
    elif args.command == "plugin":
        check_plugin(args.base, args.head)
    else:
        # gh api --paginate --slurp produces one array per page.
        releases = [release for page in json.loads(args.releases.read_text()) for release in page]
        emit(release_plan(args.head, args.repository, releases))


if __name__ == "__main__":
    main()
