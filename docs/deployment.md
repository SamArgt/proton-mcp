# Deployment

Choose the platform, start the deployment and open the private account dashboard to connect Proton Mail. Both platforms use the same MCP and Bridge images, authentication modes and mail capabilities.

| Platform | Start here | Operator workflow |
|---|---|---|
| Docker Compose | [Docker guide](deployment-compose.md#quickstart) | From `deploy/`, copy the example TOML, build or pull the images and run `docker compose up -d` for direct access. |
| Kubernetes | [Kubernetes guide](deployment-kubernetes.md#quickstart) | Copy the Kustomize example, edit its TOML and run `kubectl apply -k`. |

A paid Proton Mail account is required. Bridge runs on Linux amd64. One installation serves one account; normal upgrades preserve the Bridge session, persistent keys and [operational state](state-schema.md). Indexing and mail writes default off.

The dashboard shows the connection URL and authentication instructions. Use **Copy** or **Reveal** for the generated MCP token in static-token mode. Verify mailbox access with `mail_list_folders`.

Direct and tunnel routes both support static-token, OAuth and no-auth. No-auth grants read-only mailbox access to everyone able to reach MCP. Dashboard access is independently controlled by its private operator route, regardless of MCP authentication.

## Operations and acceptance

- Upgrades: [Docker](deployment-compose.md#upgrades) · [Kubernetes](deployment-kubernetes.md#upgrades)
- Persistent state: [Docker](deployment-compose.md#persistent-state) · [Kubernetes](deployment-kubernetes.md#persistent-state)
- Provisioned test-account acceptance: [Docker](deployment-compose.md#cold-restart-test) · [Kubernetes](deployment-kubernetes.md#cold-restart-test)
- Configuration: [operator settings and standalone operation](configuration.md)

[Documentation index](README.md) · [Architecture](architecture.md) · [Authentication](authentication.md)
