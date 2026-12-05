# CI and image releases

## Pull-request checks

[CI](../.github/workflows/ci.yml) runs for pull requests targeting `main`. Change detection includes deletions and both sides of renames. A new commit cancels that PR’s superseded run.

| Changed files | Checks |
|---|---|
| Rust source, Cargo files, Rust configuration or tests | Formatting, Clippy and Rust tests. |
| MCP image inputs in `Dockerfile`, `.dockerignore`, Cargo files and `src/` | Build and smoke-test the MCP image. |
| Bridge image inputs in `deploy/bridge/` | Build Bridge and run offline persistence/login checks. |
| Bridge check scripts | Rebuild/check Bridge in the PR. Image releases depend on image inputs. |
| Documentation, deployment, plugin or npm development-tool files | Relative links and heading anchors, JSON, plugin example/manifest and npm manifest/lock consistency, and all six route/auth Compose variants, each including the dashboard. |
| `plugins/` | Plugin version validation. |
| `.github/` or `deploy/image-versions.json` | All checks, including automation tests and workflow linting. |

Require **CI required**, pull requests and an up-to-date branch in the `main` ruleset. The final job accepts unrelated skipped checks and rejects failed or cancelled dependencies. PR jobs have read-only repository permissions. Rust and Docker caches are separate, with a BuildKit scope per image.

## Plugin version gate

Changes inside `plugins/proton/` require a stable `major.minor.patch` version greater than the current PR base in [plugin.json](../plugins/proton/plugin.json). Version-only increases are allowed. A new package needs a valid version. Missing manifests and version decreases fail validation. Keep the example in [Codex plugin](codex-plugin.md) synchronized. Changes to external documentation, marketplace settings or compatible server code follow their own checks.

## Independent image releases

[Release images](../.github/workflows/release.yml) runs after relevant pushes to `main`. Each image has its own version stream and currently targets `linux/amd64`.

- `ghcr.io/<owner>/<repository>/proton-mcp:<version>`
- `ghcr.io/<owner>/<repository>/proton-bridge:<version>`

Versions start at the floor in [image-versions.json](../deploy/image-versions.json). Relevant changes increment that image’s patch version. Raise its floor for a minor or major release. These versions are independent of the Rust package, upstream Bridge and Codex plugin versions.

The planner compares image inputs against the last published component tag, so retries include changes from failed releases. The shared build action is an input to both images. Publication runs in four steps.

1. Reserve a version in a draft release. Runs serialize and queue per image.
2. Build and verify the image locally using the MCP smoke check or offline Bridge checks.
3. Push that exact image to GHCR and record its digest and source commit.
4. Publish the release and component tag.

Retries reuse a commit’s draft version. Completed releases are no-ops on rerun. Older queued commits cannot overwrite newer releases. Keep release history and tags because they determine subsequent versions. A force-push across published history requires investigation.

Releases use `GITHUB_TOKEN` with `contents: write` and `packages: write`. Enable those permissions, GHCR package creation and repository Actions access. Set package visibility to public for anonymous pulls. The release workflow relies on the required PR checks before merge.

## Use a published image

Set `deployment.mcp_image` and `deployment.bridge_image` in `deploy/config.toml` to the exact digests from releases. Set `deployment.route` and `auth_mode` as shown in [deployment variants](deployment.md#choose-a-variant). From `deploy/`, pull the shared images and start the services.

```sh
python3 compose.py pull bridge proton-mcp
python3 compose.py up -d --no-build
```

For an existing deployment, follow [upgrade and backup](bridge-image.md#backup-restore-and-upgrades). For first use, continue with account sign-in in the [dashboard quickstart](deployment.md#quickstart).

## Dependency updates

Enable the hosted Renovate GitHub App for the repository. The [configuration](../.github/renovate.json) opens stable-release PRs, rebases them against `main` and automerges minor/patch updates after checks pass. Major updates, digest-only updates, new pins and lockfile maintenance require review. Weekly lockfile maintenance refreshes transitive dependencies.

| Dependency | Update source |
|---|---|
| Rust crates | Cargo manifest and lockfile. |
| MCP Inspector | npm development dependency and lockfile. |
| Rust compiler | Docker and CI pins, grouped with documentation versions. `Cargo.toml` defines the minimum compiler. |
| Container base images | Pinned tags and digests in Dockerfiles. |
| Tunnel image | `deployment.tunnel_image` in the TOML example. |
| GitHub Actions | Commit pins and version comments. |
| Proton Mail Bridge | Release version and Debian package checksum. Review the matching gRPC schema checksum. |
| actionlint | Release version and archive checksum. |

Package signatures, signing-key hashes and policy hashes remain independent verification requirements. Debian dependencies follow the selected suite at image build time. Deployment overrides are outside Renovate’s scope. Bridge upgrades require a live cold restart, and tunnel upgrades require hosted-client verification. [Acceptance test](deployment.md#cold-restart-test)

## Maintain and verify the automation

Keep `IMAGE_PATHS` in [automation.py](../.github/scripts/automation.py) aligned with the release workflow’s `push.paths`. Synthetic Git tests cover independent versions, skipped changes, retries, queued older commits, deletions, renames and plugin version enforcement.

```sh
python3 -m unittest discover -s .github/scripts -p 'test_*.py' -v
python3 .github/scripts/automation.py validate
python3 deploy/check.py
actionlint -ignore 'unexpected key "queue" for "concurrency" section'
```

The actionlint exception covers older releases lacking `concurrency.queue` support. GitHub’s `queue: max` retains up to 100 pending runs per group. [Concurrency behavior](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency)

For Renovate rule changes, run `renovate-config-validator --strict .github/renovate.json` and review custom-manager extraction in a dry run, especially Bridge checksums and tunnel pins.

[Documentation index](README.md) · [Deployment](deployment.md) · [Bridge image](bridge-image.md)
