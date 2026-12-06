# Architecture

One deployment serves one Proton Mail account through six read tools, attachment resources and seven opt-in write tools. Rust handles HTTP, capability authorization and IMAP/SMTP access. Proton Mail Bridge owns the Proton session, decryption and synchronization.

## Runtime architecture

Each service runs in its own container. The direct and tunnel paths are deployment alternatives.

The [Compose renderer](../deploy/compose.py) reads `config.toml` and defines Bridge, MCP and the dashboard for the selected `deployment.route`. All six route/auth combinations use the same validated topology. Nonsecret settings and limits live in TOML; Compose does not load `.env`.

```mermaid
flowchart TD
    Browser["Operator browser"]
    Client["MCP client"]
    Hosted["OpenAI tunnel endpoint"]
    subgraph Host["Docker host"]
        UI["dashboard container"]
        subgraph Net["Shared network namespace"]
            subgraph MCPContainer["proton-mcp container"]
                MCP["MCP endpoint"]
                Indexer["Optional index worker"]
            end
            Bridge["bridge container"]
            Tunnel["tunnel-client container, when enabled"]
        end
        SearchDB[("Encrypted search database / mail-index")]
        Keys[("Persistent MCP and index keys / guided-keys")]
        Status[("Sanitized index progress / index-status")]
    end
    Browser -->|Private admin route on port 8766| UI
    UI -->|Login and status over Unix socket| Bridge
    Client -->|Direct route| MCP
    Client -->|Tunnel route| Hosted
    Tunnel -->|Outbound HTTPS polling| Hosted
    Tunnel -->|Loopback HTTP on port 8765| MCP
    MCP -->|IMAP/SMTP with verified STARTTLS| Bridge
    Indexer -->|Read-only IMAP with verified STARTTLS| Bridge
    MCP -->|Indexed queries and search snapshots| SearchDB
    MCP -->|Load persistent keys| Keys
    Indexer -->|Decoded text and scan checkpoints| SearchDB
    Indexer -->|Publish counts and timestamps| Status
    Status -->|Read-only mount| UI
    Bridge -->|Account and mail sync| Proton["Proton Mail"]
```

| Service | Image | Process |
|---|---|---|
| `dashboard` | `proton-mcp` | `proton-mcp dashboard` serves the private Axum UI. |
| `proton-mcp` | `proton-mcp` | `proton-mcp serve` exposes the MCP endpoint. |
| `bridge` | `proton-bridge` | Proton Mail Bridge and the Python login helper communicate over authenticated gRPC. |
| `tunnel-client` | `ghcr.io/openai/tunnel-client` | Forwards hosted requests to MCP when the tunnel route is selected. |

## Access boundaries

The dashboard opens independently of Bridge and MCP. It trusts its private operator route and uses a restricted Unix socket for login/status actions. In static-token mode it can reveal or copy the MCP token from a separate read-only token volume; it cannot access MCP's reference key. Bridge publishes the IMAP/SMTP ports, sending address, shared credential and public certificate to a volume mounted read-only by MCP. [Dashboard behavior](guided-setup.md)

The direct route exposes MCP on host loopback, with HTTPS proxy access when configured. The tunnel route uses outbound polling. MCP independently enforces the selected mode. OAuth validates an external authorization server’s tokens and owner binding, static-token checks the deployment’s generated bearer token, and no-auth grants access to callers on the route. [Deployment variants](deployment.md#choose-a-variant) · [Authentication](authentication.md)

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

Credential, sender or port changes trigger an MCP restart. Persistent keys preserve valid mail references and live IMAP search cursors across normal restarts while the account and folder generation remain unchanged. Indexed search snapshots expire on restart, so clients must repeat those searches. [Backups and recovery](deployment.md#recovery-and-backups)

## Full-text index

The optional index worker runs inside MCP and reads Bridge through the same verified, read-only IMAP boundary. SQLCipher encrypts SQLite FTS5 storage in a dedicated volume. `mail_search` routes requests with `query` to the index and validates candidates against Bridge; other mail operations retain their live IMAP paths. The index is a rebuildable cache. The dashboard and tunnel never mount its database or key. [Index lifecycle and coverage](search-index.md) · [Tables and schema](index-schema.md)

Before opening the HTTP listener, MCP validates the index key, account binding and application schema, then applies supported upgrades atomically through `rusqlite_migration` under the exclusive database lock. Failed migrations roll back and stop startup. Rebuild is an explicit operator action that discards derived content while preserving the encryption key. Indexed cursors bind to the running index instance and expire across restart, rebuild or restore. [Migration and rebuild flows](search-index.md#schema-upgrades)

## Verification

The repository implements the dashboard, six mail tools, three auth modes, Compose variants and Codex plugin template. Synthetic tests cover their local contracts. Live Proton login, cold-restart persistence and hosted-client compatibility require a provisioned test deployment. [Acceptance checks](deployment.md#cold-restart-test)

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail tools](mail-tools.md)

Write tools preserve existing read-tool semantics and use independent ordinary
write, read-state and send capabilities. Native client approval policy remains
separate. Draft replacement verifies the new content before moving the old copy
to Trash; SMTP submission persists a pending receipt before network work.
[Write behavior and limitations](mail-writes.md)
