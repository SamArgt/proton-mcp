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

The visible page polls every three seconds. The helper supplies account state and sync progress with its observation time. Stale active progress becomes **Unknown**. MCP **Reachable** reports HTTP liveness. A client call to `mail_list_folders` verifies mailbox access.

## Runtime behavior

- **Access** comes from the private admin route. Exact Host/Origin checks and JSON-only state changes protect browser requests. The browser receives status and fixed action results.
- **Bridge login** is owned by the helper in the Bridge container. It holds the single desktop gRPC event stream independently of browser tabs. Passwords and codes pass through memory and stay out of logs.
- **Mailbox publication** writes an immutable snapshot of the IMAP credential, port and public certificate, then atomically selects it. MCP reads through a read-only mount. A credential or port change triggers an MCP restart under Compose.
- **Persistence** keeps the session, keychain, private key and pinned account in the Bridge volume. Unexpected account or certificate changes require recovery from matching state.

Container boundaries and image mapping are defined in [Architecture](architecture.md#runtime-architecture). Operations and backups are covered in [Deployment](deployment.md#recovery-and-backups).

## Verification

Synthetic tests cover login challenges, logout, reconnect, owner binding and credential publication. Live Proton login and hosted-client compatibility remain deployment acceptance checks. [Cold-restart test](deployment.md#cold-restart-test)
