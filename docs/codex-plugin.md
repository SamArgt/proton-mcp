# Connect Codex or ChatGPT to Proton Mail

Deploy with [Docker Compose](deployment-compose.md#quickstart) or [Kubernetes](deployment-kubernetes.md#quickstart). Sign in to Proton in the private dashboard and open **Connect an MCP client**. Check the route and authentication mode before choosing a connection below.

| Where you use mail | How to connect |
|---|---|
| Codex on the deployment host or with a Kubernetes port-forward | [Direct](#direct-connection) to `http://127.0.0.1:8765/mcp`. The quickstart uses a [static token](#static-token). |
| Codex on another machine | [Direct](#direct-connection) to a reachable HTTPS URL over your LAN, VPN or the internet. |
| ChatGPT with a public HTTPS endpoint | [Add a custom MCP server](#connect-chatgpt) using the full URL and OAuth. |
| ChatGPT or a supported Codex client with a private server | [Secure MCP Tunnel](#secure-mcp-tunnel) using a private registered connection. |

The MCP server supplies the mail tools. The optional [Codex plugin](#install-the-optional-codex-skills) adds workflow instructions. Installing it alone gives no mailbox access. Each client needs its own connection.

## Direct connection

Run the commands on the machine where Codex runs. Choose one URL and one authentication method matching `auth_mode` in the deployment's TOML. These examples use the server name `proton`.

The Codex CLI, IDE extension and ChatGPT desktop app share [MCP configuration](https://developers.openai.com/codex/mcp/) when using the same Codex host. For ChatGPT on the web, follow [Connect ChatGPT](#connect-chatgpt) instead.

- **Local** — Use the following default with Compose. With Kubernetes, keep the [MCP Service port-forward](deployment-kubernetes.md#quickstart) running. The dashboard on port 8766 is for administration only.

  ```sh
  PROTON_MCP_URL=http://127.0.0.1:8765/mcp
  ```

- **Remote** — Replace the example hostname with your own. Forward `/mcp` over HTTPS, add the hostname to `allowed_hosts` and set `dashboard.mcp_url` to the client-facing URL. Keep the dashboard and Bridge private. See [Compose proxy settings](deployment-compose.md#direct-route-setup) or [Kubernetes exposure](deployment-kubernetes.md#services-and-operator-managed-exposure).

  ```sh
  PROTON_MCP_URL=https://proton.example.com/mcp
  ```

### Static token

Select **Copy token** in the dashboard. Supply the value through your secret manager or enter it at the hidden prompt below in Bash or Zsh. Paste only the token, without a `Bearer` prefix.

```sh
printf 'MCP token: '
read -rs PROTON_MCP_TOKEN
printf '\n'
export PROTON_MCP_TOKEN
codex mcp add proton --url "$PROTON_MCP_URL" --bearer-token-env-var PROTON_MCP_TOKEN
```

Launch `codex` from that shell. The registration stores the URL and the variable name. Supply the variable again when starting Codex in a new environment. A desktop app launched outside that shell may need its own environment setup. Keep the token out of chat, Git, command arguments and the plugin. Every token holder gets all enabled [capability grants](authentication.md#capability-grants).

### OAuth

Use the canonical HTTPS URL. The operator must configure `oauth.issuer`, `oauth.subject` and `oauth.resource`, route `/.well-known/oauth-protected-resource/mcp` through the proxy and register the client's exact callback URL when using a pre-registered client. The authorization server must issue signed JWT access tokens for the configured resource and mailbox owner. See [OAuth requirements](authentication.md#oauth-mode).

```sh
codex mcp add proton --url "$PROTON_MCP_URL"
```

Complete the browser flow if prompted. To start login explicitly or request a read-only token, run the following command and sign in as the configured owner.

```sh
codex mcp login proton --scopes mail.read
```

For enabled writes, request only the required additional scopes, for example `--scopes mail.read,mail.write` for drafts and organization. Read-state changes and sending require separate scopes and [approval policies](#independent-write-approvals). For client registration options see the [Codex MCP guide](https://developers.openai.com/codex/mcp/).

### No authentication

Use this only for `auth_mode = "none"` on a restricted route. Everyone who can reach the endpoint can read the entire mailbox. Writes are disabled.

```sh
codex mcp add proton --url "$PROTON_MCP_URL"
```

### Check the Codex connection

Run `codex mcp get proton` to check the saved URL and credential source. Start a new Codex session, check `/mcp` and [verify a read](#installation-and-verification). To change an existing connection, edit its `[mcp_servers.proton]` table in `~/.codex/config.toml`. Remove obsolete credentials when changing modes and verify the destination before sending any token.

## Connect ChatGPT

ChatGPT on the web needs a reachable HTTPS endpoint or a Secure MCP Tunnel. A laptop's loopback address, a Kubernetes Service name or a VPN visible only to your computer will not work as a ChatGPT server URL.

1. Open [ChatGPT Plugins](https://chatgpt.com/plugins) in the intended workspace. Choose **+ → Add custom MCP server**. Workspace permissions apply.
2. Name the private connection, for example **Proton Mail**. Under **Connection**, enter your public **Server URL** including `/mcp`, or select **Tunnel** and choose the [configured tunnel](#secure-mcp-tunnel).
3. Select authentication from the table below. This server uses one mode for the whole connection. Avoid the mixed **OAuth or no authentication** option.
4. Review the risk warning, confirm if appropriate and choose **Create as a plugin**. Complete any OAuth consent and review the discovered tools. Restrict access to the intended mailbox owner.
5. In a new conversation, type `@`, select the private connection and [verify a read](#installation-and-verification). After changing capabilities or authentication, refresh the connection and check the tools again.

| MCP `auth_mode` | Server URL | Tunnel |
|---|---|---|
| `oauth` | **OAuth** with [discovery and client registration](#oauth). | **OAuth** with tunnel discovery configured. |
| `static-token` | The custom MCP form has no direct bearer-token field. Use the tunnel or deploy OAuth. | **No authentication**. The tunnel client injects the MCP token on the private hop. |
| `none` | **No authentication** only if a separate access control restricts callers. Never expose an unrestricted mailbox publicly. | **No authentication**. Restrict tunnel and plugin access to the owner. |

For OAuth, use the registration method supported by your authorization server. Enter the registered application's credentials if using a pre-registered client, or choose CIMD or dynamic client registration when supported. Never paste the dashboard MCP token into OAuth fields. See [OpenAI's custom MCP setup](https://developers.openai.com/api/docs/guides/custom-mcp-server) and [connection testing](https://developers.openai.com/plugins/deploy/connect-chatgpt).

## Monitor mail with a dot

Enable [MCP Events](mcp-events.md), refresh the custom MCP plugin and confirm `mail.received` is listed. Ask your dot to watch a folder or label and specify what deserves an update. Ask it to confirm the saved rule. No-auth on the MCP server cannot accept subscriptions. A static-token tunnel still authenticates the private hop.

## Secure MCP Tunnel

Use this route to keep MCP private. The tunnel client polls OpenAI outbound. The deployment selects one route at a time.

1. Create a tunnel in [Platform settings](https://platform.openai.com/settings/organization/tunnels) and associate the intended ChatGPT workspace and the Platform organization used by Codex. Create a restricted runtime key for the tunnel client.
2. Configure `deployment.route = "tunnel"` and `deployment.tunnel_id`. Follow [Compose tunnel setup](deployment-compose.md#secure-mcp-tunnel-setup) or [Kubernetes tunnel setup](deployment-kubernetes.md#enable-the-tunnel) for the runtime key file or Secret and startup steps. Keep the key on the deployment host.
3. For OAuth, configure `deployment.oauth_trusted_origins` and `oauth.metadata_url` for discovery. Match `oauth.resource` and the token audience to the resource advertised after tunnel rewriting. Browser login must remain reachable.
4. Confirm the tunnel client is healthy and polling. [Create the private connection](#connect-chatgpt) with the same tunnel ID. With static-token authentication, anyone who can invoke that connection inherits the token's permissions.
5. In Codex, select the registered private plugin if your client and workspace expose it. The CLI's `codex mcp add --url` takes a direct server URL. Neither the tunnel ID nor its private loopback target is a hosted server URL. If the private plugin is unavailable, use a reachable [direct deployment](#direct-connection) for that client.

See [Secure MCP Tunnel](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels) for permissions, workspace association and diagnostics.

## Install the optional Codex skills

The [repository marketplace](../.agents/plugins/marketplace.json) tracks the plugin under `./plugins/proton`. Install from GitHub without cloning the repository or editing any manifests.

```sh
codex plugin marketplace add SamArgt/proton-mcp --ref main
codex plugin add proton@proton-mcp
codex plugin list --marketplace proton-mcp
```

Before upgrading from 0.2.0, register any endpoint you previously customized in the package as a separate connection. Move any plugin-scoped approval settings to the [new server table](#independent-write-approvals). An existing independent MCP registration can stay in place.

To refresh an existing Git marketplace, run `codex plugin marketplace upgrade proton-mcp` and check the installed version with `codex plugin list --marketplace proton-mcp`. Start a new session to use the skills.

Version 0.3.0 includes [search-mail](../plugins/proton/skills/search-mail/SKILL.md), [compose-mail](../plugins/proton/skills/compose-mail/SKILL.md) and [organize-mail](../plugins/proton/skills/organize-mail/SKILL.md). The package contains no MCP server declaration, tunnel ID or credentials. ChatGPT's private MCP plugin is a separate connection and does not install these GitHub skills.

The [plugin manifest](../plugins/proton/plugin.json) is versioned independently of the stack. Keep this example synchronized when [changing the package](ci-releases.md#plugin-version-gate).

```json
{
  "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
  "name": "proton",
  "version": "0.3.0",
  "description": "Skills for searching, composing and organizing Proton Mail. Connect your Proton MCP server separately."
}
```

## Independent write approvals

Start read-only. For a direct Codex connection, merge the following settings into `~/.codex/config.toml`. Keep the URL and authentication fields in the existing server table and declare that table only once. If you chose a different server name, replace `proton` throughout.

```toml
[mcp_servers.proton]
# Keep the existing url and authentication settings here.
default_tools_approval_mode = "writes"

[mcp_servers.proton.tools.mail_set_read_state]
approval_mode = "prompt"

[mcp_servers.proton.tools.mail_send]
approval_mode = "prompt"
```

The skills package sets no approval policy. For a hosted connection, configure equivalent per-tool prompts on that connection. Keep the corresponding server grants disabled if the client cannot prompt independently for read/unread changes and sending. Enable only the intended [write permissions](mail-writes.md) on the server. An authorized raw client can perform granted writes without displaying a prompt.

## Installation and verification

1. Use an explicitly provisioned test account and a fresh client profile. Verify the selected connection and authentication mode before enabling writes.
2. Ask “Use Proton Mail to list my folders with `mail_list_folders`.” Check that the selected server actually returns folders. Seeing skills or a saved configuration alone does not verify access.
3. In a new conversation, request the filename on a synthetic test invoice. Verify that the client discovers the six read tools, searches for the message, then passes its message reference to `mail_list_attachments`. The filename can be returned from metadata alone. With indexing enabled, also search for known body text and check the returned coverage before treating missing matches as absent mail. [Search contract](mail-tools.md#full-text-query)
4. Enable only the intended test capabilities and verify tool discovery. Exercise each write on synthetic mail; test that read/unread and send each prompt independently even when ordinary writes are allowed. Cancel each prompt and verify no mutation occurred. Run this for the actual host, plugin/direct registration, route and auth mode. Local protocol tests do not establish client approval behavior.
5. Exercise the [acceptance checks](deployment-compose.md#cold-restart-test) for the selected route and mode, including rejection of another subject in OAuth mode.

For attachment acceptance, send only synthetic text, image and PDF files to the provisioned account. Check `mail_read_attachment` previews, `mail_get_attachment` embedded resources and `resources/read` through the selected direct/tunnel connection. Save a returned file using the client's file capability and compare its decoded size and SHA-256 with the original. Confirm the email remains unread. Verify oversized files fail without a partial download and scanned PDFs report the absence of an extracted text layer. SDK/protocol support and local synthetic tests do not establish that a hosted client renders images, exposes resources or saves files; record each of those outcomes separately.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail tool contract](mail-tools.md) · [Authentication](authentication.md)
