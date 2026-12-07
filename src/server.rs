use std::sync::Arc;

use axum::{Json, Router, middleware, routing::get};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio_util::sync::CancellationToken;

use crate::{
    auth::{self, Auth},
    mcp::ProtonMcp,
};

pub fn router(
    mcp: ProtonMcp,
    auth: Auth,
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
    shutdown: CancellationToken,
) -> Router {
    router_with_limits(
        mcp,
        auth,
        allowed_hosts,
        allowed_origins,
        shutdown,
        crate::config::HttpConfig::default().max_request_body_bytes,
    )
}

pub fn router_with_limits(
    mcp: ProtonMcp,
    auth: Auth,
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
    shutdown: CancellationToken,
    max_request_body_bytes: usize,
) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_hosts(allowed_hosts)
        .with_allowed_origins(allowed_origins)
        .enforce_origin_validation()
        .with_max_request_body_bytes(max_request_body_bytes)
        .with_cancellation_token(shutdown);
    let service = StreamableHttpService::new(
        move || Ok(mcp.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let mut app =
        Router::new()
            .nest_service("/mcp", service)
            .route_layer(middleware::from_fn_with_state(
                auth.clone(),
                auth::authorize,
            ));
    if let Some((path, metadata)) = auth.metadata() {
        app = app.route(
            &path,
            get(move || {
                let metadata = metadata.clone();
                async move { Json(metadata) }
            }),
        );
    }
    app.route("/healthz", get(|| async { "ok\n" }))
        .layer(middleware::from_fn(crate::observability::http))
}
