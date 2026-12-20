use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use proton_mcp::observability as obs;
use proton_mcp::{
    auth::{AuthMode, StaticTokenConfig},
    config::{Config, DashboardConfig},
    index::IndexStatus,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

#[derive(clap::Args)]
pub struct Options {
    #[arg(long)]
    config: PathBuf,
}

struct Dashboard {
    auth_mode: AuthMode,
    origin: String,
    authority: String,
    socket: PathBuf,
    token_file: PathBuf,
    slots: tokio::sync::Semaphore,
    settings: DashboardConfig,
    max_token_bytes: usize,
    index_status_file: Option<PathBuf>,
    route: String,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Login { username: String, password: String },
    Totp { password: String },
    MailboxPassword { password: String },
    Cancel,
    Logout,
    Adopt,
    Status,
}

pub async fn serve(options: Options) -> Result<(), String> {
    let config = Config::load(&options.config)?;
    if config.guided_mailbox.is_none() {
        return Err("the account dashboard requires a managed deployment".into());
    }
    let telemetry = obs::Runtime::start(&config.observability, true).await?;
    let result = serve_config(config).await;
    telemetry.shutdown().await;
    result
}

async fn serve_config(config: Config) -> Result<(), String> {
    let monitor_enabled = config.observability.metrics.enabled;
    let options = config.dashboard;
    let origin = url::Url::parse(&options.origin).map_err(|_| "invalid dashboard origin")?;
    if !matches!(origin.scheme(), "http" | "https")
        || !origin.has_host()
        || origin.origin().ascii_serialization() != options.origin
    {
        return Err(
            "dashboard.origin must be an exact HTTP(S) browser origin without a trailing slash"
                .into(),
        );
    }
    if origin.scheme() == "http"
        && !matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    {
        return Err("a remote dashboard origin requires HTTPS".into());
    }
    let dashboard = Arc::new(Dashboard {
        auth_mode: config.auth_mode,
        authority: origin[url::Position::BeforeHost..url::Position::AfterPort].to_owned(),
        origin: options.origin.clone(),
        socket: options.socket.clone(),
        token_file: options.token_file.clone(),
        slots: tokio::sync::Semaphore::new(options.max_concurrent_requests),
        settings: options.clone(),
        max_token_bytes: config.auth_limits.max_token_bytes,
        index_status_file: config.index.enabled.then_some(config.index.status_file),
        route: config
            .deployment
            .get("route")
            .and_then(toml::Value::as_str)
            .unwrap_or("direct")
            .to_owned(),
    });
    let listener = tokio::net::TcpListener::bind(options.listen_addr)
        .await
        .map_err(|_| "cannot bind dashboard listener")?;
    let monitor = monitor_enabled.then(|| {
        let state = dashboard.clone();
        tokio::spawn(async move {
            loop {
                refresh_helper_metrics(&state).await;
                tokio::time::sleep(Duration::from_millis(state.settings.poll_interval_ms)).await;
            }
        })
    });
    obs::metrics().value("service", "serving", 1);
    let result = axum::serve(listener, router(dashboard))
        .with_graceful_shutdown(super::shutdown_signal())
        .await
        .map_err(|_| "dashboard listener failed".into());
    if let Some(monitor) = monitor {
        monitor.abort();
        let _ = monitor.await;
    }
    result
}

fn router(state: Arc<Dashboard>) -> Router {
    Router::new()
        .route(
            "/",
            get(|State(state): State<Arc<Dashboard>>| async move {
                let mode = match state.auth_mode {
                    AuthMode::OAuth => "oauth",
                    AuthMode::None => "none",
                    AuthMode::StaticToken => "static-token",
                };
                Html(
                    include_str!("index.html")
                        .replace("{{auth_mode}}", mode)
                        .replace(
                            "{{direct_selected}}",
                            if state.route == "direct" {
                                "selected"
                            } else {
                                ""
                            },
                        )
                        .replace(
                            "{{tunnel_selected}}",
                            if state.route == "tunnel" {
                                "selected"
                            } else {
                                ""
                            },
                        ),
                )
            }),
        )
        .route(
            "/dashboard.css",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("dashboard.css"),
                )
            }),
        )
        .route(
            "/dashboard.js",
            get(|State(state): State<Arc<Dashboard>>| async move {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("dashboard.js")
                        .replace(
                            "{{poll_interval_ms}}",
                            &state.settings.poll_interval_ms.to_string(),
                        )
                        .replace(
                            r#""{{mcp_url}}""#,
                            &serde_json::to_string(&state.settings.mcp_url)
                                .expect("string serializes"),
                        ),
                )
            }),
        )
        .route("/api/status", get(status))
        .route("/api/index", get(index_status))
        .route("/api/account", post(action))
        .route("/api/token", post(token))
        .layer(DefaultBodyLimit::max(state.settings.max_request_body_bytes))
        .layer(middleware::from_fn_with_state(state.clone(), boundary))
        .with_state(state)
        .layer(middleware::from_fn(obs::http))
}

async fn boundary(State(state): State<Arc<Dashboard>>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let matches = |name, expected: &str| {
        let mut values = headers.get_all(name).iter();
        values.next().and_then(|v| v.to_str().ok()) == Some(expected) && values.next().is_none()
    };
    let allowed = matches(header::HOST, &state.authority)
        && (!headers.contains_key(header::ORIGIN) || matches(header::ORIGIN, &state.origin))
        && (req.method() != Method::POST || matches(header::ORIGIN, &state.origin));
    let mut response = if allowed {
        next.run(req).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'; object-src 'none'"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[derive(Deserialize, Serialize)]
struct Snapshot {
    account: String,
    phase: String,
    notice: String,
    mcp: bool,
    sync: String,
    progress: Option<f64>,
    updated: Option<u64>,
    provision: String,
}
#[derive(Deserialize)]
struct Reply {
    ok: bool,
    status: Snapshot,
}

async fn call(state: &Dashboard, action: Action) -> Result<Reply, StatusCode> {
    obs::stage("helper_request", call_inner(state, action)).await
}
async fn refresh_helper_metrics(state: &Dashboard) {
    let reply = call(state, Action::Status).await;
    obs::metrics().value("helper", "reachable", reply.is_ok() as i64);
    if let Ok(reply) = reply {
        obs::metrics().value(
            "helper",
            "observed_timestamp_seconds",
            chrono::Utc::now().timestamp(),
        );
        let snapshot = reply.status;
        for (component, value, states) in [
            (
                "bridge_account",
                snapshot.account.as_str(),
                &["signed_out", "connected", "conflict", "existing"][..],
            ),
            (
                "bridge_sync",
                snapshot.sync.as_str(),
                &["unknown", "active", "ended"][..],
            ),
            (
                "bridge_provision",
                snapshot.provision.as_str(),
                &["waiting", "ready", "error"][..],
            ),
        ] {
            for &state in states {
                obs::metrics().value(component, state, (value == state) as i64);
            }
            obs::metrics().value(component, "other", (!states.contains(&value)) as i64);
        }
        obs::metrics().value(
            "bridge_sync",
            "updated_timestamp_seconds",
            snapshot.updated.unwrap_or(0).min(i64::MAX as u64) as i64,
        );
    }
}
async fn call_inner(state: &Dashboard, action: Action) -> Result<Reply, StatusCode> {
    use std::io::{Error, ErrorKind};
    let _slot = state
        .slots
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let mut body = serde_json::to_vec(&action).map_err(|_| StatusCode::BAD_REQUEST)?;
    body.push(b'\n');
    tokio::time::timeout(
        Duration::from_secs(state.settings.helper_timeout_secs),
        async {
            let mut stream = UnixStream::connect(&state.socket).await?;
            stream.write_all(&body).await?;
            let mut reply = Vec::new();
            BufReader::new(stream.take(state.settings.helper_response_bytes as u64 + 1))
                .read_until(b'\n', &mut reply)
                .await?;
            if reply.len() > state.settings.helper_response_bytes || reply.last() != Some(&b'\n') {
                return Err(Error::from(ErrorKind::InvalidData));
            }
            serde_json::from_slice(&reply).map_err(Error::other)
        },
    )
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn status(State(state): State<Arc<Dashboard>>) -> Result<Json<Snapshot>, StatusCode> {
    Ok(Json(call(&state, Action::Status).await?.status))
}

async fn index_status(
    State(state): State<Arc<Dashboard>>,
) -> Result<Json<IndexStatus>, StatusCode> {
    let Some(path) = &state.index_status_file else {
        return Err(StatusCode::NOT_FOUND);
    };
    let path = path.clone();
    let max_bytes = state.settings.index_status_bytes;
    let bytes = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let file = std::fs::File::open(path)?;
        let mut bytes = Vec::new();
        file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if bytes.len() > max_bytes {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut status: IndexStatus =
        serde_json::from_slice(&bytes).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if !matches!(
        status.state.as_str(),
        "indexing" | "ready" | "partial" | "degraded" | "storage_full"
    ) || status.storage.max_database_bytes == 0
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .as_secs();
    if status.updated_at < 0
        || status.updated_at as u64 > now
        || now.saturating_sub(status.updated_at as u64) > state.settings.index_stale_seconds
    {
        status.state = "stale".into();
    }
    Ok(Json(status))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenRequest {}

#[derive(Serialize)]
struct TokenReply {
    token: String,
}

async fn token(
    State(state): State<Arc<Dashboard>>,
    Json(_): Json<TokenRequest>,
) -> Result<Json<TokenReply>, StatusCode> {
    if state.auth_mode != AuthMode::StaticToken {
        return Err(StatusCode::NOT_FOUND);
    }
    let _slot = state
        .slots
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let config = StaticTokenConfig {
        token_file: state.token_file.clone(),
    };
    let max_token_bytes = state.max_token_bytes;
    let token = tokio::task::spawn_blocking(move || config.read_token_with_limit(max_token_bytes))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(TokenReply { token }))
}
async fn action(
    State(state): State<Arc<Dashboard>>,
    request: Result<Json<Action>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, StatusCode> {
    let Json(action) = request.map_err(|_| StatusCode::BAD_REQUEST)?;
    if matches!(action, Action::Status) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let reply = call(&state, action).await?;
    let code = if reply.ok {
        StatusCode::OK
    } else {
        StatusCode::CONFLICT
    };
    Ok((code, Json(reply.status)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    fn test_dashboard(mode: AuthMode, root: &std::path::Path) -> Arc<Dashboard> {
        Arc::new(Dashboard {
            auth_mode: mode,
            origin: "http://127.0.0.1:8766".into(),
            authority: "127.0.0.1:8766".into(),
            socket: root.join("offline"),
            token_file: root.join("mcp-token"),
            slots: tokio::sync::Semaphore::new(1),
            settings: DashboardConfig::default(),
            max_token_bytes: proton_mcp::auth::AuthLimits::default().max_token_bytes,
            index_status_file: None,
            route: "direct".into(),
        })
    }

    #[tokio::test]
    #[ignore = "driven by integration/dashboard.mjs"]
    async fn dashboard_stack() {
        let root = PathBuf::from(std::env::var("TEST_ROOT").unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let authority = listener.local_addr().unwrap().to_string();
        let mut dashboard = test_dashboard(AuthMode::StaticToken, &root);
        let state = Arc::get_mut(&mut dashboard).unwrap();
        state.origin = format!("http://{authority}");
        state.authority = authority.clone();
        state.index_status_file = Some(root.join("index.json"));
        println!("\nSTACK http://{authority}");
        axum::serve(listener, router(dashboard)).await.unwrap();
    }

    #[tokio::test]
    async fn token_requires_static_mode_and_an_explicit_same_origin_json_request() {
        use http_body_util::BodyExt;
        let tmp = tempfile::tempdir().unwrap();
        let secret = "synthetic-dashboard-token-at-least-32-chars";
        std::fs::write(tmp.path().join("mcp-token"), format!("{secret}\n")).unwrap();
        for mode in [AuthMode::StaticToken, AuthMode::OAuth, AuthMode::None] {
            let app = router(test_dashboard(mode, tmp.path()));
            for (method, path, host, origin, content_type, body, expected) in [
                (
                    "GET",
                    "/",
                    "127.0.0.1:8766",
                    "",
                    "application/json",
                    "{}",
                    200,
                ),
                (
                    "GET",
                    "/api/status",
                    "127.0.0.1:8766",
                    "",
                    "application/json",
                    "{}",
                    503,
                ),
                (
                    "GET",
                    "/api/token",
                    "127.0.0.1:8766",
                    "",
                    "application/json",
                    "{}",
                    405,
                ),
                (
                    "POST",
                    "/api/token",
                    "foreign.example",
                    "http://127.0.0.1:8766",
                    "application/json",
                    "{}",
                    403,
                ),
                (
                    "POST",
                    "/api/token",
                    "127.0.0.1:8766",
                    "",
                    "application/json",
                    "{}",
                    403,
                ),
                (
                    "POST",
                    "/api/token",
                    "127.0.0.1:8766",
                    "http://foreign.example",
                    "application/json",
                    "{}",
                    403,
                ),
                (
                    "POST",
                    "/api/token",
                    "127.0.0.1:8766",
                    "http://127.0.0.1:8766",
                    "text/plain",
                    "{}",
                    415,
                ),
                (
                    "POST",
                    "/api/token",
                    "127.0.0.1:8766",
                    "http://127.0.0.1:8766",
                    "application/json",
                    r#"{"path":"reference-key"}"#,
                    422,
                ),
                (
                    "POST",
                    "/api/token",
                    "127.0.0.1:8766",
                    "http://127.0.0.1:8766",
                    "application/json",
                    "{}",
                    if mode == AuthMode::StaticToken {
                        200
                    } else {
                        404
                    },
                ),
            ] {
                let mut request = Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::HOST, host)
                    .header(header::CONTENT_TYPE, content_type);
                if !origin.is_empty() {
                    request = request.header(header::ORIGIN, origin);
                }
                let response = app
                    .clone()
                    .oneshot(request.body(Body::from(body)).unwrap())
                    .await
                    .unwrap();
                assert_eq!(
                    response.status().as_u16(),
                    expected,
                    "{mode:?} {method} {path}"
                );
                assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                if path == "/api/token" && expected == 200 {
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                        serde_json::json!({"token": secret})
                    );
                } else {
                    assert!(!String::from_utf8_lossy(&bytes).contains(secret));
                }
            }
        }
    }

    #[tokio::test]
    async fn token_unavailable_and_invalid_files_return_only_a_fixed_error() {
        use http_body_util::BodyExt;
        let tmp = tempfile::tempdir().unwrap();
        let app = router(test_dashboard(AuthMode::StaticToken, tmp.path()));
        for contents in [
            None,
            Some(vec![]),
            Some(b"synthetic invalid secret".to_vec()),
            Some(vec![b'a'; 16 * 1024 + 1]),
            Some(vec![0xff; 64]),
        ] {
            if let Some(contents) = contents {
                std::fs::write(tmp.path().join("mcp-token"), contents).unwrap();
            }
            let response = app
                .clone()
                .oneshot(
                    Request::post("/api/token")
                        .header(header::HOST, "127.0.0.1:8766")
                        .header(header::ORIGIN, "http://127.0.0.1:8766")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert!(
                response
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes()
                    .is_empty()
            );
        }
    }

    #[tokio::test]
    async fn index_status_is_bounded_and_stale_status_is_visible() {
        use http_body_util::BodyExt;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("index.json");
        let mut state = test_dashboard(AuthMode::None, temp.path());
        let settings = Arc::get_mut(&mut state).unwrap();
        settings.index_status_file = Some(path.clone());
        let app = router(state);
        for (contents, expected, state_name) in [
            (serde_json::json!({"state":"storage_full","updated_at":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),"indexed":10,"pending":2,"truncated":1,"failed":0,"last_synced_at":1,"storage":{"database_bytes":1044480,"max_database_bytes":1048576,"full":true}}).to_string(), StatusCode::OK, Some("storage_full")),
            (serde_json::json!({"state":"storage_full","updated_at":1,"indexed":10,"pending":2,"truncated":1,"failed":0,"last_synced_at":1,"storage":{"database_bytes":1044480,"max_database_bytes":1048576,"full":true}}).to_string(), StatusCode::OK, Some("stale")),
            (serde_json::json!({"state":"partial","updated_at":1,"indexed":10,"pending":2,"truncated":1,"failed":0,"last_synced_at":1,"storage":{"database_bytes":4096,"max_database_bytes":1048576,"full":false}}).to_string(), StatusCode::OK, Some("stale")),
            ("x".repeat(DashboardConfig::default().index_status_bytes + 1), StatusCode::SERVICE_UNAVAILABLE, None),
            (serde_json::json!({"state":"secret-content","updated_at":1,"indexed":10,"pending":2,"truncated":1,"failed":0,"last_synced_at":1,"storage":{"database_bytes":4096,"max_database_bytes":1048576,"full":false}}).to_string(), StatusCode::SERVICE_UNAVAILABLE, None),
        ] {
            std::fs::write(&path, contents).unwrap();
            let response = app.clone().oneshot(Request::get("/api/index").header(header::HOST,"127.0.0.1:8766").body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), expected);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            if let Some(name) = state_name { let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap(); assert_eq!(value["state"], name); }
            else { assert!(bytes.is_empty()); }
        }
    }

    #[tokio::test]
    async fn private_page_stays_available_and_rejects_foreign_browser_actions() {
        let tmp = tempfile::tempdir().unwrap();
        let state = Arc::new(Dashboard {
            auth_mode: AuthMode::StaticToken,
            origin: "http://127.0.0.1:8766".into(),
            authority: "127.0.0.1:8766".into(),
            socket: tmp.path().join("offline"),
            token_file: tmp.path().join("mcp-token"),
            slots: tokio::sync::Semaphore::new(1),
            settings: DashboardConfig::default(),
            max_token_bytes: proton_mcp::auth::AuthLimits::default().max_token_bytes,
            index_status_file: None,
            route: "direct".into(),
        });
        let app = router(state);
        let response = app
            .clone()
            .oneshot(
                Request::get("/dashboard.js")
                    .header(header::HOST, "127.0.0.1:8766")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let script = std::str::from_utf8(&bytes).unwrap();
        assert!(script.contains("http://127.0.0.1:8765/mcp"));
        for internal in [
            "{{mcp_url}}",
            "compose.py",
            "/etc/proton-mcp",
            "configuredTokenFile",
        ] {
            assert!(!script.contains(internal));
        }
        for (method, path, host, origin, expected) in [
            ("GET", "/", "127.0.0.1:8766", "", 200),
            ("GET", "/", "unexpected.example", "", 403),
            ("GET", "/api/status", "127.0.0.1:8766", "", 503),
            ("POST", "/api/account", "127.0.0.1:8766", "", 403),
            (
                "POST",
                "/api/account",
                "127.0.0.1:8766",
                "http://unexpected.example",
                403,
            ),
            (
                "POST",
                "/api/account",
                "127.0.0.1:8766",
                "http://127.0.0.1:8766",
                503,
            ),
            ("GET", "/mcp", "127.0.0.1:8766", "", 404),
        ] {
            let mut r = Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, host)
                .header(header::CONTENT_TYPE, "application/json");
            if !origin.is_empty() {
                r = r.header(header::ORIGIN, origin);
            }
            let response = app
                .clone()
                .oneshot(r.body(Body::from(r#"{"action":"logout"}"#)).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), expected);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }
    }
}
