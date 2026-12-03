# CI and image releases

## Pull-request checks

[CI](../.github/workflows/ci.yml) runs only for pull requests targeting `main`. A new commit cancels that PR's superseded run. A small change-detection job selects the checks below using the full Git diff, including deletions and both sides of renames.

| Changed files | Checks |
|---|---|
| Rust source, Cargo files, Rust configuration or tests | Formatting, Clippy and Rust tests. |
| MCP image inputs: `Dockerfile`, `.dockerignore`, `Cargo.toml`, `Cargo.lock`, `src/` | Build and smoke-test only the MCP server image. |
| Bridge image inputs: `deploy/bridge/Dockerfile`, `.dockerignore`, `entrypoint.sh` | Build only Bridge and run its offline persistence checks. |
| `deploy/bridge/check.py` | Rebuild/check Bridge in the PR; no image release solely for a test change. |
| Documentation, deployment configuration or plugin files | Relative links, JSON and all six Compose variants via `deploy/check.py`. |
| `plugins/` | Validate the plugin manifest version against the tested merge result. |
| `.github/` or `deploy/image-versions.json` | Exercise all checks, including automation tests and workflow linting. |

Rust compilation and Docker layers are cached separately; the two images use separate BuildKit cache scopes. A test-only Rust change does not build an image. A documentation, Compose or tunnel-pin change does not build either image. Plugin changes do not rebuild either server image.

Configure the `main` branch ruleset to require **CI required**, which always runs and rejects a failed or cancelled dependency while allowing unrelated checks to be skipped. Require pull requests and an up-to-date branch before merging. Do not require the conditional jobs individually. The workflow itself has no top-level path filter, so a documentation-only PR still gets a final status. PRs have read-only repository permissions and never log in to GHCR.

## Plugin version gate

Any added, modified, renamed or removed file under `plugins/proton/`, or any manifest field other than `version`, requires a version greater than the one on `main` in [plugin.json](../plugins/proton/plugin.json). Versions must use stable `major.minor.patch` syntax; comparison is numeric. A version-only increase is allowed, and a decrease always fails. A newly introduced package needs a valid initial version. Removing its manifest fails the check.

Documentation outside the package, marketplace configuration outside `plugins/proton/`, and compatible MCP server changes do not require a plugin bump. Update the JSON example in [the plugin guide](codex-plugin.md) when changing the manifest. The gate checks the merge result against the current PR base, so an outdated PR cannot reuse a version already added on `main`.

## Independent image releases

[Release images](../.github/workflows/release.yml) runs on pushes to `main` that touch an image input, the image version file, or its publishing implementation. This is the post-merge workflow; it does not rerun the Rust suite. Enforcing PR-only changes on `main` is the branch ruleset's responsibility. The two images publish independently to:

- `ghcr.io/<owner>/<repository>/proton-mcp:<version>`
- `ghcr.io/<owner>/<repository>/proton-bridge:<version>`

Both currently target `linux/amd64`, matching the supported deployment host. The third-party tunnel image is pinned separately and is never republished.

Each image starts at its version floor in [image-versions.json](../deploy/image-versions.json), currently `0.1.0`. Subsequent relevant changes automatically increment that image's patch version. A Bridge-only change does not increment the MCP server version. For an intentional minor or major release, raise only that image's floor; the planner uses it when it exceeds all reserved versions. These are **image release versions**, independent of the Rust package's version, Proton's bundled Bridge version and the Codex plugin version.

The planner compares each image's inputs with its last published component tag, rather than only the triggering push. This catches unpublished changes left by a failed earlier run on the next eligible push. The shared [image build action](../.github/actions/build-image/action.yml) is an input to both images because it controls platforms and image metadata. If there are no input or version-floor changes, it skips the build, push, tag and release. Source tags are `proton-mcp-v0.1.0` and `proton-bridge-v0.1.0`, each pointing to the exact built commit.

Publication proceeds as follows:

1. Reserve the version in a draft GitHub release. Runs serialize per image and queue rather than cancel pending merges.
2. Build the image with cached layers, load it locally, and run the MCP CLI smoke check or the offline Bridge checks. The workflow does not contact a Proton account.
3. Push that exact tested image to GHCR. Read its registry digest and add the version, digest and source commit to the release notes.
4. Publish the release and its source tag. Only published releases are the baseline for subsequent image comparisons.

Successful reruns are no-ops. A failed run keeps its draft, and retrying the same commit reuses that reserved version. A later commit reserves another version, so failed builds can leave gaps in patch numbers. Draft versions are unfinished and may be rebuilt; deploy only images with a published release and pin their digest. An older queued run cannot supersede a newer published image. Keep published releases and tags: they are the version history. Force-pushing `main` across a published release is rejected by the planner and requires operator investigation.

The workflows use the repository's `GITHUB_TOKEN` with `contents: write` and `packages: write` only for releases. No personal token or registry secret is needed. The repository/organization must allow these permissions and GHCR package creation. For an existing package, grant this repository Actions access. Set package visibility to public if anonymous pulls are intended; workflow permissions do not change visibility. This checkout does not configure branch rules or registry permissions.

## Use a published image

After the first successful release, copy the exact image reference and digest from its release notes into `MCP_IMAGE` or `BRIDGE_IMAGE` in `deploy/.env`. The local-build defaults remain available. From `deploy/`, select the existing route overlay:

```sh
docker compose -f compose.yaml -f compose.tunnel.yaml pull
docker compose -f compose.yaml -f compose.tunnel.yaml up -d --no-build
```

Use `compose.direct.yaml` instead for the direct route. Follow the [Bridge upgrade and backup procedure](bridge-image.md#backup-restore-and-upgrades) when replacing Bridge. Hosted-client compatibility and the [cold-restart acceptance test](deployment.md#cold-restart-test) still need a provisioned test deployment.

## Dependency updates

[Renovate configuration](../.github/renovate.json) uses the hosted Renovate GitHub App. Enable the app for the GitHub repository and merge this configuration into `main` to start updates. This checkout does not install the app or grant repository access. No bot token or scheduled workflow is needed in this repository when using the hosted app.

Renovate opens pull requests for stable releases. Minor and patch updates automerge after checks pass, including updates to Bridge, the tunnel image and build tooling. Renovate performs the merge on a subsequent run (`platformAutomerge: false`), so GitHub's repository-level auto-merge feature is not required. These PRs rebase when behind `main`; keep **CI required** mandatory in the branch ruleset as described above. Major updates, digest-only updates, new pins and lockfile-maintenance PRs remain manual.

The Dependency Dashboard tracks pending updates. Weekly lockfile maintenance refreshes transitive Cargo dependencies; ordinary crate updates also update `Cargo.lock`. Merging an update can publish a new image through the release workflow, but deployment acceptance checks still apply before using it.

| Dependency | Update source and files |
|---|---|
| Rust crates and development dependencies | Native Cargo manager for `Cargo.toml` and `Cargo.lock`. |
| Rust compiler | Docker builder tag/digest and CI's `RUST_VERSION`, grouped with the version in the root README and agent instructions. `Cargo.toml`'s `rust-version` remains the minimum supported compiler, not the CI pin. |
| Rust and Debian base images | Native Dockerfile manager; release tags and SHA-256 digests stay pinned across both Dockerfiles. |
| External tunnel image | Custom Docker manager for the `${TUNNEL_IMAGE:-…}` Compose fallback and the commented example override; both pins update in the same PR. |
| GitHub Actions | Native Actions manager, including the composite build action; commit pins and version comments update together. |
| Proton Mail Bridge | GitHub release attachments update `BRIDGE_VERSION` and `BRIDGE_SHA256` together; Docker expands the release into its amd64 Debian asset URL. |
| actionlint | GitHub release attachments update the CI download version and SHA-256 together. |

The [release-attachment datasource](https://docs.renovatebot.com/modules/datasource/github-release-attachments/) identifies an upstream asset from its existing checksum and resolves the matching asset for the new release. Package checksum and signature checks remain mandatory during the Bridge build. A missing/renamed asset or changed package revision needs maintainer investigation; never remove a hash or signature check to make an update pass. Bridge signing-key and verification-policy hashes are trust pins and require explicit upstream verification when changed. Debian packages installed with `apt-get` follow the selected Debian suite at image build time; they have no separately versioned repository pins.

Local `proton-mcp:local` and `proton-bridge:local` tags, our image release floors, and plugin/application versions are project outputs rather than upstream dependencies. Operator overrides in ignored `deploy/.env` and private configuration are outside Renovate's scope. Updates use the existing PR checks and independent image releases. A Bridge update still needs the [cold-restart acceptance test](deployment.md#cold-restart-test) on a provisioned test account before deployment; a tunnel update needs hosted-client verification.

Validate the config with Renovate's `renovate-config-validator --strict .github/renovate.json` when changing its rules. Also run the automation and deployment checks below. Review extraction with a Renovate dry run after changing custom-manager patterns, especially the Bridge package/checksum pair and both tunnel pins.

## Maintain and verify the automation

When changing Docker build inputs, update `IMAGE_PATHS` in [automation.py](../.github/scripts/automation.py) and the release workflow's `push.paths` together. Tests use synthetic Git repositories to cover independent versions, skipped changes, failed releases, retries, queued older commits, deletions, renames and plugin version enforcement.

```sh
python3 -m unittest discover -s .github/scripts -p 'test_*.py' -v
python3 .github/scripts/automation.py validate
python3 deploy/check.py
actionlint -ignore 'unexpected key "queue" for "concurrency" section'
```

The actionlint compatibility exception covers older releases that do not recognize `concurrency.queue`; the exact diagnostic for that key is suppressed. GitHub supports [`queue: max`](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency), with up to 100 pending runs per group. All other workflow lint checks remain enabled. The actions and linter download are pinned to verified commits or checksums.

[Documentation index](README.md) · [Deployment guide](deployment.md) · [Bridge image](bridge-image.md) · [Codex plugin](codex-plugin.md)
