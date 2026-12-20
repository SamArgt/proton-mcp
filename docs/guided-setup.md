# Account dashboard

The dashboard has its own optional private metrics listener and OTLP exporter. With metrics enabled, it caches sanitized helper state on its normal polling interval; no scrape invokes the helper. [Observability configuration and state freshness](observability.md)

A private UI manages Proton sign-in and shows account, sync and MCP status. Any browser on the operator’s route can open it, including during a Bridge or MCP outage. Start with the [deployment guides](deployment.md).

## Component flow

The dashboard sends login and status actions to the Bridge login helper over a restricted Unix socket. The helper manages Bridge through authenticated gRPC and publishes the mailbox settings that MCP needs to connect. The diagram shows these logical responsibilities independently of deployment boundaries.

```mermaid
flowchart LR
    UI["Account dashboard"]
    Helper["Bridge login helper"]
    Bridge["Proton Mail Bridge"]
    Settings[("Published mailbox settings")]
    MCP["MCP server"]
    UI -->|Login and status| Helper
    Helper <-->|Account control| Bridge
    Helper -->|Publish snapshot| Settings
    Settings -->|Read settings| MCP
```

Bridge keeps its session and keychain in its own persistent state. MCP has read-only access to the published credential, ports, sender and public certificate. The dashboard can operate while MCP waits for these settings.

## Account lifecycle

```mermaid
stateDiagram-v2
    [*] --> SignedOut
    SignedOut --> SigningIn: Connect Proton Mail
    SigningIn --> Challenge: Code or mailbox password
    Challenge --> SigningIn: Submit
    SigningIn --> Connected: Bridge confirms login
    SigningIn --> SignedOut: Rejected or unsupported
    Challenge --> SignedOut: Cancel or expire
    Connected --> SignedOut: Sign out or session expires
```

A single existing connected account requires **Use signed-in account** before publication. Reconnect is bound to the original Proton account. Existing Bridge configurations must use IMAP STARTTLS.

The dashboard supports password sign-in, TOTP and separate mailbox passwords. Hardware-key-only challenges, human verification and recovery of locked accounts are current UI limitations.

## Status

The visible page polls every three seconds. The helper supplies account state and sync progress with its observation time. Stale active progress becomes **Unknown**. MCP **Reachable** reports HTTP liveness. A client call to `mail_list_folders` verifies mailbox access.

When `[index].enabled` is true, the dashboard reads sanitized status from its read-only `index-status` mount. It displays worker state, counts, freshness and allocated index bytes against the configured database limit separately from Bridge synchronization. **Index storage full** explains how to increase `index.max_database_bytes` or free disk space and restart MCP without rebuilding. Storage errors remain visible until restart; stale snapshots are explicitly labeled as last reported values. Rebuilding is requested through `index.rebuild_generation` in TOML and a restart, not a dashboard action. It never mounts the search database or index encryption key. Limits and polling intervals are internal application policy. See [index behavior and recovery](search-index.md).

## Interface

The dashboard follows the visual tokens and component conventions of [Proton's web design system](https://design-system.protontech.ch/): purple primary actions, neutral settings panels, 8 px control radii and compact typography.

Local HTML and CSS use a system-font fallback; no external stylesheets, fonts or scripts are loaded. The layout adapts to narrow screens and the browser's light/dark preference, with visible keyboard focus and status text alongside color indicators.

Page navigation links to service status, account management and MCP clients. **Connect an MCP client** starts expanded and shows the MCP URL, authentication guidance and token controls. Deployment and CLI commands belong in the platform guides. Closing the connection panel clears a revealed token.

The masked token field contains only a bullet placeholder until Reveal is requested; Hide empties the field rather than retaining a secret behind a password mask.

## Runtime behavior

### Frontend serving

The Rust binary embeds the dashboard's HTML, CSS and JavaScript from `src/dashboard/` and serves them alongside the private API. There is no frontend bundler, framework or Node.js requirement for building or running the dashboard. Rust fills in public connection settings when serving the page and script; credentials are fetched only through the private API. See [frontend development](development.md#dashboard-frontend).

### Operator access and login

Access comes from the private admin route. Exact Host/Origin checks and JSON-only state changes protect browser requests. The browser receives status and fixed action results.

The helper owns Bridge login and holds the single desktop gRPC event stream independently of browser tabs. Passwords and codes pass through memory and stay out of logs.

### MCP token

The token appears masked under **Connect an MCP client** in static-token mode. **Reveal** fetches and displays it; **Hide** clears it. **Copy** fetches it directly into the clipboard without revealing it. Clipboard failures offer manual copying through Reveal.

Closing the panel, changing route or leaving the tab clears the displayed value. OAuth and no-auth modes have no token controls.

Token access uses a same-origin JSON `POST /api/token` after a button click, never status polling or the initial HTML. Responses use `Cache-Control: no-store`; the UI does not store the token in browser storage.

The endpoint reads only the [dashboard token copy](configuration.md#application-owned-settings) on its read-only volume. It returns 404 outside static-token mode or 503 while the token is unavailable. Everyone admitted to the private operator route can retrieve the MCP token.

Both deployment platforms give the dashboard read-only access to `dashboard-token`, containing a derived MCP-token copy published by MCP. It never mounts `guided-keys`, so the reference key remains private to MCP. The persistent token stays in `guided-keys` across restarts.

MCP clears the copy on startup and, in static-token mode, atomically republishes the configured token with owner-only permissions before waiting for Bridge. Authentication uses that same snapshot.

Standalone MCP processes do not publish a dashboard token copy; the account dashboard belongs to managed deployments.

### Mailbox publication and persistence

The helper writes an immutable snapshot of the shared IMAP/SMTP credential, both STARTTLS ports, sending address and public certificate, then atomically selects it. MCP reads through a read-only mount.

MCP loads the metadata, certificate and credential into memory as one generation,
then rechecks the selected snapshot. If publication changes during any read, MCP
discards the partial load and retries the complete new generation. Stable malformed
or unreadable snapshots still fail startup. Adapter construction uses the captured
bytes, so cleanup of an old generation cannot race a later credential/certificate
file open. Loading runs off the async runtime; shutdown can cancel the wait.

Both the helper and MCP enforce the same internal 4096-byte bound on credential fields. The helper rejects implicit-TLS mode for either protocol. A credential, sending-address or port change triggers an MCP restart under Compose.

The Bridge volume keeps the session, keychain, private key and pinned account. Unexpected account or certificate changes require recovery from matching state.

Container boundaries, image mapping and storage are defined in the deployment architecture for [Compose](deployment-compose.md#deployment-architecture) and [Kubernetes](deployment-kubernetes.md#deployment-architecture). Each guide also covers operations and persistent state.

## Verification

Synthetic tests cover login challenges, logout, reconnect, owner binding, credential publication and the token endpoint's mode, browser-origin, JSON and size restrictions. Live Proton login and hosted-client compatibility remain deployment acceptance checks. [Cold-restart test](deployment-compose.md#cold-restart-test)

[Documentation index](README.md) · [Deployment](deployment.md) · [Search index](search-index.md)
