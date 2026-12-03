# Proton MCP

Self-hosted Rust MCP server for one Proton Mail account. Search mail, read text and list attachments without changing unread status. Includes Docker images for the server and Proton Mail Bridge, plus a configurable Codex plugin.

**Requirements:** a paid Proton Mail account and Docker Compose on x86-64 Linux. Native MCP server builds require Rust 1.97.1 and a running Bridge.

## Quickstart

[Choose your variant and follow the setup walkthrough](docs/deployment.md#choose-a-variant). It covers all six direct/tunnel and authentication combinations, from Bridge login to your first mail query. [Codex setup](docs/codex-plugin.md).

## Deployment

Choose direct HTTPS or an outbound tunnel, with OAuth, a static token or explicit no-auth mode. No-auth grants mailbox access to everyone who can reach the endpoint. [Deployment guide](docs/deployment.md) · [Technical docs](docs/README.md) · [Agent instructions](AGENTS.md)
