# Architecture

The first release gives one mailbox owner remote, read-only access to one Proton Mail account. This repository owns the Rust MCP server and the Codex plugin. Proton Mail Bridge handles the Proton session, encryption and mailbox synchronization. Codex and other authorized MCP clients can use the same MCP endpoint.

```mermaid
flowchart TD
    Client["MCP client"] -->|Direct HTTPS| Edge["Reverse proxy"]
    Client -->|Tunnel connection| Hosted["OpenAI tunnel endpoint"]
    Client -. OAuth login .-> Auth["Authorization server"]
    subgraph Pair["Shared network namespace"]
        Tunnel["Optional tunnel client"]
        Server["Rust MCP server"]
        Bridge["Proton Mail Bridge"]
        Tunnel -->|Loopback HTTP| Server
        Server -->|IMAP with STARTTLS| Bridge
    end
    Tunnel -->|Outbound HTTPS polling| Hosted
    Edge --> Server
    Server -. Signing keys .-> Auth
    Bridge --> Proton["Proton Mail"]
    Bridge --> Volume["Bridge volume"]
```

Choose one route and one MCP authentication mode. On the direct route the MCP client reaches a host mapping, typically behind HTTPS for remote access. The tunnel route adds an outbound tunnel client and keeps the MCP listener on loopback. The authorization server participates only in OAuth mode. In static-token mode the MCP server verifies one shared credential. In no-auth mode it selects the configured mailbox owner and grants the four read-only operations to any caller with access to the listener. All three modes use the same mail adapter, Bridge login and signed references. [Variant matrix and configuration](deployment.md#choose-a-variant)

## Where data lives

| Data | Location and lifetime |
|---|---|
| Proton session, keychain and synchronized mail | Bridge manages these in the Bridge volume across container restarts. |
| Bridge credential, Bridge public certificate and reference key | Provisioned by the operator and mounted for the MCP server. Stable reference keys let valid references survive an MCP server restart. |
| Fetched headers and decoded text | In MCP server memory during a call. Fields returned to the MCP client are visible to the client and the model processing them. |
| Message references and cursors | Returned to the MCP client and verified on subsequent calls. The MCP server needs no application database for the read-only release. |

## Deployment acceptance milestones

The repository implements the four tools, all three authentication modes, Dockerfiles for the MCP server and Bridge, and a configurable direct plugin package. Unit and synthetic IMAP/HTTP tests run without Proton credentials. The following checks require a provisioned deployment and remain separate from those automated tests.

1. **Mail adapter.** Read a synthetic unread message with a non-ASCII subject and a PDF attachment. On a provisioned test account, repeat after a Bridge restart and verify the message remains unread.
2. **Remote MCP server.** Connect from another machine, discover the four tools, paginate a search and read one result. Exercise a stale message reference, an unavailable Bridge and the selected mode’s access checks.
3. **Codex plugin.** Use a fresh client connection and repeat the same lookup across both routes. Exercise owner rejection with OAuth, missing credentials with static-token mode, and the intended access boundary with no-auth mode.

## Extending the system

A future Calendar or Drive module can register its own tools and scopes in the same MCP server. Give each service its own data-access implementation and credentials. A read-only Calendar module could consume an explicitly shared calendar feed. A Drive module would need a separate SDK and session integration. [Calendar sharing](https://proton.me/support/share-calendar-via-link) · [Proton Drive SDK](https://github.com/ProtonDriveApps/sdk)

Drafts and sending would introduce distinct `mail.draft` and `mail.send` permissions. Sending also needs approval bound to the exact draft, sender and recipients, plus a durable operation ledger for ambiguous SMTP outcomes. For a second mailbox owner, the simplest initial topology is another isolated deployment. Sharing one instance among owners would require separate provisioning and routing.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Deployment and recovery](deployment.md)
