# Architecture

One deployment serves one Proton Mail account through six read tools, attachment resources and seven opt-in write tools.

The MCP server authorizes client requests and accesses mail through Proton Mail Bridge. Bridge owns the Proton session, decryption and synchronization. The account dashboard lets the operator manage sign-in and service status.

## Runtime architecture

The main mail flow is client → MCP server → Bridge → Proton Mail. The operator manages the account through the dashboard and Bridge login helper. This view describes component responsibilities independently of how they are deployed.

```mermaid
flowchart LR
    Client["MCP client"]
    Browser["Operator browser"]
    MCP["MCP server"]
    UI["Account dashboard"]
    Helper["Bridge login helper"]
    Bridge["Proton Mail Bridge"]
    Client -->|Mail tools and attachments| MCP
    MCP -->|Optional signed event| Callback["Verified HTTPS callback"]
    Browser -->|Private admin route| UI
    MCP -->|Mail access| Bridge
    UI -->|Sign-in and status| Helper
    Helper <-->|Account control| Bridge
    Bridge -->|Account and mail sync| Proton["Proton Mail"]
```

Detailed views: [connection routes](#connection-routes), [dashboard and mailbox setup](guided-setup.md#component-flow), [search indexing](search-index.md#component-flow) and [MCP request lifecycle](mcp-server.md#request-lifecycle).

| Component | Responsibility |
|---|---|
| Account dashboard | Private operator UI for sign-in, service status and client setup. |
| MCP server | Authorizes client requests and exposes mail tools and attachment resources. |
| Event workers | Inside MCP, check subscribed folders and send queued metadata to verified callbacks. |
| Bridge login helper | Manages the Bridge account and publishes mailbox connection settings. |
| Proton Mail Bridge | Owns the Proton session, mail decryption and synchronization. |
| Tunnel client | Forwards hosted requests to MCP when the tunnel route is selected. |

Container boundaries, image mapping, network exposure and storage resources are shown in the [Compose deployment architecture](deployment-compose.md#deployment-architecture) and [Kubernetes deployment architecture](deployment-kubernetes.md#deployment-architecture).

## Connection routes

Direct and tunnel routes are alternatives. On the direct route, clients use a reachable MCP endpoint provided by the deployment. On the tunnel route, the tunnel client polls OpenAI outbound to receive requests and return responses.

```mermaid
flowchart LR
    Client["MCP client"]
    Direct["Direct MCP endpoint"]
    Hosted["OpenAI tunnel endpoint"]
    Tunnel["Tunnel client, when enabled"]
    MCP["MCP server"]
    Client -->|Direct route| Direct
    Direct --> MCP
    Client -->|Tunnel route| Hosted
    Hosted <-->|Tunnel polls over HTTPS| Tunnel
    Tunnel -->|MCP requests| MCP
```

MCP accesses Bridge over verified STARTTLS. Bridge's mail listeners stay private to the integration. Selecting a route does not change MCP authorization: every request uses the configured auth mode.

The dashboard has its own private operator route, independent of MCP client access. It remains available while MCP waits for account setup. Each deployment guide defines how these endpoints are reached.

## Access boundaries

The dashboard opens independently of Bridge and MCP. It trusts its private operator route and uses a restricted Unix socket for login/status actions. In static-token mode it can reveal or copy a separate read-only copy of the MCP token; it cannot access MCP's reference key.

The Bridge login helper publishes the IMAP/SMTP ports, sending address, shared credential and public certificate as a snapshot that MCP can only read. [Dashboard behavior](guided-setup.md#component-flow)

MCP independently enforces the selected auth mode. OAuth validates an external authorization server's tokens and owner binding. Static-token checks the generated bearer token. No-auth grants read-only access to callers on the route. [Authentication](authentication.md)

Write tools require separate ordinary-write, read-state and send capabilities. Client approval policy is independent of server authorization. [Write behavior and limitations](mail-writes.md)

## State ownership

| State | Owner and lifetime |
|---|---|
| Proton session, keychain, cache and account/certificate binding | Bridge, in its private persistent state. |
| Published IMAP/SMTP credential, ports, sender and public certificate | Bridge login helper writes `guided-mail`. MCP loads one complete snapshot. |
| MCP token and reference key | MCP generates and reuses them in `guided-keys`. |
| Dashboard token copy | MCP publishes only the static MCP token in `dashboard-token`; the dashboard has read-only access. Recreated from the persistent token on startup. |
| Mail headers and decoded text | MCP memory during a call, then the authorized client’s result. With indexing enabled, normalized searchable content also persists in the encrypted `mail-index` database. |
| Attachment bytes and previews | Bounded MCP memory and, for PDF text extraction, a short-lived Poppler process. Delivered through authenticated tools/resources; no persistent attachment cache or index content. |
| Search database and encryption key | MCP owns `mail-index`; the separate key stays in `guided-keys`. The database is bound to the configured mailbox owner and Proton account. |
| Send receipts | MCP-only persistent state holds bounded atomic outcomes and keyed digests, independently of the rebuildable index. |
| [Event state](events-schema.md) | MCP owns encrypted subscriptions, checkpoints and pending deliveries on the durable receipts volume. The separate key stays in `guided-keys`. |
| Index progress | MCP writes sanitized counts, timestamps and database capacity status to `index-status`; the dashboard has read-only access. |
| Applied rebuild generation | MCP stores a nonsecret counter beside the cache in `mail-index`; an explicit higher `index.rebuild_generation` resets only derived search data on startup. |
| References and cursors | Client-held opaque values, authenticated by MCP and bound to the configured owner and Proton account. |

Credential, sender or port changes trigger an MCP restart. Persistent keys preserve valid mail references and live IMAP search cursors across normal restarts while the account and folder generation remain unchanged.

Indexed search snapshots expire on restart, so clients must repeat those searches. See [Compose volumes](deployment-compose.md#persistent-state) and [Kubernetes PVCs](deployment-kubernetes.md#persistent-state) for persistent state.

## MCP Events

[Event subscriptions](mcp-events.md) travel over the authenticated MCP route. While subscriptions are active, MCP scans Bridge with read-only IMAP independently of indexing. A separate worker delivers each match over outbound HTTPS. The tunnel handles incoming MCP requests only.

## Full-text index

The optional index worker runs inside MCP and reads Bridge through verified, read-only IMAP. It maintains an encrypted, rebuildable search cache. `mail_search` requests with `query` use the index and validate candidates against Bridge; other mail operations retain their live IMAP paths.

The dashboard receives sanitized progress and storage usage only; neither it nor the tunnel can read the database or key. See the [index component flow](search-index.md#component-flow), [schema validation and rebuilds](search-index.md#schema-and-rebuilds) and [database schema](index-schema.md).

## Observability

MCP and the dashboard expose optional private metrics and export traces to an existing shared collector. Their JSON stdout and the helper's sanitized lifecycle/state events feed the deployment's host/node log collector. No monitoring backend is bundled. Metrics read cached operational state; telemetry failures do not gate mail access or readiness. See [signal flow, configuration and access](observability.md).

## Verification

Synthetic tests cover local contracts for the dashboard, mail tools, authentication, both deployment platforms and the skills-only Codex plugin.

Live Proton login, cold-restart persistence and hosted-client compatibility require a provisioned test deployment. Acceptance checks: [Compose](deployment-compose.md#cold-restart-test) · [Kubernetes](deployment-kubernetes.md#cold-restart-test).

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail tools](mail-tools.md)
