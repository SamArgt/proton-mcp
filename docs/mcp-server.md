# MCP server

`proton-mcp` will be one Rust binary with one Tokio runtime. Axum handles HTTP routing. The official Rust MCP SDK, `rmcp`, supplies tool discovery, schema generation and Streamable HTTP. Mount its `StreamableHttpService` at `/mcp`. Make OAuth discovery reachable over the chosen route in OAuth mode. Apply the selected auth mode to every MCP request. [Rust MCP SDK](https://github.com/modelcontextprotocol/rust-sdk)

## Proposed Rust modules

| Path | Responsibility |
|---|---|
| `src/main.rs` | Read configuration and secret files, construct the mail adapter and auth mode, mount routes, and manage shutdown. |
| `src/auth.rs` | Resolve the request according to the selected auth mode and attach the configured mailbox owner and allowed permissions. Publish discovery metadata only for OAuth. |
| `src/mcp.rs` | Register the four tools, expose typed schemas and map Rust results into MCP structured results and tool errors. |
| `src/mail/mod.rs` | Define typed mail operations, limits, references and cursors. |
| `src/mail/bridge.rs` | Execute read-only IMAP operations against Bridge. |
| `src/mail/mime.rs` | Select MIME parts, decode bounded text and extract attachment metadata. |

## Request lifecycle

1. **Start up.** Require an explicit `--auth-mode oauth|static-token|none`, read the route’s `PROTON_MCP_LISTEN_ADDR`, and validate Bridge settings, common secrets and inputs for the selected mode before serving. Missing or unknown modes fail startup. Never fall back to no-auth mode on a validation error. A configuration error should say which setting failed without printing its value.
2. **Resolve access.** In OAuth and static-token modes, Axum middleware checks the bearer credential and owner binding for each request. In no-auth mode it attaches the configured mailbox owner and fixed read-only permissions. Caller-supplied identity headers and tool arguments cannot change this selection. Tool discovery advertises schemas without opening an IMAP session.
3. **Dispatch.** A `tools/call` request names a tool and supplies arguments. Deserialize into its typed input, enforce limits and `mail.read`, and pass the resolved mailbox owner to the mail adapter. No tool accepts identity or network configuration in its arguments.
4. **Read.** The mail adapter acquires a permit, opens a verified IMAP session and executes the operation within the request deadline. The handler awaits that work within the request lifetime so cancellation discards the session.
5. **Respond.** Return the documented fields in MCP structured content. A completed search with zero matches is a successful result. A backend failure is a tool error. Record duration, tool name, result count and error class. Keep subjects, addresses, bodies, filenames, search terms and credentials out of logs.

HTTP authentication failures, MCP protocol errors and mail tool errors have different consumers. The [authentication page](authentication.md) defines HTTP responses. The SDK handles malformed MCP requests and unknown methods. The [mail tool contract](mail-tools.md) defines the tool-level errors callers can act on.

[Documentation index](README.md) · [Shared glossary](glossary.md) · [Mail adapter](mail-adapter.md)
