# Account dashboard

An always-on private UI manages Proton sign-in and shows account, sync and MCP status. Any browser on the operator’s route can open it, including during a Bridge or MCP outage. Start with the [deployment quickstart](deployment.md#quickstart).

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

A single existing connected account requires **Use signed-in account** before publication. Reconnect is bound to the original Proton account. The dashboard supports password sign-in, TOTP and separate mailbox passwords. Hardware-key-only challenges, human verification and recovery of locked accounts are current UI limitations. Existing Bridge configurations must use IMAP STARTTLS.

## Status

The visible page polls at `dashboard.poll_interval_ms` (three seconds by default). The helper supplies account state and sync progress with its observation time. Stale active progress becomes **Unknown**. MCP **Reachable** reports HTTP liveness. A client call to `mail_list_folders` verifies mailbox access.

When `[index].enabled` is true, the dashboard reads sanitized status from its read-only `index-status` mount. It displays worker state, counts and freshness separately from Bridge synchronization. It never mounts the search database or index encryption key. Limits and polling intervals are configured in `[dashboard]`. See [index behavior and recovery](search-index.md).

## Interface

The dashboard follows the visual tokens and component conventions of [Proton's web design system](https://design-system.protontech.ch/): purple primary actions, neutral settings panels, 8 px control radii and compact typography. Local HTML and CSS implement these styles with a system-font fallback; no external stylesheets, fonts or scripts are loaded. The layout adapts to narrow screens and the browser's light/dark preference, with visible keyboard focus and status text alongside color indicators.

Page navigation links to service status, account management and MCP clients. **Connect an MCP client** starts expanded; the Docker-host command is under **Codex CLI setup** in direct static-token mode. Closing the connection panel still clears a revealed token.

The masked token field contains only a bullet placeholder until Reveal is requested; Hide empties the field rather than retaining a secret behind a password mask.

## Runtime behavior

- **Access** comes from the private admin route. Exact Host/Origin checks and JSON-only state changes protect browser requests. The browser receives status and fixed action results.
- **MCP token** appears masked under **Connect an MCP client** in static-token mode. **Reveal** fetches and displays it; **Hide** clears it. **Copy** fetches it directly into the clipboard without revealing it. Closing the panel, changing route or leaving the tab clears the displayed value. Clipboard failures offer manual copying through Reveal. OAuth and no-auth modes have no token controls.
- **Token access** uses a same-origin JSON `POST /api/token` only after a button click, never status polling or the initial HTML. Responses use `Cache-Control: no-store`; the UI does not store the token in browser storage. The endpoint only reads the `dashboard.token_file` path configured in TOML and returns 404 outside static-token mode or 503 while the token is unavailable. The dashboard trusts the private operator route, so everyone admitted to that route can retrieve the MCP token.
- **Bridge login** is owned by the helper in the Bridge container. It holds the single desktop gRPC event stream independently of browser tabs. Passwords and codes pass through memory and stay out of logs.
- **Mailbox publication** writes an immutable snapshot of the shared IMAP/SMTP credential, both STARTTLS ports, sending address and public certificate, then atomically selects it. Both the helper and MCP enforce `mail.credential_field_bytes` on credential fields. MCP reads through a read-only mount. The helper rejects implicit-TLS mode for either protocol. A credential, sending-address or port change triggers an MCP restart under Compose.
- **Persistence** keeps the session, keychain, private key and pinned account in the Bridge volume. Unexpected account or certificate changes require recovery from matching state.

Compose gives the dashboard read-only access to `dashboard-token`, containing a derived MCP-token copy published by MCP. It never mounts `guided-keys`, so the reference key remains private to MCP. MCP clears the copy on startup and, in static-token mode, atomically republishes the configured token with owner-only permissions before waiting for Bridge. Authentication uses that same snapshot. The existing persistent token remains in `guided-keys` and is preserved across upgrades. Outside Compose, publication is opt-in with root `dashboard_token_file` in TOML; it must point to a separate file from the persistent keys.

Container boundaries and image mapping are defined in [Architecture](architecture.md#runtime-architecture). Operations and backups are covered in [Deployment](deployment.md#recovery-and-backups).

## Verification

Synthetic tests cover login challenges, logout, reconnect, owner binding, credential publication and the token endpoint's mode, browser-origin, JSON and size restrictions. Live Proton login and hosted-client compatibility remain deployment acceptance checks. [Cold-restart test](deployment.md#cold-restart-test)

[Documentation index](README.md) · [Deployment](deployment.md) · [Search index](search-index.md)
