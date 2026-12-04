use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use proton_mcp::auth::{AuthMode, StaticTokenConfig};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

#[derive(clap::Args)]
pub struct Options {
    #[arg(long, env = "MCP_AUTH_MODE", default_value = "static-token")]
    auth_mode: AuthMode,
    #[arg(long, env = "DASHBOARD_LISTEN_ADDR", default_value = "127.0.0.1:8766")]
    listen_addr: SocketAddr,
    #[arg(
        long,
        env = "DASHBOARD_ORIGIN",
        default_value = "http://127.0.0.1:8766"
    )]
    origin: String,
    #[arg(long, default_value = "/run/bridge-control/control.sock")]
    socket: PathBuf,
    #[arg(
        long,
        env = "DASHBOARD_TOKEN_FILE",
        default_value = "/run/dashboard-token/mcp-token"
    )]
    token_file: PathBuf,
}

struct Dashboard {
    auth_mode: AuthMode,
    origin: String,
    authority: String,
    socket: PathBuf,
    token_file: PathBuf,
    slots: tokio::sync::Semaphore,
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
    let origin = url::Url::parse(&options.origin).map_err(|_| "invalid dashboard origin")?;
    if !matches!(origin.scheme(), "http" | "https")
        || !origin.has_host()
        || origin.origin().ascii_serialization() != options.origin
    {
        return Err(
            "DASHBOARD_ORIGIN must be an exact HTTP(S) browser origin without a trailing slash"
                .into(),
        );
    }
    if origin.scheme() == "http"
        && !matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    {
        return Err("a remote dashboard origin requires HTTPS".into());
    }
    let dashboard = Arc::new(Dashboard {
        auth_mode: options.auth_mode,
        authority: origin[url::Position::BeforeHost..url::Position::AfterPort].to_owned(),
        origin: options.origin,
        socket: options.socket,
        token_file: options.token_file,
        slots: tokio::sync::Semaphore::new(12),
    });
    let listener = tokio::net::TcpListener::bind(options.listen_addr)
        .await
        .map_err(|_| "cannot bind dashboard listener")?;
    axum::serve(listener, router(dashboard))
        .with_graceful_shutdown(super::shutdown_signal())
        .await
        .map_err(|_| "dashboard listener failed".into())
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
                Html(include_str!("index.html").replace("{{auth_mode}}", mode))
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
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("dashboard.js"),
                )
            }),
        )
        .route("/api/status", get(status))
        .route("/api/account", post(action))
        .route("/api/token", post(token))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), boundary))
        .with_state(state)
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
    use std::io::{Error, ErrorKind};
    let _slot = state
        .slots
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let mut body = serde_json::to_vec(&action).map_err(|_| StatusCode::BAD_REQUEST)?;
    body.push(b'\n');
    tokio::time::timeout(Duration::from_secs(8), async {
        let mut stream = UnixStream::connect(&state.socket).await?;
        stream.write_all(&body).await?;
        let mut reply = Vec::new();
        BufReader::new(stream.take(8193))
            .read_until(b'\n', &mut reply)
            .await?;
        if reply.len() > 8192 || reply.last() != Some(&b'\n') {
            return Err(Error::from(ErrorKind::InvalidData));
        }
        serde_json::from_slice(&reply).map_err(Error::other)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn status(State(state): State<Arc<Dashboard>>) -> Result<Json<Snapshot>, StatusCode> {
    Ok(Json(call(&state, Action::Status).await?.status))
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
    let token = tokio::task::spawn_blocking(move || config.read_token())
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
        })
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
    async fn private_page_stays_available_and_rejects_foreign_browser_actions() {
        let tmp = tempfile::tempdir().unwrap();
        let state = Arc::new(Dashboard {
            auth_mode: AuthMode::StaticToken,
            origin: "http://127.0.0.1:8766".into(),
            authority: "127.0.0.1:8766".into(),
            socket: tmp.path().join("offline"),
            token_file: tmp.path().join("mcp-token"),
            slots: tokio::sync::Semaphore::new(1),
        });
        let app = router(state);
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
