# Proton MCP

Self-hosted Rust MCP server for one Proton Mail account. Search mail, optionally index message text, read messages and list attachments without changing unread status. Opt-in [write tools](docs/mail-writes.md) add drafts, sending and organization with separate read/unread permission. Includes Docker images and a configurable Codex plugin.

Requires a paid Proton Mail account, Docker Compose 2.24.4+ and Python 3.11+ (or `uv`) on x86-64 Linux. Development builds use Rust 1.97.1.

## Quickstart

Configure `deploy/config.toml`, start the stack with the TOML-driven Compose launcher and open the private account dashboard at `http://127.0.0.1:8766` to connect Proton Mail and check status. The dashboard handles sign-in and account status. [Deployment quickstart](docs/deployment.md#quickstart) · [Codex setup](docs/codex-plugin.md)

## Deployment

Upgrade manually with `python3 deploy/compose.py upgrade --latest`, or select `--release vMAJOR.MINOR.PATCH`. Each release supplies the matching MCP, Bridge and tunnel images. [Upgrade guide](docs/deployment.md#manual-upgrades)

Choose direct HTTPS or an outbound tunnel, with OAuth, a static token or explicit no-auth mode. No-auth grants mailbox access to everyone who can reach the endpoint. [Deployment guide](docs/deployment.md) · [Technical docs](docs/README.md) · [Agent instructions](AGENTS.md)
