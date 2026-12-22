//! Runs the production service lifecycle in isolated test subprocesses against synthetic STARTTLS mail and an OTLP receiver.
use axum::{
    Router,
    body::{Bytes, to_bytes},
    routing::post,
};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use prost::Message;
use serde_json::{Value, json};
use std::{
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;

// This entry point exists only in the integration-test executable. Internal test
// limits never become production configuration options or environment overrides.
#[test]
fn synthetic_service_process() {
    let Ok(path) = std::env::var("PROTON_TEST_FIXTURE") else {
        return;
    };
    let fixture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut config: proton_mcp::config::Config =
        toml::from_str(include_str!("../deploy/config.example.toml")).unwrap();
    config.listen_addr = fixture["listen_addr"].as_str().unwrap().parse().unwrap();
    config.guided_mailbox = fixture["guided_mailbox"].as_str().unwrap().into();
    config.reference_key_file = fixture["reference_key_file"].as_str().unwrap().into();
    if fixture["events_enabled"] == true {
        config.events_enabled = true;
        config.state_directory = config.reference_key_file.with_file_name("state");
    }
    {
        let root = config.reference_key_file.parent().unwrap();
        config.dashboard.token_file = root.join("token-copy");
        config.index.max_consecutive_failures = 7;
        config.mail.deadline_seconds = 1;
        config.index.database_file = root.join("index.db");
        config.index.key_file = root.join("index.key");
        config.index.status_file = root.join("status.json");
    }
    config.static_token.as_mut().unwrap().token_file = fixture["static_token"]["token_file"]
        .as_str()
        .unwrap()
        .into();
    config.observability.metrics.enabled = true;
    config.observability.metrics.mcp_listen_addr =
        fixture["observability"]["metrics"]["mcp_listen_addr"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
    let t = &fixture["observability"]["traces"];
    config.observability.traces = proton_mcp::observability::TraceConfig {
        enabled: true,
        endpoint: t["endpoint"].as_str().unwrap().into(),
        bearer_token_file: t["bearer_token_file"].as_str().map(Into::into),
        ca_certificate_file: t["ca_certificate_file"].as_str().map(Into::into),
        queue_capacity: t["queue_capacity"].as_u64().unwrap() as usize,
        batch_size: 1,
        batch_interval_ms: 20,
        export_timeout_ms: 100,
        shutdown_timeout_ms: 500,
        ..Default::default()
    };
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let telemetry = proton_mcp::observability::Runtime::start(&config.observability, false)
            .await
            .unwrap();
        proton_mcp::runtime::serve(config).await.unwrap();
        telemetry.shutdown().await;
    });
}

const SECRET: &str = "synthetic-private-marker-do-not-export";
const TRACE_ID: &str = "0102030405060708090a0b0c0d0e0f10";

struct Process {
    child: Child,
    dir: tempfile::TempDir,
    port: u16,
    metrics: u16,
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
impl Process {
    fn start(
        certificate: &str,
        bridge: u16,
        collector: u16,
        waiting: bool,
        capacity: usize,
    ) -> Self {
        Self::configured(certificate, bridge, collector, waiting, capacity, |_, _| {})
    }
    fn configured(
        certificate: &str,
        bridge: u16,
        collector: u16,
        waiting: bool,
        capacity: usize,
        configure: impl FnOnce(&mut Value, &std::path::Path),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let port = port();
        let metrics = crate::port();
        let mut config = json!({"static_token": {},
            "observability": {"metrics": {}, "traces": {}}});
        config["listen_addr"] = format!("127.0.0.1:{port}").into();
        config["allowed_hosts"] = Value::Array(vec!["localhost".into(), "127.0.0.1".into()]);
        config["guided_mailbox"] = dir.path().join("mailbox").to_str().unwrap().into();
        for (field, filename, data) in [
            ("reference_key_file", "key", vec![7; 32]),
            ("unused", "token", SECRET.as_bytes().to_vec()),
        ] {
            let path = dir.path().join(filename);
            std::fs::write(&path, data).unwrap();
            if field != "unused" {
                config[field] = path.to_str().unwrap().into();
            } else {
                config["static_token"]["token_file"] = path.to_str().unwrap().into();
            }
        }
        std::fs::write(dir.path().join("cert.pem"), certificate).unwrap();
        std::fs::write(
            dir.path().join("credential.toml"),
            format!("username = '{SECRET}'\npassword = '{SECRET}'\n"),
        )
        .unwrap();
        if !waiting {
            let root = dir.path().join("mailbox");
            let generation = root.join("mail-test");
            std::fs::create_dir_all(&generation).unwrap();
            for file in ["cert.pem", "credential.toml"] {
                std::fs::copy(dir.path().join(file), generation.join(file)).unwrap();
            }
            std::fs::write(
                generation.join("mailbox.json"),
                json!({
                    "port":bridge, "smtp_port":1025, "sender":"test@example.invalid",
                    "owner_hash":"a".repeat(64)
                })
                .to_string(),
            )
            .unwrap();
            std::os::unix::fs::symlink("mail-test", root.join("current")).unwrap();
        }
        config["observability"]["metrics"]["enabled"] = true.into();
        config["observability"]["metrics"]["mcp_listen_addr"] =
            format!("127.0.0.1:{metrics}").into();
        config["observability"]["traces"]["enabled"] = true.into();
        config["observability"]["traces"]["endpoint"] =
            format!("http://127.0.0.1:{collector}/v1/traces").into();
        config["observability"]["traces"]["batch_interval_ms"] = 20.into();
        config["observability"]["traces"]["export_timeout_ms"] = 100.into();
        config["observability"]["traces"]["shutdown_timeout_ms"] = 500.into();
        config["observability"]["traces"]["queue_capacity"] = (capacity as i64).into();
        config["observability"]["traces"]["batch_size"] = 1.into();
        configure(&mut config, dir.path());
        let path = dir.path().join("runtime-fixture.json");
        std::fs::write(&path, serde_json::to_string(&config).unwrap()).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "synthetic_service_process", "--nocapture"])
            .env("PROTON_TEST_FIXTURE", path)
            .env("RUST_LOG", "trace")
            .env("OTEL_RESOURCE_ATTRIBUTES", format!("secret={SECRET}"))
            .env(
                "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
                format!("x-private={SECRET}"),
            )
            .stdout(Stdio::from(
                std::fs::File::create(dir.path().join("stdout")).unwrap(),
            ))
            .stderr(Stdio::from(
                std::fs::File::create(dir.path().join("stderr")).unwrap(),
            ))
            .spawn()
            .unwrap();
        Self {
            child,
            dir,
            port,
            metrics,
        }
    }
    async fn metrics(&self) -> String {
        reqwest::get(format!("http://127.0.0.1:{}/metrics", self.metrics))
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }
    async fn ready(&mut self) {
        for _ in 0..100 {
            if let Ok(response) =
                reqwest::get(format!("http://127.0.0.1:{}/metrics", self.metrics)).await
            {
                let body = response.text().await.unwrap();
                if body.contains("state=\"serving\"} 1")
                    || (!self.dir.path().join("mailbox/current").exists()
                        && body.contains("state=\"waiting_for_mailbox\"} 1"))
                {
                    return;
                }
            }
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "{}",
                std::fs::read_to_string(self.dir.path().join("stderr")).unwrap()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("metrics did not start");
    }
    async fn call(&self, method: &str, params: Value, authorized: bool) -> (u16, Value) {
        let mut request = reqwest::Client::new()
            .post(format!("http://127.0.0.1:{}/mcp", self.port))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-03-26")
            .header("traceparent", format!("00-{TRACE_ID}-1112131415161718-01"))
            .header("baggage", format!("secret={SECRET}"))
            .body(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string());
        if authorized {
            request = request.bearer_auth(SECRET);
        }
        let response = request.send().await.unwrap_or_else(|e| {
            panic!(
                "{method}, authorized={authorized}: {e}; stderr={}\nstdout={}",
                std::fs::read_to_string(self.dir.path().join("stderr")).unwrap(),
                std::fs::read_to_string(self.dir.path().join("stdout")).unwrap()
            )
        });
        let status = response.status().as_u16();
        let body = response.bytes().await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }
    async fn stop(&mut self) {
        // The child is an isolated binary created above; no operator process is signalled.
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGTERM);
        }
        for _ in 0..200 {
            if self.child.try_wait().unwrap().is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("service did not stop within bounded shutdown");
    }
}

async fn bridge(
    failures: bool,
) -> (
    String,
    u16,
    tokio::task::JoinHandle<()>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let pem = cert.cert.pem();
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = connections.clone();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = socket.accept().await {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let mut stream = BufReader::new(stream);
                stream
                    .get_mut()
                    .write_all(b"* OK synthetic\r\n")
                    .await
                    .unwrap();
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let tag = line.split_whitespace().next().unwrap();
                stream
                    .get_mut()
                    .write_all(format!("{tag} OK STARTTLS\r\n").as_bytes())
                    .await
                    .unwrap();
                let Ok(tls) = acceptor.accept(stream.into_inner()).await else {
                    return;
                };
                let mut stream = BufReader::new(tls);
                loop {
                    line.clear();
                    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let tag = line.split_whitespace().next().unwrap();
                    let response = if line.contains(" LIST ") {
                        format!("* LIST () \"/\" \"{SECRET}\"\r\n{tag} OK LIST\r\n")
                    } else if line.contains(" EXAMINE ") && !failures {
                        format!(
                            "* 0 EXISTS\r\n* OK [UIDVALIDITY 7] generation\r\n* OK [UIDNEXT 1] next\r\n{tag} OK done\r\n"
                        )
                    } else if line.contains(" EXAMINE ") {
                        format!(
                            "* 7 EXISTS\r\n* OK [UIDVALIDITY 7] generation\r\n* OK [UIDNEXT 8] next\r\n{tag} OK done\r\n"
                        )
                    } else if line.contains(" UID FETCH 1:7 (UID INTERNALDATE)") {
                        let dates = (1..=7).map(|uid|format!("* {uid} FETCH (UID {uid} INTERNALDATE \"30-Nov-2026 09:15:00 +0000\")\r\n")).collect::<String>();
                        format!("{dates}{tag} OK done\r\n")
                    } else if line.contains(" UID FETCH ") {
                        // Exercise wire and parser errors carrying private data, a
                        // timeout, two missing structures and a missing body.
                        let uid = line.split_whitespace().nth(3).unwrap();
                        if uid == "7" {
                            let invalid = SECRET.repeat(2048);
                            let _ = stream
                                .get_mut()
                                .write_all(format!("{invalid}\r\n").as_bytes())
                                .await;
                            continue;
                        }
                        if uid == "4" {
                            continue;
                        }
                        let header = format!("Subject: {SECRET}\r\n\r\n");
                        let fields = if line.contains("BODYSTRUCTURE") {
                            let structure = match uid {
                                // Empty disposition parameters and a Go-style escape.
                                "6" => {
                                    r#" BODYSTRUCTURE (("text" "plain" NIL NIL NIL "7BIT" 8 1)("image" "png" NIL NIL NIL "base64" 8 NIL ("inline" ()) NIL NIL) "mixed")"#
                                }
                                "5" => {
                                    r#" BODYSTRUCTURE (("text" "plain" NIL NIL NIL "7BIT" 8 1)("image" "png" NIL NIL "a\tb" "base64" 8) "mixed")"#
                                }
                                "1" => r#" BODYSTRUCTURE ("TEXT" "PLAIN" NIL NIL NIL "7BIT" 10 1)"#,
                                _ => "",
                            };
                            format!(
                                "{structure} BODY[HEADER]<0> {{{}}}\r\n{header}",
                                header.len()
                            )
                        } else {
                            format!(" BODY[1.MIME]<0> {{{}}}\r\n{header}", header.len())
                        };
                        format!("* 1 FETCH (UID {uid}{fields})\r\n{tag} OK done\r\n")
                    } else {
                        format!("{tag} OK done\r\n")
                    };
                    if stream
                        .get_mut()
                        .write_all(response.as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
    (pem, port, task, connections)
}

#[tokio::test]
async fn index_failures_are_aggregated_and_private_even_when_a_batch_stops_early() {
    let (pem, bridge_port, peer, _) = bridge(true).await;
    let mut process = Process::start(&pem, bridge_port, port(), false, 128);
    process.ready().await;
    let metrics = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let metrics = process.metrics().await;
            if metrics.lines().any(|l| {
                l.starts_with("proton_mcp_operations_total{")
                    && l.contains("operation=\"index_cycle\"")
                    && l.contains("outcome=\"mail_unavailable\"")
            }) {
                break metrics;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    process.stop().await;
    peer.abort();
    let stdout = std::fs::read_to_string(process.dir.path().join("stdout")).unwrap();
    assert!(!metrics.contains(SECRET) && !stdout.contains(SECRET));
    let rows: Vec<Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| row["event"] == "index_extraction_failure")
        .collect();
    assert_eq!(rows.len(), 5, "{rows:?}");
    for (reason, count) in [
        ("structure_missing", 2),
        ("body_missing", 1),
        ("deadline", 1),
        ("wire_line_limit", 1),
        ("header_response", 2),
    ] {
        let row = rows.iter().find(|row| row["outcome"] == reason).unwrap();
        assert_eq!(row["result_count"], count);
        assert_eq!(row["workload"], "index");
        if reason == "header_response" {
            assert!(row["message"].as_str().unwrap().contains("BODYSTRUCTURE"));
        }
        assert!(
            metrics
                .lines()
                .any(|line| line.starts_with("proton_mcp_events_total{")
                    && line.contains("operation=\"index_extraction_failure\"")
                    && line.contains("workload=\"index\"")
                    && line.contains(&format!("outcome=\"{reason}\""))
                    && line.ends_with(&format!("}} {count}")))
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_http_metrics_logs_and_otlp_are_correlated_and_private() {
    let batches = Arc::new(Mutex::new(Vec::new()));
    let captured = batches.clone();
    let collector = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let collector_port = collector.local_addr().unwrap().port();
    let receiver = tokio::spawn(async move {
        axum::serve(
            collector,
            Router::new().route(
                "/v1/traces",
                post(move |request: axum::extract::Request| {
                    let captured = captured.clone();
                    async move {
                        assert!(request.headers().get("x-private").is_none());
                        let body = to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
                        assert!(!body.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
                        captured
                            .lock()
                            .unwrap()
                            .push(ExportTraceServiceRequest::decode(body).unwrap());
                        ([("content-type", "application/x-protobuf")], Bytes::new())
                    }
                }),
            ),
        )
        .await
        .unwrap();
    });
    let (pem, bridge_port, peer, connections) = bridge(false).await;
    let mut process = Process::configured(
        &pem,
        bridge_port,
        collector_port,
        false,
        2048,
        |config, _| {
            config["events_enabled"] = true.into();
        },
    );
    process.ready().await;
    // A scheduled check runs independently of HTTP traffic. Once it succeeds,
    // probes and rejected requests must leave the IMAP connection count unchanged.
    let ready_url = format!("http://127.0.0.1:{}/readyz", process.port);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let metrics = process.metrics().await;
            // The in-flight gauge appears before the worker opens EXAMINE.
            if metrics.contains("state=\"mailbox_ready\"} 1")
                && metrics.lines().any(|line| {
                    line.starts_with("proton_mcp_operations_total{")
                        && line.contains("operation=\"index_cycle\"")
                        && line.contains("outcome=\"ok\"")
                })
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let baseline = connections.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(baseline, 3); // Readiness LIST, index LIST and EXAMINE.
    for _ in 0..3 {
        assert_eq!(reqwest::get(&ready_url).await.unwrap().status(), 200);
    }
    assert_eq!(
        process
            .call(
                "tools/call",
                json!({"name":"mail_list_folders","arguments":{}}),
                false
            )
            .await
            .0,
        401
    );
    let (_, rejected) = process.call("events/subscribe",json!({
        "name":"mail.received","arguments":{"subject":SECRET,"sender":SECRET},
        "delivery":{"mode":"webhook","url":format!("https://127.0.0.1/{SECRET}"),"secret":SECRET}
    }),true).await;
    assert_eq!(rejected["error"]["code"], -32602);
    assert!(!rejected.to_string().contains(SECRET));
    assert_eq!(
        connections.load(std::sync::atomic::Ordering::Relaxed),
        baseline
    );
    let (_, folders) = process
        .call(
            "tools/call",
            json!({"name":"mail_list_folders","arguments":{}}),
            true,
        )
        .await;
    assert_eq!(
        folders["result"]["structuredContent"]["folders"][0]["name"],
        SECRET
    );
    process
        .call(
            "tools/call",
            json!({"name":SECRET,"arguments":{"query":SECRET}}),
            true,
        )
        .await;
    process
        .call(
            "tools/call",
            json!({"name":"mail_send","arguments":{"subject":SECRET}}),
            true,
        )
        .await;
    process
        .call(
            "resources/read",
            json!({"uri":format!("proton-mail://attachment/{SECRET}")}),
            true,
        )
        .await;
    let before = connections.load(std::sync::atomic::Ordering::Relaxed);
    let response = reqwest::Client::new()
        .get(format!(
            "http://127.0.0.1:{}/{SECRET}?q={SECRET}",
            process.port
        ))
        .header("traceparent", SECRET)
        .header("tracestate", SECRET)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    let metrics = process.metrics().await;
    assert_eq!(
        connections.load(std::sync::atomic::Ordering::Relaxed),
        before
    );
    assert!(!metrics.contains(SECRET));
    for expected in [
        "operation=\"unknown_tool\"",
        "operation=\"resource_read\"",
        "operation=\"events_subscribe\"",
        "outcome=\"permission_denied\"",
        "operation=\"imap_tls\"",
    ] {
        assert!(metrics.contains(expected), "{expected}");
    }
    process.stop().await;
    let stdout = std::fs::read_to_string(process.dir.path().join("stdout")).unwrap();
    let stderr = std::fs::read_to_string(process.dir.path().join("stderr")).unwrap();
    assert!(!stdout.contains(SECRET) && !stderr.contains(SECRET));
    // The test executable adds its own harness banner/result around service logs.
    for line in stdout.lines().filter(|line| {
        !line.is_empty()
            && !line.starts_with("running ")
            && !line.starts_with("test ")
            && !line.starts_with("test result:")
    }) {
        assert!(serde_json::from_str::<Value>(line).is_ok(), "{line}");
    }
    assert!(stdout.contains(TRACE_ID));
    let batches = batches.lock().unwrap();
    let spans: Vec<_> = batches
        .iter()
        .flat_map(|b| &b.resource_spans)
        .flat_map(|r| &r.scope_spans)
        .flat_map(|s| &s.spans)
        .collect();
    let tool = spans
        .iter()
        .find(|s| s.name == "mail_list_folders" && s.trace_id == (1..=16).collect::<Vec<u8>>())
        .expect("tool span exported");
    assert_eq!(tool.trace_id, (1..=16).collect::<Vec<u8>>());
    assert!(
        spans
            .iter()
            .any(|s| s.name == "http_mcp" && s.span_id == tool.parent_span_id)
    );
    assert!(
        spans
            .iter()
            .any(|s| s.name == "imap_tls" && s.trace_id == tool.trace_id)
    );
    peer.abort();
    receiver.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn metrics_before_activation_and_collector_outage_are_bounded() {
    let (pem, bridge_port, peer, _) = bridge(false).await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let collector_port = socket.local_addr().unwrap().port();
    let receiver = tokio::spawn(async move {
        axum::serve(
            socket,
            Router::new().route(
                "/v1/traces",
                post(|| async {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    ""
                }),
            ),
        )
        .await
        .unwrap();
    });
    let mut waiting = Process::start(&pem, bridge_port, collector_port, true, 1);
    waiting.ready().await;
    assert!(
        waiting
            .metrics()
            .await
            .contains("state=\"waiting_for_mailbox\"} 1")
    );
    assert!(
        reqwest::get(format!("http://127.0.0.1:{}/healthz", waiting.port))
            .await
            .is_err()
    );
    waiting.stop().await;
    let mut running = Process::start(&pem, bridge_port, collector_port, false, 1);
    running.ready().await;
    let start = Instant::now();
    for _ in 0..50 {
        running
            .call(
                "tools/call",
                json!({"name":"mail_send","arguments":{}}),
                true,
            )
            .await;
    }
    assert!(start.elapsed() < Duration::from_secs(5));
    let metrics = running.metrics().await;
    assert!(metrics.contains("operation=\"trace_dropped\""));
    running.stop().await;
    peer.abort();
    receiver.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authenticated_export_requires_trusted_tls_and_uses_only_configured_credentials() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;
    const TOKEN: &str = "synthetic-collector-token";
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let pem = cert.cert.pem();
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let received = Arc::new(AtomicUsize::new(0));
    let count = received.clone();
    let receiver = tokio::spawn(async move {
        while let Ok((stream, _)) = socket.accept().await {
            let acceptor = acceptor.clone();
            let count = count.clone();
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let mut stream = BufReader::new(stream);
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    headers.push_str(&line);
                    assert!(headers.len() < 8192);
                    if line == "\r\n" {
                        break;
                    }
                }
                let headers = headers.to_ascii_lowercase();
                assert!(headers.starts_with("post /v1/traces http/1.1\r\n"));
                assert!(headers.contains(&format!("authorization: bearer {TOKEN}\r\n")));
                assert!(!headers.contains("x-private") && !headers.contains(SECRET));
                let size: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                assert!(size <= 1024 * 1024);
                let mut body = vec![0; size];
                stream.read_exact(&mut body).await.unwrap();
                assert!(!body.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()));
                ExportTraceServiceRequest::decode(body.as_slice()).unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                let _ = stream.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-protobuf\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            });
        }
    });
    for trusted in [false, true] {
        let before = received.load(Ordering::SeqCst);
        let mut process = Process::configured(&pem, 9, port, false, 2048, |config, dir| {
            let t = &mut config["observability"]["traces"];
            t["endpoint"] = format!("https://127.0.0.1:{port}/v1/traces").into();
            std::fs::write(dir.join("collector-token"), TOKEN).unwrap();
            t.as_object_mut().unwrap().insert(
                "bearer_token_file".into(),
                dir.join("collector-token").to_str().unwrap().into(),
            );
            if trusted {
                t.as_object_mut().unwrap().insert(
                    "ca_certificate_file".into(),
                    dir.join("cert.pem").to_str().unwrap().into(),
                );
            }
        });
        process.ready().await;
        process
            .call(
                "tools/call",
                json!({"name":"mail_send","arguments":{}}),
                true,
            )
            .await;
        let outcome = if trusted { "ok" } else { "error" };
        let expected =
            format!("operation=\"trace_export\",workload=\"foreground\",outcome=\"{outcome}\"");
        for _ in 0..100 {
            if process.metrics().await.contains(&expected) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(process.metrics().await.contains(&expected));
        process.stop().await;
        assert_eq!(received.load(Ordering::SeqCst) > before, trusted);
        assert!(
            !std::fs::read_to_string(process.dir.path().join("stdout"))
                .unwrap()
                .contains(TOKEN)
        );
    }
    receiver.abort();
}
