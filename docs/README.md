# Documentation index

Start with the [architecture](architecture.md) for the system design and the [shared glossary](glossary.md) for the names used across the repository. The Rust server, Compose files and configurable plugin package are implemented here. A real Bridge account, authorization server and tunnel connection are provisioned by the operator; their acceptance checks are in the deployment guide.

| Page | What it owns |
|---|---|
| [Architecture](architecture.md) | Runtime topology, trust boundaries, persistent state and delivery milestones. |
| [Shared glossary](glossary.md) | Canonical names for components, credentials, folders, references and cursors. |
| [MCP server](mcp-server.md) | Rust modules, request lifecycle, deadlines and error boundaries. |
| [Authentication](authentication.md) | Bridge login, no-auth, static-token and OAuth modes, owner binding and discovery. |
| [Mail tool contract](mail-tools.md) | Public tool names, inputs, outputs, pagination and tool errors. |
| [Mail adapter](mail-adapter.md) | IMAP session lifecycle, read-only fetches, MIME handling and reference validation. |
| [Deployment and recovery](deployment.md) | A step-by-step quickstart for all six variants, followed by networking, credentials, tunnel setup and recovery details. |
| [Bridge image](bridge-image.md) | Bundled image, interactive login, unattended keychain, backup and package upgrades. |
| [Codex plugin](codex-plugin.md) | Packaging, connection, installation and end-to-end verification. |
| [CI and image releases](ci-releases.md) | Dependency updates, selective PR checks, plugin version enforcement, independent image versions and GHCR publishing. |

To understand a read, follow the [mail tool contract](mail-tools.md) into the [mail adapter](mail-adapter.md). To connect a remote Codex client, follow [deployment](deployment.md), [authentication](authentication.md), then the [Codex plugin](codex-plugin.md). The [project README](../README.md) provides the quickstart. [Repository instructions](../AGENTS.md) cover builds and maintenance.
