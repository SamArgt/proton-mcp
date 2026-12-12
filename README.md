# Proton MCP

Self-hosted Rust MCP server for one Proton Mail account. Search mail, optionally index message text, read messages and inspect attachments without changing unread status. Opt-in [write tools](docs/mail-writes.md) add drafts, sending and organization with separate read/unread permission.

Deploy with **Docker Compose** or **Kubernetes and Kustomize**. Both use the same images and private account dashboard. Requires a paid Proton Mail account and Linux amd64 containers.

## Quickstart

- [Docker Compose](docs/deployment-compose.md#quickstart): copy the example TOML, build or pull the images and run `docker compose up -d` from `deploy/`.
- [Kubernetes](docs/deployment-kubernetes.md#quickstart): copy the installation example, run `kubectl apply -k`, then port-forward the dashboard Service.

Open the dashboard to connect Proton, check status and copy the MCP token. [Codex setup](docs/codex-plugin.md)

![Proton MCP account dashboard showing a connected mailbox, search index status and MCP client setup with a masked token](docs/images/dashboard.png)

## Deployment

Choose direct access or an outbound tunnel, with OAuth, a static token or explicit no-auth mode. No-auth grants read-only mailbox access to everyone who can reach the endpoint. Stack releases provide matching images and deployment files; upgrades are manual.

[Deployment guides](docs/deployment.md) · [Technical docs](docs/README.md) · [Agent instructions](AGENTS.md) · [MIT License](LICENSE)
