# Deployment variants and recovery

**Setup path:** [choose a variant](#choose-a-variant) → [prepare Bridge and credentials](#quickstart) → [start the selected route](#3-start-your-route) → [connect your client](#4-connect-and-verify). The quickstart covers all six combinations; the sections after it provide the operational details.

Choose **one route** (`direct` or `tunnel`) and **one MCP authentication mode** (`oauth`, `static-token` or `none`). Every combination runs the same Rust MCP server and Proton Mail Bridge. The route selects the Compose overlay and listener. The mode selects how the MCP server handles callers. Proton login, verified IMAP STARTTLS and the four read-only tools apply to all six variants.

The [Compose files](../deploy/compose.yaml), [sample app configuration](../deploy/config.example.toml) and [server Dockerfile](../Dockerfile) are in the repository. This quickstart builds the MCP image locally. The repository also builds a [Bridge wrapper image](bridge-image.md) from Proton's signed Linux package. After the first successful image release, you can instead [use the published GHCR images](ci-releases.md#use-a-published-image). You provision the account, secrets and optional tunnel. Automated synthetic tests and Compose rendering do not replace the [live acceptance test](#cold-restart-test).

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

## Quickstart

### Before you start

You need an x86-64 Linux host with Docker Compose and a paid Proton Mail account. **Both the MCP server and Bridge images are built from this repository.** Bridge uses Proton's pinned amd64 package; other architectures require amd64 emulation. See [Bridge image details](bridge-image.md) for persistence and upgrades.

OAuth additionally needs an authorization server. The tunnel route additionally needs a Platform tunnel and its runtime key; Compose uses the pinned official tunnel-client image. Choose these using the variant table above before starting. This walkthrough is for a new deployment; for an existing stack, follow [switching variants](#first-login-and-switching-variants).

### 1. Build the server and prepare Bridge

From the repository root:

```sh
cd deploy
test -f .env || cp .env.example .env
# Edit MCP_AUTH_MODE in .env before building.
docker compose -f compose.yaml build
```

**All remaining commands run from `deploy/`.** In `.env`, keep `BRIDGE_IMAGE=proton-bridge:local` and `MCP_IMAGE=proton-mcp:local`. Set `MCP_AUTH_MODE` to one of `none`, `static-token` or `oauth`; the example selects `static-token`.

Sign in to Bridge:

```sh
docker compose -f compose.yaml run --rm --no-deps bridge --cli
```

At the Bridge prompt, run `login` and complete sign-in and 2FA. Run `info` to find the **IMAP username, Bridge-generated password and IMAP port**. A new Bridge configuration uses STARTTLS; if `info` shows SSL, run `imap-security` and confirm the switch. Run `updates autoupdates disable` and confirm, so upgrades follow the pinned container image. Run `cert export`, enter `/home/bridge/export` when prompted, then run `quit`. The Bridge volume retains your session, keychain and certificate across startup and restarts. [Bridge CLI](https://proton.me/support/bridge-cli-guide) · [Bridge settings](https://proton.me/support/comprehensive-guide-to-bridge-settings)

### 2. Save the configuration and credentials

```sh
umask 077
mkdir -p private/mcp
test -f private/mcp/config.toml || cp config.example.toml private/mcp/config.toml
test -f private/mcp/reference-key || openssl rand -hex 32 > private/mcp/reference-key
```

Copy only the exported **public certificate** out of the stopped Bridge volume:

```sh
docker compose -f compose.yaml run --rm --no-deps -T bridge --export-cert > private/mcp/bridge-cert.pem
```

Bridge's private key stays in its own volume. Create `private/mcp/bridge-client.toml` in your editor:

```toml
username = 'YOUR_BRIDGE_IMAP_USERNAME'
password = 'YOUR_BRIDGE_IMAP_PASSWORD'
```

Use the credential from Bridge, not your Proton account password. These are TOML literal strings; if a value contains a single quote, use an appropriately escaped TOML double-quoted string.

In `private/mcp/config.toml`, check the Bridge IMAP port (`1143` in the example). Keep the `/etc/proton-mcp/…` paths: these are paths **inside the container**. You can leave `mailbox_owner = "personal"`. The example TLS name `127.0.0.1` matches Bridge's generated certificate.

Complete only the row for your chosen authentication mode:

| `MCP_AUTH_MODE` | Additional setup |
|---|---|
| `none` | No MCP credential. Everyone with access to the endpoint can read the mailbox. |
| `static-token` | Generate `private/mcp/mcp-token` with the command below. Keep the example's `[static_token]` section. |
| `oauth` | Fill `[oauth]`: trusted `issuer`, allowed `subject`, exact MCP `resource`/audience and `metadata_url`. Configure your authorization server to issue signed access tokens for this resource with `mail.read` and support your client's login flow. See [OAuth setup](authentication.md#oauth-mode), then apply the route-specific settings in step 3. |

Unused auth sections can remain in the example; their credential files are not read. For **static-token only**:

```sh
test -f private/mcp/mcp-token || openssl rand -hex 32 > private/mcp/mcp-token
```

Give the MCP container's group read access to its completed files (Linux host):

```sh
sudo chgrp -R 10001 private/mcp
chmod 750 private/mcp
chmod 640 private/mcp/*
```

This keeps ownership with your host user and allows container UID/GID `10001:10001` to read the bind mount. With rootless Docker or user-namespace remapping, use an equivalent ACL or ownership mapping for the container's mapped user.

### 3. Start your route

#### Direct: none, static-token or OAuth

The local MCP URL is `http://127.0.0.1:8765/mcp`. For remote clients, first configure an HTTPS reverse proxy and add its public hostname to `allowed_hosts` in `config.toml`. For OAuth, also forward the discovery path and set `oauth.resource` and `oauth.metadata_url` to the public URLs. [Direct route details](#direct-route-setup)

```sh
docker compose -f compose.yaml -f compose.direct.yaml config --quiet
docker compose -f compose.yaml -f compose.direct.yaml up -d
```

#### Tunnel: none, static-token or OAuth

Create your Platform tunnel following [tunnel setup](#secure-mcp-tunnel-setup). Set `TUNNEL_ID` in `.env`; the tunnel image is already pinned in Compose. Then prepare the tunnel's secret directory:

```sh
mkdir -p private/tunnel
chmod 700 private/tunnel
```

Save the runtime key in `private/tunnel/runtime-key` using your editor. Complete the extra setup for your mode:

| Mode | Additional tunnel setup |
|---|---|
| `none` | None. |
| `static-token` | Create the local authorization header file with the command below. |
| `oauth` | Set `OAUTH_TRUSTED_ORIGINS` in `.env`. Configure the resource audience and discovery URL for the hosted route using the [tunnel OAuth settings](#secure-mcp-tunnel-setup). The authorization server's browser login must be reachable. |

For **tunnel + static-token only**:

```sh
{ printf 'Bearer '; tr -d '\r\n' < private/mcp/mcp-token; printf '\n'; } > private/tunnel/mcp-authorization
```

Allow the user of your chosen tunnel image to read `private/tunnel/` and its files, using restrictive ownership/group permissions or an ACL. Its UID depends on the image; the MCP server's `10001` is not necessarily correct for it.

```sh
docker compose -f compose.yaml -f compose.tunnel.yaml config --quiet
docker compose -f compose.yaml -f compose.tunnel.yaml up -d
```

### 4. Connect and verify

Use the row for your exact variant:

| Variant | Client connection |
|---|---|
| Direct + none | Connect to your MCP URL without a bearer token. Keep the route private or access-controlled. |
| Direct + static-token | Connect to your MCP URL with the token from `private/mcp/mcp-token`. See the CLI example below. |
| Direct + OAuth | Connect to the public HTTPS MCP URL and complete OAuth login as the configured owner. |
| Tunnel + none | Select **Tunnel**, your tunnel ID, and **No authentication** in the hosted connection flow. |
| Tunnel + static-token | Select **Tunnel**, your tunnel ID, and **No authentication**. The tunnel client supplies the local MCP token from the header file. |
| Tunnel + OAuth | Select **Tunnel**, your tunnel ID, and **OAuth**; complete the owner login. |

For **direct + static-token**, with Codex CLI running on the deployment host:

```sh
export PROTON_MCP_TOKEN="$(cat private/mcp/mcp-token)"
codex mcp add proton --url http://127.0.0.1:8765/mcp \
  --bearer-token-env-var PROTON_MCP_TOKEN
codex
```

If `proton` is already registered, update that connection instead of adding it again. For a remote Codex process, use the public HTTPS URL and make the same token available in that process's environment. An already-running desktop app does not inherit an export from this terminal. More client options are in the [Codex plugin guide](codex-plugin.md).

Ask the connected client: **“Use Proton to list my folders, then show the five newest messages in Inbox.”** A successful mail call verifies the connection through to Bridge. On the direct route, `curl --fail http://127.0.0.1:8765/healthz` returns `ok` when the MCP process is running, but does not check Bridge. Allow Bridge's initial synchronization to finish before investigating missing mail.

If the call fails, check [troubleshooting](#troubleshooting). After the first successful query, perform the [cold-restart test](#cold-restart-test) with a provisioned test account. Synthetic tests and Compose rendering do not establish live deployment compatibility.

## Select the Compose files

Run these commands from `deploy/`. The base file defines `bridge`, `proton-mcp` and the Bridge volume. Select exactly one route overlay per stack. Both routes use the same Compose project name so its Bridge volume survives a route change.

| Overlay | Services | Network behavior |
|---|---|---|
| [compose.direct.yaml](../deploy/compose.direct.yaml) | `bridge`, `proton-mcp` | MCP listens on `0.0.0.0:8765` inside the shared namespace. Bridge owns the host mapping `127.0.0.1:8765:8765`. A reverse proxy on the host can provide remote HTTPS. |
| [compose.tunnel.yaml](../deploy/compose.tunnel.yaml) | `bridge`, `proton-mcp`, `tunnel-client` | All three share the Bridge network namespace. The tunnel client targets `http://127.0.0.1:8765/mcp`. MCP binds to loopback, all host ports are unpublished and the tunnel client polls OpenAI over outbound HTTPS. |

On the direct route, other containers attached to the same Docker network can also reach the MCP listener. Keep membership restricted when relying on network access alone. On the tunnel route, the tunnel client and Bridge can reach loopback, but their filesystem mounts are separate. Bridge's IMAP port stays private in both layouts. [Compose networking](https://docs.docker.com/compose/how-tos/networking/) · [Secure MCP Tunnel](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels)

With both local images built, these commands render two examples. Substitute any mode from the table. Use `up -d --remove-orphans` in place of `config` to launch a provisioned deployment.

```sh
MCP_AUTH_MODE=static-token docker compose -f compose.yaml -f compose.direct.yaml config
MCP_AUTH_MODE=none docker compose -f compose.yaml -f compose.tunnel.yaml config
```

The defaults are locally built `proton-bridge:local` and `proton-mcp:local`. Run `docker compose -f compose.yaml build` to build both. You can override `BRIDGE_IMAGE` and `MCP_IMAGE` with the [independently versioned GHCR images](ci-releases.md#use-a-published-image) or images published to your own registry. Pin deployed images by digest.

The tunnel overlay defaults to `ghcr.io/openai/tunnel-client:v0.0.22@sha256:0a7c53089d4e098c0739ad2ea379130d447a4109d8b8f3124c9efbc8ab59dfb9`. This pins the multi-architecture image index for [v0.0.22](https://github.com/openai/tunnel-client/releases/tag/v0.0.22), the latest stable release verified on 2026-12-03. `TUNNEL_IMAGE` is an optional override; keep an exact release and digest when changing it. For upgrades, verify the new release's registry digest and update both [compose.tunnel.yaml](../deploy/compose.tunnel.yaml) and [`.env.example`](../deploy/.env.example), then run `python3 deploy/check.py` from the repository root and verify the hosted connection on a provisioned deployment. [Tunnel image and release tags](https://github.com/openai/tunnel-client/blob/master/docs/deployment/docker.md)

Set `TUNNEL_ID` to the tunnel ID from Platform. Set `OAUTH_TRUSTED_ORIGINS` for tunnel + OAuth to the exact additional discovery origins, including the authorization server origin (e.g. `https://auth.example.com`). Copy [`.env.example`](../deploy/.env.example) to `deploy/.env`, or export these nonsecret selections before running Compose. A direct deployment requires no tunnel settings.

## Provision the images and files

Target one x86-64 Linux host with Docker Compose and a paid Proton Mail account. From the repository root, build the server with `docker build -t proton-mcp:local .`. The multi-stage Dockerfile runs `cargo build --release --locked` and installs the binary into a Debian image as UID/GID `10001:10001`. Its entrypoint is `proton-mcp`. The base Compose file supplies `serve --config /etc/proton-mcp/config.toml --auth-mode <mode>`. The selected overlay supplies `PROTON_MCP_LISTEN_ADDR`. The [Bridge Dockerfile](../deploy/bridge/Dockerfile) installs a pinned, signature-verified Proton package. Its wrapper runs as UID/GID `10002:10002`, initializes `pass` with GnuPG in `/home/bridge`, accepts `--cli` for bootstrap and otherwise starts Bridge noninteractively. [Bridge image maintenance and backup](bridge-image.md) [Proton platform requirements](https://proton.me/support/operating-systems-supported-bridge) · [Bridge package verification](https://proton.me/support/verifying-bridge-package) · [Supported keychains](https://proton.me/support/bridge-for-linux)

Create `private/mcp/` and, for a tunnel deployment, `private/tunnel/` under `deploy/`. These directories are ignored by Git. Restrict host permissions while allowing server UID/GID `10001:10001` to read `private/mcp/` and the tunnel image's user to read `private/tunnel/`. Mounts are read-only and the server filesystem is read-only. Files owned by your host user with mode `0600` will need an appropriate owner, group or ACL for the container user. The MCP server mounts only the first directory. The tunnel client mounts only the second. Provision just the inputs for the selected mode.

| Path under `deploy/` | When used | Contents |
|---|---|---|
| `private/mcp/config.toml` | All | Copy [config.example.toml](../deploy/config.example.toml). Set the stable mailbox owner identifier, Bridge address, expected TLS server name and file paths. |
| `private/mcp/bridge-client.toml`, `private/mcp/bridge-cert.pem` | All | Bridge-generated IMAP `username` and `password` as TOML strings, and the exported Bridge public certificate. |
| `private/mcp/reference-key` | All | Persistent random signing key for references and cursors, 32–4,096 raw bytes. Restore it with the deployment to keep existing valid references usable. |
| `private/mcp/mcp-token` | Static-token mode | Raw, high-entropy MCP token, at least 32 ASCII bearer characters (generate with `openssl rand -hex 32`). Configure the direct MCP client with the same value or provision the tunnel header below. |
| `[oauth]` in `private/mcp/config.toml` | OAuth mode | Trusted issuer, allowed subject, expected resource/audience and protected-resource metadata URL for this route. |
| `private/tunnel/runtime-key` | All tunnel variants | Restricted OpenAI tunnel runtime key used to poll OpenAI. It grants no IMAP or MCP permissions. |
| `private/tunnel/mcp-authorization` | Tunnel + static-token only | The complete HTTP header value `Bearer <MCP token>`. Use the same token as the raw server-side file. Rotate both files together. |
| Docker volume `bridge-home` | All | Bridge's configuration, Linux keychain and encrypted mail cache. Only Bridge mounts it. Protect its backups and required keychain unlock material. |

Before launch, from `deploy/`:

```sh
umask 077
mkdir -p private/mcp
cp config.example.toml private/mcp/config.toml
# Fill bridge-client.toml and export bridge-cert.pem from Bridge.
openssl rand -hex 32 > private/mcp/reference-key
openssl rand -hex 32 > private/mcp/mcp-token
```

Edit `config.toml` for the Bridge certificate name and the selected auth mode. The example uses `127.0.0.1`, which is the IP subject alternative name in Bridge-generated certificates; do not substitute `localhost` unless your exported certificate includes it. The adapter pins the exported server certificate. When Bridge regenerates its certificate, export the new public certificate, replace `bridge-cert.pem` and restart the MCP server. Generate keys only when provisioning a new deployment; overwriting the reference key invalidates every existing reference and cursor. After setting the image variables and file permissions, run the selected Compose command with `up -d --remove-orphans`.

To run the binary without Docker, use `cargo build --release --locked`, change the configuration's file paths to host paths, then run:

```sh
PROTON_MCP_LISTEN_ADDR=127.0.0.1:8765 target/release/proton-mcp \
  serve --config /path/to/config.toml --auth-mode static-token
```

## Direct route setup

Point local clients at `http://127.0.0.1:8765/mcp`. Set `allowed_hosts` in `config.toml` to the hostnames clients or the proxy present, including the public name if the proxy preserves `Host`. The default allows only `localhost`, `127.0.0.1` and `::1`. Browser requests carrying `Origin` are rejected by default; list any intended browser origins explicitly in `allowed_origins`, including scheme and an explicit port, even `:443` or `:80`. Requests without `Origin`, such as ordinary MCP clients, do not need an origin entry. For a remote client, use a reverse proxy with an appropriate network access policy and HTTPS. Forward `/mcp` to `127.0.0.1:8765`. In OAuth mode also forward the protected-resource metadata path, use the public MCP endpoint as `oauth.resource`, and register the correct redirect URI with the authorization server. In no-auth mode, every process with a route to MCP can call the four mail tools. A proxy exposed to the internet needs its own access control in this variant. [Direct Codex connection](codex-plugin.md#direct-connection-for-the-private-pilot)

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

1. Select the auth mode and build both images. Before starting the daemon, run `docker compose -f compose.yaml run --rm --no-deps bridge --cli` from `deploy/`. Use `login`, `info`, and `cert export` (directory `/home/bridge/export`), then `quit`, as in the quickstart. Retrieve the public certificate with the wrapper's `--export-cert` command. Use the same Bridge volume and keychain for the subsequent service startup.
2. Prepare the private files and render the selected route. Launch it, allow initial synchronization, and use the read-only tools with a test mailbox. [Bridge CLI](https://proton.me/support/bridge-cli-guide) · [Cache and certificate export](https://proton.me/support/comprehensive-guide-to-bridge-settings)
3. To change route or auth mode, stop the old selection with `down --remove-orphans` using its original environment and files. Keep the volume (omit `-v`). Reconfigure the client connection, prepare only the new mode's secrets and start the new selection. Stopping first removes any old direct port mapping or tunnel client before a less restrictive auth mode starts. For a Bridge container replacement, recreate the services sharing its namespace.

## Cold-restart test

This requires an explicitly provisioned test account and a running deployment; it is not run by CI. From the intended MCP client, search for a known unread message with a non-ASCII subject and a PDF attachment. Read its text, list its attachments and verify in Proton Mail that it remains unread. Repeat after a cold keychain start with the Bridge volume retained. Check the selected variant separately:

- **Direct:** the host mapping is loopback-only, and the tunnel client is absent. Check access from both sides of any proxy or VPN boundary.
- **Tunnel:** no host ports are published. Confirm polling/readiness and complete a real tool call through the selected workspace. Stopping the tunnel client should stop remote calls.
- **OAuth:** an expired token yields 401. A valid token with the wrong owner or insufficient scope yields 403 before IMAP access.
- **Static token:** a local MCP call without the token yields 401. For the tunneled variant, the hosted call succeeds using the header file.
- **No auth:** a request without a credential succeeds from the intended route and exposes only the four read-only tools. Confirm that unintended users or networks cannot reach that route.

## Troubleshooting

| Symptom | Check |
|---|---|
| Compose reports a missing required variable | Set `MCP_AUTH_MODE`; tunnel variants also need `TUNNEL_ID`, and tunnel + OAuth needs `OAUTH_TRUSTED_ORIGINS`. The tunnel image has a pinned default. |
| MCP cannot read a configuration or secret file | Check the bind-mount path and permissions for UID/GID `10001:10001`. |
| HTTP 401 | Check the MCP token, or OAuth token expiry, issuer and resource audience. |
| HTTP 403 | Check the OAuth owner/scope and HTTP Host/Origin allowlists. |
| Tools return `mail_unavailable` | Check Bridge startup, keychain unlock, initial sync, IMAP port, STARTTLS, certificate pin and Bridge credential. |
| Hosted client cannot discover tools | Check the tunnel's workspace association, runtime-key permissions, polling and selected auth mode. |
| `stale_reference` after resync | Run a fresh search and use its new reference. |

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Codex plugin](codex-plugin.md)
