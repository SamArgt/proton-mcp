# Observability

Proton MCP integrates with shared monitoring infrastructure. Metrics and traces are opt-in; sanitized JSON logs always go to stdout. The deployment does not install a collector, storage backend, Grafana, dashboards or alert rules.

```mermaid
flowchart LR
    App["MCP server + account dashboard"]
    Helper["Bridge login helper"]
    Metrics["Shared metrics scraper"]
    Logs["Shared host/node log collector"]
    Collector["Shared OTLP collector"]
    Storage["Existing metrics, log and trace backends"]
    UI["Existing Grafana / backend UI"]
    Metrics -->|Scrape private /metrics| App
    App -->|JSON stdout| Logs
    Helper -->|Sanitized JSON stdout| Logs
    App -->|Push OTLP HTTP/protobuf| Collector
    Metrics --> Storage
    Logs --> Storage
    Collector --> Storage
    UI -->|Query| Storage
```

A collector is a running service, commonly an OpenTelemetry Collector or Grafana Alloy container. It receives, processes and forwards telemetry; storage and querying belong to the backends. An existing collector can serve multiple applications, including a standalone Compose deployment. Container stdout needs a collector on the Docker host or Kubernetes node; a remote OTLP endpoint alone cannot read those logs.

## Runtime configuration

Edit the selected TOML and recreate the services. MCP and the dashboard use separate service names and metrics listeners.

```toml
[observability.metrics]
enabled = true
mcp_listen_addr = "0.0.0.0:9464"
dashboard_listen_addr = "0.0.0.0:9465"

[observability.traces]
enabled = true
endpoint = "https://collector.example.internal/v1/traces"
sample_ratio = 0.1
queue_capacity = 2048
batch_size = 256
batch_interval_ms = 1000
export_timeout_ms = 3000
shutdown_timeout_ms = 5000
# Optional files, readable by UID/GID 10001:
# bearer_token_file = "/run/telemetry-secrets/bearer-token"
# ca_certificate_file = "/run/telemetry-secrets/ca.pem"
```

The endpoint is the complete OTLP HTTP/protobuf URL, including `/v1/traces`, normally on port 4318. OTLP gRPC/4317 is not supported. Use HTTPS across untrusted networks; bearer authentication requires it. CA verification remains enabled; an optional PEM adds trust without disabling hostname verification. Redirects and proxy environment variables are disabled. The bearer file contains only the token, without `Bearer `.

Omitted observability settings disable both listeners/exporters. Native default metrics addresses are loopback; container examples use wildcard addresses, but remain disabled until selected. Metrics ports must differ from each other and application ports. Invalid enabled settings or unreadable configured secrets fail startup. Healthcheck, key preparation and index rebuild commands never bind metrics or create exporters.

The trace queue is bounded per process, including spans currently exporting. Full queues drop spans; requests do not wait for export. The SDK retries transient failures within the export time budget. Shutdown attempts a bounded flush; queued telemetry may be lost. Rust stdout uses a lossy 1,024-record queue so a slow log sink cannot block mail calls. Telemetry failure does not change mail results, health probes or readiness.

## Standalone Docker Compose

Choose a trusted shared Docker network, or loopback host ports for a collector running on the host. Both options work with direct/tunnel routes and every auth mode. Add these keys to the existing `[deployment]` section, then enable metrics/traces above:

```toml
# Existing network managed by your monitoring stack; optional.
monitoring_network = "monitoring"
# Optional host-agent access; zero/omitted means no port mapping.
metrics_host = "127.0.0.1"
mcp_metrics_port = 9464
dashboard_metrics_port = 9465
# Relative to this TOML; used only when trace credential files are configured.
telemetry_secrets_directory = "private/telemetry"
```

On the shared network, scrape `bridge:9464/metrics` and `dashboard:9465/metrics`. MCP shares Bridge's network namespace. Set the trace URL to reachable collector DNS, for example `http://otel-collector:4318/v1/traces`. For multiple Proton deployments on one network, use their unique container names/discovery labels instead of ambiguous service aliases.

The monitoring network is an operator trust boundary: it also reaches other wildcard-bound listeners, including the private dashboard. Join only trusted services. Without a shared network, the host agent can scrape `127.0.0.1:9464` and `127.0.0.1:9465`. Inside a container, `localhost` refers to its own network namespace; use a routable collector address, or Docker Desktop's host gateway when the collector runs on the host. The dashboard's admin network permits outbound export.

The launcher binds only configured `bearer-token`/`ca.pem` files into MCP and the dashboard, read-only. Bridge and the tunnel receive no telemetry credential mounts. No ports are added to the tunnel, and the MCP application's existing listener rules remain in force.

## Kubernetes

In the ignored installation's `kustomization.yaml`, add `../components/monitoring` under `components`, alongside `../components/tunnel` if used. Enable metrics in TOML. The component adds one ClusterIP Service, `proton-mcp-metrics`, with ports 9464 and 9465. Keep these ports aligned with TOML if customizing them. It publishes unready Pod addresses so scrapes work while MCP waits for mailbox setup.

Configure the existing scraper to scrape **both** Service ports at `/metrics`, and the existing node log collector to parse MCP, dashboard and helper JSON. No Prometheus Operator CRDs are required. Point traces at the shared collector's Service DNS name. Restrict metrics ingress to the scraper with your network policy; the metrics listener has no application authentication. Never route it through the public MCP endpoint or tunnel.

For authenticated export, provision a separate Secret named `proton-mcp-telemetry` containing `bearer-token` and optionally `ca.pem`. Copy [the mount patch](../deploy/kubernetes/example/telemetry-secrets.example.yaml) into the ignored installation, list it under `patches`, and configure the corresponding TOML paths. Only MCP and the dashboard mount it; restart the Pod after rotating files because exporters load them at startup.

```sh
kubectl -n proton-mcp port-forward service/proton-mcp-metrics 9464:9464 9465:9465
# In another terminal:
curl http://127.0.0.1:9464/metrics
curl http://127.0.0.1:9465/metrics
```

## Signal catalog

Every metric starts with `proton_mcp_`. Counter suffixes are `_total`; histogram series have `_bucket`, `_sum` and `_count`. Operation labels are registered tool names, normalized HTTP routes or fixed backend stages. `workload` is `foreground` or `index`; `outcome` is a bounded semantic code. Never aggregate different `status` states together: their units differ.

| Metric | Meaning |
|---|---|
| `operations_total`, `operation_duration_seconds`, `operations_in_flight` | HTTP response-head handling, tool calls, attachment resource reads and index cycles. Tool success/errors are separate from HTTP status. Dropped read futures count as `cancelled`; writes retain `outcome_unknown`. |
| `stage_outcomes_total`, `stage_duration_seconds` | Authorization/key refresh, mail permits, write/index/receipt locks, IMAP connect/greeting/STARTTLS/TLS/login/operation, SMTP stages and final reply, index database work, helper requests and PDF extraction. Times include relevant waits. |
| `result_items` | Sizes of returned message, folder and attachment lists; successful empty results remain success. |
| `data_bytes` | Fetched/decoded attachment bytes, preview bytes and decoded mail text. |
| `events_total` | Deadline expiry, attachment limits/decoding/truncation, PDF timeout, index queue rejection, receipt persistence/capacity, send outcomes/replays and trace export/drops. |
| `status{component="service"}` | `serving` and MCP `waiting_for_mailbox`, booleans. |
| `status{component="index"}` | Message counts `indexed`, `pending`, `failed`, `truncated`; `database_bytes`, `database_limit_bytes`; boolean `storage_full`; Unix-second update, last-sync and last-successful-cycle timestamps. |
| `status{component="index_state"}` | One-hot `indexing`, `ready`, `partial`, `degraded`, `storage_full`. |
| `status{component="helper"}` | Boolean `reachable`, Unix-second `observed_timestamp_seconds`. |
| `status{component="bridge_account" / "bridge_sync" / "bridge_provision"}` | One-hot sanitized helper states; sync also has `updated_timestamp_seconds`. Gate these on helper reachability/freshness; values retain the last successful observation. |
| `status{component="receipts"}` | Cached `count` and configured `limit`; receipts remain private persistent state. |
| `status{component="telemetry"}` | Cumulative `log_records_dropped` and Unix-second `last_export_failure_timestamp_seconds`. |

Scraping reads in-memory counters and cached snapshots only. It never opens IMAP/SMTP, queries SQLite, reads receipts or calls the helper. The dashboard polls the existing helper socket at its configured poll interval when metrics are enabled. Absent series mean no observation yet; timestamps use zero when no successful value exists. Index background stages have metrics but no per-message trace spans; one cycle span bounds trace volume.

Use the existing host/node exporters for CPU, memory, filesystem free space and container restarts. Helper sync state reflects Bridge's published events, not proof of complete mail synchronization. SMTP `accepted` means Bridge accepted submission, not recipient delivery; `unknown` is never a safe resend instruction.

## Privacy and correlation

Completion logs contain component/version, timestamp, operation, outcome, duration, result count and trace/span IDs. IDs are zero when tracing is disabled. Traces use service names `proton-mcp` and `proton-mcp-dashboard`. Valid incoming W3C `traceparent` joins a trace across the HTTP/MCP task boundary; invalid headers start a fresh trace. Baggage and tracestate are ignored. Sampling is controlled locally by `sample_ratio`; unsampled traces are absent from storage, even when IDs appear in logs.

No signal contains subjects, addresses, folder names, filenames, bodies, search terms, references, cursors, idempotency keys, credentials, raw protocol lines or SQL. Dependency logging stays disabled; `RUST_LOG` cannot enable it. Export destinations, headers and resources come from explicit configuration, not `OTEL_*` environment values. Raw upstream Bridge output remains suppressed by the helper. Infrastructure-owned tunnel/container logs have their own collection policy.

## Verification

`cargo test --locked --test observability` runs the real binary with a synthetic STARTTLS peer and OTLP receivers. It checks correlation, private-data exclusion, trusted/untrusted collector TLS, file-based bearer authentication, authorization before IMAP access, scrapes before guided activation and queue saturation/collector outages. The full suite covers read-only commands, writes/receipts, cancellation, limits and index behavior.

`python3 deploy/check.py` renders all six route/auth combinations with telemetry off/on on both platforms and checks secret mounts. `python3 deploy/compose/smoke.py` and `python3 deploy/kubernetes/smoke.py` use disposable resources and synthetic mail for real scrapes, exports and collector outages. Bridge wrapper acceptance remains `python3 deploy/bridge/check.py`. Real Proton and hosted-tunnel acceptance require a separately provisioned test deployment.

[Documentation index](README.md) · [Compose](deployment-compose.md) · [Kubernetes](deployment-kubernetes.md)
