# Development tools

See [native Codex result measurements](codex-context.md) for the synthetic MCP response and model input comparison.

## Local prerequisites

PDF attachment previews use Poppler's `pdftotext` on PATH. The MCP container includes `poppler-utils`. For native development and the synthetic PDF tests, install `poppler-utils` on Debian/Ubuntu or `poppler` with Homebrew on macOS. Reading other supported formats and downloading original files do not require Poppler. [Attachment behaviour](mail-tools.md#attachment-reading-and-downloads) · [Extraction resource limits](mail-adapter.md#resource-limits)

## Disposable integration tests

Run from the checkout with Rust, Python 3.12 with venv and pip, Node.js with npm, and a local Docker engine. Leave `DOCKER_DEFAULT_PLATFORM` unset. Supply the same suite names to both commands, or select a subset.

```sh
python3.12 integration/prepare.py mail oauth sdk dashboard
integration/.venv/bin/python integration/run.py mail oauth sdk dashboard
```

| Suite | Coverage |
|---|---|
| `mail` | Python MCP SDK exercises all 13 tools. Independent IMAP checks cover unread state, multiple labels, draft replacement and delivery. A separate IMAP client moves an indexed message. The suite also cancels a read and interrupts Stalwart with another request outstanding. A second account sends a multipart SMTP message to trigger a signed event. The test stops the process with delivery pending, restarts it, verifies the event and reads its message. |
| `mail` recovery | Temporary storage failure, same-key concurrent sends, interruption before submission and after SMTP returns, draft replacement, interrupted indexing, content upgrade and generation rebuild. Replay after an uncertain send must return unknown without resubmitting. Two account directories share the test reference key so owner checks matter. |
| `oauth` | Keycloak imports a disposable realm. Authorization code with PKCE, HTTPS discovery, JWKS rotation, expiry, refresh, scope and deployment permission intersection, owner and audience rejection, event verification, issuer outage and restart. |
| `sdk` | The official TypeScript SDK connects twice, discovers tools, makes concurrent calls, checks enriched search results and both JSON representations, downloads a 1 MiB attachment through a resource link and handles an invalid reference. |
| `dashboard` | Chromium drives the embedded dashboard and real HTTP routes. A synthetic Unix socket replaces the login helper. The suite exercises rejected login, cancel, reload, two challenges, token controls, index status, mobile width, logout and helper recovery. No Docker required. |

The [runner](../integration/run.py) launches two ignored test entry points from Cargo's native test binaries. Standard input drives index cycles and event scans without waiting for production polling intervals. The integration harness installs a temporary issuer certificate only in its own HTTPS client. The process interruption checkpoints compile only under `cfg(test)`. The dashboard uses its own temporary directory. No suite reads the operator configuration or requires Proton credentials.

Stalwart and Keycloak use separate internal Docker networks. Only fixed TCP proxy listeners publish ephemeral loopback ports. Stalwart receives a disposable certificate and two synthetic accounts with local delivery. The fixture creates the folder names the adapter recognizes. Stalwart 0.15.5 omits the requested `1.MIME` section for single-part messages. The suite checks SMTP output independently over IMAP, uses multipart messages for read and event assertions, and expects partial index coverage after rebuilding. Its test-only failure threshold accommodates adjacent single-part drafts. Review this expectation when updating Stalwart.

The [Compose](deployment-compose.md#cold-restart-test) and [Kubernetes](deployment-kubernetes.md#cold-restart-test) live acceptance checks still require a provisioned test account. The automated suites cannot establish Proton-specific behavior, hosted tunnel connectivity or hosted-client prompts.

## Install MCP Inspector

The official [MCP Inspector](https://github.com/modelcontextprotocol/inspector) is a local development dependency in [package.json](../package.json). It provides a browser UI and CLI for inspecting tool schemas and calling the MCP server. Node and Inspector are not needed to build the Rust binary or run the deployment images.

Use Node.js `^22.23.4 || ^24.22.1 || >=26.12.1` and npm, matching Inspector's supported runtimes. From the repository root:

```sh
npm ci
```

The committed [package-lock.json](../package-lock.json) pins the dependency tree. Keep it synchronized with `package.json` when updating Inspector. `node_modules/` is ignored by Git and excluded from the Docker build context.

## Local architecture

Native Rust commands use the installed host toolchains. For local containers, leave `DOCKER_DEFAULT_PLATFORM` unset and build MCP/dashboard natively; Bridge alone requires amd64:

```sh
docker build -t proton-mcp:local .
docker build --platform linux/amd64 -t proton-bridge:local deploy/bridge
python3 deploy/kubernetes/tests/tunnel.py
python3 deploy/kubernetes/smoke.py
```

Compose source builds already follow this split. The Kubernetes smoke runner detects the Docker engine architecture, rejects mismatched MCP images, and imports native MCP/fixture images separately from amd64 Bridge. On ARM, only the real Bridge container and its volume initializer need emulation; the synthetic IMAP peer and telemetry collector run natively. See [Kubernetes development checks](deployment-kubernetes.md#source-development) for prerequisites. GitHub workflows continue building and testing `linux/amd64` images for release.

## Build caches

Native Cargo commands reuse `target/`. Clippy's check artifacts, executable/test artifacts and release artifacts are distinct; a completed Clippy check does not replace test compilation. Dependency features, compiler settings and native build-script inputs can invalidate cached dependencies. Keep the toolchain and environment consistent and preserve `target/`; use `CARGO_LOG=cargo::compiler::fingerprint=info` on an unexpectedly rebuilding command to capture its reason.

The default local MCP Docker build uses BuildKit cache mounts for downloaded Cargo packages and compiled artifacts, with separate cache IDs for each target platform. Source edits rebuild the application while retaining compatible dependency artifacts. Cache access is locked for concurrent builds. The executable is copied out of the cache during compilation so the final runtime image contains only the installed binary and runtime dependencies. Crate-root timestamps are refreshed to ensure a source edit or checkout cannot accidentally reuse an older application binary.

The first build on a builder still populates these caches; pruning the builder cache or switching builders may require rebuilding dependencies. Native macOS artifacts cannot be reused for Linux container builds. On fresh runners, [PR and release builds](ci-releases.md#stack-releases) use the `ci` target to export compiled dependencies as BuildKit layers for `linux/amd64`.

## Dashboard frontend

The dashboard uses [HTML](../src/dashboard/index.html), [CSS](../src/dashboard/dashboard.css) and [JavaScript](../src/dashboard/dashboard.js), embedded directly in the Rust binary. There is no frontend dependency installation or bundling step. After editing these files, rebuild with `cargo build --locked` and restart the dashboard.

Rust supplies the selected auth mode, connection route, MCP URL and polling interval when serving the page and script. Account, index and token requests use the same private origin. Node.js is only needed for optional development tools such as MCP Inspector, not for building or running the dashboard.

Verify sign-in, authenticator/mailbox-password challenges, cancellation, account adoption, logout, offline recovery, index/storage reporting, and all auth/route variants with synthetic API responses. Check token reveal/hide/copy, panel closure, route changes, tab hiding, late responses and clipboard failure. Inspect narrow and wide layouts and check the browser console for errors. Real Bridge acceptance requires an explicitly provisioned test account.

## Connect to the local MCP server

Follow the [deployment quickstart](deployment-compose.md#quickstart) using **direct + static-token** and an explicitly provisioned test account. Wait for the dashboard to show the MCP endpoint as reachable. Inspector connects to the running server; it does not start Bridge or the Rust service.

Obtain the generated MCP token with **Copy** under **Connect an MCP client** in the dashboard. Alternatively, run the following from `deploy/` in your own terminal:

```sh
docker compose exec -T proton-mcp cat /etc/proton-mcp/mcp-token
```

From the repository root, create a private Inspector configuration:

```sh
umask 077
mkdir -p deploy/private
touch deploy/private/inspector.json
chmod 600 deploy/private/inspector.json
```

Edit `deploy/private/inspector.json` to contain the following, replacing the placeholder with the generated MCP token. This file is ignored by Git; keep it private and do not include it in logs or bug reports.

```json
{
  "mcpServers": {
    "proton": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {
        "Authorization": "Bearer REPLACE_WITH_MCP_TOKEN"
      }
    }
  }
}
```

Start the browser UI from the repository root:

```sh
npm run inspector -- --config deploy/private/inspector.json
```

Open the local URL printed by Inspector, select `proton` and connect. The `http` transport means **Streamable HTTP**. Inspector reads this session configuration without rewriting it. Keep Inspector on its default loopback listener with its own authentication enabled; its UI/API credential is separate from the MCP token.

Inspect the **Tools** list. It should contain `mail_list_folders`, `mail_search`, `mail_read`, `mail_list_attachments`, `mail_read_attachment` and `mail_get_attachment`. The resource templates list includes `proton-mail://attachment/{part_ref}`. Discovery checks the connection and authorization without accessing IMAP. To verify the provisioned test mailbox, call `mail_list_folders` with `{}`, then follow the [mail tool contract](mail-tools.md) with synthetic test messages. Verify a downloaded synthetic attachment's SHA-256, its preview and preserved unread status. Keep mailbox results out of fixtures, screenshots and logs.

Stop Inspector with **Ctrl-C**. The Compose stack continues running independently.

## CLI checks

Use the same private configuration from the repository root:

```sh
# Discover tool schemas without reading the mailbox.
npm run inspector:cli -- --config deploy/private/inspector.json --server proton --method tools/list

# Verify mailbox access only against the provisioned test account.
npm run inspector:cli -- --config deploy/private/inspector.json --server proton --method tools/call --tool-name mail_list_folders
```

For another direct endpoint, change `url` in the private configuration. No-auth mode omits `headers`; OAuth requires the authorization server and client registration described in [Authentication](authentication.md#oauth-mode). The tunnel route does not publish the host's port 8765, so these local commands target the direct route. A 401 indicates missing or invalid authentication; a 403 can indicate owner/scope or Host/Origin rejection. Keep the configured access restrictions and TLS verification enabled. [Deployment troubleshooting](deployment-compose.md#troubleshooting)

Inspector discovery alone does not establish Bridge readiness, unread preservation or hosted-client compatibility. Those require the [deployment acceptance checks](deployment-compose.md#cold-restart-test).

## Operational state

The [state schema](../src/storage/migrations/001_state.sql) defines the event and receipt tables. The [migration runner](../src/storage/migrations.rs) uses `rusqlite_migration` to apply the schema and bind the account transactionally. Keep the [table reference](state-schema.md#tables) synchronized with the SQL.

Test initialization, rollback, restart after interruption and rejection of unexpected schemas, keys and owners. Check pending and completed receipt replay, subscription checkpoints and pending deliveries. Run the disposable mail integration suite for SMTP or event behavior changes.

## Index schema

The encrypted search cache uses an embedded [base schema](../src/index/schema.sql) and the attachment and [header recovery](../src/index/coverage.sql) additions applied by the schema module. The [schema module](../src/index/schema.rs) validates supported versions, all application schema definitions and the account binding before reusing a database. New schema, account binding and `PRAGMA user_version` commit together. Initialization uses the existing writer lock, operation deadline and database-size budget.

Keep the version 3 base schema stable. Add structural migrations in `schema.rs` and increment `VERSION` for schema changes. Increment `CONTENT_VERSION` when existing messages must be re-extracted, for example after a MIME decoding change. Adding a derived message field may need both increments. A SQL index alone needs only a schema bump. Preserve the legacy mapping to content versions 1 and 2 when adding future versions.

Explicitly rebuild incompatible disposable indexes. Keep the [schema reference](index-schema.md) synchronized. Schema identity belongs in source control, not `config.toml`. The separate `index.rebuild_generation` setting is an operator request to discard derived data once at startup, not a schema selector. Preserve Bridge state, keys and send receipts.

Use encrypted synthetic databases to verify initialization and rollback, repeated opens, retained messages/FTS results/checkpoints, and rejection of altered definitions, unsupported versions, wrong accounts and wrong keys. Run the required Rust checks and `python3 deploy/check.py`. [Schema and recovery behavior](search-index.md#schema-and-rebuilds)

[Documentation index](README.md) · [MCP server](mcp-server.md) · [Deployment](deployment.md)
