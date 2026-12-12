# CI and image releases

## Pull-request checks

[CI](../.github/workflows/ci.yml) runs for pull requests targeting `main`. Change detection includes deletions and both sides of renames. A new commit cancels that PR’s superseded run.

| Changed files | Checks |
|---|---|
| Rust source, Cargo files, Rust configuration or tests | Formatting, Clippy and Rust tests. |
| MCP image inputs in `Dockerfile`, `.dockerignore`, Cargo files and `src/` | Build and smoke-test the MCP image. |
| Bridge image inputs in `deploy/bridge/` | Build Bridge and run offline persistence/login checks. |
| Bridge check scripts | Rebuild/check Bridge in the PR. Image releases depend on image inputs. |
| Documentation, deployment, plugin or npm development-tool files | Relative links and heading anchors, JSON, plugin example/manifest and npm manifest/lock consistency, and all six route/auth variants for both Compose and Kubernetes, each including the dashboard. |
| Kubernetes manifests or image inputs | Official tunnel image configuration checks with networking disabled, plus an isolated kind smoke test with fresh volumes and a synthetic STARTTLS peer; no real Proton account. |
| `plugins/` | Plugin version validation. |
| `.github/` or `deploy/release.json` | All checks, including automation tests and workflow linting. |

Require **CI required**, pull requests and an up-to-date branch in the `main` ruleset. The final job accepts unrelated skipped checks and rejects failed or cancelled dependencies. PR jobs have read-only repository permissions. Rust and Docker caches are separate, with a BuildKit scope per image.

## Plugin version gate

Changes inside `plugins/proton/` require a stable `major.minor.patch` version greater than the current PR base in [plugin.json](../plugins/proton/plugin.json). Version-only increases are allowed. A new package needs a valid version. Missing manifests and version decreases fail validation. Keep the example in [Codex plugin](codex-plugin.md) synchronized. Changes to external documentation, marketplace settings or compatible server code follow their own checks.

## Stack releases

[Release stack](../.github/workflows/release.yml) publishes one completed GitHub release, tagged `vMAJOR.MINOR.PATCH`, after relevant pushes to `main`. MCP, Bridge, tunnel pins and shipped deployment files all trigger a release. A manual workflow dispatch on `main` can retry publication.

GitHub workflows explicitly build both images for `linux/amd64` and test them on amd64 runners. Both images use the same release version. Local source builds instead use the Docker engine architecture for MCP/dashboard and test fixtures, while Bridge remains amd64. Release image names:

- `ghcr.io/<owner>/<repository>/proton-mcp:<version>` (MCP and dashboard)
- `ghcr.io/<owner>/<repository>/proton-bridge:<version>`

The tunnel keeps its upstream version and digest. [release.json](../deploy/release.json) owns that pin and the stack version floor. Relevant changes increment the stack patch version; raise the floor for a minor or major release. The stack version is independent of the Rust package, upstream Bridge and Codex plugin versions.

Publication runs as one serialized job:

1. Compare stack inputs with the last published stack tag and reserve the next version in a draft release.
2. Check deployment/release automation, then build and verify both images using the MCP smoke check and offline Bridge checks.
3. Push those tested images and record their digests with the pinned tunnel in `images.json`.
4. Upload `images.json`, `proton-mcp-deploy.tar.gz` and its SHA-256 checksum. Publish the release and mark it latest only after every artifact is available.

The bundle contains an explicit allowlist of the Compose base and optional tunnel override, the Kustomize base, optional tunnel/monitoring components, example/checker, telemetry Secret mount template, example configuration, release metadata and the image manifest. Compose images and Kubernetes image transforms are populated from that same manifest, including the tunnel initializer. Operator configuration, secret values, volumes and mailbox data are never packaged. It contains no local build contexts.

Retries reuse the same commit's draft version. Completed releases and older queued commits are no-ops. Unpublished image tags/assets may be replaced while retrying a draft; published releases must remain unchanged. Failed changes remain included in the next release. Retain release history and tags; a force-push across published history requires investigation.

Releases use `GITHUB_TOKEN` with `contents: write` and `packages: write`. Enable those permissions, GHCR package creation and repository Actions access. The release workflow relies on required PR checks before merge.

## Install or upgrade a release

For first installation, follow the [Compose](deployment-compose.md#quickstart) or [Kubernetes](deployment-kubernetes.md#quickstart) quickstart. For upgrades, rebuild local images or update the image references in [Compose](deployment-compose.md#upgrades) or [Kustomize](deployment-kubernetes.md#upgrades). The release’s `images.json` lists the matching tags and digests. Check the release notes for any required configuration changes.

## Dependency updates

Enable the hosted Renovate GitHub App for the repository. The [configuration](../.github/renovate.json) opens stable-release PRs, rebases them against `main` and automerges minor/patch updates after checks pass. Major updates, digest-only updates, new pins and lockfile maintenance require review. Weekly lockfile maintenance refreshes transitive dependencies.

| Dependency | Update source |
|---|---|
| Rust crates | Cargo manifest and lockfile. |
| MCP Inspector | npm development dependency and lockfile. |
| Rust compiler | Docker and CI pins, grouped with documentation versions. `Cargo.toml` defines the minimum compiler. |
| Container base images | Pinned tags and digests in Dockerfiles. |
| Tunnel image | `tunnel_image` in `deploy/release.json`; keep the Compose tunnel file and Kustomize component in sync with this pin. Each release records it in the image manifest. |
| GitHub Actions | Commit pins and version comments. |
| Proton Mail Bridge | Release version and Debian package checksum. Review the matching gRPC schema checksum. |
| actionlint | Release version and archive checksum. |

Package signatures, signing-key hashes and policy hashes remain independent verification requirements. Debian dependencies follow the selected suite at image build time. Image overrides in an operator configuration are outside Renovate’s scope. Merging a Bridge or tunnel update publishes a new stack release; installing it remains manual. Bridge upgrades require a live cold restart, and tunnel upgrades require hosted-client verification. [Acceptance test](deployment-compose.md#cold-restart-test)

## Maintain and verify the automation

Keep `STACK_PATHS` in [automation.py](../.github/scripts/automation.py) aligned with the release workflow’s `push.paths`. Synthetic Git tests cover shared versions, dependency-only releases, skipped changes, retries, queued older commits, deletions, renames and plugin version enforcement. Deployment checks verify the archive allowlist, checksum, pinned images and rendered Compose and Kubernetes resources using synthetic release metadata.

```sh
python3 -m unittest discover -s .github/scripts -p 'test_*.py' -v
python3 .github/scripts/automation.py validate
python3 deploy/check.py
actionlint
```

The release concurrency group permits one running job and retains the latest pending run. The planner compares against the last published release, so a newer pending run includes changes from superseded runs. [Concurrency behavior](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency)

For Renovate rule changes, run `renovate-config-validator --strict .github/renovate.json` and review custom-manager extraction in a dry run, especially Bridge checksums and tunnel pins.

[Documentation index](README.md) · [Deployment](deployment.md) · [Bridge image](bridge-image.md)
