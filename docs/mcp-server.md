# MCP server

`proton-mcp` is one Rust binary with one Tokio runtime. Axum handles HTTP routing. The official Rust MCP SDK, `rmcp`, supplies tool discovery, schema generation and Streamable HTTP at `/mcp`. OAuth discovery is available only in OAuth mode. The selected auth mode applies to every MCP request. [Rust MCP SDK](https://github.com/modelcontextprotocol/rust-sdk)

## Rust modules

| Path | Responsibility |
|---|---|
| `src/deployment.rs` | Local health probes, private Kubernetes volume setup and preparation of the official tunnel configuration and derived authorization header. |
| `src/main.rs` and `src/runtime.rs` | Parse CLI arguments and run the shared service lifecycle, listener and shutdown. |
| `src/dashboard/` | Separate Axum command serving the private UI, constrained Bridge operations over a Unix socket and on-demand access to the static MCP token copy. |
| `src/guided.rs` | Generate persistent MCP keys, publish the dashboard token copy, load the published Bridge snapshot and detect replacement snapshots. |
| `src/config.rs` and `src/config/operator.rs` | Parse strict operator settings, resolve internal defaults and validate startup settings. |
| `src/observability/` | Bounded metrics, sanitized JSON events, operation guards, trace context and optional batched OTLP export. |
| `src/server.rs` | Mount Streamable HTTP and discovery routes with auth and host/origin restrictions. |
| `src/auth.rs` | Resolve the request according to the selected auth mode and attach the application's fixed mailbox owner and allowed permissions. Publish discovery metadata only for OAuth. |
| `src/storage/` | Open the private SQLCipher state database, bind the owner, apply numbered migrations and serialize short blocking operations for receipts and events. |
| `src/events.rs` and `src/events/` | Manage [event subscriptions](mcp-events.md), encrypted delivery state, signed challenges and background delivery. |
| `src/mail/bridge/events.rs` | Share bounded read-only scans and fetch new message headers for active subscriptions. |
| [Tool definitions](../src/mcp/tools.rs) | Register the names, capabilities, input and output types, schemas and annotations for six read and seven write tools. |
| [MCP handler](../src/mcp.rs) | Check permissions, dispatch typed calls, expose attachment resources and map results and errors. |
| `src/index.rs` and `src/index/search.rs` | Encrypted FTS5 database, coverage, query snapshots and bounded blocking database work. |
| `src/index/schema.rs` and `src/index/migrations/001_index.sql` | Validate the current index schema and account binding; initialize an empty database atomically. |
| `src/mail/mod.rs` | Define typed mail operations, limits and adapter entrypoints. |
| `src/mail/receipts.rs` | Look up, reserve and complete send receipts in the shared state database independently of SMTP. |
| `src/mail/refs.rs` | Authenticate owner-bound typed references and search cursors. |
| `src/mail/bridge.rs` | Execute read-only IMAP operations against Bridge; `bridge/writing.rs` owns explicit writes and `bridge/smtp.rs` owns pinned SMTP. |
| `src/mail/bridge/indexing.rs` | Synchronize index content through bounded IMAP reads and validate indexed search candidates against Bridge. |
| `src/mail/tls.rs` | Verify exact Bridge certificate pins, names, validity, usage and TLS signatures. |
| `src/mail/wire.rs` | Bound IMAP protocol lines, declared literals and nesting before parsing. |
| `src/mail/mime.rs` | Select MIME parts, decode bounded text and extract attachment metadata. |
| `src/mail/attachment.rs` | Decode original attachment bytes and produce bounded text, image and PDF previews. |

The transport uses stateless requests and JSON responses; callers do not need a persistent MCP session ID. Indexed pagination separately maintains short-lived search snapshots. The public `/healthz` endpoint checks HTTP liveness only; it does not open an IMAP session or prove that Bridge is ready. MCP request bodies are limited to 64 KiB by internal policy. Host and Origin checks use explicit configured allowlists; see [direct route setup](deployment-compose.md#direct-route-setup).

Tool input schemas are generated from the Rust input types. The shared generator recursively expresses type unions as `anyOf` branches with one type each, including nullable search filters and draft patch fields in `$defs`. This avoids MCP Inspector's type-array portability warnings while preserving explicit nulls, optional fields and validation constraints. Existing composition rules remain independent constraints; annotation values such as defaults and examples are not rewritten. This schema representation does not establish compatibility with every hosted client.

Every tool advertises an object `outputSchema` generated from its Rust serialization contract. Both the success payload and the shared structured error are valid alternatives because some clients validate even when `isError` is true. The success shape of `mail_read` allows a message preview or a complete draft. Output schemas inline nested types and omit Rust-specific integer format hints. The Python and TypeScript SDK integration tests exercise discovery and validation.

With events enabled, the server advertises `events` and dispatches `events/list`, `events/subscribe` and `events/unsubscribe` through the SDK custom request handler. The HTTP transport remains stateless. Shutdown cancels scans and delivery together.

## Request lifecycle

1. **Start up.** Load the TOML file selected by `--config`, including auth mode and deployment route; derive internal listeners and state paths; Compose mounts this file for the service. Generate missing MCP keys and validate the selected auth configuration. Wait for the first published mailbox, then load its credential and certificate before binding MCP. With sending or events enabled, open and migrate [operational state](state-schema.md) before serving requests. Unlock the separate search database, validate its current account/schema or initialize an empty database atomically under the writer lock before opening the HTTP listener. Failed initialization rolls back and stops startup. A replacement snapshot triggers shutdown so Compose restarts MCP with the new settings. Configuration errors identify the failed setting without exposing its value.
2. **Resolve access.** In OAuth and static-token modes, Axum middleware checks the bearer credential and owner binding for each request. In no-auth mode it attaches the application's fixed mailbox owner and fixed read-only permission. Authenticated modes attach their effective capability grants. Caller-supplied identity headers and tool arguments cannot change this selection. Tool discovery advertises schemas without opening an IMAP session.
3. **Dispatch.** A `tools/call` request names a tool and supplies arguments. Resolve it through the same registry used for discovery and annotations, reject unknown names, check its capability, deserialize into its typed input, enforce limits and baseline `mail.read`, and pass the resolved mailbox owner to the mail adapter. No tool accepts identity or network configuration in its arguments.
4. **Read.** The mail adapter acquires a permit, opens a verified IMAP session and executes the operation within the request deadline. Indexed search includes its shared-lock wait as well as the permit wait in that deadline. The handler awaits that work within the request lifetime so cancellation discards the session.
5. **Respond.** Return the documented fields in MCP structured content. The SDK also supplies a JSON text block for compatibility. Clients should pass one representation to the model. Use `link_only` with `mail_get_attachment` when the client can retrieve resources separately. A completed search with zero matches is a successful result. A backend failure is a tool error. Record duration, tool name, result count and error class. Keep subjects, addresses, bodies, filenames, search terms and credentials out of logs. The binary enables only sanitized `proton_mcp=info` events and disables dependency logging; `RUST_LOG` does not override this filter.

HTTP authentication failures, MCP protocol errors and mail tool errors have different consumers. The [authentication page](authentication.md) defines HTTP responses. The SDK handles malformed MCP requests and unknown methods. The [mail tool contract](mail-tools.md) defines the tool-level errors callers can act on.

Attachment `resources/read` requests apply the same authorization and cancellation boundary as tool calls, then invoke the same complete-file retrieval path. Resource discovery never scans IMAP: a template is advertised and individual links come from attachment listings. Binary resources contain MIME-decoded bytes encoded as base64, while readable previews use text or image content. Resource errors use JSON-RPC errors with stable mail codes in `data.code`. The client owns file saving; no public download route is added.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail adapter](mail-adapter.md)

## Write execution

`src/mail/write.rs` owns write schemas and limits; `compose.rs` validates the
supported plain-text MIME boundary; `receipts.rs` persists bounded send outcomes.
Authorization is checked before backend access even for tools omitted from
discovery. Cancellation of writes reports an unknown outcome rather than a
retryable read error. The receipt store retains pending sends after cancellation.
[Write contracts](mail-writes.md) · [Client policy](codex-plugin.md#independent-write-approvals)

## Deployment commands

Optional [observability](observability.md) starts before guided mailbox activation: private metrics remain available while `/healthz` is absent. Operation guards record semantic outcomes even when futures are dropped. Trace context crosses the HTTP/MCP task boundary explicitly; backend stage spans retain bounded names and exclude arguments. Shutdown attempts a bounded export flush.

`healthcheck --config PATH --target mcp|dashboard` probes only loopback, without proxy environment variables, redirects, credentials or mailbox access, with a two-second timeout. The dashboard probe sends its configured origin authority as Host and checks the page independently of Bridge. MCP readiness checks `/readyz`. Before guided activation neither MCP endpoint has a listener.

### Service health and worker supervision

- `GET /healthz` checks the HTTP listener. The dashboard helper and tunnel startup use this signal so discovery can run while Bridge recovers.
- `GET /readyz` returns 200 after a successful mailbox check, or 503 before the first success, after a failed check, when the last success is 45 seconds old, or during shutdown. The response contains no account details. Neither HTTP probe initiates mail access.
- Once MCP starts listening, an independent worker immediately lists folders through the existing verified STARTTLS connection flow. It uses the shared IMAP permits and a ten-second total ceiling, including queueing. It waits 30 seconds after success or ten seconds after failure before checking again. This runs independently of indexing and events. It reads no messages. Readiness measures recent IMAP availability. It does not certify external OAuth, SMTP, index freshness or webhook delivery.

The runtime monitors the readiness and index workers and any enabled event workers. An unexpected return or panic cancels the other workers and stops HTTP serving. The runtime allows up to 15 seconds for workers and HTTP requests to drain, then returns an error so Compose or Kubernetes can restart MCP. Ordinary mailbox failures leave MCP running so readiness can recover automatically.

`prepare-tunnel --config PATH --output-dir DIRECTORY` is an init-only command. It validates the tunnel route/listener and selected auth settings, reuses the persistent static token, and atomically writes owner-only native tunnel configuration, a nonsecret health URL and, in static-token mode, a derived bearer header. The output must be separate from persistent state. OAuth/none remove a stale header. JSON serialization is used as valid YAML to avoid interpolating configuration into shell commands. The runtime key is referenced by path and never read by this command.
