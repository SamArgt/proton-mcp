# Development tools

## Install MCP Inspector

The official [MCP Inspector](https://github.com/modelcontextprotocol/inspector) is a local development dependency in [package.json](../package.json). It provides a browser UI and CLI for inspecting tool schemas and calling the MCP server. Node and Inspector are not needed to build the Rust binary or run the deployment images.

Use Node.js `^22.23.4 || ^24.22.1 || >=26.12.1` and npm, matching Inspector's supported runtimes. From the repository root:

```sh
npm ci
```

The committed [package-lock.json](../package-lock.json) pins the dependency tree. Keep it synchronized with `package.json` when updating Inspector. `node_modules/` is ignored by Git and excluded from the Docker build context.

## Connect to the local MCP server

Follow the [deployment quickstart](deployment.md#quickstart) using **direct + static-token** and an explicitly provisioned test account. Wait for the dashboard to show the MCP endpoint as reachable. Inspector connects to the running server; it does not start Bridge or the Rust service.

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

Inspect the **Tools** list. It should contain `mail_list_folders`, `mail_search`, `mail_read` and `mail_list_attachments`. Discovery checks the connection and authorization without accessing IMAP. To verify the provisioned test mailbox, call `mail_list_folders` with `{}`, then follow the [mail tool contract](mail-tools.md) with synthetic test messages. Keep mailbox results out of fixtures, screenshots and logs.

Stop Inspector with **Ctrl-C**. The Compose stack continues running independently.

## CLI checks

Use the same private configuration from the repository root:

```sh
# Discover tool schemas without reading the mailbox.
npm run inspector:cli -- --config deploy/private/inspector.json --server proton --method tools/list

# Verify mailbox access only against the provisioned test account.
npm run inspector:cli -- --config deploy/private/inspector.json --server proton --method tools/call --tool-name mail_list_folders
```

For another direct endpoint, change `url` in the private configuration. No-auth mode omits `headers`; OAuth requires the authorization server and client registration described in [Authentication](authentication.md#oauth-mode). The tunnel route does not publish the host's port 8765, so these local commands target the direct route. A 401 indicates missing or invalid authentication; a 403 can indicate owner/scope or Host/Origin rejection. Keep the configured access restrictions and TLS verification enabled. [Deployment troubleshooting](deployment.md#troubleshooting)

Inspector discovery alone does not establish Bridge readiness, unread preservation or hosted-client compatibility. Those require the [deployment acceptance checks](deployment.md#cold-restart-test).

[Documentation index](README.md) · [MCP server](mcp-server.md) · [Deployment](deployment.md)
