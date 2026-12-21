# Shared glossary

Use these terms in the design, source code and operational documentation. Backticked names give the exact protocol field, scope or component identifier where applicable.

## Components and people

| Term | Meaning in this project |
|---|---|
| MCP | Model Context Protocol, used for tool discovery and calls between an MCP client and the MCP server. |
| MCP client | Software that connects to the MCP endpoint and invokes tools. Codex acts as the MCP client. |
| Codex plugin | The optional `proton` package supplies skills for searching, composing and organizing mail. Users connect their MCP server separately. |
| MCP server | The `proton-mcp` service runs the Rust binary in `serve` mode. It authorizes calls and exposes the mail tools. |
| Stack release | One published Proton MCP version containing the MCP and Bridge image digests, pinned upstream tunnel image and matching Compose files and Kustomize manifests. Installed manually as a unit. |
| Account dashboard | Private web UI for sign-in, status and MCP client setup. The `dashboard` service runs the same Rust image as the MCP server with the `dashboard` command. |
| Bridge login helper | Process inside the `bridge` container that manages the Bridge desktop gRPC session, accepts dashboard actions over a Unix socket and publishes the mailbox settings for MCP. |
| Streamable HTTP | The MCP transport used to carry tool discovery, calls and results over HTTP. Remote clients reach it over HTTPS. |
| MCP Events | Optional subscription methods on the MCP endpoint. `mail.received` reports a newly observed message in a monitored folder. |
| Subscription | A time-limited rule binding a principal, event, filters and verified callback URL. |
| Webhook | Signed outbound HTTPS request delivering one event to a verified callback. |
| MCP endpoint | The Rust service’s Streamable HTTP endpoint at `/mcp`. Direct clients use a reachable URL. A tunnel client forwards from an OpenAI-hosted endpoint to the private MCP endpoint. |
| Operational state | The encrypted `state.db` database that stores send receipts, event subscriptions, checkpoints and queued webhook deliveries. |
| Search index | Encrypted SQLite FTS5 cache of received dates, decoded headers and message body text, owned by MCP and rebuilt from Bridge. |
| Index coverage | Counts of indexed, pending, truncated and failed messages, together with synchronization timestamps. |
| Index schema | The current embedded SQL definition of the encrypted cache. SQLite's `user_version` identifies the schema; incompatible disposable caches require an explicit rebuild. |
| Index content version | Application version of extracted message data. MCP checks it independently of the SQL schema. |
| Index rebuild | MCP replaces derived search data from Bridge while retaining the encryption key. Outdated content, an operator generation increase or the offline command can trigger it. |
| Rebuild generation | Operator counter in TOML compared with the applied counter beside the cache. A higher value requests one rebuild; it is separate from the schema version and IMAP folder generations. |
| Mail adapter | The MCP server's Rust module that implements mail operations through IMAP and decodes MIME data. |
| Proton Mail Bridge (Bridge) | Proton's process that authenticates to Proton Mail, decrypts mail on the deployment host and exposes local IMAP. The Compose service is `bridge`. |
| Mailbox owner | The identity authorized to access the configured Proton Mail account. Each deployment serves one mailbox owner. |
| Operator | The person who deploys the containers and manages Proton sign-in through the dashboard. One person can be both operator and mailbox owner. |
| Authorization server | The OAuth service that authenticates the mailbox owner and issues OAuth access tokens. The MCP server is the OAuth resource server. |
| Direct route | The MCP client connects to the MCP server through a local port-forward, a cluster Service, a host mapping or a reachable HTTPS reverse proxy. |
| Tunnel route | The deployment uses OpenAI Secure MCP Tunnel. Its `tunnel-client` service polls OpenAI outbound and forwards requests to the private MCP endpoint. |
| Reverse proxy | Optional component on the direct route that terminates HTTPS and forwards MCP and, in OAuth mode, discovery requests. |
| Telemetry collector | Operator-managed service that receives and forwards telemetry to storage. A shared OTLP endpoint accepts traces; a host/node collector reads container stdout. |
| OTLP | OpenTelemetry Protocol. This project exports traces using HTTP/protobuf to a full `/v1/traces` URL. |

## Credentials and state

| Term | Meaning in this project |
|---|---|
| No-auth mode (`none`) | The MCP server uses the configured mailbox owner and a fixed read-only policy. The route and its access controls determine who can call it. |
| Static-token mode (`static-token`) | A bearer credential maps to the configured mailbox owner. The direct MCP client or tunnel client presents it. |
| OAuth mode (`oauth`) | The deployment mode in which the MCP server authenticates requests using OAuth access tokens. |
| PKCE | Proof Key for Code Exchange. It binds an OAuth authorization code to the client that initiated the authorization request. |
| Bridge credential | The IMAP username and password provided by Bridge. The mail adapter presents it over verified STARTTLS. |
| Bridge public certificate | The public certificate the helper obtains from Bridge and publishes for MCP to verify the local TLS endpoint. Its private key belongs to Bridge. |
| MCP token | A high-entropy bearer secret verified by the MCP server in static-token mode. |
| Tunnel runtime key | The credential the tunnel client uses to poll OpenAI. It authenticates the tunnel process to the control plane. |
| OAuth access token | A credential issued by the authorization server for the MCP endpoint. An access token for this deployment must identify the configured mailbox owner and grant the required scope. |
| Owner binding | The server-side mapping from an authenticated identity or static credential to the configured mailbox owner. No-auth mode selects the configured mailbox directly. |
| `mail.write` | Opt-in capability for drafts, stars, moves and labels. |
| `mail.read_state` | Independent opt-in capability to mark mail read or unread; requires its own client approval policy. |
| `mail.send` | Independent opt-in capability for SMTP submission with durable idempotency receipts. |
| Send receipt | MCP-only persisted outcome and keyed request digest; pending attempts replay as unknown and are never automatically resent. |
| `mail.read` | Baseline permission for the six read tools and attachment resources, also required for writes. OAuth carries it as a scope. |
| Reference key | The persistent MCP server secret that authenticates references and cursors. It is separate from all login credentials. |
| Index key | A generated 32-byte SQLCipher key stored separately from the search database, in the MCP key volume. |
| Bridge volume | The persistent Docker volume or Kubernetes PVC holding Bridge's configuration, Linux keychain and encrypted mail cache. |

## Mail data and identifiers

| Term | Meaning in this project |
|---|---|
| IMAP | Internet Message Access Protocol. The mail adapter uses it to read folders and messages from Bridge. |
| STARTTLS | The IMAP command that upgrades the connection to TLS before the mail adapter presents the Bridge credential. |
| Folder | A selectable IMAP mailbox, including a Proton label exposed by Bridge. “Mailbox owner” refers to the person whose account contains these folders. |
| Folder reference (`folder_ref`) | An opaque, owner-bound identifier returned for a folder. A displayed folder name is for people. |
| UID and UIDVALIDITY | IMAP's per-folder message identifier and the folder generation in which that identifier is valid. The adapter uses both to identify a message. |
| Message reference (`message_ref`) | An authenticated opaque handle to one message in one folder generation for one mailbox owner. |
| Part reference (`part_ref`) | An opaque handle binding one MIME part to a message reference. Attachment listings return it alongside the part's metadata. |
| Attachment resource URI | A `proton-mail://attachment/<part_ref>` URI fetched through authenticated MCP `resources/read`. It returns original decoded file bytes and is not a public download URL. |
| Cursor (`cursor`, `next_cursor`) | An authenticated continuation for a particular search. A result's `next_cursor` becomes the next request's `cursor`. |
| Envelope | The selected message headers returned to the MCP client, including subject, sender, recipients and date. |
| MIME | Multipurpose Internet Mail Extensions, the format describing a message's text, alternative representations and attachments. |

[Documentation index](README.md) · [IMAP specification](https://www.rfc-editor.org/rfc/rfc9051.html)
