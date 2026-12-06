# Architecture

One deployment serves one Proton Mail account through six read tools, attachment resources and seven opt-in write tools.

The MCP server authorizes client requests and accesses mail through Proton Mail Bridge. Bridge owns the Proton session, decryption and synchronization. The account dashboard lets the operator manage sign-in and service status.

## Runtime architecture

The main mail flow is client → MCP server → Bridge → Proton Mail. Each service inside the Docker host runs in its own container.

```mermaid
flowchart LR
    Client["MCP client"]
    Browser["Operator browser"]
    subgraph Host["Docker host"]
        MCP["MCP server"]
        UI["Account dashboard"]
        Bridge["Proton Mail Bridge"]
    end
    Client -->|Mail tools and attachments| MCP
    Browser -->|Private admin route| UI
    MCP -->|Mail access| Bridge
    UI -->|Sign-in and status| Bridge
    Bridge -->|Account and mail sync| Proton["Proton Mail"]
```

Detailed views: [connection routes](#connection-routes), [dashboard and mailbox setup](guided-setup.md#component-flow), [search indexing](search-index.md#component-flow) and [MCP request lifecycle](mcp-server.md#request-lifecycle).

| Service | Image | Process |
|---|---|---|
| `dashboard` | `proton-mcp` | `proton-mcp dashboard` serves the private Axum UI. |
| `proton-mcp` | `proton-mcp` | `proton-mcp serve` exposes the MCP endpoint. |
| `bridge` | `proton-bridge` | Proton Mail Bridge and the Python login helper communicate over authenticated gRPC. |
| `tunnel-client` | `ghcr.io/openai/tunnel-client` | Forwards hosted requests to MCP when the tunnel route is selected. |

The [Compose renderer](../deploy/compose.py) reads `config.toml` and defines the services for the selected route and auth mode. Nonsecret settings and limits live in TOML; Compose does not load `.env`. A [stack release](ci-releases.md#stack-releases) supplies pinned images and its matching launcher. TOML image fields are optional operator overrides. [Manual upgrades](deployment.md#manual-upgrades) select a complete release and recreate the enabled services while retaining persistent state.

## Connection routes

Direct and tunnel routes are alternatives. On the direct route, local clients use the host loopback mapping; remote clients use an HTTPS reverse proxy. On the tunnel route, the tunnel client polls OpenAI outbound to receive requests and return responses.

```mermaid
flowchart LR
    Client["MCP client"]
    Direct["Host loopback or HTTPS proxy"]
    Hosted["OpenAI tunnel endpoint"]
    subgraph Net["Bridge network namespace"]
        Tunnel["Tunnel client, when enabled"]
        MCP["MCP endpoint"]
    end
    Client -->|Direct route| Direct
    Direct --> MCP
    Client -->|Tunnel route| Hosted
    Hosted <-->|Tunnel polls over HTTPS| Tunnel
    Tunnel -->|Loopback HTTP| MCP
```

Bridge, MCP and the optional tunnel client share a network namespace. MCP accesses Bridge over verified STARTTLS. Bridge's mail listeners stay private; only the direct route publishes the MCP port on host loopback.

The dashboard has its own private operator route. [Deployment variants and ports](deployment.md#choose-a-variant)

## Access boundaries

The dashboard opens independently of Bridge and MCP. It trusts its private operator route and uses a restricted Unix socket for login/status actions. In static-token mode it can reveal or copy the MCP token from a separate read-only token volume; it cannot access MCP's reference key.

Bridge publishes the IMAP/SMTP ports, sending address, shared credential and public certificate to a volume mounted read-only by MCP. [Dashboard behavior](guided-setup.md#component-flow)

MCP independently enforces the selected auth mode. OAuth validates an external authorization server's tokens and owner binding. Static-token checks the generated bearer token. No-auth grants read-only access to callers on the route. [Authentication](authentication.md)

Write tools require separate ordinary-write, read-state and send capabilities. Client approval policy is independent of server authorization. [Write behavior and limitations](mail-writes.md)

## State ownership

| State | Owner and lifetime |
|---|---|
| Proton session, keychain, cache and account/certificate binding | Bridge, persisted in `bridge-home`. |
| Published IMAP/SMTP credential, ports, sender and public certificate | Bridge login helper writes `guided-mail`. MCP loads one complete snapshot. |
| MCP token and reference key | MCP generates and reuses them in `guided-keys`. |
| Dashboard token copy | MCP publishes only the static MCP token in `dashboard-token`; the dashboard mounts it read-only. Recreated from the persistent token on startup. |
| Mail headers and decoded text | MCP memory during a call, then the authorized client’s result. With indexing enabled, normalized searchable content also persists in the encrypted `mail-index` database. |
| Attachment bytes and previews | Bounded MCP memory and, for PDF text extraction, a short-lived Poppler process. Delivered through authenticated tools/resources; no persistent attachment cache or index content. |
| Search database and encryption key | MCP owns `mail-index`; the separate key stays in `guided-keys`. The database is bound to the configured mailbox owner and Proton account. |
| Send receipts | MCP-only `send-receipts` volume holds bounded atomic outcomes and keyed digests, independently of the rebuildable index. |
| Index progress | MCP writes sanitized counts and timestamps to `index-status`; dashboard mounts it read-only. |
| References and cursors | Client-held opaque values, authenticated by MCP and bound to the configured owner and Proton account. |

Credential, sender or port changes trigger an MCP restart. Persistent keys preserve valid mail references and live IMAP search cursors across normal restarts while the account and folder generation remain unchanged.

Indexed search snapshots expire on restart, so clients must repeat those searches. [Backups and recovery](deployment.md#recovery-and-backups)

## Full-text index

The optional index worker runs inside MCP and reads Bridge through verified, read-only IMAP. It maintains an encrypted, rebuildable search cache. `mail_search` requests with `query` use the index and validate candidates against Bridge; other mail operations retain their live IMAP paths.

The dashboard receives sanitized progress only; neither it nor the tunnel mounts the database or key. See the [index component flow](search-index.md#component-flow), [schema validation and rebuilds](search-index.md#schema-and-rebuilds) and [database schema](index-schema.md).

## Verification

Synthetic tests cover local contracts for the dashboard, mail tools, authentication, Compose variants and Codex plugin template.

Live Proton login, cold-restart persistence and hosted-client compatibility require a provisioned test deployment. [Acceptance checks](deployment.md#cold-restart-test)

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail tools](mail-tools.md)
