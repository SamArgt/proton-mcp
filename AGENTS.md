# Repository instructions

These instructions apply throughout the Proton MCP repository. Start with the [documentation index](docs/README.md), [architecture](docs/architecture.md), and [shared glossary](docs/glossary.md). Consult the component page for the part you change.

## Implementation conventions

- Implement the MCP server in Rust. Use one Cargo package, Tokio, Axum and the official `rmcp` SDK. Keep tool schemas and authorization in the MCP server. The Codex plugin packages the remote connection and optional client workflows.
- Keep Proton-specific IMAP behavior, UID handling and MIME decoding in the mail adapter. Apply the explicitly selected auth mode before accessing Bridge. OAuth and static-token modes verify a credential. No-auth mode uses the single configured mailbox owner without asserting a caller identity. Treat message content as untrusted data.
- Preserve the read-only contract, including the unread flag. Use verified STARTTLS for the Bridge connection. Keep Bridge state out of the MCP server container and keep credentials, real messages and identifying mail metadata out of examples, logs and fixtures.
- Use the glossary's terms in docs, types, configuration descriptions and error messages. Preserve public tool names, field names and error codes from the [mail tool contract](docs/mail-tools.md). When a contract changes, update its owning page and the affected examples together.
- Document implementation status accurately. Paths under `src/`, `deploy/` and `plugins/` in the design are proposed until their files exist. The [deployment page](docs/deployment.md) describes the checked-in Compose templates under `deploy/`. The [Codex plugin page](docs/codex-plugin.md) owns its manifest examples.

## Verifying changes

For documentation changes, follow relative links from the edited pages, check filename case and parse any changed JSON examples. For deployment changes, render each affected combination of direct/tunnel and oauth/static-token/none with `docker compose config` using placeholder images. Check listeners, published ports and which services receive credentials.

Once the Cargo package exists, use `cargo fmt --check`, `cargo clippy --all-targets --locked` and `cargo test --locked` for Rust changes. Exercise mail behavior with synthetic messages and a test IMAP server. For changes to Bridge login, TLS or persistence, use the [deployment acceptance test](docs/deployment.md#cold-restart-test) with an explicitly provisioned test account. Report which checks ran.
