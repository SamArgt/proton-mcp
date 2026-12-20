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
RELEASE_CONFIG = "deploy/release.json"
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
    automation = any(p.startswith(".github/") or p == RELEASE_CONFIG for p in paths)
    rust = automation or any(matches(p, ("src/", "tests/", "benches/", "examples/",
        "Cargo.toml", "Cargo.lock", "build.rs", ".cargo/", "rust-toolchain.toml",
        "rust-toolchain", "rustfmt.toml", ".rustfmt.toml", "clippy.toml")) for p in paths)
    docs = automation or any(matches(p, ("docs/", "deploy/", "plugins/", ".agents/",
        "README.md", "AGENTS.md", "Dockerfile", ".dockerignore", "package.json",
        "package-lock.json")) for p in paths)
    kubernetes = automation or any(matches(p, ("deploy/kubernetes/", *IMAGE_PATHS["proton-mcp"], *IMAGE_PATHS["proton-bridge"])) for p in paths)
    compose = automation or any(matches(p, ("deploy/compose.yaml", "deploy/compose.tunnel.yaml",
        "deploy/tests/compose_smoke.py", "deploy/kubernetes/tests/collector.py",
        "deploy/kubernetes/tests/bridge.py", *IMAGE_PATHS["proton-mcp"],
        *IMAGE_PATHS["proton-bridge"])) for p in paths)
    # Share the already compiled test executables. UI-only edits need no mail service.
    suites = set()
    for path in paths:
        if automation or matches(path, ("Cargo.toml", "Cargo.lock", "src/main.rs", "src/lib.rs",
                "src/config.rs", "src/config/", "integration/fixture.py", "integration/run.py",
                "integration/prepare.py", "integration/requirements.txt")):
            suites.update(("mail", "oauth", "dashboard", "sdk"))
        elif matches(path, ("src/dashboard/", "integration/dashboard.mjs")):
            suites.add("dashboard")
        elif matches(path, ("integration/package.json", "integration/package-lock.json")):
            suites.update(("dashboard", "sdk"))
        elif path == "integration/sdk.mjs":
            suites.add("sdk")
        elif path == "integration/oauth.py":
            suites.add("oauth")
        elif path.startswith("src/") or path == "integration/stalwart.toml":
            suites.update(("mail", "oauth", "sdk"))
    # Both deployment suites share a single pair of image builds.
    bridge_only = not (kubernetes or compose) and any(p in (
        "deploy/bridge/check.py", "deploy/bridge/test_guided.py", "deploy/bridge/test_settings.py"
    ) for p in paths)
    return {"integration": " ".join(sorted(suites)), "compose": compose, "rust": rust,
            "docs": docs, "automation": automation, "kubernetes": kubernetes,
            "plugin": automation or any(p.startswith("plugins/") for p in paths),
            "bridge_only": bridge_only}


def version(value):
    if not isinstance(value, str) or not SEMVER.fullmatch(value):
        raise ValueError(f"Expected a stable major.minor.patch version, got {value!r}")
    return tuple(map(int, value.split(".")))


def check_release_config():
    config = json.loads(Path(RELEASE_CONFIG).read_text())
    if set(config) != {"tunnel_image"}:
        raise ValueError(f"{RELEASE_CONFIG} must define only tunnel_image")
    if not re.fullmatch(r"ghcr\.io/openai/tunnel-client:v[0-9.]+@sha256:[a-f0-9]{64}", config["tunnel_image"]):
        raise ValueError("Tunnel image must have an upstream version and SHA-256 digest")
    print("Tunnel pin is valid.")


def ancestor(base, head):
    result = subprocess.run(["git", "merge-base", "--is-ancestor", base, head], check=False)
    if result.returncode not in (0, 1):
        raise RuntimeError("Cannot determine release ancestry")
    return result.returncode == 0


def main_commit(head):
    sha = git("rev-parse", f"{head}^{{commit}}")
    if not ancestor(sha, "refs/remotes/origin/main"):
        raise ValueError("Release commit must be on main")
    return sha


def stable_tag(tag):
    return tag.startswith("v") and SEMVER.fullmatch(tag[1:])


def next_tag(head):
    sha = main_commit(head)
    tags = [tag for tag in git("tag", "--list", "v*").splitlines() if stable_tag(tag)]
    if not tags:
        raise ValueError("Push the first stable release tag manually")
    # Recover a missed dispatch even if another tag was pushed in the meantime.
    existing = [tag for tag in git("tag", "--points-at", sha).splitlines() if stable_tag(tag)]
    if len(existing) > 1:
        raise ValueError("Multiple stable tags on this commit. Dispatch the intended tag explicitly.")
    if existing:
        return {"tag": existing[0], "create": False}
    major, minor, patch = max(version(tag[1:]) for tag in tags)
    previous = git("rev-parse", f"refs/tags/v{major}.{minor}.{patch}^{{commit}}")
    if ancestor(sha, previous):
        return {"tag": "", "create": False}  # A newer merge already includes this change.
    if not ancestor(previous, sha):
        raise ValueError("Latest stable tag is outside the merged commit's history")
    return {"tag": f"v{major}.{minor}.{patch + 1}", "create": True}


def release_plan(tag, head, repository, releases):
    if not stable_tag(tag):
        raise ValueError("Expected a stable vMAJOR.MINOR.PATCH tag")
    sha = main_commit(head)
    if git("rev-parse", f"refs/tags/{tag}^{{commit}}") != sha:
        raise ValueError("Tag does not match the workflow commit")
    draft_exists = False
    latest = True
    for release in releases:
        name = release["tag_name"]
        if name == tag:
            if not release["draft"]:
                return {"publish": False}
            if release["target_commitish"] != sha or release.get("prerelease"):
                raise ValueError("Existing draft does not match this release")
            draft_exists = True
        elif stable_tag(name) and not release["draft"] and not release.get("prerelease"):
            if version(name[1:]) > version(tag[1:]):
                latest = False
    registry = f"ghcr.io/{repository.lower()}"
    return {"publish": True, "version": tag[1:], "tag": tag, "latest": latest,
            "registry": registry, "draft_exists": draft_exists,
            "mcp_cache": f"{registry}/buildcache-mcp:latest"}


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
    auto = commands.add_parser("next-tag")
    auto.add_argument("--head", required=True)
    plan = commands.add_parser("plan")
    plan.add_argument("--tag", required=True)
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
    elif args.command == "next-tag":
        emit(next_tag(args.head))
    else:
        # gh api --paginate --slurp produces one array per page.
        releases = [release for page in json.loads(args.releases.read_text()) for release in page]
        emit(release_plan(args.tag, args.head, args.repository, releases))


if __name__ == "__main__":
    main()
