# Configuration

Configuration describes operator choices. The application owns internal listeners, generated-file paths, protocol bounds, queue sizes, batching, polling and timeouts. Unknown settings, including removed tuning fields, are rejected rather than ignored.

Start with [the Compose example](../deploy/config.example.toml) or [the Kubernetes example](../deploy/kubernetes/example/config.toml). Both examples list every supported operator setting with its purpose and default. Optional sections and values are commented out; uncomment the section header and the keys you need. Values without defaults are labeled as examples and identify when they are required. The complete parser contract lives in [operator.rs](../src/config/operator.rs).

## Setup choices

| Settings | When to configure |
|---|---|
| `auth_mode` | Required: `static-token`, `oauth` or `none`. The example selects static-token. |
| `deployment.route` | Defaults to `direct`; select `tunnel` for the tunnel route. |
| `deployment.tunnel_id` | Required for a tunnel. Supply its runtime key separately. |
| `oauth.issuer`, `oauth.subject`, `oauth.resource` | Required for OAuth: authorization server, authorized subject and exact resource audience. |
| `deployment.oauth_trusted_origins` | Required for OAuth through a tunnel; newline-separated trusted discovery origins. |
| `dashboard.origin`, `dashboard.mcp_url` | External URLs when using a private proxy. Local URLs derive from host mappings if omitted. |
| `allowed_hosts`, `allowed_origins` | Explicit MCP host and browser-origin allowlists. Defaults accept local hosts and no browser origins. Origin entries require an explicit port. |
| `write.permissions.write`, `.read_state`, `.send` | Independent authorization choices, all off by default. No-auth cannot enable them. |

`oauth.metadata_url` normally derives from the resource URL: `https://proton.example.com/mcp` produces `https://proton.example.com/.well-known/oauth-protected-resource/mcp`. Override it when discovery routing differs. A changed public MCP URL still needs matching `allowed_hosts` and, with OAuth, an exact resource audience; the application does not broaden trust automatically.

## Optional flexibility

| Settings | Defaults and purpose |
|---|---|
| `deployment.project_name` | `proton-mcp`; identifies the Compose installation and its volumes. Keep stable for an existing installation. |
| `deployment.mcp_host`, `.dashboard_host` | `127.0.0.1`; host bindings must remain loopback. |
| `deployment.mcp_port`, `.dashboard_port` | `8765`, `8766`; change host ports to avoid collisions. Internal ports stay fixed. |
| `deployment.mcp_image`, `.bridge_image`, `.tunnel_image` | Omit for release pins, or local development tags in a source checkout. |
| `deployment.tunnel_secrets_directory` | `private/tunnel`, relative to the Compose config file. Contains `runtime-key` and, for static-token tunneling, `mcp-authorization`. |
| `index.enabled` | `false`; opt in to persistent encrypted full-text indexing. |
| `index.max_database_bytes` | 1 GiB for the main database; reserve extra journal space. |
| `index.rebuild_generation` | `0`; increment for an explicit cache rebuild, never decrease. |
| `write.max_receipts` | 10,000; reaching capacity blocks new sends without deleting existing receipts. |
| `write.writes_per_minute`, `.sends_per_minute` | 60 and 10; process-local activity limits. |
| `observability.metrics.enabled` | `false`; enable private metrics. |
| `deployment.monitoring_network` | Optional external Compose network for a trusted scraper. |
| `deployment.metrics_host` | `127.0.0.1`; optional host-agent publishing remains loopback. |
| `deployment.mcp_metrics_port`, `.dashboard_metrics_port` | `0` (not published); optional host ports for metrics. |
| `observability.traces.enabled`, `.endpoint` | Disabled; enabling requires the full OTLP HTTP/protobuf signal URL. |
| `observability.traces.sample_ratio` | `1.0`; control trace volume. |
| `observability.traces.bearer_token`, `.custom_ca` | `false`; enable loading `bearer-token` and/or `ca.pem` from telemetry secrets. Bearer authentication requires HTTPS. |
| `deployment.telemetry_secrets_directory` | `private/telemetry`, relative to the Compose config; native processes resolve relative paths from their working directory. |

Kubernetes images, namespace, storage class, PVC sizes, resources and Secret mounts remain installation-overlay settings. Its tunnel and monitoring components must match the selected application features. See [Kubernetes deployment](deployment-kubernetes.md).

## Application-owned settings

Managed MCP listens on container/Pod port 8765, using wildcard binding for direct access and loopback for tunnels. The dashboard uses port 8766. Enabled metrics use private ports 9464 and 9465; tunnel health uses loopback port 8080. Bridge inputs and sending identity come from the helper's published snapshot.

The stable internal mailbox-owner label is `personal`. OAuth subject authorization and the helper's Proton account binding remain separate checks.

State paths are fixed and retain the established volume layout:

| State | Managed path |
|---|---|
| Published Bridge snapshot | `/run/guided-mail` |
| Reference key, MCP token, index key | `/etc/proton-mcp/reference-key`, `/etc/proton-mcp/mcp-token`, `/etc/proton-mcp/index-key` |
| Dashboard token copy and control socket | `/run/dashboard-token/mcp-token`, `/run/bridge-control/control.sock` |
| Search cache and progress | `/var/lib/proton-mcp/index/search.db`, `/run/index-status/status.json` |
| Durable send receipts | `/var/lib/proton-mcp/sends` |

There are no `[mail]`, `[http]`, `[auth_limits]`, `[guided]` or `[bridge_helper]` operator sections. Internal `MailLimits`, `AuthLimits`, index, dashboard and exporter defaults own their quantitative bounds. Supported message limits remain 32 KiB serialized content, 50 recipients and 16 label changes. This simplification never resets Bridge, keys or send receipts; cache rebuilds still require an explicit operator action.

## Standalone operation

[config.standalone.toml](../deploy/config.standalone.toml) serves an externally managed Bridge without the account dashboard. Set the absolute `standalone.state_directory` and the external Bridge address, TLS server name, pinned public certificate file and credential file under `[standalone.bridge]`. Credentials use `username` and `password` TOML fields; never put them in the operator config. STARTTLS and certificate verification remain mandatory.

The native listener defaults to `127.0.0.1:8765`; `standalone.listen_addr` can select another interface or port. Standalone operation uses the direct route. It does not support indexing because there is no helper-published authoritative Proton account binding. If enabling writes, supply `standalone.sender` and, if different from the default, `standalone.smtp_address` (loopback STARTTLS, default port 1025).

Run `proton-mcp serve --config /absolute/path/config.toml`. MCP generates missing keys under `state_directory/keys/` and reuses them on restart; retrieve `keys/mcp-token` through your local secret-management workflow. Send receipts live under `state_directory/sends/`. Back up both keys and receipts. No dashboard token copy is published. Native metrics bind loopback on the fixed metrics ports. Optional trace credentials use the configured telemetry secrets directory with the same fixed filenames.

[Documentation index](README.md) · [Authentication](authentication.md) · [Search index](search-index.md)
