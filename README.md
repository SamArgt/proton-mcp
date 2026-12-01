# Proton MCP

Proton MCP is a design for a self-hosted Rust MCP server and a Codex plugin that give a mailbox owner read-only access to Proton Mail. A typical request is “Find the latest invoice from my ISP and tell me the PDF filename.” Codex can search message headers, read the matching message if needed, and list its attachments while preserving the unread flag.

**The project is at the design stage.** This repository contains the architecture, tool contracts and configurable Compose deployment templates. The Rust binary, container images and installable Codex plugin are planned deliverables.

## How it fits together

Docker Compose runs the Rust MCP server alongside Proton Mail Bridge. Choose a direct connection or add OpenAI Secure MCP Tunnel as a third service with no published ports. Independently select OAuth, a static MCP token or explicit no-auth mode. In no-auth mode, every caller able to reach the MCP endpoint can read the deployment’s configured mailbox. The first deployment targets one mailbox owner with a paid Proton Mail account on an x86-64 Linux host. [Proton Mail Bridge for Linux](https://proton.me/support/bridge-for-linux)

| First-release tool | What the mailbox owner can do |
|---|---|
| `mail_list_folders` | Discover selectable folders and labels. |
| `mail_search` | Find messages by sender, recipient, subject, date or unread status. |
| `mail_read` | Read a selected message's envelope and text. |
| `mail_list_attachments` | Inspect attachment names, types and sizes. |

## Where to start

- Read the [architecture](docs/architecture.md) for the trust boundaries and delivery milestones.
- Use the [documentation index](docs/README.md) to find implementation details for each component and the [shared glossary](docs/glossary.md) for project terminology.
- See [deployment and recovery](docs/deployment.md) for the six variants, Compose commands, credentials and first-login process.
- Follow the [repository instructions](AGENTS.md) when contributing.
