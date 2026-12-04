use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use proton_mcp::auth::AuthMode;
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
}

struct Dashboard {
    auth_mode: AuthMode,
    origin: String,
    authority: String,
    socket: PathBuf,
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

    #[tokio::test]
    async fn private_page_stays_available_and_rejects_foreign_browser_actions() {
        let tmp = tempfile::tempdir().unwrap();
        let state = Arc::new(Dashboard {
            auth_mode: AuthMode::StaticToken,
            origin: "http://127.0.0.1:8766".into(),
            authority: "127.0.0.1:8766".into(),
            socket: tmp.path().join("offline"),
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
