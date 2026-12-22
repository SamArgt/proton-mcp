# CI and image releases

```mermaid
flowchart TD
    PR["Pull request targeting main"] --> CI["Run checks selected by changed files"]
    CI --> Gate{"CI required passed?"}
    Gate -->|No| Fix["Resolve failed or cancelled checks"]
    Gate -->|Yes| Merge["Merge into main"]
    Merge --> Label{"autorelease label present?"}
    Label -->|No| Stop["No automatic release"]
    Label -->|Yes| Auto["Autorelease creates the next patch tag on the merge commit"]
    Auto -->|workflow_dispatch on the tag| Release["Release stack validates the tag and commit"]
    Manual["Maintainer pushes a new vMAJOR.MINOR.PATCH tag"] -->|Tag push| Release
    Release --> Build["Build and verify MCP and Bridge"]
    Build --> Push["Push both images to GHCR"]
    Push --> Bundle["Package the deployment with pinned image digests"]
    Bundle --> Publish["Publish the GitHub release and assets"]
```

## Pull-request checks

[CI](../.github/workflows/ci.yml) runs for pull requests targeting `main`. Change detection includes deletions and both sides of renames. A new commit cancels that PR’s superseded run.

| Changed files | Checks |
|---|---|
| Rust source, Cargo files, Rust configuration or tests | Formatting, Clippy and Rust tests. |
| Dashboard source or browser test | Playwright in Chromium. |
| Backend source | Stalwart mail workflows, Keycloak OAuth and TypeScript SDK. Shared entry points, configuration, Cargo manifests and shared test setup also select the browser suite. |
| Integration-only changes | Select by suite. The npm lockfile selects both Node clients. Python dependencies and test service pins select all suites. |
| Compose files, Compose harness, shared smoke fixtures or image inputs | Disposable Compose smoke with retained volumes, monitoring outage and a static-token to no-auth configuration change. |
| MCP image inputs in `Dockerfile`, `.dockerignore`, Cargo files and `src/` | Build and smoke-test the MCP image. |
| Bridge image inputs in `deploy/bridge/` | Build Bridge and run offline persistence/login checks. |
| Bridge check scripts | Rebuild/check Bridge in the PR. Image releases depend on image inputs. |
| Documentation, deployment, plugin or npm development-tool files | Relative links and heading anchors, JSON, plugin example/manifest and npm manifest/lock consistency, and all six route/auth variants for both Compose and Kubernetes, each including the dashboard. |
| Kubernetes manifests or image inputs | Official tunnel image configuration checks with networking disabled, plus an isolated kind smoke test with fresh volumes and a synthetic STARTTLS peer; no real Proton account. |
| `plugins/` | Plugin version validation. |
| `.github/` or `deploy/release.json` | All checks, including automation tests and workflow linting. |

Require **CI required**, pull requests and an up-to-date branch in the `main` ruleset. The final job accepts unrelated skipped checks and rejects failed or cancelled dependencies. PR jobs have read-only repository permissions. Rust and Docker caches are separate, with a BuildKit scope per image.

GitHub scopes caches written by a pull request to that PR. CI warms the shared native Rust cache on `main` after changes to `Cargo.toml`, `Cargo.lock` or the CI workflow. An exact cache hit skips compilation. Run **CI** manually on `main` to repopulate an evicted native cache. Warming builds no Docker images.

The Kubernetes job builds and verifies both images once for the selected deployment suites. Compose and kind run concurrently when both are selected. A change to Bridge check scripts runs a separate Bridge job only when both stack checks are skipped.

[Disposable integration tests](development.md#disposable-integration-tests) reuse the Rust test executables. Python dependency installation, npm setup and pulls for selected containers overlap native compilation. Browser-only tests do not start Stalwart or Keycloak. The native Renovate npm and pip managers track the test manifests. A custom manager tracks the three image tags and multi-platform digests in [prepare.py](../integration/prepare.py).

The PR Rust job disables debug symbols for Clippy and tests. It compiles tests with `cargo test --locked --no-run` and saves the cache before running them, so a failed test can still leave a reusable build. The cache key tracks the OS, compiler and Cargo manifests.

For PRs and releases, the MCP Docker target `ci` uses cargo-chef to cache compiled release dependencies in a BuildKit layer. Source edits that leave the recipe unchanged reuse this layer. Default local builds use Cargo cache mounts. Both paths use the same release profile and runtime image.

## Plugin version gate

Changes inside `plugins/proton/` require a stable `major.minor.patch` version greater than the current PR base in [plugin.json](../plugins/proton/plugin.json). Version-only increases are allowed. A new package needs a valid version. Missing manifests and version decreases fail validation. Keep the example in [Codex plugin](codex-plugin.md) synchronized. Changes to external documentation, marketplace settings or compatible server code follow their own checks.

## Stack releases

[Release stack](../.github/workflows/release.yml) publishes from a stable `vMAJOR.MINOR.PATCH` tag. The tag selects both the commit and the stack version. The commit must be reachable from `main`. Ordinary merges and pushes to `main` do not publish anything.

| How to release | Result |
|---|---|
| Merge a PR into `main` with the `autorelease` label | [Autorelease](../.github/workflows/autorelease.yml) tags the exact merged commit with the next patch version. For example, `v0.2.9` becomes `v0.2.10`. |
| Push a tag manually | Choose any stable version, including the first release or a minor or major bump. Subsequent automatic releases increment the highest stable tag, including tags whose builds are pending. |

To tag a reviewed commit manually, fetch the GitHub repository's history and substitute the intended version and commit below. Push one tag at a time.

```sh
git fetch origin main --tags
git tag v0.3.0 origin/main
git push origin refs/tags/v0.3.0
```

Create the `autorelease` label. The merge job uses the built-in `GITHUB_TOKEN` with `contents: write` to create the tag and `actions: write` to dispatch Release stack on that tag. [GitHub suppresses push workflows for tags created by this token but allows explicit dispatch](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/trigger-a-workflow). Manual tag pushes trigger Release stack directly. Branch dispatches skip publication. No separate credentials are needed.

The privileged merge job runs trusted automation from `main` and never checks out the PR head. It skips unmerged PRs, unlabeled PRs and merges covered by a newer tag. Tag creation never moves an existing ref. Restrict tag creation to trusted maintainers and the automation, and protect release tags against updates and deletion.

If tag creation succeeds but dispatch fails, rerun Autorelease. It reuses the stable tag on the exact merge commit, even if a newer version now exists. On the first attempt an existing tag is left alone. If several stable tags point to that commit, choose the intended one explicitly with `gh workflow run release.yml --ref v0.3.0`, substituting the correct tag.

GitHub workflows explicitly build both images for `linux/amd64` and test them on amd64 runners. Both images use the same release version. Local source builds instead use the Docker engine architecture for MCP/dashboard and test fixtures, while Bridge remains amd64. Release image names:

- `ghcr.io/<owner>/<repository>/proton-mcp:<version>` (MCP and dashboard)
- `ghcr.io/<owner>/<repository>/proton-bridge:<version>`

[release.json](../deploy/release.json) owns the upstream tunnel version and digest. MCP initialization and `proton-mcp --version` report the release version compiled into the image via `PROTON_MCP_VERSION` (`dev` in CI builds, the Cargo package version for local builds without that argument). The stack version is independent of the Rust package, upstream Bridge and Codex plugin versions.

The release job logs in to GHCR before building MCP. It imports and updates `ghcr.io/<owner>/<repository>/buildcache-mcp:latest` across release tags. The first release populates the cache. BuildKit exports intermediate layers with `mode=max`, so restrict cache writes to trusted release automation and treat its contents as source code. Cache export failures do not block publication. Bridge builds use GitHub Actions caches only.

For same-repository PRs, the Kubernetes job uses `GITHUB_TOKEN` with `packages: read` to import the MCP release cache alongside the PR’s GitHub Actions cache. Grant the repository Actions read access to the GHCR cache package. Fork PRs and failed logins skip the registry import. PRs export only to GitHub Actions. If the release cache is missing or the recipe has changed, BuildKit can compile dependencies locally.

Publication runs as one serialized job.

1. Validate the tag against the workflow commit and `main`. Create or resume a matching draft.
2. Check deployment and release automation, then build and verify both images using the MCP smoke check and offline Bridge checks.
3. Push those tested images and record their digests with the pinned tunnel in `images.json`.
4. Update both GHCR `latest` tags for the source Kubernetes example only when the release plan marks this version as the newest.
5. Upload `images.json`, `proton-mcp-deploy.tar.gz` and its SHA-256 checksum. Publish only after every artifact is available. An older retry preserves the newer latest release.

The bundle contains an explicit allowlist of the Compose base and optional tunnel override, the Kustomize base, optional tunnel/monitoring components, example/checker, telemetry Secret mount template, example configuration, release metadata and the image manifest. Compose images and Kubernetes image transforms are populated from that same manifest, including the tunnel initializer. Operator configuration, secret values, volumes and mailbox data are never packaged. It contains no local build contexts.

Retry a failed release by rerunning its original tag workflow in Actions. The run can replace unpublished image tags and draft assets for that same commit. A conflicting draft fails validation. A completed release is a no-op. If a fix requires a code change, publish a new tag and retain the original one.

Releases use `GITHUB_TOKEN` with `contents: write` and `packages: write`. Enable those permissions, GHCR package creation and repository Actions access. The release workflow relies on required PR checks before merge.

## Install a release

Follow the [Compose](deployment-compose.md#quickstart) or [Kubernetes](deployment-kubernetes.md#quickstart) quickstart. The release’s `images.json` lists the matching tags and digests.

## Dependency updates

Enable the hosted Renovate GitHub App for the repository. The [configuration](../.github/renovate.json) schedules routine branch creation and updates, including lockfile maintenance, for Mondays in Paris time. The hosted app can run several times during that day. A branch that needs a rebase after Monday may wait until the following week.

For the first run, open the GitHub **Dependency Dashboard** issue. Under **Rate-Limited**, select **Create all rate-limited PRs at once** to request the entire backlog in one run. This leaves the recurring schedule, rate limits and grouping rules unchanged.

Renovate assigns new PRs to `SamArgt`. It groups minor and patch updates into one PR, rebases it against `main` and automerges it after checks pass. Renovate adds the `autorelease` label to this PR so merging it into `main` triggers a [patch release](#stack-releases). The Monday schedule does not restrict when a merge can trigger publication.

Renovate opens a separate PR for each major dependency upgrade and groups Docker digest updates into one PR. Both require review, as do new pins, other digest-only updates and weekly lockfile maintenance.

| Dependency | Update source |
|---|---|
| Rust crates | Cargo manifest and lockfile. |
| cargo-chef | Custom manager for the pinned install command in the root Dockerfile. |
| MCP Inspector | npm development dependency and lockfile. |
| Integration test dependencies | PyPI pins in `integration/requirements.txt`, npm manifest and lockfile in `integration/`, and container pins in `integration/prepare.py`. |
| Rust compiler | Docker and CI pins, grouped with documentation versions. `Cargo.toml` defines the minimum compiler. |
| Container base images | Pinned tags and digests in Dockerfiles. |
| Tunnel image | `tunnel_image` in `deploy/release.json`; keep the Compose tunnel file and Kustomize component in sync with this pin. Each release records it in the image manifest. |
| GitHub Actions | Commit pins and version comments. |
| Proton Mail Bridge | Release version and Debian package checksum. Review the matching gRPC schema checksum. |
| actionlint | Release version and archive checksum. |

Package signatures, signing-key hashes and policy hashes remain independent verification requirements. Debian dependencies follow the selected suite at image build time. Image overrides in an operator configuration are outside Renovate’s scope. Bridge and tunnel updates ship with the next tagged release. Installation remains manual. Verify Bridge with a live cold restart and the tunnel with a hosted client. [Acceptance test](deployment-compose.md#cold-restart-test)

## Maintain and verify the automation

Synthetic Git tests cover manual and automatic version selection, tag and commit validation, retries, renames and plugin version enforcement. Deployment checks verify both Git object ID lengths, the archive allowlist, checksum, pinned images and rendered Compose and Kubernetes resources.

```sh
python3 -m unittest discover -s .github/scripts -p 'test_*.py' -v
python3 .github/scripts/automation.py validate
python3 deploy/check.py
actionlint
```

Tag creation and publication use separate [concurrency queues](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#concurrency). The [actionlint configuration](../.github/actionlint.yaml) filters only the unsupported queue key diagnostic for these workflows until the pinned linter supports it.

For Renovate rule changes, run `renovate-config-validator --strict .github/renovate.json` and review custom-manager extraction in a dry run, especially Bridge checksums and tunnel pins.

If the dashboard reports a PyPI `no-result` warning, reproduce the lookup from the repository root with Renovate installed. Inspect the dependency’s `currentVersion` and `warnings` in the debug output.

```sh
LOG_LEVEL=debug RENOVATE_ENABLED_MANAGERS=pip_requirements renovate --platform=local --dry-run=lookup
```

If the pin resolves locally, check the next dashboard refresh and the hosted job logs in the linked Mend portal before changing the requirement.

[Documentation index](README.md) · [Deployment](deployment.md) · [Bridge image](bridge-image.md)
