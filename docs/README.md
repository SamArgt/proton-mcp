# Documentation index

Start with the [architecture](architecture.md) for the system design and the [shared glossary](glossary.md) for the names used across the repository. These pages describe the intended first release.

| Page | What it owns |
|---|---|
| [Architecture](architecture.md) | Runtime topology, trust boundaries, persistent state and delivery milestones. |
| [Shared glossary](glossary.md) | Canonical names for components, credentials, folders, references and cursors. |
| [MCP server](mcp-server.md) | Rust modules, request lifecycle, deadlines and error boundaries. |
| [Authentication](authentication.md) | Bridge login, no-auth, static-token and OAuth modes, owner binding and discovery. |
| [Mail tool contract](mail-tools.md) | Public tool names, inputs, outputs, pagination and tool errors. |
| [Mail adapter](mail-adapter.md) | IMAP session lifecycle, read-only fetches, MIME handling and reference validation. |
| [Deployment and recovery](deployment.md) | Six route/auth variants, Compose templates, tunnel setup, secret mounts, first login and recovery. |
| [Codex plugin](codex-plugin.md) | Packaging, connection, installation and end-to-end verification. |

To implement a first read, follow the [mail tool contract](mail-tools.md) into the [mail adapter](mail-adapter.md). To connect a remote Codex client, follow [deployment](deployment.md), [authentication](authentication.md), then the [Codex plugin](codex-plugin.md). The [project README](../README.md) describes the release scope. [Repository instructions](../AGENTS.md) cover contributions.
