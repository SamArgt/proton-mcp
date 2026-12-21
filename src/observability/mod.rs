//! Only bounded operational enums and numeric measurements cross this boundary.
mod config;
mod runtime;
pub use config::{Config, MetricsConfig, TraceConfig};
pub use runtime::{Runtime, install_logs, install_subscriber};

use axum::{extract::Request, middleware::Next, response::Response};
use opentelemetry::{
    propagation::{Extractor, TextMapPropagator},
    trace::TraceContextExt,
};
use prometheus_client::{
    encoding::{EncodeLabelSet, text::encode},
    metrics::{counter::Counter, family::Family, gauge::Gauge, histogram::Histogram},
    registry::Registry,
};
use std::{future::Future, sync::OnceLock, time::Instant};
use tracing::{Instrument, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt;

tokio::task_local! { pub static BACKGROUND: bool; }
tokio::task_local! { pub(crate) static EVENTS: (); }
tokio::task_local! { pub(crate) static READINESS: (); }
pub fn workload() -> &'static str {
    if READINESS.try_with(|_| ()).is_ok() {
        "readiness"
    } else if EVENTS.try_with(|_| ()).is_ok() {
        "events"
    } else if BACKGROUND.try_with(|v| *v).unwrap_or(false) {
        "index"
    } else {
        "foreground"
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct OperationLabels {
    operation: &'static str,
    workload: &'static str,
}
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct OutcomeLabels {
    operation: &'static str,
    workload: &'static str,
    outcome: &'static str,
}
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct StateLabels {
    component: &'static str,
    state: &'static str,
}
type Histograms = Family<OperationLabels, Histogram, fn() -> Histogram>;
fn durations() -> Histogram {
    Histogram::new([
        0.001, 0.005, 0.01, 0.05, 0.1, 0.25, 0.5, 1., 2.5, 5., 10., 30., 60.,
    ])
}
fn sizes() -> Histogram {
    Histogram::new([1024., 4096., 16384., 65536., 262144., 1048576., 4194304.])
}

#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    operations: Family<OutcomeLabels, Counter>,
    duration: Histograms,
    inflight: Family<OperationLabels, Gauge>,
    stages: Family<OutcomeLabels, Counter>,
    stage_duration: Histograms,
    events: Family<OutcomeLabels, Counter>,
    bytes: Histograms,
    results: Histograms,
    values: Family<StateLabels, Gauge>,
}
impl Default for Metrics {
    fn default() -> Self {
        let mut registry = Registry::with_prefix("proton_mcp");
        let operations = Family::default();
        let duration = Family::new_with_constructor(durations as fn() -> Histogram);
        let inflight = Family::default();
        let stages = Family::default();
        let stage_duration = Family::new_with_constructor(durations as fn() -> Histogram);
        let events = Family::default();
        let bytes = Family::new_with_constructor(sizes as fn() -> Histogram);
        let results = Family::new_with_constructor(
            (|| Histogram::new([0., 1., 5., 10., 50., 100., 1000., 4096.])) as fn() -> Histogram,
        );
        let values = Family::default();
        registry.register(
            "operations",
            "Completed operations by semantic outcome",
            operations.clone(),
        );
        registry.register(
            "operation_duration_seconds",
            "Operation wall time including waits",
            duration.clone(),
        );
        registry.register(
            "operations_in_flight",
            "Operations currently executing",
            inflight.clone(),
        );
        registry.register(
            "stage_outcomes",
            "Backend and queue stages by outcome",
            stages.clone(),
        );
        registry.register(
            "stage_duration_seconds",
            "Backend and queue stage wall time",
            stage_duration.clone(),
        );
        registry.register("events", "Bounded operational events", events.clone());
        registry.register(
            "data_bytes",
            "Transferred or decoded data size",
            bytes.clone(),
        );
        registry.register(
            "status",
            "Cached operational counts, timestamps and states; see signal catalog",
            values.clone(),
        );
        registry.register(
            "result_items",
            "Items in tool result collections",
            results.clone(),
        );
        Self {
            registry,
            operations,
            duration,
            inflight,
            stages,
            stage_duration,
            events,
            bytes,
            results,
            values,
        }
    }
}
static METRICS: OnceLock<Metrics> = OnceLock::new();
pub fn metrics() -> &'static Metrics {
    METRICS.get_or_init(Metrics::default)
}
impl Metrics {
    pub fn encode(&self) -> String {
        self.value(
            "telemetry",
            "log_records_dropped",
            runtime::log_drops().min(i64::MAX as usize) as i64,
        );
        let mut out = String::new();
        let _ = encode(&mut out, &self.registry);
        out
    }
    pub fn event(&self, event: &'static str, outcome: &'static str) {
        self.events
            .get_or_create(&OutcomeLabels {
                operation: event,
                workload: workload(),
                outcome,
            })
            .inc();
    }
    pub fn value(&self, component: &'static str, state: &'static str, value: i64) {
        self.values
            .get_or_create(&StateLabels { component, state })
            .set(value);
    }
    pub(crate) fn receipt_added(&self) {
        self.values
            .get_or_create(&StateLabels {
                component: "receipts",
                state: "count",
            })
            .inc();
    }
    pub fn bytes(&self, operation: &'static str, value: usize) {
        self.bytes
            .get_or_create(&OperationLabels {
                operation,
                workload: workload(),
            })
            .observe(value as f64);
    }
    pub fn index(&self, status: &crate::index::IndexStatus) {
        for (state, value) in [
            ("indexed", status.indexed),
            ("header_only", status.header_only),
            (
                "synchronized",
                u64::from(status.sync_state == crate::index::SyncState::Synchronized),
            ),
            ("pending", status.pending),
            ("failed", status.failed),
            ("truncated", status.truncated),
            ("database_bytes", status.storage.database_bytes),
            ("database_limit_bytes", status.storage.max_database_bytes),
        ] {
            self.value("index", state, value.min(i64::MAX as u64) as i64);
        }
        self.value("index", "storage_full", status.storage.full as i64);
        self.value("index", "updated_timestamp_seconds", status.updated_at);
        self.value(
            "index",
            "last_synced_timestamp_seconds",
            status.last_synced_at.unwrap_or(0),
        );
        for state in ["indexing", "ready", "partial", "degraded", "storage_full"] {
            self.value("index_state", state, (status.state == state) as i64);
        }
    }
}

/// A terminal record is emitted even when its future is dropped. No inputs are retained.
pub struct Operation {
    name: &'static str,
    workload: &'static str,
    start: Instant,
    outcome: &'static str,
    stage: bool,
    result_count: Option<usize>,
    pub span: Span,
}
impl Operation {
    pub fn new(name: &'static str) -> Self {
        Self::create(name, false)
    }
    pub fn stage(name: &'static str) -> Self {
        Self::create(name, true)
    }
    fn create(name: &'static str, stage: bool) -> Self {
        let work = workload();
        let span = if stage && work == "index" {
            Span::none()
        } else {
            tracing::info_span!(
                "operation",
                otel.name = name,
                operation = name,
                workload = work,
                outcome = tracing::field::Empty,
                result_count = tracing::field::Empty,
                otel.status_code = tracing::field::Empty
            )
        };
        if !stage {
            metrics()
                .inflight
                .get_or_create(&OperationLabels {
                    operation: name,
                    workload: work,
                })
                .inc();
        }
        Self {
            name,
            workload: work,
            start: Instant::now(),
            outcome: "cancelled",
            stage,
            result_count: None,
            span,
        }
    }
    pub fn finish(&mut self, outcome: &'static str) {
        self.outcome = outcome;
    }
    pub fn results(&mut self, count: usize) {
        self.result_count = Some(count);
    }
}
impl Drop for Operation {
    fn drop(&mut self) {
        let labels = OperationLabels {
            operation: self.name,
            workload: self.workload,
        };
        let outcomes = OutcomeLabels {
            operation: self.name,
            workload: self.workload,
            outcome: self.outcome,
        };
        self.span.record("outcome", self.outcome);
        if !matches!(self.outcome, "ok" | "applied" | "unchanged" | "accepted") {
            self.span.record("otel.status_code", "ERROR");
        }
        let elapsed = self.start.elapsed().as_secs_f64();
        if self.stage {
            metrics().stages.get_or_create(&outcomes).inc();
            metrics()
                .stage_duration
                .get_or_create(&labels)
                .observe(elapsed);
        } else {
            if let Some(count) = self.result_count {
                metrics()
                    .results
                    .get_or_create(&labels)
                    .observe(count as f64);
                self.span.record("result_count", count as u64);
            }
            metrics().operations.get_or_create(&outcomes).inc();
            metrics().duration.get_or_create(&labels).observe(elapsed);
            metrics().inflight.get_or_create(&labels).dec();
            let context = self.span.context();
            let span = context.span();
            let sc = span.span_context();
            tracing::info!(event = "operation_completed", operation = self.name, workload = self.workload,
                outcome = self.outcome, duration_ms = elapsed * 1000.,
                result_count = self.result_count.unwrap_or(0) as u64,
                trace_id = %sc.trace_id(), span_id = %sc.span_id());
        }
    }
}
pub fn stage<T, E>(
    name: &'static str,
    future: impl Future<Output = Result<T, E>>,
) -> impl Future<Output = Result<T, E>> {
    // IMAP futures contain large protocol buffers. Keep nested instrumentation
    // from multiplying their stack footprint in the unoptimized server too.
    let future = Box::pin(future);
    async move {
        let mut op = Operation::stage(name);
        let result = future.instrument(op.span.clone()).await;
        op.finish(if result.is_ok() { "ok" } else { "error" });
        result
    }
}
pub fn wait<T>(name: &'static str, future: impl Future<Output = T>) -> impl Future<Output = T> {
    let future = Box::pin(future);
    async move {
        let mut op = Operation::stage(name);
        let result = future.instrument(op.span.clone()).await;
        op.finish("ok");
        result
    }
}

struct TraceParent<'a>(&'a axum::http::HeaderMap);
impl Extractor for TraceParent<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        if key != "traceparent" {
            return None;
        }
        let value = self.0.get(key)?.to_str().ok()?;
        (value.len() <= 256).then_some(value)
    }
    fn keys(&self) -> Vec<&str> {
        vec!["traceparent"]
    }
}
#[derive(Clone)]
pub struct RequestTrace(pub opentelemetry::Context);
pub async fn http(mut request: Request, next: Next) -> Response {
    let path = match request.uri().path() {
        "/mcp" | "/mcp/" => "http_mcp",
        "/healthz" => "http_health",
        "/readyz" => "http_ready",
        "/" => "http_dashboard",
        "/api/status" => "http_status",
        "/api/index" => "http_index",
        "/api/token" => "http_token",
        "/api/account" => "http_action",
        p if p.starts_with("/.well-known/") => "http_discovery",
        _ => "http_other",
    };
    let mut op = Operation::new(path);
    let parent = opentelemetry_sdk::propagation::TraceContextPropagator::new()
        .extract(&TraceParent(request.headers()));
    let _ = op.span.set_parent(parent);
    request
        .extensions_mut()
        .insert(RequestTrace(op.span.context()));
    let response = next.run(request).instrument(op.span.clone()).await;
    op.finish(match response.status().as_u16() {
        200..=299 => "ok",
        300..=399 => "redirect",
        401 => "unauthorized",
        403 => "forbidden",
        400..=499 => "client_error",
        _ => "server_error",
    });
    response
}

/// Convert structured results back to an enum; never use arbitrary strings as labels.
pub fn outcome(value: &str) -> &'static str {
    match value {
        "ok" => "ok",
        "applied" => "applied",
        "unchanged" => "unchanged",
        "partial" => "partial",
        "accepted" => "accepted",
        "rejected" => "rejected",
        "unknown" => "unknown",
        "permission_denied" => "permission_denied",
        "invalid_arguments" => "invalid_arguments",
        "invalid_reference" => "invalid_reference",
        "stale_reference" => "stale_reference",
        "message_not_found" => "message_not_found",
        "mail_unavailable" => "mail_unavailable",
        "index_unavailable" => "index_unavailable",
        "index_storage_full" => "index_storage_full",
        "search_too_broad" => "search_too_broad",
        "cursor_expired" => "cursor_expired",
        "attachment_too_large" => "attachment_too_large",
        "unsupported_attachment" => "unsupported_attachment",
        "invalid_attachment" => "invalid_attachment",
        "extraction_unavailable" => "extraction_unavailable",
        "unsupported_operation" => "unsupported_operation",
        "draft_conflict" => "draft_conflict",
        "outcome_unknown" => "outcome_unknown",
        "rate_limited" => "rate_limited",
        "idempotency_conflict" => "idempotency_conflict",
        "receipt_unavailable" => "receipt_unavailable",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_records_one_terminal_outcome_and_releases_inflight() {
        for (name, terminal) in [
            ("test_cancelled_read", "cancelled"),
            ("test_cancelled_write", "outcome_unknown"),
        ] {
            let (started, ready) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                let mut op = Operation::new(name);
                if terminal == "outcome_unknown" {
                    op.finish(terminal);
                }
                started.send(()).unwrap();
                std::future::pending::<()>().await;
                op.finish("ok");
            });
            ready.await.unwrap();
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            let labels = OperationLabels {
                operation: name,
                workload: "foreground",
            };
            assert_eq!(metrics().inflight.get_or_create(&labels).get(), 0);
            assert_eq!(
                metrics()
                    .operations
                    .get_or_create(&OutcomeLabels {
                        operation: name,
                        workload: "foreground",
                        outcome: terminal
                    })
                    .get(),
                1
            );
            assert_eq!(
                metrics()
                    .operations
                    .get_or_create(&OutcomeLabels {
                        operation: name,
                        workload: "foreground",
                        outcome: "ok"
                    })
                    .get(),
                0
            );
        }
    }
}
