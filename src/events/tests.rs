//! Test the actual HTTP handler, pinned IMAP peer, encrypted database and signed HTTPS callback.
use super::*;
use crate::{
    auth::{Auth, AuthMode, StaticTokenConfig},
    mail::TestMailbox,
    mcp::ProtonMcp,
    server,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use std::collections::BTreeMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

const TOKEN: &str = "synthetic-bearer-credential-for-tests-only";
const HOST: &str = "callback.example.org";

struct Receiver {
    client: reqwest::Client,
    url: String,
    received: tokio::sync::mpsc::Receiver<(BTreeMap<String, String>, Vec<u8>)>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Receiver {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Receiver {
    async fn start() -> Self {
        Self::listen(0).await
    }

    async fn listen(port: u16) -> Self {
        let cert = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(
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
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let url = format!("https://{HOST}:{}/receive", address.port());
        // Only the synthetic client resolves the example hostname to loopback.
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .resolve(HOST, address)
            .add_root_certificate(reqwest::Certificate::from_der(cert.cert.der()).unwrap())
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
        let (send, received) = tokio::sync::mpsc::channel(16);
        let task = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = acceptor.accept(stream).await.unwrap();
                let mut bytes = Vec::new();
                while !bytes.ends_with(b"\r\n\r\n") {
                    bytes.push(stream.read_u8().await.unwrap());
                    assert!(bytes.len() < 8192);
                }
                let request = String::from_utf8(bytes).unwrap();
                let headers: BTreeMap<_, _> = request
                    .lines()
                    .filter_map(|s| s.split_once(": "))
                    .map(|(k, v)| (k.to_lowercase(), v.to_owned()))
                    .collect();
                let mut body = vec![0; headers["content-length"].parse().unwrap()];
                stream.read_exact(&mut body).await.unwrap();
                let message: Value = serde_json::from_slice(&body).unwrap();
                let path = request.split_whitespace().nth(1).unwrap();
                let reply = if path == "/bad" {
                    json!({})
                } else {
                    json!({"challenge":message["challenge"]})
                }
                .to_string();
                let status = match (message["type"].as_str(), path) {
                    (None, "/gone") => "410 Gone",
                    (None, "/retry") => "503 Unavailable",
                    (None, "/large") => "413 Too Large",
                    _ => "200 OK",
                };
                send.send((headers, body)).await.unwrap();
                let response = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
                    reply.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        Self {
            client,
            url,
            received,
            task,
        }
    }

    async fn signed(&mut self, id: &str, keys: &[u8]) -> Value {
        let (headers, body) =
            tokio::time::timeout(std::time::Duration::from_secs(2), self.received.recv())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(headers["x-mcp-subscription-id"], id);
        let webhook = &headers["webhook-id"];
        let timestamp = &headers["webhook-timestamp"];
        let signatures = headers["webhook-signature"].split(' ').collect::<Vec<_>>();
        assert_eq!(signatures.len(), keys.len());
        for (byte, signature) in keys.iter().zip(signatures) {
            let mut mac = Hmac::<Sha256>::new_from_slice(&[*byte; 32]).unwrap();
            mac.update(format!("{webhook}.{timestamp}.").as_bytes());
            mac.update(&body);
            mac.verify_slice(
                &STANDARD
                    .decode(signature.strip_prefix("v1,").unwrap())
                    .unwrap(),
            )
            .unwrap();
        }
        let value: Value = serde_json::from_slice(&body).unwrap();
        if value["type"] != "verification" {
            assert_eq!(value["eventId"], *webhook);
        }
        value
    }
}

async fn state(dir: &tempfile::TempDir, owner: &str) -> Result<crate::storage::State, String> {
    crate::storage::State::open(
        dir.path().join("state"),
        dir.path().join("keys/state-key"),
        owner.into(),
    )
    .await
}

async fn service(
    f: &TestMailbox,
    dir: &tempfile::TempDir,
    receiver: &Receiver,
) -> (Arc<Events>, Router) {
    let token_file = dir.path().join("token");
    std::fs::write(&token_file, TOKEN).unwrap();
    let auth = Auth::new(
        AuthMode::StaticToken,
        "test-owner".into(),
        Some(StaticTokenConfig { token_file }),
        None,
    )
    .await
    .unwrap();
    let mail = Arc::new(f.adapter.clone());
    let mut events = Events::open(
        mail.clone(),
        auth.event_principal().unwrap(),
        state(dir, "account").await.unwrap(),
    )
    .await
    .unwrap();
    Arc::get_mut(&mut events).unwrap().client = receiver.client.clone();
    let mcp = ProtonMcp::new(mail, "test-owner".into()).with_events(Some(events.clone()));
    let app = server::router(
        mcp,
        auth,
        vec!["localhost".into()],
        vec![],
        Default::default(),
    );
    (events, app)
}

async fn rpc(app: &Router, method: &str, params: Value) -> Value {
    let request = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    let req = Request::post("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-03-26")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::from(request.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let bytes = to_bytes(res.into_body(), 65536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn params(url: &str, key: u8, args: Value) -> Value {
    json!({"name":"mail.received","arguments":args,
        "delivery":{"mode":"webhook","url":url,"secret":format!("whsec_{}",STANDARD.encode([key;32]))},
        "cursor":null})
}

#[tokio::test]
async fn authenticated_webhooks_resume_rotate_and_stop() {
    let f = TestMailbox::new().await;
    f.set_boundary(7, 41);
    let mut receiver = Receiver::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (events, app) = service(&f, &dir, &receiver).await;
    let init=rpc(&app,"initialize",json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}})).await;
    assert_eq!(init["result"]["capabilities"]["events"], json!({}));
    let catalog = rpc(&app, "events/list", json!({})).await;
    assert_eq!(catalog["result"]["events"][0]["name"], EVENT);
    events.scan().await.unwrap();
    assert!(f.commands().is_empty());
    let args = json!({"sender":"robot","subject":"Facture","recipient":"person","unread":true});
    let request = params(&receiver.url, 1, args.clone());
    let first = rpc(&app, "events/subscribe", request.clone()).await;
    let id = first["result"]["id"].as_str().expect("subscription");
    assert_eq!(receiver.signed(id, &[1]).await["type"], "verification");
    events.scan().await.unwrap();
    assert!(!events.deliver_one().await.unwrap());
    f.set_boundary(7, 42);
    let second = rpc(&app, "events/subscribe", request.clone()).await;
    assert_eq!(second["result"]["id"], id);
    events.scan().await.unwrap();
    events.scan().await.unwrap();
    let pending = events.store.pending().await.unwrap().unwrap();
    let commands = f.commands();
    assert!(commands.iter().any(|c| c.contains(
        "UID 41:41 FROM \"robot\" SUBJECT \"Facture\" OR TO \"person\" CC \"person\" UNSEEN"
    )));
    assert_eq!(
        commands
            .iter()
            .filter(|c| c.contains("BODY.PEEK[HEADER]"))
            .count(),
        1
    );
    assert!(
        !commands
            .iter()
            .any(|c| c.contains("SELECT ") || c.contains("STORE ") || c.contains("BODYSTRUCTURE"))
    );
    drop(app);
    drop(events);
    let db = std::fs::read(dir.path().join("state/state.db")).unwrap();
    assert!(!db.starts_with(b"SQLite format"));
    assert!(!String::from_utf8_lossy(&db).contains("Facture"));
    let (events, app) = service(&f, &dir, &receiver).await;
    assert!(!events.deliver_one().await.unwrap());
    events.scan().await.unwrap();
    let refresh = rpc(&app, "events/subscribe", params(&receiver.url, 2, args)).await;
    assert_eq!(refresh["result"]["id"], id);
    receiver.signed(id, &[2]).await;
    assert!(events.deliver_one().await.unwrap());
    let delivered = receiver.signed(id, &[2, 1]).await;
    assert_eq!(delivered["eventId"], pending.id);
    assert_eq!(delivered["data"]["subject"], "Facture é");
    assert!(
        delivered["data"]["sender"]
            .as_str()
            .unwrap()
            .contains("robot@example.org")
    );
    assert_eq!(
        delivered["data"]["received_at"],
        "2026-11-30T09:15:00+00:00"
    );
    assert_eq!(delivered["data"].as_object().unwrap().len(), 4);
    let read = rpc(
        &app,
        "tools/call",
        json!({"name":"mail_read","arguments":{"message_ref":delivered["data"]["message_ref"]}}),
    )
    .await;
    assert_eq!(read["result"]["structuredContent"]["text"], "Bonjour é");
    assert!(!events.deliver_one().await.unwrap());
    f.set_boundary(7, 43);
    events.scan().await.unwrap();
    assert!(events.store.pending().await.unwrap().is_some());
    let mut stop = request;
    stop["delivery"].as_object_mut().unwrap().remove("secret");
    for _ in 0..2 {
        assert_eq!(
            rpc(&app, "events/unsubscribe", stop.clone()).await["result"],
            json!({})
        );
    }
    assert!(events.store.watches().await.unwrap().is_empty());
    assert!(!events.deliver_one().await.unwrap());
}

#[tokio::test]
async fn bad_callback_and_invalid_filters_do_not_open_imap() {
    let f = TestMailbox::new().await;
    let receiver = Receiver::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (events, app) = service(&f, &dir, &receiver).await;
    let unauthenticated = Request::post("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"jsonrpc":"2.0","id":9,"method":"events/subscribe",
               "params":params(&receiver.url,1,json!({}))})
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(unauthenticated).await.unwrap().status(),
        401
    );
    for args in [
        json!({"query":"unsupported"}),
        json!({"subject":"hello\n"}),
        json!({"folder_ref":"fake"}),
    ] {
        let res = rpc(&app, "events/subscribe", params(&receiver.url, 3, args)).await;
        assert_eq!(res["error"]["code"], -32602);
    }
    let bad = params(&receiver.url.replace("/receive", "/bad"), 1, json!({}));
    let res = rpc(&app, "events/subscribe", bad).await;
    assert_eq!(res["error"]["code"], -32015);
    assert_eq!(res["error"]["data"]["reason"], "challenge_failed");
    assert!(f.commands().is_empty());
    assert!(events.store.watches().await.unwrap().is_empty());
}

#[test]
fn callback_policy_requires_public_https_and_valid_keys() {
    for s in [
        "http://example.org",
        "https://127.1",
        "https://0.0.0.0",
        "https://[::1]",
        "https://[::ffff:10.1.1.1]",
        "https://192.168.1.1",
        "https://100.64.1.1",
        "https://169.254.0.1",
        "https://[fe80::1]",
        "https://[fc00::1]",
        "https://user:pass@example.org",
        "https://example.org#fragment",
    ] {
        assert!(webhook::destination(s).is_err());
    }
    assert!(webhook::destination("https://receiver.example.org/callback").is_ok());
    for bytes in [23, 24, 64, 65] {
        assert_eq!(
            webhook::key(&format!("whsec_{}", STANDARD.encode(vec![1; bytes]))).is_some(),
            (24..=64).contains(&bytes)
        );
    }
}

#[tokio::test]
async fn shared_scan_handles_filters_catchup_and_generation_changes() {
    let f = TestMailbox::new().await;
    f.set_boundary(7, 28);
    let receiver = Receiver::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (events, app) = service(&f, &dir, &receiver).await;
    let label = f.adapter.list_folders().await.unwrap().folders[1]
        .folder_ref
        .clone();
    for args in [
        json!({"subject":"no-match"}),
        json!({"unread":true}),
        json!({}),
        json!({"folder_ref":label}),
    ] {
        let response = rpc(&app, "events/subscribe", params(&receiver.url, 1, args)).await;
        assert!(response["result"]["id"].is_string());
    }
    let before = f.commands().len();
    f.set_boundary(7, 43);
    events.scan().await.unwrap();
    let commands = f.commands();
    // Two batches per folder, even though there are three Inbox filters.
    assert_eq!(
        commands[before..]
            .iter()
            .filter(|s| s.contains("BODY.PEEK[HEADER]"))
            .count(),
        4
    );
    let total = events
        .store
        .run(|tx| tx.query_row("SELECT count(*) FROM outbox", [], |r| r.get::<_, i64>(0)))
        .await
        .unwrap();
    assert_eq!(total, 15 * 3);
    f.set_boundary(8, 41);
    events.scan().await.unwrap();
    assert!(events.store.pending().await.unwrap().is_none());
    f.set_boundary(8, 42);
    events.scan().await.unwrap();
    let total = events
        .store
        .run(|tx| tx.query_row("SELECT count(*) FROM outbox", [], |r| r.get::<_, i64>(0)))
        .await
        .unwrap();
    assert_eq!(total, 3);
}

#[tokio::test]
async fn transient_retries_preserve_identity_and_permanent_failures_stop() {
    let f = TestMailbox::new().await;
    let mut receiver = Receiver::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (events, app) = service(&f, &dir, &receiver).await;
    for (offset, path) in ["retry", "large", "gone"].into_iter().enumerate() {
        let next = 40 + offset as u32;
        f.set_boundary(7, next);
        let request = params(
            &receiver.url.replace("/receive", &format!("/{path}")),
            4,
            json!({}),
        );
        let result = rpc(&app, "events/subscribe", request.clone()).await;
        let id = result["result"]["id"].as_str().unwrap();
        receiver.signed(id, &[4]).await;
        f.set_boundary(7, next + 1);
        events.scan().await.unwrap();
        assert!(events.deliver_one().await.unwrap());
        let first = receiver.signed(id, &[4]).await;
        assert!(!events.deliver_one().await.unwrap());
        let pending = events
            .store
            .run(|tx| tx.execute("UPDATE outbox SET due=0 WHERE attempts=1", []))
            .await
            .unwrap();
        if path == "retry" {
            assert_eq!(pending, 1);
            assert!(events.deliver_one().await.unwrap());
            assert_eq!(first, receiver.signed(id, &[4]).await);
        } else {
            assert_eq!(pending, 0);
        }
        assert_eq!(
            events.store.watches().await.unwrap().is_empty(),
            path == "gone"
        );
        rpc(&app, "events/unsubscribe", request).await;
    }
}

#[tokio::test]
async fn expiry_credential_change_and_account_mismatch_fail_closed() {
    let f = TestMailbox::new().await;
    f.set_boundary(7, 41);
    let receiver = Receiver::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (events, app) = service(&f, &dir, &receiver).await;
    let request = params(&receiver.url, 5, json!({}));
    let invoke = || CustomRequest::new("events/subscribe", Some(request.clone()));
    assert!(events.request(invoke(), now() - 1).await.is_err());
    let expiry = now() + 15_000;
    let result = events.request(invoke(), expiry).await.unwrap();
    assert_eq!(
        DateTime::parse_from_rfc3339(result.0["refreshBefore"].as_str().unwrap())
            .unwrap()
            .timestamp_millis(),
        expiry
    );
    f.set_boundary(7, 42);
    events.scan().await.unwrap();
    assert!(events.store.pending().await.unwrap().is_some());
    events
        .store
        .run(|tx| tx.execute("UPDATE subscriptions SET expires=0", []))
        .await
        .unwrap();
    assert!(!events.deliver_one().await.unwrap());
    assert!(events.store.watches().await.unwrap().is_empty());
    events.request(invoke(), i64::MAX).await.unwrap();
    events
        .store
        .run(|tx| {
            tx.execute(
                "INSERT INTO send_receipts VALUES('synthetic-attempt', ?, 'pending')",
                ["a".repeat(64)],
            )
        })
        .await
        .unwrap();
    assert!(state(&dir, "account").await.is_err());
    drop(app);
    drop(events);
    assert!(state(&dir, "another-account").await.is_err());
    let rotated = Store::open(state(&dir, "account").await.unwrap(), "changed".into())
        .await
        .unwrap();
    assert!(rotated.watches().await.unwrap().is_empty());
    let outcome = rotated
        .run(|tx| {
            tx.query_row(
                "SELECT outcome FROM send_receipts WHERE idempotency_key='synthetic-attempt'",
                [],
                |r| r.get::<_, String>(0),
            )
        })
        .await
        .unwrap();
    assert_eq!(outcome, "pending");
}

#[tokio::test]
async fn full_queue_preserves_boundary_and_canceled_scan_cannot_resurrect() {
    let f = TestMailbox::new().await;
    f.set_boundary(7, 41);
    let receiver = Receiver::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (events, app) = service(&f, &dir, &receiver).await;
    let request = params(&receiver.url, 6, json!({}));
    rpc(&app, "events/subscribe", request.clone()).await;
    f.set_boundary(7, 43);
    events
        .store
        .run(|tx| {
            tx.execute(
                "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4095)
         INSERT INTO outbox SELECT 'e'||i,seq,7,i+100,x'00',0,0 FROM n,subscriptions",
                [],
            )
        })
        .await
        .unwrap();
    events.scan().await.unwrap();
    let watches = events
        .store
        .watches()
        .await
        .unwrap()
        .remove("INBOX")
        .unwrap();
    assert_eq!(watches[0].next, 42);
    let scan = f.adapter.event_scan("INBOX", &watches).await.unwrap();
    rpc(&app, "events/unsubscribe", request.clone()).await;
    rpc(&app, "events/subscribe", request).await;
    assert_eq!(events.store.enqueue(watches, scan).await.unwrap().0, 0);
    assert!(events.store.pending().await.unwrap().is_none());
    assert_eq!(events.store.watches().await.unwrap()["INBOX"][0].next, 43);
}

#[tokio::test]
async fn background_worker_detects_mail_and_shuts_down() {
    let f = TestMailbox::new().await;
    f.set_boundary(7, 42);
    let mut receiver = Receiver::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (events, app) = service(&f, &dir, &receiver).await;
    let response = rpc(
        &app,
        "events/subscribe",
        params(&receiver.url, 7, json!({})),
    )
    .await;
    let id = response["result"]["id"].as_str().unwrap();
    receiver.signed(id, &[7]).await;
    f.set_boundary(7, 43);
    let stop = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(events.clone().run(stop.clone()));
    let data = receiver.signed(id, &[7]).await;
    assert_eq!(data["name"], EVENT);
    let _guard = events.delivery.lock().await;
    assert!(events.store.pending().await.unwrap().is_none());
    stop.cancel();
    worker.await.unwrap();
}

mod stack;
