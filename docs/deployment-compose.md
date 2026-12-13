# Docker Compose deployment

Start the containers, open the dashboard and connect your Proton account. The application manages the Bridge credential, public certificate and persistent MCP keys.

## Quickstart

Use [compose.yaml](../deploy/compose.yaml) with Docker Compose 2.24.4+ and Linux containers. You need a paid Proton Mail account. No host Python installation is required. The quickstart uses direct access and a static token. For hosted access, configure the [tunnel](#secure-mcp-tunnel-setup) before starting the stack.

From a **source checkout**, build the two images and start all three services. MCP and the dashboard use the Docker engine’s native architecture. Bridge requires amd64 emulation on ARM.

```sh
cd deploy
test -f config.toml || cp config.example.toml config.toml
docker compose build bridge proton-mcp
docker compose up -d
```

From a **release bundle**, verify the published SHA-256 checksum and extract the archive into a fresh directory. Run the same commands there, replacing the build step with `docker compose pull bridge proton-mcp`. The bundle pins both images by digest and requires amd64 support. The dashboard reuses the MCP image.

[config.example.toml](../deploy/config.example.toml) selects **direct + static-token**. The services read `config.toml` at startup. You can change authentication, enable indexing or adjust mail permissions there. Docker settings live in [Compose files](#compose-files).

1. Open [the dashboard](http://127.0.0.1:8766). Use this exact address with the default configuration; `localhost` is a different browser origin.
2. Choose **Connect Proton Mail** and complete any authenticator-code or mailbox-password prompt. For an existing connected account, choose **Use signed-in account**.
3. Open **Connect an MCP client** and follow the [Codex or ChatGPT setup guide](codex-plugin.md). In static-token mode, use **Copy** or **Reveal** for the generated MCP token. Call `mail_list_folders` to verify mailbox access.

The dashboard stays available through sign-out and Bridge or MCP outages. Reconnect uses the original account. Supported sign-in methods and limitations are described in [Account dashboard](guided-setup.md).

From `deploy/`, use `docker compose ps`, `docker compose logs -f` and `docker compose down` for routine operations. Keep the project name `proton-mcp` to reuse the same named volumes. No `.env` file is needed. Keep Compose environment overrides such as `COMPOSE_PROJECT_NAME` unset.

## Compose files

Use [compose.yaml](../deploy/compose.yaml) for direct access. For the [tunnel route](#secure-mcp-tunnel-setup), add [compose.tunnel.yaml](../deploy/compose.tunnel.yaml). Keep the same file selection for every command, including upgrades and `down`.

For local changes, use an ignored `compose.override.yaml`. Compose loads it automatically with the default base file. When selecting files explicitly, include it last. For example, to change the two direct host ports, use the following override and set `dashboard.origin = "http://127.0.0.1:9877"` and `dashboard.mcp_url = "http://127.0.0.1:9876/mcp"` in TOML.

```yaml
services:
  bridge:
    ports: !override ["127.0.0.1:9876:8765"]
  dashboard:
    ports: !override ["127.0.0.1:9877:8766"]
```

For [monitoring](observability.md#standalone-docker-compose), supply your own collector access and credential mounts. Check `docker compose config` before starting. Keep published ports on loopback. Never add a host MCP mapping to the tunnel route. Keep the same MCP image for `proton-mcp`, `dashboard` and `prepare-tunnel` when overriding images. To isolate a second installation, choose a distinct project name with `docker compose -p NAME` and separate host ports and configuration.

## Deployment architecture

Compose runs three services. The tunnel route adds a one-shot `prepare-tunnel` service and a long-running `tunnel-client`. MCP and the tunnel share Bridge's network namespace; the dashboard uses the separate `admin` network and reaches the helper through a shared Unix socket. The diagram shows default ports and both alternative MCP routes.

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
        TunnelFiles[("Runtime key and generated configuration<br/>Read-only mounts")]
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
| `prepare-tunnel` | `proton-mcp` | Generate tunnel configuration and the optional bearer header, then exit. |
| `tunnel-client` | `ghcr.io/openai/tunnel-client` | Official tunnel client, when enabled. |

The host MCP mapping exists only on the direct route. The dashboard mapping exists in both routes and every auth mode. Bridge's IMAP/SMTP ports have no host mappings. Remote exposure requires an operator-managed HTTPS proxy; the supplied mappings remain on host loopback.

Shared volumes omitted from the diagram carry published mailbox settings (`guided-mail`), the helper socket (`dashboard-control`), a derived MCP-token copy (`dashboard-token`) and sanitized index progress (`index-status`). MCP reads mailbox settings; the dashboard mounts only its socket, token and progress volumes read-only. Neither the dashboard nor the tunnel mounts MCP's persistent keys, receipts or index. Only the tunnel client mounts the runtime key.

Compose binds the same TOML file into Bridge, MCP and the dashboard. For tunnels, the network-isolated initializer reads TOML, creates or reuses the static MCP token when selected and writes the client configuration and optional bearer header to `tunnel-generated`. MCP and the client wait for successful preparation. The client mounts the generated files read-only and waits for MCP health before polling. Stack releases supply matching image digests; operations preserve the named volumes. See the [logical architecture](architecture.md#runtime-architecture) for component responsibilities and [persistent state](#persistent-state) for volume ownership.

## Upgrades

**Local builds** — From `deploy/` in the updated checkout, rebuild and restart the stack.

```sh
docker compose up -d --build --force-recreate
```

**Published images** — Copy the new release’s full image references from `images.json` into `compose.yaml`. Use the same MCP image for `proton-mcp` and `dashboard`. If you use the tunnel, also update `prepare-tunnel` and `tunnel-client` in `compose.tunnel.yaml`. Replace the digest along with the tag.

```sh
docker compose up -d --pull always --force-recreate
```

Both commands reuse the project’s named volumes.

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
The application fixes this path for managed deployments. Standalone deployments
store receipts under their configured state directory.
Retain it across restarts and index rebuilds. Send receipts store pending/completed outcomes
without mail content. If full, new sends stop; no receipts are silently evicted.
An explicit reset loses duplicate protection. Never reset it as part of ordinary
Bridge or index recovery. [Write limits, receipts and acceptance](mail-writes.md)

## Choose a variant

Both routes support all three authentication modes and include the dashboard. Match `deployment.route` in TOML with the selected Compose files.

| `deployment.route` | Derived internal listener | MCP exposure |
|---|---|---|
| `direct` | `0.0.0.0:8765` | Host loopback at `127.0.0.1:8765` by default. Add an HTTPS proxy for remote access. |
| `tunnel` | `127.0.0.1:8765` | Private loopback inside Bridge's network namespace, reached by outbound tunnel polling. |

Set root `auth_mode` to match the client connection.

| Mode | Direct client | Tunnel client | Mailbox access |
|---|---|---|---|
| `static-token` | Present the generated MCP token. | Choose **No authentication**. The tunnel injects the local MCP token. | Callers with the token or permission to invoke the tunnel connection. |
| `oauth` | Complete OAuth. | Choose **OAuth**. | The configured mailbox owner with `mail.read`. |
| `none` | Choose no authentication. | Choose **No authentication**. | Everyone with access to the selected route. |

The dashboard listens on container port 8766. The default browser origin is `http://127.0.0.1:8766`. Set `dashboard.origin` and `dashboard.mcp_url` when a port override or proxy changes these URLs.

### Direct route setup

Local clients use `http://127.0.0.1:8765/mcp`. For remote clients, configure an HTTPS proxy forwarding `/mcp` to the host loopback port. In no-auth mode, the proxy must restrict access to intended callers.

Add the public hostname to `allowed_hosts`. For browser MCP clients, `allowed_origins` entries require the scheme and explicit port, including `:443`. The helper supplies Bridge connection settings. Container paths are fixed inside dedicated volumes and cannot be overridden.

For OAuth, configure an authorization server and fill `[oauth]` with its issuer, allowed subject, exact resource audience and discovery URL. Forward the discovery path through the proxy and register the client's redirect URI. [OAuth contract](authentication.md#oauth-mode)

### Secure MCP Tunnel setup

1. Create a Platform tunnel for the intended organization and workspace. Permit outbound HTTPS to `api.openai.com:443`. [Platform tunnel settings](https://platform.openai.com/settings/organization/tunnels) · [Tunnel permissions](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels)
2. If switching routes, first run `docker compose down` with the old file selection, retaining volumes. In `config.toml`, set `route = "tunnel"` and `tunnel_id` under `[deployment]`. Put the restricted runtime key in `deploy/private/tunnel/runtime-key`, readable by container UID 10001.
3. From `deploy/`, select the tunnel files below. Build or pull the two application images as in the quickstart before first use. Check that the host MCP port is absent from the rendered configuration.

```sh
export COMPOSE_FILE=compose.yaml:compose.tunnel.yaml
docker compose config
docker compose up -d
docker compose ps -a
```

Repeat the export in new shells. On Windows, separate filenames with a semicolon. Connect Proton through the dashboard. A successful `prepare-tunnel` exits with code zero. For **static-token**, it generates the bearer header automatically. In the hosted client, select **Connection → Tunnel**, the tunnel ID and the authentication option from the table above.

After changing route, auth mode or tunnel settings, stop the whole stack with the old file selection and start it again with the new one. To return to direct access, set `route = "direct"` and remove `compose.tunnel.yaml` from the selection (use `unset COMPOSE_FILE` for the default stack).

For **OAuth**, set `deployment.oauth_trusted_origins` to newline-separated authorization-server discovery origins. Set `oauth.metadata_url` to the metadata URL reachable by the tunnel client, and `oauth.resource` to the exact resource advertised after tunnel rewriting. Match that audience on the authorization server and keep browser login reachable. Validate discovery and an authenticated call through the hosted client. The initializer generates the pinned tunnel client's configuration from TOML. [Tunnel configuration](https://github.com/openai/tunnel-client/blob/v0.0.22/docs/configuration.md)

## Enable full-text indexing

Set `enabled = true` in the `[index]` section of `config.toml`, then recreate MCP and the dashboard from `deploy/`:

```sh
docker compose up -d --force-recreate proton-mcp dashboard
```

Services load TOML at startup. Editing the bind-mounted file alone does not reload running processes, and `up -d` alone may not recreate them. Recreate other affected services when changing their settings; use the full stack for route or shared-network changes.

The background worker builds an encrypted, account-bound search cache through read-only IMAP. It uses the separately generated `index-key` in `guided-keys`, stores the database in `mail-index`, and publishes sanitized progress to `index-status` for the dashboard. The tunnel and dashboard cannot read the database or encryption key. The dashboard displays storage usage and capacity errors. Increase `index.max_database_bytes` and recreate MCP to resume after reaching the configured limit; no rebuild is needed.

To rebuild intentionally, increment `[index].rebuild_generation` and run `docker compose up -d --no-deps --force-recreate proton-mcp`. Repeated starts with the same generation retain progress. Never decrease the counter. This preserves Bridge, keys and send receipts.

Indexed body extraction has a larger internal bounded budget than interactive `mail_read`. Search reports incomplete or truncated coverage. [Database paths and contents](search-index.md#database-location-and-contents) · [Schema upgrades](search-index.md#schema-and-rebuilds) · [Rebuild procedure](search-index.md#recovery) · [Tool contract](mail-tools.md)

## Configuration and limits

The [complete example](../deploy/config.example.toml) lists every operator setting with its description and default. Authentication and route are active; optional values and section headers are commented out, including OAuth, proxy URLs, storage budgets, rate limits, monitoring and standalone inputs. Uncomment only the sections and keys needed for your setup. See [configuration ownership](configuration.md) for standalone operation and fixed state locations.

The server rejects unknown settings. Internal timeouts, buffer sizes, parser limits and generated-file paths are owned by the application.

## Persistent state

Keep the same Compose project name and volumes. `docker compose down -v` deletes the Bridge session and keychain (`bridge-home`), MCP credentials and keys (`guided-keys`), duplicate-send protection and optional event state (`send-receipts`).

[MCP Events](mcp-events.md) uses outbound HTTPS and stores encrypted subscriptions and pending metadata under `send-receipts/events`. Keep the separate `events-key` in `guided-keys`. Both routes use the same mounts.

Bridge republishes its connection settings in `guided-mail`. You can [rebuild the search index](#enable-full-text-indexing) in `mail-index` without touching the other volumes.

## Cold-restart test

Use an explicitly provisioned test account containing synthetic messages. Do not use a personal mailbox for automated acceptance.

1. Connect the account through the dashboard. Search, read an unread test message, and list its attachment metadata; verify it stays unread.
2. With indexing enabled, wait for a completed scan and search for body text, including encoded and HTML messages. Verify coverage, pagination and restart resume.
3. Run `docker compose down` without `-v`, then `docker compose up -d`. Confirm Bridge reuses its session, certificate binding and keychain, and MCP reuses its keys/index.
4. Repeat tool calls and verify unread status. Delete or move a synthetic message and confirm index reconciliation, then test the selected direct or hosted tunnel client.

Synthetic tests and Docker rendering do not establish live Proton login, persistence, full mailbox coverage, search throughput or hosted-client compatibility. Record the Bridge/image versions and actual acceptance results when provisioning a deployment.

## Troubleshooting

- Dashboard unavailable: check the configured host port, browser origin and dashboard container logs.
- MCP waiting for mailbox: connect or explicitly use the signed-in account in the dashboard.
- HTTP 401/403: check selected auth mode, token/owner/scope and Host/Origin allowlists.
- `mail_unavailable`: check Bridge status, certificate binding, resource limits and retry with backoff.
- `index_unavailable`: indexing is disabled, not ready or failed. Check index status; do not interpret this as no matching mail.
- If startup fails, check `docker compose ps` and service logs. Compare `config.toml` with the example. `docker compose config` validates the YAML only.

[Documentation index](README.md) · [Architecture](architecture.md) · [Authentication](authentication.md)
