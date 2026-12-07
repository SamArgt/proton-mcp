use super::{Config, metrics};
use axum::{Router, routing::get};
use opentelemetry::{Context, KeyValue, trace::TracerProvider};
use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
use opentelemetry_otlp::{WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    error::OTelSdkResult,
    trace::{
        BatchConfigBuilder, BatchSpanProcessor, Sampler, SdkTracer, SdkTracerProvider, Span,
        SpanData, SpanExporter, SpanProcessor,
    },
};
use std::{
    collections::HashMap,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::{
    EnvFilter,
    fmt::{FmtContext, FormatEvent, FormatFields, format::Writer},
    layer::SubscriberExt,
    util::SubscriberInitExt,
};

/// A separate allowlisted event formatter; span argument bags are never serialized.
struct JsonEvent {
    component: &'static str,
}
#[derive(Default)]
struct Fields(serde_json::Map<String, serde_json::Value>);
impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        self.record_str(field, &format!("{value:?}"));
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if allowed(field.name()) {
            self.0.insert(field.name().into(), value.into());
        }
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if allowed(field.name()) {
            self.0.insert(field.name().into(), value.into());
        }
    }
    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        if allowed(field.name()) {
            self.0.insert(field.name().into(), value.into());
        }
    }
    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        if allowed(field.name()) {
            self.0.insert(field.name().into(), value.into());
        }
    }
    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        if allowed(field.name()) {
            self.0.insert(field.name().into(), value.into());
        }
    }
}
fn allowed(name: &str) -> bool {
    matches!(
        name,
        "message"
            | "event"
            | "operation"
            | "workload"
            | "outcome"
            | "duration_ms"
            | "trace_id"
            | "span_id"
            | "max_database_bytes"
            | "generation"
            | "result_count"
    )
}
impl<S, N> FormatEvent<S, N> for JsonEvent
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> fmt::Result {
        let mut fields = Fields::default();
        event.record(&mut fields);
        fields
            .0
            .insert("timestamp".into(), chrono::Utc::now().to_rfc3339().into());
        fields
            .0
            .insert("severity".into(), event.metadata().level().as_str().into());
        fields.0.insert("component".into(), self.component.into());
        fields
            .0
            .insert("version".into(), env!("CARGO_PKG_VERSION").into());
        writeln!(writer, "{}", serde_json::Value::Object(fields.0))
    }
}
pub fn install_subscriber(
    component: &'static str,
    tracer: Option<SdkTracer>,
) -> Result<tracing_appender::non_blocking::WorkerGuard, String> {
    let (writer, guard) = tracing_appender::non_blocking::NonBlockingBuilder::default()
        .buffered_lines_limit(1024)
        .lossy(true)
        .finish(std::io::stdout());
    let _ = LOG_DROPS.set(writer.error_counter());
    tracing_subscriber::registry()
        .with(EnvFilter::new("off,proton_mcp=info"))
        .with(
            tracing_subscriber::fmt::layer()
                .event_format(JsonEvent { component })
                .with_writer(writer),
        )
        .with(tracer.map(|tracer| {
            tracing_opentelemetry::layer()
                .with_tracer(tracer)
                .with_location(false)
                .with_threads(false)
                .with_tracked_inactivity(false)
        }))
        .try_init()
        .map_err(|_| "cannot initialize observability subscriber".to_owned())?;
    Ok(guard)
}
pub fn install_logs() -> Result<tracing_appender::non_blocking::WorkerGuard, String> {
    install_subscriber("proton-mcp-command", None)
}

// Rebuild the HTTP request from explicitly configured values. The SDK's implicit
// OTEL_* header environment handling cannot override credentials or destination.
struct ConfiguredClient {
    client: telemetry_http::blocking::Client,
    endpoint: axum::http::Uri,
    token: Option<axum::http::HeaderValue>,
}
impl fmt::Debug for ConfiguredClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ConfiguredTelemetryClient")
    }
}
#[async_trait::async_trait]
impl HttpClient for ConfiguredClient {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        let mut fixed = Request::builder()
            .method("POST")
            .uri(self.endpoint.clone())
            .header("content-type", "application/x-protobuf")
            .body(request.into_body())?;
        if let Some(token) = &self.token {
            fixed.headers_mut().insert("authorization", token.clone());
        }
        self.client.send_bytes(fixed).await
    }
}

#[derive(Debug)]
struct Exporter {
    inner: opentelemetry_otlp::SpanExporter,
    pending: Arc<AtomicUsize>,
}
impl SpanExporter for Exporter {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        let size = batch.len();
        let result = self.inner.export(batch).await;
        self.pending.fetch_sub(size, Ordering::Relaxed);
        metrics().event("trace_export", if result.is_ok() { "ok" } else { "error" });
        if result.is_err() {
            metrics().value(
                "telemetry",
                "last_export_failure_timestamp_seconds",
                chrono::Utc::now().timestamp(),
            );
        }
        result
    }
    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }
}
/// Admission counts queued AND exporting spans, so the SDK's equally sized
/// queue cannot overflow invisibly. Requests never wait for the collector.
#[derive(Debug)]
struct Processor {
    inner: BatchSpanProcessor,
    pending: Arc<AtomicUsize>,
    cap: usize,
    closed: AtomicBool,
}
impl SpanProcessor for Processor {
    fn on_start(&self, span: &mut Span, cx: &Context) {
        self.inner.on_start(span, cx);
    }
    fn on_end(&self, span: SpanData) {
        if !span.span_context.is_sampled() {
            return;
        }
        if self.closed.load(Ordering::Acquire)
            || self
                .pending
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    (n < self.cap).then_some(n + 1)
                })
                .is_err()
        {
            metrics().event("trace_dropped", "queue_full_or_closed");
            return;
        }
        self.inner.on_end(span);
    }
    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }
    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.closed.store(true, Ordering::Release);
        self.inner.shutdown_with_timeout(timeout)
    }
    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

static LOG_DROPS: std::sync::OnceLock<tracing_appender::non_blocking::ErrorCounter> =
    std::sync::OnceLock::new();
pub(super) fn log_drops() -> usize {
    LOG_DROPS.get().map_or(0, |c| c.dropped_lines())
}

pub struct Runtime {
    log_guard: tracing_appender::non_blocking::WorkerGuard,
    provider: Option<SdkTracerProvider>,
    cancel: CancellationToken,
    listener: Option<tokio::task::JoinHandle<()>>,
    timeout: Duration,
}
impl Runtime {
    pub async fn start(config: &Config, dashboard: bool) -> Result<Self, String> {
        config.validate()?;
        let component = if dashboard {
            "proton-mcp-dashboard"
        } else {
            "proton-mcp"
        };
        let traces = config.traces.clone();
        let timeout = Duration::from_millis(traces.shutdown_timeout_ms);
        let provider = if traces.enabled {
            Some(
                tokio::task::spawn_blocking(move || provider(traces, component))
                    .await
                    .map_err(|_| "cannot initialize tracing")??,
            )
        } else {
            None
        };
        let log_guard =
            install_subscriber(component, provider.as_ref().map(|p| p.tracer(component)))?;
        metrics().value("service", "serving", 0);
        let cancel = CancellationToken::new();
        let listener = if config.metrics.enabled {
            let address = if dashboard {
                config.metrics.dashboard_listen_addr
            } else {
                config.metrics.mcp_listen_addr
            };
            let socket = tokio::net::TcpListener::bind(address)
                .await
                .map_err(|_| "cannot bind observability metrics listener")?;
            let stop = cancel.clone();
            Some(tokio::spawn(async move {
                let app = Router::new().route(
                    "/metrics",
                    get(|| async {
                        (
                            [(
                                axum::http::header::CONTENT_TYPE,
                                "application/openmetrics-text; version=1.0.0; charset=utf-8",
                            )],
                            metrics().encode(),
                        )
                    }),
                );
                if axum::serve(socket, app)
                    .with_graceful_shutdown(stop.cancelled_owned())
                    .await
                    .is_err()
                {
                    tracing::error!(
                        event = "metrics_listener_failed",
                        "Metrics listener stopped"
                    );
                }
            }))
        } else {
            None
        };
        tracing::info!(event = "service_starting", "Service starting");
        Ok(Self {
            log_guard,
            provider,
            cancel,
            listener,
            timeout,
        })
    }
    pub async fn shutdown(self) {
        metrics().value("service", "serving", 0);
        tracing::info!(event = "service_stopping", "Service stopping");
        self.cancel.cancel();
        if let Some(listener) = self.listener {
            listener.abort();
            let _ = listener.await;
        }
        if let Some(provider) = self.provider {
            let timeout = self.timeout;
            let _ = tokio::time::timeout(
                timeout + Duration::from_millis(100),
                tokio::task::spawn_blocking(move || {
                    if provider.shutdown_with_timeout(timeout).is_err() {
                        metrics().event("trace_shutdown", "timeout_or_error");
                    }
                }),
            )
            .await;
        }
        let _ = tokio::task::spawn_blocking(move || drop(self.log_guard)).await;
    }
}

fn provider(t: super::TraceConfig, component: &'static str) -> Result<SdkTracerProvider, String> {
    // reqwest's no-provider feature requires an explicit process default.
    // Use the same crypto implementation as the Bridge TLS connections.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let timeout = Duration::from_millis(t.export_timeout_ms);
    let mut client = telemetry_http::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout)
        .redirect(telemetry_http::redirect::Policy::none())
        .no_proxy();
    if let Some(path) = t.ca_certificate_file {
        let pem =
            crate::config::read_bounded(&path, 65536, "observability.traces.ca_certificate_file")?;
        let certificate = telemetry_http::Certificate::from_pem(&pem)
            .map_err(|_| "invalid telemetry CA certificate")?;
        client = client.add_root_certificate(certificate);
    }
    let token = if let Some(path) = t.bearer_token_file {
        let raw =
            crate::config::read_bounded(&path, 8192, "observability.traces.bearer_token_file")?;
        let raw = std::str::from_utf8(&raw)
            .map_err(|_| "invalid telemetry bearer token")?
            .trim();
        if raw.is_empty() || !raw.bytes().all(|c| c.is_ascii_graphic()) {
            return Err("invalid telemetry bearer token".into());
        }
        Some(
            axum::http::HeaderValue::from_str(&format!("Bearer {raw}"))
                .map_err(|_| "invalid telemetry bearer token")?,
        )
    } else {
        None
    };
    let client = ConfiguredClient {
        client: client
            .build()
            .map_err(|_| "cannot initialize telemetry HTTPS client")?,
        endpoint: t
            .endpoint
            .parse()
            .map_err(|_| "invalid telemetry endpoint")?,
        token,
    };
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_http_client(client)
        .with_endpoint(t.endpoint)
        .with_protocol(opentelemetry_otlp::Protocol::HttpBinary)
        .with_timeout(timeout)
        .with_headers(HashMap::new())
        .build()
        .map_err(|_| "invalid telemetry exporter configuration")?;
    let pending = Arc::new(AtomicUsize::new(0));
    let inner = BatchSpanProcessor::builder(Exporter {
        inner: exporter,
        pending: pending.clone(),
    })
    .with_batch_config(
        BatchConfigBuilder::default()
            .with_max_queue_size(t.queue_capacity)
            .with_max_export_batch_size(t.batch_size)
            .with_scheduled_delay(Duration::from_millis(t.batch_interval_ms))
            .build(),
    )
    .build();
    Ok(SdkTracerProvider::builder()
        .with_span_processor(Processor {
            inner,
            pending,
            cap: t.queue_capacity,
            closed: AtomicBool::new(false),
        })
        .with_sampler(Sampler::TraceIdRatioBased(t.sample_ratio))
        .with_max_attributes_per_span(16)
        .with_max_events_per_span(16)
        .with_max_links_per_span(0)
        .with_resource(
            Resource::builder_empty()
                .with_attributes([
                    KeyValue::new("service.name", component),
                    KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
                ])
                .build(),
        )
        .build())
}
