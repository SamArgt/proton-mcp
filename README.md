# Proton MCP

Self-hosted Rust MCP server for one Proton Mail account. Search an encrypted local index, read messages and inspect attachments without changing unread status. Opt-in [write tools](docs/mail-writes.md) add drafts, sending and organization with separate read/unread permission.

Deploy with **Docker Compose** or **Kubernetes and Kustomize**. Both use the same images and private account dashboard. Requires a paid Proton Mail account and Linux amd64 containers.

## Quickstart

- [Docker Compose](docs/deployment-compose.md#quickstart): copy the example TOML, build or pull the images and run `docker compose up -d` from `deploy/`.
- [Kubernetes](docs/deployment-kubernetes.md#quickstart): copy the installation example, run `kubectl apply -k`, then port-forward the dashboard Service.

Sign in to Proton in the dashboard, then [connect Codex or ChatGPT](docs/codex-plugin.md).

![Proton MCP account dashboard showing a connected mailbox, search index status and MCP client setup with a masked token](docs/images/dashboard.png)

## Available tools

All tools require [`mail.read`](docs/mail-tools.md). The server lists each [write tool](docs/mail-writes.md) only if the client has the additional permission shown below.

| Tool | Description | Additional permission |
|---|---|---|
| `mail_list_folders` | List available folders and labels. | — |
| `mail_search` | Search one folder using full-text queries and filters. | — |
| `mail_read` | Read message headers and text without marking the message as read. | — |
| `mail_list_attachments` | List attachment names, types and sizes without downloading the files. | — |
| `mail_read_attachment` | Preview supported images and text files or extract text from a PDF. | — |
| `mail_get_attachment` | Retrieve the original file or a link to its MCP resource. | — |
| `mail_create_draft` | Save a plain-text draft without sending it. | `mail.write` |
| `mail_update_draft` | Edit a plain-text draft using its current revision. | `mail.write` |
| `mail_set_starred` | Star or unstar a message. | `mail.write` |
| `mail_move` | Move a message to another folder, including Archive or Trash. | `mail.write` |
| `mail_update_labels` | Add or remove existing labels on a message. | `mail.write` |
| `mail_set_read_state` | Mark a message as read or unread. | `mail.read_state` |
| `mail_send` | Send a plain-text message and leave saved drafts unchanged. | `mail.send` |

## Deployment

Choose direct access or an outbound tunnel, with OAuth, a static token or explicit no-auth mode. No-auth grants read-only mailbox access to everyone who can reach the endpoint. Stack releases provide matching images and deployment files.

[Deployment guides](docs/deployment.md) · [Technical docs](docs/README.md) · [Agent instructions](AGENTS.md) · [MIT License](LICENSE)
