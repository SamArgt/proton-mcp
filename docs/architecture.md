# Architecture

One deployment serves one Proton Mail account through four read-only MCP tools. Rust handles HTTP, authorization and IMAP access. Proton Mail Bridge owns the Proton session, decryption and synchronization.

## Runtime architecture

Each service runs in its own container. The direct and tunnel paths are deployment alternatives.

The base [Compose file](../deploy/compose.yaml) defines Bridge, MCP and the dashboard. Add either the [direct overlay](../deploy/compose.direct.yaml) or the [tunnel overlay](../deploy/compose.tunnel.yaml) to select the route.

```mermaid
flowchart TD
    Browser["Operator browser"]
    Client["MCP client"]
    Hosted["OpenAI tunnel endpoint"]
    subgraph Host["Docker host"]
        UI["dashboard container"]
        subgraph Net["Shared network namespace"]
            MCP["proton-mcp container"]
            Bridge["bridge container"]
            Tunnel["tunnel-client container, when enabled"]
        end
    end
    Browser -->|Private admin route on port 8766| UI
    UI -->|Login and status over Unix socket| Bridge
    Client -->|Direct route| MCP
    Client -->|Tunnel route| Hosted
    Tunnel -->|Outbound HTTPS polling| Hosted
    Tunnel -->|Loopback HTTP on port 8765| MCP
    MCP -->|IMAP with verified STARTTLS| Bridge
    Bridge -->|Account and mail sync| Proton["Proton Mail"]
```

| Service | Image | Process |
|---|---|---|
| `dashboard` | `proton-mcp` | `proton-mcp dashboard` serves the private Axum UI. |
| `proton-mcp` | `proton-mcp` | `proton-mcp serve` exposes the MCP endpoint. |
| `bridge` | `proton-bridge` | Proton Mail Bridge and the Python login helper communicate over authenticated gRPC. |
| `tunnel-client` | `ghcr.io/openai/tunnel-client` | Forwards hosted requests to MCP when the tunnel route is selected. |

## Access boundaries

The dashboard opens independently of Bridge and MCP. It trusts its private operator route and uses a restricted Unix socket for login/status actions. In static-token mode it can reveal or copy the MCP token from a separate read-only token volume; it cannot access MCP's reference key. Bridge publishes the IMAP credential and public certificate to a volume mounted read-only by MCP. [Dashboard behavior](guided-setup.md)

The direct route exposes MCP on host loopback, with HTTPS proxy access when configured. The tunnel route uses outbound polling. MCP independently enforces the selected mode. OAuth validates an external authorization server’s tokens and owner binding, static-token checks the deployment’s generated bearer token, and no-auth grants access to callers on the route. [Deployment variants](deployment.md#choose-a-variant) · [Authentication](authentication.md)

## State ownership

| State | Owner and lifetime |
|---|---|
| Proton session, keychain, cache and account/certificate binding | Bridge, persisted in `bridge-home`. |
| Published IMAP credential, port and public certificate | Bridge login helper writes `guided-mail`. MCP loads one complete snapshot. |
| MCP token and reference key | MCP generates and reuses them in `guided-keys`. |
| Dashboard token copy | MCP publishes only the static MCP token in `dashboard-token`; the dashboard mounts it read-only. Recreated from the persistent token on startup. |
| Mail headers and decoded text | MCP memory during a call, then the authorized client’s result. |
| References and cursors | Client-held opaque values, authenticated by MCP and bound to the configured owner and Proton account. |

Credential or port changes trigger an MCP restart. Persistent keys preserve valid references across normal restarts. [Backups and recovery](deployment.md#recovery-and-backups)

## Verification

The repository implements the dashboard, four mail tools, three auth modes, Compose variants and Codex plugin template. Synthetic tests cover their local contracts. Live Proton login, cold-restart persistence and hosted-client compatibility require a provisioned test deployment. [Acceptance checks](deployment.md#cold-restart-test)

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail tools](mail-tools.md)
