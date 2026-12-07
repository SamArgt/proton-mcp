# Docker Compose deployment

Start the containers, open the dashboard and connect your Proton account. The application manages the Bridge credential, public certificate and persistent MCP keys.

## Quickstart

Requires Docker Compose 2.24.4+, Python 3.11+ (or `uv` to run the bundled launcher with Python 3.13), a paid Proton Mail account and Linux containers. Bridge runs as x86-64; ARM hosts need amd64 emulation. Docker Desktop can publish the local ports directly on your laptop.

```sh
cd deploy
test -f config.toml || cp config.example.toml config.toml
python3 compose/compose.py build bridge proton-mcp
python3 compose/compose.py up -d
```

[config.example.toml](../deploy/config.example.toml) selects **direct + static-token**. Copy it to ignored `deploy/config.toml` and edit that file for all nonsecret deployment settings, runtime parameters and limits. [compose.py](../deploy/compose/compose.py) validates TOML, renders Compose and forwards the remaining command arguments to Docker. `python3 compose/compose.py --render` prints the topology without starting anything. An alternate configuration uses `python3 compose/compose.py --config /absolute/path/config.toml up -d`.

Run `python3 compose/compose.py --help` (or `-h`) for common commands, local build/start examples and manual upgrades. Put launcher options such as `--config` and `--local` before the command; arguments after it belong to Docker Compose, except for the launcher's `upgrade` command. Use `docker compose COMMAND --help` for all options of a Compose command, or `python3 compose/compose.py upgrade --help` for upgrade options.

The launcher disables Compose's automatic `.env` loading. No `.env` file is required. Any `.env` you maintain should contain secrets only; this application reads credentials from generated or explicitly configured secret files. Ports, auth mode, route, tunnel ID, paths and limits belong in TOML. Image overrides are optional: source checkouts use local build tags and the repository tunnel pin; installed releases use their image manifest. [Stack releases](ci-releases.md#install-or-upgrade-a-release)

1. Open [the dashboard](http://127.0.0.1:8766). Use this exact address with the default configuration; `localhost` is a different browser origin.
2. Choose **Connect Proton Mail** and complete any authenticator-code or mailbox-password prompt. For an existing connected account, choose **Use signed-in account**.
3. Open **Connect an MCP client** and follow its instructions. In static-token mode, use **Copy** or **Reveal** for the generated MCP token. Call `mail_list_folders` to verify mailbox access.

The dashboard stays available through sign-out and Bridge or MCP outages. Reconnect uses the original account. Supported sign-in methods and limitations are described in [Account dashboard](guided-setup.md).

## Deployment architecture

Compose runs three containers and adds `tunnel-client` only for the tunnel route. MCP and the tunnel share Bridge's network namespace; the dashboard uses the separate `admin` network and reaches the helper through a shared Unix socket. The diagram shows default ports and both alternative MCP routes.

```mermaid
flowchart TB
    Browser["Operator browser"]
    Client["MCP client"]
    Hosted["OpenAI tunnel endpoint"]
    subgraph Host["Docker host"]
        DashboardPort["Host loopback 127.0.0.1:8766"]
        McpPort["Host loopback 127.0.0.1:8765<br/>Direct route only"]
        subgraph Admin["admin network"]
            UI["dashboard container"]
        end
        subgraph Net["Shared Bridge network namespace"]
            Bridge["bridge container<br/>Bridge + login helper"]
            MCP["proton-mcp container"]
            Tunnel["tunnel-client container<br/>Tunnel route only"]
        end
        BridgeState[("bridge-home<br/>Named volume")]
        McpState[("guided-keys, send-receipts, mail-index<br/>Separate named volumes")]
        TunnelFiles[("Private tunnel files<br/>Read-only bind mount")]
    end
    Browser --> DashboardPort
    DashboardPort -->|8766| UI
    Client -->|Direct route| McpPort
    McpPort -->|8765 published by bridge| MCP
    Client -->|Tunnel route| Hosted
    Hosted <-->|Outbound HTTPS polling| Tunnel
    Tunnel -->|Loopback HTTP| MCP
    UI -->|Unix socket via shared volume| Bridge
    MCP -->|Loopback IMAP and SMTP with STARTTLS| Bridge
    Bridge -->|HTTPS| Proton["Proton Mail"]
    Bridge --- BridgeState
    MCP --- McpState
    TunnelFiles --> Tunnel
```

| Container | Image | Process |
|---|---|---|
| `dashboard` | `proton-mcp` | `proton-mcp dashboard` |
| `proton-mcp` | `proton-mcp` | `proton-mcp serve` |
| `bridge` | `proton-bridge` | Bridge and the login helper, supervised by `tini`. |
| `tunnel-client` | `ghcr.io/openai/tunnel-client` | Official tunnel client, when enabled. |

The host MCP mapping exists only on the direct route. The dashboard mapping exists in both routes and every auth mode. Bridge's IMAP/SMTP ports have no host mappings. Remote exposure requires an operator-managed HTTPS proxy; the supplied mappings remain on host loopback.

Shared volumes omitted from the diagram carry published mailbox settings (`guided-mail`), the helper socket (`dashboard-control`), a derived MCP-token copy (`dashboard-token`) and sanitized index progress (`index-status`). MCP reads mailbox settings; the dashboard mounts only its socket, token and progress volumes read-only. Neither the dashboard nor the tunnel mounts MCP's persistent keys, receipts or index. The tunnel receives its runtime key and, for static-token, a derived bearer-header file through its private bind mount.

The launcher binds the same TOML file into Bridge, MCP and the dashboard. It translates tunnel settings into the official client's flags. Stack releases supply matching image digests; operations preserve the named volumes. See the [logical architecture](architecture.md#runtime-architecture) for component responsibilities and [recovery and backups](#recovery-and-backups) for the full storage inventory.

## Manual upgrades

Run one command from the repository or extracted release bundle root:

```sh
python3 deploy/compose/compose.py upgrade --latest
```

To choose an exact published version, use `upgrade --release v0.2.0`. For another operator configuration, put `--config /absolute/path/config.toml` before `upgrade`. The updater infers the public GitHub repository from the installed bundle or checkout's `origin`; add `--repository OWNER/REPO` when bootstrapping without either. It does not run on a timer or automatically after a release.

Before upgrading, follow the [backup guidance](bridge-image.md#backup-restore-and-upgrades). The updater downloads the completed release's deployment files, verifies their SHA-256 checksum, validates deployment configuration and pulls images before stopping anything. It then stops and recreates the whole enabled stack without deleting volumes. The command displays selected images and explicit overrides, waits up to 120 seconds for container startup and prints status. This reports running/healthy containers according to Compose, not Proton login or hosted-client acceptance; check the dashboard afterward.

### Defaults and overrides

Omit `deployment.mcp_image`, `deployment.bridge_image` and `deployment.tunnel_image` to use the release defaults. Set a field only when intentionally overriding that image. The updater reports overrides and leaves them unchanged. An explicit `:local` override must already exist locally; it is inspected instead of pulled. Other overrides are pulled. Configuration and tunnel-secret paths continue to refer to the original operator directory.

Downloaded releases and an active-release pointer are stored in `.<config filename>.releases/` beside the configuration, for example `deploy/.config.toml.releases/`. Keep this directory along with the configuration. The original `compose.py` forwards subsequent `up`, `down`, `logs`, `ps` and `--render` calls to the selected release's matching launcher. Upgrading does not overwrite your source checkout or configuration. Only one upgrade per configuration can run at a time.

For source development, `--local` bypasses the selected release and uses this checkout's launcher and local image defaults:

```sh
python3 deploy/compose/compose.py --local build bridge proton-mcp
python3 deploy/compose/compose.py --local up -d --force-recreate
```

`--local` applies only to the current invocation and does not build images itself. Repeat it for subsequent local commands, such as `--local ps`, `--local logs -f proton-mcp dashboard` and `--local down`; omitting it resumes use of the selected release. Explicit image overrides still apply. The downloadable deployment bundle has no source build contexts; local builds require a source checkout.

### Upgrade failures

Download, checksum, configuration or pull failures occur before stopping the stack and leave the active release unchanged. After the old stack stops, the new release is selected before startup. If startup fails, its launcher remains available for `ps` and `logs`; fix the reported issue and retry `up -d --no-build` or the upgrade command. Persistent volumes are retained, and the updater does not automatically roll back data.

Selecting an earlier release uses the same explicit upgrade command. A rollback may need a compatible backup if Bridge or the index changed its stored data. [Index upgrade behavior](search-index.md#schema-and-rebuilds) · [Cold-restart acceptance](#cold-restart-test)

## Enable mail writes

Writes default off. After configuring the client's [independent approval
policies](codex-plugin.md#independent-write-approvals), enable only the required
`[write.permissions]` booleans in ignored `deploy/config.toml` and restart MCP.
OAuth tokens also need matching `mail.write`, `mail.read_state` or `mail.send`
scopes; static-token grants apply to everyone holding the token. No-auth remains
read-only. Guided setup supplies SMTP settings and the account's first sending
address automatically. Both Bridge listeners stay private to the shared network
namespace.

Compose gives only MCP a `send-receipts` volume at `/var/lib/proton-mcp/sends`.
The renderer rejects any other `write.receipt_directory`; omitted settings use
this default. Standalone deployments can choose another private writable directory.
Retain it across restarts and index rebuilds. It stores pending/completed outcomes
without mail content. If full, new sends stop; no receipts are silently evicted.
An explicit reset loses duplicate protection. Never reset it as part of ordinary
Bridge or index recovery. [Write limits, receipts and acceptance](mail-writes.md)

## Choose a variant

The renderer supports all six direct/tunnel × oauth/static-token/none combinations, always including the dashboard.

| `deployment.route` | Root `listen_addr` | MCP exposure |
|---|---|---|
| `direct` | `0.0.0.0:8765` | Host loopback at `deployment.mcp_host` / `deployment.mcp_port`; add an HTTPS proxy for remote access. |
| `tunnel` | `127.0.0.1:8765` | Private loopback inside Bridge's network namespace, reached by outbound tunnel polling. |

Set root `auth_mode` to match the client connection.

| Mode | Direct client | Tunnel client | Mailbox access |
|---|---|---|---|
| `static-token` | Present the generated MCP token. | Choose **No authentication**. The tunnel injects the local MCP token. | Callers with the token or permission to invoke the tunnel connection. |
| `oauth` | Complete OAuth. | Choose **OAuth**. | The configured mailbox owner with `mail.read`. |
| `none` | Choose no authentication. | Choose **No authentication**. | Everyone with access to the selected route. |

The container dashboard listener is `dashboard.listen_addr`; its host mapping is `deployment.dashboard_host` / `deployment.dashboard_port`. Update `dashboard.origin` when changing the browser URL, and `dashboard.mcp_url` when changing the client-facing MCP URL. Host mappings remain loopback; a private HTTPS proxy can expose the dashboard deliberately.

### Direct route setup

Local clients use `http://127.0.0.1:8765/mcp`. For remote clients, configure an HTTPS proxy forwarding `/mcp` to the host loopback port. In no-auth mode, the proxy must restrict access to intended callers.

Add the public hostname to `allowed_hosts`. For browser MCP clients, `allowed_origins` entries require the scheme and explicit port, including `:443`. The helper supplies Bridge connection settings. The example's container paths correspond to dedicated volumes; the renderer rejects paths that leave those mounts or alias persistent keys.

For OAuth, configure an authorization server and fill `[oauth]` with its issuer, allowed subject, exact resource audience and discovery URL. Forward the discovery path through the proxy and register the client's redirect URI. [OAuth contract](authentication.md#oauth-mode)

### Secure MCP Tunnel setup

1. Create a Platform tunnel for the intended organization and workspace. Set `deployment.route = "tunnel"`, root `listen_addr = "127.0.0.1:8765"` and `deployment.tunnel_id` in TOML. Save the restricted runtime key in `deploy/private/tunnel/runtime-key`. Permit outbound HTTPS to `api.openai.com:443`. [Platform tunnel settings](https://platform.openai.com/settings/organization/tunnels) · [Tunnel permissions](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels)
2. From `deploy/`, run `python3 compose/compose.py up -d bridge proton-mcp dashboard` and connect Proton in the dashboard.
3. For static-token, create the header file below. Give the tunnel image's user read access to `private/tunnel/`, then run `python3 compose/compose.py up -d`. In the hosted client, select **Connection → Tunnel**, the tunnel ID and the authentication option from the table above.

For **static-token**, supply the tunnel's local authorization header from the generated MCP token. Run from `deploy/`.

```sh
umask 077
mkdir -p private/tunnel
token="$(python3 compose/compose.py exec -T proton-mcp cat /etc/proton-mcp/mcp-token)" &&
    test -n "$token" && printf 'Bearer %s\n' "$token" > private/tunnel/mcp-authorization
unset token
```

For **OAuth**, set `deployment.oauth_trusted_origins` to newline-separated authorization-server discovery origins. Set `oauth.metadata_url` to the metadata URL reachable by the tunnel client, and `oauth.resource` to the exact resource advertised after tunnel rewriting. Match that audience on the authorization server and keep browser login reachable. Validate discovery and an authenticated call through the hosted client. The renderer translates TOML into the pinned tunnel client's supported flags. [Tunnel configuration](https://github.com/openai/tunnel-client/blob/v0.0.22/docs/configuration.md)

## Enable full-text indexing

Set `enabled = true` in the `[index]` section of `config.toml`, then recreate MCP and the dashboard from `deploy/`:

```sh
python3 compose/compose.py up -d --force-recreate proton-mcp dashboard
```

Services load TOML at startup. Editing the bind-mounted file alone does not reload running processes, and `up -d` alone may not recreate them. Recreate other affected services when changing their settings; use the full stack for route or shared-network changes.

The background worker builds an encrypted, account-bound search cache through read-only IMAP. It uses the separately generated `index-key` in `guided-keys`, stores the database in `mail-index`, and publishes sanitized progress to `index-status` for the dashboard. The tunnel and dashboard cannot read the database or encryption key. The dashboard displays storage usage and capacity errors. Increase `index.max_database_bytes` and recreate MCP to resume after reaching the configured limit; no rebuild is needed.

To rebuild intentionally, increment `[index].rebuild_generation` and run `python3 compose/compose.py up -d --no-deps --force-recreate proton-mcp`. Repeated starts with the same generation retain progress. Never decrease the counter. This preserves Bridge, keys and send receipts.

Configure `[index]` separately from `[mail]`: indexed body extraction has a larger bounded budget than interactive `mail_read`. Search reports incomplete or truncated coverage. [Database paths and contents](search-index.md#database-location-and-contents) · [Schema upgrades](search-index.md#schema-and-rebuilds) · [Rebuild procedure](search-index.md#recovery) · [Tool contract](mail-tools.md)

## Configuration and limits

The complete checked-in parameter inventory is [config.example.toml](../deploy/config.example.toml). The server rejects unknown settings and inconsistent bounds.

| Section | Owns |
|---|---|
| Root | Auth mode, listener, mailbox owner, origins, keys and guided paths. |
| `[deployment]` | Route, optional image overrides, host ports, project and tunnel settings. |
| `[mail]` | IMAP concurrency/deadline, transfer/parser/MIME limits, search scan/page sizes and reference/input bounds. |
| `[index]` | Rebuild generation, polling/batch sizes, extraction/storage/query/session bounds, database/key/status paths. |
| `[write]` and `[write.permissions]` | Independent write grants, SMTP/sender settings, content/rate limits and durable send-receipt storage. |
| `[http]` | MCP request-body limit. |
| `[auth_limits]` | Token/discovery/key limits, cache lifetime and network/verification timeouts. |
| `[dashboard]` | Listener/origin/client URL, helper limits, polling and status limits. |
| `[guided]` | Published mailbox polling and snapshot-read limits. |
| `[bridge_helper]` | Login/RPC/control/monitor/certificate/startup/shutdown bounds. |

Compile-time protocol and cryptographic invariants, such as key minimum strength and reference format, remain implementation constants. Limits have defaults in code for omitted fields and are exposed explicitly in the example. Configuration paths are the only required bootstrap CLI arguments; nonsecret environment variables no longer select service behavior.

## Recovery and backups

For shared metrics scraping, JSON log collection and optional OTLP export, follow [Observability](observability.md#standalone-docker-compose). It supports a trusted external monitoring network or loopback metrics mappings with the same standalone launcher. No monitoring services are added to the application stack.

| Situation | Action |
|---|---|
| Signed out | Reconnect in the dashboard. Normal container restarts reuse the saved session. |
| Bridge credential or port changed | MCP restarts automatically. Retry when the endpoint shows **Reachable**. |
| Account or certificate mismatch | Restore matching volumes. A deliberately new identity uses a separate Compose project and new client registration. |
| Upgrade images and deployment files | Run `python3 compose/compose.py upgrade --latest` or choose `--release vMAJOR.MINOR.PATCH`. See [manual upgrades](#manual-upgrades). |
| Change route/auth mode | Stop with `python3 compose/compose.py down`, edit TOML and run `python3 compose/compose.py up -d`. Retain volumes. Recreate Bridge, MCP and tunnel together because they share a network namespace. |
| Incomplete index or runtime worker failure | Inspect coverage and let synchronization retry. Ordinary mail tools remain available. |
| Index schema change | Only the current schema is supported. Explicitly rebuild an incompatible disposable cache. [Schema behavior](search-index.md#schema-and-rebuilds) |
| Corruption detected during startup, key/account mismatch, unsupported schema or failed initialization | Startup fails closed and leaves the index for recovery. Corruption first encountered at runtime can instead cause search or worker failures. Follow the [index recovery procedure](search-index.md#recovery), restore matching state, or disable indexing to use ordinary mail tools. |

Stop the stack before backing up these volumes, preserving ownership and permissions.

| Volume | Contents |
|---|---|
| `bridge-home` | Proton session, keychain, cache, private certificate key and owner binding. |
| `guided-mail` | Published IMAP credential and public certificate. |
| `guided-keys` | Reference key, optional MCP token and separate index key. |
| `send-receipts` | Pending and completed send outcomes and idempotency bindings. Preserve with the matching reference key and account. |
| `mail-index` | Rebuildable encrypted search database. Retain its matching key if backing it up. |

Also save TOML configuration and tunnel secrets. `dashboard-control` holds a disposable socket. `dashboard-token` is a derived static-token copy. `index-status` contains disposable counts/status only. `python3 compose/compose.py down -v` deletes persistent volumes.

Restore send receipts together with the matching `guided-keys` and mailbox state.
Keep the receipt directory owned by MCP's container UID 10001, mode 0700, with
files mode 0600. A missing or older receipt backup loses duplicate protection for
sends absent from that backup; do not retry uncertain submissions with new keys.
An index rebuild never requires removing receipts. See [durable receipt behavior](mail-writes.md#sending-and-durable-receipts).

## Cold-restart test

Use an explicitly provisioned test account containing synthetic messages. Do not use a personal mailbox for automated acceptance.

1. Connect the account through the dashboard. Search, read an unread test message, and list its attachment metadata; verify it stays unread.
2. With indexing enabled, wait for a completed scan and search for body text, including encoded and HTML messages. Verify coverage, pagination and restart resume.
3. Run `python3 compose/compose.py down` without `-v`, then `python3 compose/compose.py up -d`. Confirm Bridge reuses its session, certificate binding and keychain, and MCP reuses its keys/index.
4. Repeat tool calls and verify unread status. Delete or move a synthetic message and confirm index reconciliation, then test the selected direct or hosted tunnel client.

Synthetic tests and Docker rendering do not establish live Proton login, persistence, full mailbox coverage, search throughput or hosted-client compatibility. Record the Bridge/image versions and actual acceptance results when provisioning a deployment.

## Troubleshooting

- Dashboard unavailable: check the configured host port, browser origin and dashboard container logs.
- MCP waiting for mailbox: connect or explicitly use the signed-in account in the dashboard.
- HTTP 401/403: check selected auth mode, token/owner/scope and Host/Origin allowlists.
- `mail_unavailable`: check Bridge status, certificate binding, resource limits and retry with backoff.
- `index_unavailable`: indexing is disabled, not ready or failed. Check index status; do not interpret this as no matching mail.
- Compose configuration rejected: compare the TOML file with the example. The launcher sanitizes parse errors to avoid printing configuration values.

[Documentation index](README.md) · [Architecture](architecture.md) · [Authentication](authentication.md)
