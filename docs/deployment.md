# Deployment variants and recovery

Choose **one route** (`direct` or `tunnel`) and **one MCP authentication mode** (`oauth`, `static-token` or `none`). Every combination runs the same Rust MCP server and Proton Mail Bridge. The route selects the Compose overlay and listener. The mode selects how the MCP server handles callers. Proton login, verified IMAP STARTTLS and the four read-only tools apply to all six variants.

The [Compose files](../deploy/compose.yaml) and [sample app configuration](../deploy/config.example.toml) are in the repository. They can be rendered with Docker Compose now. Starting the stack requires images implementing the proposed MCP server and Bridge wrapper entrypoints. The Rust binary and those images are still planned.

## Choose a variant

| Route | `MCP_AUTH_MODE` | MCP client setup | Who can read the configured mailbox? |
|---|---|---|---|
| Direct | `oauth` | Use the direct HTTPS URL and OAuth. | The mailbox owner whose verified issuer and subject match and whose token grants `mail.read`. |
| Direct | `static-token` | Supply the MCP token as a bearer credential, e.g. through the Codex CLI. | A caller with the MCP token and network access. |
| Direct | `none` | Use a trusted local or access-controlled private route and select no authentication. | Every caller able to reach the listener. Keep this variant off public ingress. |
| Tunnel | `oauth` | Choose **Tunnel** and **OAuth** in the hosted connection flow. | The mailbox owner verified by the MCP server, among callers able to use the tunnel. |
| Tunnel | `static-token` | Choose **Tunnel** and **No authentication**. The tunnel client adds the MCP token on its local request. | Anyone permitted to invoke that connection acts through the same token. A direct local caller still needs the MCP token. |
| Tunnel | `none` | Choose **Tunnel** and **No authentication**. | Anyone permitted to invoke that connection, plus any process able to reach the private listener. There is no per-user identity at the MCP server. |

For a private, unshared homelab connection, `tunnel` + `none` has the fewest moving parts. Use `tunnel` + `oauth` if the Rust server must distinguish the mailbox owner from other people who can invoke the connection. For a local Codex client on a VPN, `direct` + `static-token` needs neither a tunnel nor an authorization server. The [authentication design](authentication.md) defines the request checks.

## Select the Compose files

Run these commands from `deploy/`. The base file defines `bridge`, `proton-mcp` and the Bridge volume. Select exactly one route overlay per stack. Both routes use the same Compose project name so its Bridge volume survives a route change.

| Overlay | Services | Network behavior |
|---|---|---|
| [compose.direct.yaml](../deploy/compose.direct.yaml) | `bridge`, `proton-mcp` | MCP listens on `0.0.0.0:8765` inside the shared namespace. Bridge owns the host mapping `127.0.0.1:8765:8765`. A reverse proxy on the host can provide remote HTTPS. |
| [compose.tunnel.yaml](../deploy/compose.tunnel.yaml) | `bridge`, `proton-mcp`, `tunnel-client` | All three share the Bridge network namespace. The tunnel client targets `http://127.0.0.1:8765/mcp`. MCP binds to loopback, all host ports are unpublished and the tunnel client polls OpenAI over outbound HTTPS. |

On the direct route, other containers attached to the same Docker network can also reach the MCP listener. Keep membership restricted when relying on network access alone. On the tunnel route, the tunnel client and Bridge can reach loopback, but their filesystem mounts are separate. Bridge's IMAP port stays private in both layouts. [Compose networking](https://docs.docker.com/compose/how-tos/networking/) · [Secure MCP Tunnel](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels)

With the image variables set, these commands render two examples. Substitute any mode from the table. Use `up -d --remove-orphans` in place of `config` to launch a provisioned deployment.

```sh
MCP_AUTH_MODE=static-token docker compose -f compose.yaml -f compose.direct.yaml config
MCP_AUTH_MODE=none docker compose -f compose.yaml -f compose.tunnel.yaml config
```

Set `BRIDGE_IMAGE` and `MCP_IMAGE` to pinned image references. For the tunnel overlay also set `TUNNEL_IMAGE` to a pinned release of `ghcr.io/openai/tunnel-client` and `TUNNEL_ID` to the tunnel ID from Platform. Set `OAUTH_TRUSTED_ORIGINS` for tunnel + OAuth to the exact additional discovery origins, including the authorization server origin (e.g. `https://auth.example.com`). Store these nonsecret selections in `deploy/.env` or export them before running Compose. A direct deployment requires no tunnel settings. [Tunnel image and release tags](https://github.com/openai/tunnel-client/blob/master/docs/deployment/docker.md)

## Provision the images and files

Target one x86-64 Linux host with Docker Compose and a paid Proton Mail account. Build the Rust binary with `cargo build --release --locked` in a multi-stage image. Its non-root entrypoint is `proton-mcp`. The base Compose file supplies `serve --config /etc/proton-mcp/config.toml --auth-mode <mode>`. The selected overlay supplies `PROTON_MCP_LISTEN_ADDR`. Build the Bridge wrapper around a pinned, signature-verified Linux package, a non-root home at `/home/bridge` and a supported headless keychain such as `pass` with GnuPG. Its entrypoint should accept `--cli` for bootstrap and otherwise start Bridge noninteractively. [Proton platform requirements](https://proton.me/support/operating-systems-supported-bridge) · [Bridge package verification](https://proton.me/support/verifying-bridge-package) · [Supported keychains](https://proton.me/support/bridge-for-linux)

Create `private/mcp/` and, for a tunnel deployment, `private/tunnel/` under `deploy/`. These directories are ignored by Git. Restrict their host permissions while allowing the respective container user to read its own files. The MCP server mounts only the first directory. The tunnel client mounts only the second. Provision just the inputs for the selected mode.

| Path under `deploy/` | When used | Contents |
|---|---|---|
| `private/mcp/config.toml` | All | Copy [config.example.toml](../deploy/config.example.toml). Set the stable mailbox owner identifier, Bridge address, expected TLS server name and file paths. |
| `private/mcp/bridge-client.toml`, `private/mcp/bridge-cert.pem` | All | Bridge-generated IMAP `username` and `password` as TOML strings, and the exported Bridge public certificate. |
| `private/mcp/reference-key` | All | Persistent random signing key for references and cursors. Restore it with the deployment to keep existing valid references usable. |
| `private/mcp/mcp-token` | Static-token mode | Raw, high-entropy MCP token. Configure the direct MCP client with the same value or provision the tunnel header below. |
| `[oauth]` in `private/mcp/config.toml` | OAuth mode | Trusted issuer, allowed subject, expected resource/audience and protected-resource metadata URL for this route. |
| `private/tunnel/runtime-key` | All tunnel variants | Restricted OpenAI tunnel runtime key used to poll OpenAI. It grants no IMAP or MCP permissions. |
| `private/tunnel/mcp-authorization` | Tunnel + static-token only | The complete HTTP header value `Bearer <MCP token>`. Use the same token as the raw server-side file. Rotate both files together. |
| Docker volume `bridge-home` | All | Bridge's configuration, Linux keychain and encrypted mail cache. Only Bridge mounts it. Protect its backups and required keychain unlock material. |

## Direct route setup

Point local clients at the host's loopback mapping. For a remote client, use a reverse proxy with an appropriate network access policy and HTTPS. Forward `/mcp` to `127.0.0.1:8765`. In OAuth mode also forward the protected-resource metadata path, use the public MCP endpoint as `oauth.resource`, and register the correct redirect URI with the authorization server. In no-auth mode, every process with a route to MCP can call the four mail tools. A proxy exposed to the internet needs its own access control in this variant. [Direct Codex connection](codex-plugin.md#direct-connection-for-the-private-pilot)

## Secure MCP Tunnel setup

1. Create a tunnel in [Platform tunnel settings](https://platform.openai.com/settings/organization/tunnels) and associate only the intended Platform organization and ChatGPT workspace. Creation requires Tunnels **Read + Manage**. Running the tunnel client or selecting a tunnel requires **Read + Use**. Plugin invocation also follows workspace permissions.
2. Supply the tunnel settings and runtime key described above. Allow outbound HTTPS to `api.openai.com:443` by default. The official image starts `tunnel-client run`. Compose selects the checked-in tunnel settings matching `MCP_AUTH_MODE`.
3. With the tunnel client running, use **Add custom MCP server → Connection → Tunnel** and select the tunnel ID. Choose the authentication setting in the variant table. The loopback URL is used only by the tunnel client. A private tunnel connection supports personal/workspace use. Public plugin submission requires a reachable public HTTPS MCP endpoint. [OpenAI setup and permissions](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels) · [Custom MCP server authentication choices](https://developers.openai.com/api/docs/guides/custom-mcp-server)

| Tunnel settings | Behavior to verify |
|---|---|
| [none.env](../deploy/tunnel/none.env) | Disable OAuth discovery and forward ordinary MCP requests without a credential. The MCP server applies its configured mailbox and read-only policy. |
| [static-token.env](../deploy/tunnel/static-token.env) | Disable OAuth discovery. Load a static `Authorization` header from the mounted file on the local MCP hop. The OpenAI control plane receives the separate tunnel runtime key. A forwarded client authorization header takes precedence, so use **No authentication** on the hosted connection for this variant. |
| [oauth.env](../deploy/tunnel/oauth.env) | Enable OAuth discovery and trust the configured authorization server origin. Forward the mailbox owner's bearer token. Set `oauth.metadata_url` to the protected-resource metadata URL reachable by the tunnel client (e.g. on its loopback MCP origin). For `oauth.resource`, use the exact resource advertised to the hosted client after tunnel rewriting. Configure that audience on the authorization server and validate it in Rust. The browser still needs a route to the authorization server's login page. |

Use the installed tunnel client's diagnostics to verify discovery, the advertised resource, token audience and an authenticated call. If OAuth token or registration endpoints are private, configure the tunnel client's documented OAuth forwarding options as needed. [Tunnel client configuration](https://github.com/openai/tunnel-client/blob/master/docs/configuration.md) · [Connector request flow](https://github.com/openai/tunnel-client/blob/master/docs/connectors.md)

## First login and switching variants

1. Select the auth mode and set both core image variables. Before starting the daemon, run `docker compose -f compose.yaml run --rm --no-deps bridge --cli` from `deploy/`. Complete Proton login and 2FA, obtain the Bridge credential and export the public certificate. Use the same Bridge volume and keychain for the subsequent service startup.
2. Prepare the private files and render the selected route. Launch it, allow initial synchronization, and use the read-only tools with a test mailbox. [Bridge CLI](https://proton.me/support/bridge-cli-guide) · [Cache and certificate export](https://proton.me/support/comprehensive-guide-to-bridge-settings)
3. To change route or auth mode, stop the old selection with `down --remove-orphans` using its original environment and files. Keep the volume (omit `-v`). Reconfigure the client connection, prepare only the new mode's secrets and start the new selection. Stopping first removes any old direct port mapping or tunnel client before a less restrictive auth mode starts. For a Bridge container replacement, recreate the services sharing its namespace.

## Cold-restart test

From the intended MCP client, search for a known unread message with a non-ASCII subject and a PDF attachment. Read its text, list its attachments and verify in Proton Mail that it remains unread. Repeat after a cold keychain start with the Bridge volume retained. Check the selected variant separately:

- **Direct:** the host mapping is loopback-only, and the tunnel client is absent. Check access from both sides of any proxy or VPN boundary.
- **Tunnel:** no host ports are published. Confirm polling/readiness and complete a real tool call through the selected workspace. Stopping the tunnel client should stop remote calls.
- **OAuth:** an expired token yields 401. A valid token with the wrong owner or insufficient scope yields 403 before IMAP access.
- **Static token:** a local MCP call without the token yields 401. For the tunneled variant, the hosted call succeeds using the header file.
- **No auth:** a request without a credential succeeds from the intended route and exposes only the four read-only tools. Confirm that unintended users or networks cannot reach that route.

If discovery works but reads return `mail_unavailable`, check Bridge startup, keychain unlock, initial sync, TLS trust and the Bridge credential. If the hosted client cannot discover tools, check the tunnel's workspace association, runtime-key permissions, polling and chosen auth mode. A `stale_reference` after resync requires a fresh search.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Codex plugin](codex-plugin.md)
