# Codex plugin

The Codex plugin named `proton` tells Codex where to find the MCP endpoint and how to authenticate. On connection, Codex discovers the tool schemas from the MCP server. The plugin can package optional instructions for workflows such as finding an invoice. Mail access, limits and authorization are implemented by the MCP server.

## Repository package

| Repository path | Contents |
|---|---|
| `plugins/proton/plugin.json` | Portable plugin manifest with its name, version and description. |
| `plugins/proton/mcp.json` | Streamable HTTP endpoint and authentication declaration. |
| `plugins/proton/skills/search-mail/SKILL.md` | Search workflow, cursor handling and untrusted-message guidance. |
| `.agents/plugins/marketplace.json` | Repository marketplace entry pointing to `./plugins/proton`, relative to the repository root. |

The checked-in [plugin manifest](../plugins/proton/plugin.json) contains the following.

```json
{
  "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
  "name": "proton",
  "version": "0.1.2",
  "description": "Search and read Proton Mail through a self-hosted MCP server."
}
```

The adjacent [mcp.json](../plugins/proton/mcp.json) is a **direct OAuth** template. Replace the example hostname with your deployed MCP endpoint before installation; `proton.example.com` is not a running service. Match the authentication declaration to your selected mode using the table below. Supply credentials through the connection flow, never through committed files.

```json
{
  "$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json",
  "mcpServers": {
    "proton": {
      "type": "streamable-http",
      "url": "https://proton.example.com/mcp",
      "extensions": {
        "com.openai": { "auth": { "type": "oauth" } }
      }
    }
  }
}
```

The [repository marketplace](../.agents/plugins/marketplace.json) registers plugin name `proton`, path `./plugins/proton`, category `Productivity`, installation policy `AVAILABLE` and authentication policy `ON_INSTALL`. The plugin package can be versioned separately from compatible MCP server releases. [OpenAI plugin packaging and marketplace format](https://developers.openai.com/plugins/build/plugins)

Package edits require a version bump and synchronized JSON examples. [Version gate](ci-releases.md#plugin-version-gate)

## Match the plugin to the deployment

| Route | Connection configuration |
|---|---|
| Direct OAuth | Use the URL and OAuth declaration above. Complete browser sign-in. |
| Direct static token | Use the CLI example below. For a host with connection-time bearer secret entry, the portable auth declaration is `{"type":"api_key","headerScheme":"bearer"}`. Keep the token outside the package. |
| Direct no-auth | Use the private reachable URL and `{"type":"none"}` in the same auth declaration. Limit access to the endpoint to the intended callers. |
| Tunnel | Register a private custom MCP connection with **Connection → Tunnel** and select its tunnel ID. Use **OAuth** for `oauth` and **No authentication** for `none` or a `static-token` deployment that injects the token on the local hop. Use the resulting private plugin/registered connection on supported surfaces. The URL-based direct manifest above is for direct clients. The tunnel ID selects the hosted route, and the private loopback URL belongs in the tunnel client. |

For a deployment-specific marketplace entry choose a connection policy appropriate to the auth mode. The `ON_INSTALL` example above applies to direct OAuth. [Plugin authentication declarations](https://developers.openai.com/plugins/build/plugins) · [Tunnel registration](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels)

## Direct connection

After dashboard sign-in, open **Connect an MCP client** for the local Codex registration command and instructions to retrieve the generated token. Run the displayed `python3 compose.py` helper command from `deploy/`. For a remote client, use the reachable HTTPS URL and supply the token through that client’s environment.

```sh
codex mcp add proton --url https://proton.example.com/mcp \
  --bearer-token-env-var PROTON_MCP_TOKEN
```

A local Codex process can use an endpoint reachable over a LAN or VPN. A hosted MCP client needs its own route, such as a public HTTPS endpoint or a supported Secure MCP Tunnel. [Codex MCP configuration](https://developers.openai.com/codex/mcp/) · [Hosted connection options](https://developers.openai.com/plugins/deploy/connect-chatgpt)

## Installation and verification

1. Connect an explicitly provisioned test account in the dashboard and select the client settings for your deployment. [Route and auth modes](deployment.md#choose-a-variant)
2. Replace the template endpoint and auth declaration before installing. Use a fresh profile. Install the direct package from the repository marketplace or install the private plugin created from the selected tunnel. Complete the credential step for that variant.
3. In a new conversation, request the filename on a synthetic test invoice. Verify that the client discovers the six tools, searches for the message, then passes its message reference to `mail_list_attachments`. The filename can be returned from metadata alone. With indexing enabled, also search for known body text and check the returned coverage before treating missing matches as absent mail. [Search contract](mail-tools.md#full-text-query)
4. Exercise the [acceptance checks](deployment.md#cold-restart-test) for the selected route and mode, including rejection of another subject in OAuth mode.

For attachment acceptance, send only synthetic text, image and PDF files to the provisioned account. Check `mail_read_attachment` previews, `mail_get_attachment` embedded resources and `resources/read` through the selected direct/tunnel connection. Save a returned file using the client's file capability and compare its decoded size and SHA-256 with the original. Confirm the email remains unread. Verify oversized files fail without a partial download and scanned PDFs report the absence of an extracted text layer. SDK/protocol support and local synthetic tests do not establish that a hosted client renders images, exposes resources or saves files; record each of those outcomes separately.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail tool contract](mail-tools.md) · [Authentication](authentication.md)
