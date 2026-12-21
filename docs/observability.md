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

A collector is a running service, commonly an OpenTelemetry Collector or Grafana Alloy container. It receives, processes and forwards telemetry; storage and querying belong to the backends. An existing collector can serve multiple applications, including a Compose deployment. Container stdout needs a collector on the Docker host or Kubernetes node; a remote OTLP endpoint alone cannot read those logs.

## Runtime configuration

Edit the selected TOML and recreate the services. MCP and the dashboard use separate service names and metrics listeners.

```toml
[observability.metrics]
enabled = true

[observability.traces]
enabled = true
endpoint = "https://collector.example.internal/v1/traces"
sample_ratio = 0.1
# Optional files, readable by UID/GID 10001:
# bearer_token = true # supply bearer-token in the telemetry secrets directory/Secret
# custom_ca = true # supply ca.pem in the same directory/Secret
```

The endpoint is the complete OTLP HTTP/protobuf URL, including `/v1/traces`, normally on port 4318. OTLP gRPC/4317 is not supported. Use HTTPS across untrusted networks; bearer authentication requires it. CA verification remains enabled; an optional PEM adds trust without disabling hostname verification. Redirects and proxy environment variables are disabled. The bearer file contains only the token, without `Bearer `.

Omitted observability settings disable both listeners/exporters. Metrics bind private container/Pod interfaces on fixed ports 9464 and 9465. Metrics remain disabled until selected. Queue, batch and timeout bounds are internal policy. Invalid enabled settings or unreadable configured secrets fail startup. Healthcheck, key preparation and index rebuild commands never bind metrics or create exporters.

The trace queue is bounded per process, including spans currently exporting. Full queues drop spans; requests do not wait for export. The SDK retries transient failures within the export time budget. Shutdown attempts a bounded flush; queued telemetry may be lost. Rust stdout uses a lossy 1,024-record queue so a slow log sink cannot block mail calls. Telemetry failure does not change mail results, health probes or readiness.

## Docker Compose

Monitoring is optional and operator-managed. The supplied Compose files publish no metrics ports and mount no telemetry credentials. Use your own Docker network or local override to connect a trusted scraper to `bridge:9464/metrics` and `dashboard:9465/metrics`. MCP shares Bridge’s network namespace. Keep these unauthenticated endpoints private.

For authenticated traces or a custom CA, mount the configured files read-only under `/run/telemetry-secrets/` for MCP and the dashboard only.

## Kubernetes

In the ignored installation's `kustomization.yaml`, add `../components/monitoring` under `components`, alongside `../components/tunnel` if used. Enable metrics in TOML. The component adds one ClusterIP Service, `proton-mcp-metrics`, with ports 9464 and 9465. These internal ports are fixed by the release. It publishes unready Pod addresses so scrapes work while MCP waits for mailbox setup.

Configure the existing scraper to scrape **both** Service ports at `/metrics`, and the existing node log collector to parse MCP, dashboard and helper JSON. No Prometheus Operator CRDs are required. Point traces at the shared collector's Service DNS name. Restrict metrics ingress to the scraper with your network policy; the metrics listener has no application authentication. Never route it through the public MCP endpoint or tunnel.

For authenticated export, provision a separate Secret named `proton-mcp-telemetry` containing `bearer-token` and optionally `ca.pem`. Copy [the mount patch](../deploy/kubernetes/example/telemetry-secrets.example.yaml) into the ignored installation, list it under `patches`, and enable `observability.traces.bearer_token` and, when needed, `custom_ca` in TOML. Only MCP and the dashboard mount it; restart the Pod after rotating files because exporters load them at startup.

```sh
kubectl -n proton-mcp port-forward service/proton-mcp-metrics 9464:9464 9465:9465
# In another terminal:
curl http://127.0.0.1:9464/metrics
curl http://127.0.0.1:9465/metrics
```

## Signal catalog

Every metric starts with `proton_mcp_`. Counter suffixes are `_total`. Histogram series have `_bucket`, `_sum` and `_count`. Operation labels are registered tool names, event methods, normalized HTTP routes or fixed backend stages. Workloads are `foreground`, `events`, `readiness` and `index`. Each outcome is a bounded semantic code. Keep status states separate because their units differ.

| Metric | Meaning |
|---|---|
| `operations_total`, `operation_duration_seconds`, `operations_in_flight` | HTTP response-head handling, tool calls, attachment resource reads and index cycles. Tool success/errors are separate from HTTP status. Dropped read futures count as `cancelled`; writes retain `outcome_unknown`. |
| `stage_outcomes_total`, `stage_duration_seconds` | Authorization/key refresh, mail permits, write, index, receipt and event locks, IMAP connect/greeting/STARTTLS/TLS/login/operation, SMTP stages and final reply, index database work, helper requests and PDF extraction. Times include relevant waits. |
| `result_items` | Sizes of returned message, folder and attachment lists; successful empty results remain success. |
| `data_bytes` | Fetched/decoded attachment bytes, preview bytes and decoded mail text. |
| `events_total` | Deadline expiry, attachment limits/decoding/truncation, PDF timeout, index queue rejection, [failed extraction attempts](search-index.md#diagnosing-failed-entries) (`operation="index_extraction_failure"`, `workload="index"`, fixed reason in `outcome`), receipt persistence attempts and errors, send outcomes/replays and trace export/drops. |
| `status{component="service"}` | `serving`, MCP `waiting_for_mailbox` and `mailbox_ready` (last completed [readiness check](mcp-server.md#service-health-and-worker-supervision)), booleans. |
| `status{component="events"}` | Cached subscription, monitored folder and pending delivery counts under `subscriptions`, `folders` and `pending`. |
| `events_total` for [MCP Events](mcp-events.md) | `mail_scan` failures, `mail_received` queued, `event_store` errors or full queue, expired subscriptions, failed callback verification and `webhook_delivery` outcomes `accepted`, `retry`, `gone` or `failed`. Acceptance confirms HTTP receipt only. |
| `status{component="index"}` | Boolean `synchronized` for completed scans even with partial coverage, and message counts `indexed`, `header_only`, `pending`, `failed`, `truncated`; `database_bytes`, `database_limit_bytes`; boolean `storage_full`; Unix-second update, last-sync and last-successful-cycle timestamps. |
| `status{component="index_state"}` | One-hot `indexing`, `ready`, `partial`, `degraded`, `storage_full`. |
| `status{component="helper"}` | Boolean `reachable`, Unix-second `observed_timestamp_seconds`. |
| `status{component="bridge_account" / "bridge_sync" / "bridge_provision"}` | One-hot sanitized helper states; sync also has `updated_timestamp_seconds`. Gate these on helper reachability/freshness; values retain the last successful observation. |
| `status{component="receipts"}` | Cached `count` of reserved send keys, including pending and rejected attempts. Initialized on state open and incremented after each new reservation. |
| `status{component="telemetry"}` | Cumulative `log_records_dropped` and Unix-second `last_export_failure_timestamp_seconds`. |

Scraping reads in-memory counters and cached snapshots only. It never opens IMAP/SMTP, queries SQLite, reads receipts or calls the helper. The dashboard polls the existing helper socket at its internal poll interval when metrics are enabled. Absent series mean no observation yet; timestamps use zero when no successful value exists. Index background stages have metrics but no per-message trace spans; one cycle span bounds trace volume.

Use the existing host/node exporters for CPU, memory, filesystem free space and container restarts. Helper sync state reflects Bridge's published events, not proof of complete mail synchronization. SMTP `accepted` means Bridge accepted submission, not recipient delivery; `unknown` is never a safe resend instruction.

## Privacy and correlation

Completion logs contain component/version, timestamp, operation, outcome, duration, result count and trace/span IDs. IDs are zero when tracing is disabled. Traces use service names `proton-mcp` and `proton-mcp-dashboard`. Valid incoming W3C `traceparent` joins a trace across the HTTP/MCP task boundary; invalid headers start a fresh trace. Baggage and tracestate are ignored. Sampling is controlled locally by `sample_ratio`; unsampled traces are absent from storage, even when IDs appear in logs.

No signal contains subjects, addresses, folder names, filenames, bodies, search terms, references, cursors, idempotency keys, credentials, raw protocol lines or SQL. Dependency logging stays disabled; `RUST_LOG` cannot enable it. Export destinations, headers and resources come from explicit configuration, not `OTEL_*` environment values. Raw upstream Bridge output remains suppressed by the helper. Infrastructure-owned tunnel/container logs have their own collection policy.

## Verification

`cargo test --locked --test observability` runs the production service lifecycle in isolated test subprocesses with a synthetic STARTTLS peer and OTLP receivers. It checks correlation, private-data exclusion, trusted/untrusted collector TLS, file-based bearer authentication, authorization before IMAP access, scrapes before guided activation and queue saturation/collector outages. The full suite covers read-only commands, writes/receipts, cancellation, limits and index behavior.

`python3 deploy/check.py` checks the Compose and Kubernetes configurations and their secret mounts. Rust tests verify all six application route/auth combinations. `python3 deploy/tests/compose_smoke.py` and `python3 deploy/kubernetes/smoke.py` supply their own disposable monitoring infrastructure and synthetic mail to test scrapes, exports and collector outages. Bridge wrapper acceptance remains `python3 deploy/bridge/check.py`. Real Proton and hosted-tunnel acceptance require a separately provisioned test deployment.

[Documentation index](README.md) · [Compose](deployment-compose.md) · [Kubernetes](deployment-kubernetes.md)
