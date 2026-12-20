# Documentation index

Start with the [architecture](architecture.md) for the system design and the [shared glossary](glossary.md) for the names used across the repository. For installation, follow [Deployment](deployment.md), then manage the account in the dashboard.

| Page | What it owns |
|---|---|
| [Architecture](architecture.md) | Deployment-agnostic components, connection routes, access boundaries and state ownership. |
| [Shared glossary](glossary.md) | Canonical names for components, credentials, folders, references and cursors. |
| [MCP server](mcp-server.md) | Rust modules, request lifecycle, deadlines and error boundaries. |
| [MCP Events](mcp-events.md) | Enable a dot to monitor selected folders, manage filters and receive signed webhooks. |
| [Operational state database](state-schema.md) | Send receipts, event subscriptions, checkpoints, migrations, backups and recovery. |
| [Observability](observability.md) | Private metrics, JSON logs, shared OTLP export, deployment wiring and signal/privacy contracts. |
| [Development tools](development.md) | Install MCP Inspector and inspect the local server through its browser UI or CLI. |
| [Authentication](authentication.md) | Bridge login, no-auth, static-token and OAuth modes, owner binding and discovery. |
| [Mail tool contract](mail-tools.md) | Public tool names, inputs, outputs, pagination and tool errors. |
| [Mail writes](mail-writes.md) | Opt-in drafts, sending and organization; independent read-state policy, receipts and acceptance. |
| [Full-text search index](search-index.md) | Database paths and volumes, stored data, synchronization, coverage, schema validation and rebuild flows. |
| [Index database schema](index-schema.md) | Tables, columns, constraints, logical relationships, FTS triggers, search snapshots and current schema version. |
| [Mail adapter](mail-adapter.md) | IMAP session lifecycle, read-only fetches, MIME handling and reference validation. |
| [Configuration](configuration.md) | Operator choices, optional settings, internal defaults and standalone setup. |
| [Deployment](deployment.md) | Choose Docker Compose or Kubernetes. |
| [Docker Compose deployment](deployment-compose.md) | Container/network topology and image mapping, quickstart, route/auth settings, upgrades, recovery and acceptance. |
| [Kubernetes deployment](deployment-kubernetes.md) | StatefulSet/Service topology and image mapping, Kustomize, port-forwarding, tunnel setup, storage and upgrades. |
| [Account dashboard](guided-setup.md) | The always-on operator UI for sign-in, service status, reconnecting a mailbox and copying the MCP token. |
| [Bridge image](bridge-image.md) | Verified package, login helper, unattended keychain and image maintenance. |
| [Connect Codex or ChatGPT](codex-plugin.md) | Local and remote MCP connections, authentication, Secure MCP Tunnel, optional Codex skills and verification. |
| [CI and image releases](ci-releases.md) | Dependency updates, selective PR checks, plugin version enforcement, one stack version, manual upgrades and GHCR publishing. |

[Repository instructions](../AGENTS.md) define build commands, ownership and required checks.
