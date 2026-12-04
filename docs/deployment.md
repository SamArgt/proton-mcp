# Deployment

Start the containers, open the dashboard and connect your Proton account. The application manages the Bridge credential, public certificate and persistent MCP keys.

## Quickstart

Requires Docker Compose 2.24.4+, a paid Proton Mail account and Linux containers. Bridge runs as x86-64; ARM hosts need amd64 emulation. For local development, run Docker on your laptop (for example, Docker Desktop on macOS). Its published ports are accessible through your laptop's loopback interface without SSH or a reverse proxy. From the repository root, build and start the stack.

```sh
cd deploy
test -f .env || cp .env.example .env
docker compose build bridge proton-mcp
docker compose up -d
```

The example `.env` selects **direct + static-token**. For an existing `.env`, use `COMPOSE_FILE=compose.yaml:compose.direct.yaml` and `MCP_AUTH_MODE=static-token`. The dashboard is included in the base Compose file; remove its former overlay from existing `COMPOSE_FILE` settings when upgrading. Released image digests can replace the local build. [Image releases](ci-releases.md#use-a-published-image)

1. Open [the dashboard](http://127.0.0.1:8766) in your laptop's browser. Use this exact address with the default configuration; `localhost` is a different browser origin.
2. Choose **Connect Proton Mail** and complete any authenticator-code or mailbox-password prompt. For an existing connected account, choose **Use signed-in account**.
3. Open **Connect an MCP client** and follow its instructions. In static-token mode, use **Copy** to copy the masked MCP token or **Reveal** to view it, then enter it in your client's bearer-token setting. Call `mail_list_folders` from that client to verify mailbox access.

The dashboard stays available through sign-out and Bridge or MCP outages. Reconnect uses the original account. Supported sign-in methods and current limitations are described in [Account dashboard](guided-setup.md).

## Choose a variant

Select one route in `deploy/.env`. The base Compose file defines Bridge, MCP, the dashboard and their persistent volumes. Add exactly one route overlay to select MCP exposure.

| Route | `COMPOSE_FILE` | MCP exposure |
|---|---|---|
| Direct | `compose.yaml:compose.direct.yaml` | Host loopback port 8765, with HTTPS proxy access when configured. |
| Tunnel | `compose.yaml:compose.tunnel.yaml` | Private loopback inside Bridge’s network namespace, reached by outbound tunnel polling. |

Set `MCP_AUTH_MODE` to match the client connection.

| Mode | Direct client | Tunnel client | Mailbox access |
|---|---|---|---|
| `static-token` | Present the generated MCP token. | Choose **No authentication**. The tunnel injects the local MCP token. | Callers with the token or permission to invoke the tunnel connection. |
| `oauth` | Complete OAuth. | Choose **OAuth**. | The configured mailbox owner with `mail.read`. |
| `none` | Choose no authentication. | Choose **No authentication**. | Everyone with access to the selected route. |

OAuth, public HTTPS and tunnel configuration are deployment settings. Proton sign-in and status are managed in the dashboard. [Authentication](authentication.md) · [Client configuration](codex-plugin.md)

### Direct route setup

Local clients use `http://127.0.0.1:8765/mcp`. For remote clients, configure an HTTPS proxy forwarding `/mcp` to host loopback port 8765. In no-auth mode, the proxy must restrict access to the intended callers.

For custom settings, copy `deploy/config.example.toml` to `deploy/private/mcp/config.toml`, make it readable by container UID 10001, and set `DASHBOARD_CONFIG=./private/mcp/config.toml` in `.env`. Add the public hostname to `allowed_hosts`. For browser MCP clients, `allowed_origins` entries require the scheme and explicit port, including `:443`. The helper supplies the Bridge connection settings. Keep the example’s key paths under `/etc/proton-mcp`.

For OAuth, configure an authorization server and fill `[oauth]` with its issuer, allowed subject, exact resource audience and discovery URL. Forward the discovery path through the proxy and register the client’s redirect URI. [OAuth contract](authentication.md#oauth-mode)

### Secure MCP Tunnel setup

1. Create a Platform tunnel for the intended organization and workspace. Set `TUNNEL_ID` in `.env` and save its restricted runtime key in `deploy/private/tunnel/runtime-key`. For OAuth, complete the OAuth settings below before starting. Permit outbound HTTPS to `api.openai.com:443`. [Platform tunnel settings](https://platform.openai.com/settings/organization/tunnels) · [Tunnel permissions](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels)
2. From `deploy/`, run `docker compose up -d bridge proton-mcp dashboard` and connect Proton in the dashboard.
3. For static-token, create the header file below. Give the tunnel image’s user read access to `private/tunnel/`, then run `docker compose up -d`. In the hosted client, select **Connection → Tunnel**, the tunnel ID and the authentication option from the table above.

For **static-token**, supply the tunnel’s local authorization header from the generated MCP token. Run from `deploy/`.

```sh
umask 077
mkdir -p private/tunnel
token="$(docker compose exec -T proton-mcp cat /etc/proton-mcp/mcp-token)" &&
    test -n "$token" && printf 'Bearer %s\n' "$token" > private/tunnel/mcp-authorization
unset token
```

For **OAuth**, use a custom configuration as described above. Set `OAUTH_TRUSTED_ORIGINS` to the authorization server’s discovery origins. Set `oauth.metadata_url` to the metadata URL reachable by the tunnel client, and `oauth.resource` to the exact resource advertised after tunnel rewriting. Match that audience on the authorization server and keep its browser login reachable. Validate discovery and an authenticated call through the hosted client. [Tunnel configuration](https://github.com/openai/tunnel-client/blob/master/docs/configuration.md)

## Recovery and backups

| Situation | Action |
|---|---|
| Signed out | Reconnect in the dashboard. Normal container restarts reuse the saved session. |
| Bridge credential or port changed | MCP restarts automatically. Retry when the endpoint shows **Reachable**. |
| Account or certificate mismatch | Restore matching volumes from backup. A deliberately new identity uses a separate Compose project and new client registration. |
| Upgrade or change route/auth mode | Run `docker compose down` with the old settings, update the image/configuration and run `docker compose up -d`. Retain the volumes. Recreate Bridge, MCP and tunnel together because they share a network namespace. |

Stop the stack before backing up these volumes, preserving ownership and permissions.

| Volume | Contents |
|---|---|
| `bridge-home` | Proton session, keychain, cache, private certificate key and owner binding. |
| `guided-mail` | Published IMAP credential and public certificate. |
| `guided-keys` | Reference key and optional MCP token. |

Also save custom configuration and tunnel secrets. `dashboard-control` holds a disposable socket. `docker compose down -v` deletes persistent volumes.

`dashboard-token` holds only a derived static-token copy and needs no separate backup. MCP recreates it from the configured persistent token on startup; the dashboard mounts it read-only. When upgrading to token controls, rebuild/pull the MCP image and recreate both MCP and dashboard with the updated Compose file so this volume is mounted. A token-unavailable message can mean MCP has not started successfully yet. The dashboard never mounts the reference-key volume.

## Troubleshooting

| Symptom | Check |
|---|---|
| Dashboard unavailable | `dashboard` container status, port 8766 and the configured browser origin. |
| Bridge unavailable or MCP waiting | Bridge container status and dashboard account state. |
| HTTP 401 / 403 | Client authentication, owner/scope and Host/Origin settings. |
| `mail_unavailable` | Dashboard account and sync status. Retry after reconnect or synchronization. |
| Hosted client cannot discover tools | Tunnel runtime key, workspace association, polling and auth mode. |
| `stale_reference` | Run a fresh search. |

## Cold-restart test

Maintainer acceptance requires an explicitly provisioned test account and the intended MCP client.

- Sign in through the dashboard, complete TOTP, sign out, verify mail access fails, and reconnect to the same account.
- Close the browser and restart the dashboard. Verify MCP can still list folders.
- Read a known unread message with a non-ASCII subject and PDF attachment. Verify text, attachment metadata and unread preservation before and after a cold stack restart with volumes retained.
- Check the selected route’s exposure and authentication. OAuth rejects expired tokens with 401 and the wrong owner/scope with 403. Static-token rejects missing tokens. No-auth access stays within the intended route. Stopping the tunnel stops hosted calls.

Live Proton login, cold-restart persistence and hosted-client compatibility require a provisioned deployment alongside the automated checks.

[Documentation index](README.md) · [Architecture](architecture.md) · [Codex plugin](codex-plugin.md)
