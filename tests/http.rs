use std::{path::PathBuf, sync::Arc};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use proton_mcp::{
    auth::{Auth, AuthMode, StaticTokenConfig},
    mail::{BridgeConfig, MailAdapter},
    mcp::ProtonMcp,
    server,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const TOKEN: &str = "synthetic-test-token-with-at-least-32-characters";

async fn app(mode: AuthMode) -> (tempfile::TempDir, Router) {
    app_with_permissions(mode, Default::default()).await
}

async fn app_with_permissions(
    mode: AuthMode,
    permissions: proton_mcp::auth::Permissions,
) -> (tempfile::TempDir, Router) {
    app_with_readiness(
        mode,
        permissions,
        CancellationToken::new(),
        tokio::sync::watch::channel(None).1,
    )
    .await
}

async fn app_with_readiness(
    mode: AuthMode,
    permissions: proton_mcp::auth::Permissions,
    shutdown: CancellationToken,
    readiness: tokio::sync::watch::Receiver<Option<tokio::time::Instant>>,
) -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    std::fs::write(dir.path().join("cert.pem"), cert.cert.pem()).unwrap();
    std::fs::write(
        dir.path().join("credential.toml"),
        "username = 'synthetic'\npassword = 'synthetic-only'\n",
    )
    .unwrap();
    let token_file = dir.path().join("token");
    std::fs::write(&token_file, TOKEN).unwrap();
    let auth = Auth::new(
        mode,
        "test-owner".into(),
        Some(StaticTokenConfig { token_file }),
        None,
    )
    .await
    .unwrap()
    .with_permissions(permissions)
    .unwrap();
    let mail = MailAdapter::new(
        BridgeConfig {
            address: "127.0.0.1:9".into(),
            tls_server_name: "localhost".into(),
            certificate_file: dir.path().join("cert.pem"),
            credential_file: dir.path().join("credential.toml"),
        },
        "test-owner".into(),
        vec![7; 32],
        proton_mcp::index::Index::open(
            proton_mcp::index::IndexConfig {
                database_file: dir.path().join("search.db"),
                status_file: dir.path().join("status.json"),
                key_file: dir.path().join("index-key"),
                ..Default::default()
            },
            "test-owner".into(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let router = server::router_with_limits(
        ProtonMcp::new(Arc::new(mail), "test-owner".into()),
        auth,
        vec!["localhost".into()],
        vec![],
        shutdown,
        proton_mcp::config::HttpConfig::default().max_request_body_bytes,
        readiness,
    );
    (dir, router)
}

fn request(body: Value, token: Option<&str>) -> Request<Body> {
    let mut request = Request::post("/mcp")
        .header("host", "localhost")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-03-26");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.body(Body::from(body.to_string())).unwrap()
}

async fn json_response(app: Router, body: Value, token: Option<&str>) -> Value {
    let response = app.oneshot(request(body, token)).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn discovery_and_tools_use_the_official_transport_without_bridge() {
    let (_files, app) = app(AuthMode::StaticToken).await;
    let initialize = json_response(app.clone(), json!({
        "jsonrpc":"2.0", "id":1, "method":"initialize",
        "params":{"protocolVersion":"2025-03-26", "capabilities":{}, "clientInfo":{"name":"synthetic-client", "version":"1"}}
    }), Some(TOKEN)).await;
    assert_eq!(initialize["result"]["serverInfo"]["name"], "proton-mcp");
    assert_eq!(
        initialize["result"]["serverInfo"]["version"],
        proton_mcp::version()
    );
    assert!(initialize["result"]["capabilities"]["resources"].is_object());
    assert!(initialize["result"]["capabilities"].get("events").is_none());
    let disabled = json_response(
        app.clone(),
        json!({"jsonrpc":"2.0","id":9,"method":"events/list"}),
        Some(TOKEN),
    )
    .await;
    assert_eq!(disabled["error"]["code"], -32601);
    let resources = json_response(
        app.clone(),
        json!({"jsonrpc":"2.0","id":5,"method":"resources/list"}),
        Some(TOKEN),
    )
    .await;
    assert_eq!(resources["result"]["resources"], json!([]));
    let templates = json_response(
        app.clone(),
        json!({"jsonrpc":"2.0","id":6,"method":"resources/templates/list"}),
        Some(TOKEN),
    )
    .await;
    assert_eq!(
        templates["result"]["resourceTemplates"][0]["uriTemplate"],
        "proton-mail://attachment/{part_ref}"
    );
    let listing = json_response(
        app.clone(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        Some(TOKEN),
    )
    .await;
    let tools = listing["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert!(
            tool["inputSchema"]["properties"]
                .get("mailbox_owner")
                .is_none()
        );
    }
    let read = json_response(app, json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mail_read","arguments":{"message_ref":"fake"}}}), Some(TOKEN)).await;
    assert_eq!(read["result"]["isError"], true);
    assert_eq!(
        read["result"]["structuredContent"]["code"],
        "invalid_reference"
    );
}

#[tokio::test]
async fn authentication_is_applied_to_every_http_method_and_request() {
    let (_files, app) = app(AuthMode::StaticToken).await;
    for method in ["POST", "GET", "DELETE"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/mcp")
                    .header("host", "localhost")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().contains_key("www-authenticate"));
    }
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    let unauthorized = app
        .clone()
        .oneshot(request(body.clone(), Some("wrong")))
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    json_response(app.clone(), body.clone(), Some(TOKEN)).await;
    assert_eq!(
        app.clone()
            .oneshot(request(body, None))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.oneshot(
            Request::get("/.well-known/oauth-protected-resource/mcp")
                .body(Body::empty())
                .unwrap()
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn no_auth_mode_rejects_bad_arguments_and_exposes_only_read_tools() {
    let (_files, app) = app(AuthMode::None).await;
    for (field, arguments) in [
        ("limit", json!({"limit":51})),
        ("limit", json!({"limit":-1})),
        ("sort", json!({"sort":"uid_desc"})),
        ("sort", json!({"sort":"relevance"})),
        ("since", json!({"since":"not-a-date"})),
        (
            "before",
            json!({"since":"2026-10-10","before":"2026-10-01"}),
        ),
        ("folder_role", json!({"folder_role":"custom"})),
        (
            "folder_role",
            json!({"folder_role":"sent","folder_ref":"fake"}),
        ),
    ] {
        let response = json_response(app.clone(), json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mail_search","arguments":arguments}}), None).await;
        assert_eq!(response["result"]["isError"], true, "{response}");
        let error = &response["result"]["structuredContent"];
        assert_eq!(error["code"], "invalid_arguments");
        assert_eq!(error["field"], field);
        assert!(error["message"].is_string());
    }
    for (name, arguments) in [
        ("mail_read", json!({})),
        ("mail_read_attachment", json!({})),
        (
            "mail_get_attachment",
            json!({"part_ref":"fake", "path":"/tmp/file"}),
        ),
        (
            "mail_list_folders",
            json!({"mailbox_owner":"another-owner"}),
        ),
    ] {
        let response = json_response(app.clone(), json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}), None).await;
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(
            response["result"]["structuredContent"]["code"],
            "invalid_arguments"
        );
    }
    let response = json_response(app, json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mail_send","arguments":{}}}), None).await;
    assert_eq!(
        response["result"]["structuredContent"]["code"],
        "permission_denied"
    );
}

#[tokio::test]
async fn host_origin_and_request_size_are_bounded() {
    let (_files, app) = app(AuthMode::None).await;
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    for (header, value) in [
        ("host", "attacker.example"),
        ("origin", "https://attacker.example"),
    ] {
        let mut req = request(body.clone(), None);
        req.headers_mut().insert(
            axum::http::HeaderName::from_static(header),
            value.parse().unwrap(),
        );
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let response = app
        .clone()
        .oneshot(request(json!({"padding":"x".repeat(65 * 1024)}), None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let response = app
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn cli_requires_toml_auth_selection_and_disallows_cli_overrides() {
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_proton-mcp"));
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut config: toml::Value =
        toml::from_str(include_str!("../deploy/config.example.toml")).unwrap();
    config.as_table_mut().unwrap().remove("auth_mode");
    std::fs::write(file.path(), toml::to_string(&config).unwrap()).unwrap();
    let output = std::process::Command::new(&binary)
        .args(["serve", "--config"])
        .arg(file.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("config contains invalid TOML"));
    let output = std::process::Command::new(binary)
        .args([
            "serve",
            "--config",
            "not-used.toml",
            "--auth-mode",
            "invalid",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--auth-mode"));
}

#[tokio::test]
async fn write_permissions_are_checked_before_arguments_or_backend_access() {
    use proton_mcp::auth::Permissions;
    for (mode, permissions) in [
        (AuthMode::None, Permissions::default()),
        (AuthMode::StaticToken, Permissions::default()),
        (
            AuthMode::StaticToken,
            Permissions {
                write: true,
                ..Default::default()
            },
        ),
        (
            AuthMode::StaticToken,
            Permissions {
                read_state: true,
                ..Default::default()
            },
        ),
        (
            AuthMode::StaticToken,
            Permissions {
                send: true,
                ..Default::default()
            },
        ),
    ] {
        let (_files, app) = app_with_permissions(mode, permissions).await;
        let listing = json_response(
            app.clone(),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            Some(TOKEN),
        )
        .await;
        for (name, permitted) in [
            ("mail_create_draft", permissions.write),
            ("mail_update_draft", permissions.write),
            ("mail_send", permissions.send),
            ("mail_set_read_state", permissions.read_state),
            ("mail_set_starred", permissions.write),
            ("mail_move", permissions.write),
            ("mail_update_labels", permissions.write),
        ] {
            let listed = listing["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == name);
            assert_eq!(listed, permitted);
            // Deliberately malformed input must never be parsed by an unauthorized write.
            let response=json_response(app.clone(),json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":{"unknown":"value"}}}),Some(TOKEN)).await;
            assert_eq!(
                response["result"]["structuredContent"]["code"],
                if permitted {
                    "invalid_arguments"
                } else {
                    "permission_denied"
                }
            );
        }
    }
    assert!(
        !Permissions {
            write: true,
            read_state: true,
            send: true,
        }
        .allows("mail_unknown")
    );
}

#[tokio::test]
async fn readiness_requires_a_fresh_success_and_stops_before_http_drains() {
    use tokio::time::{Duration, Instant};
    let (observations, readiness) = tokio::sync::watch::channel(None);
    let shutdown = CancellationToken::new();
    let (_dir, router) = app_with_readiness(
        AuthMode::StaticToken,
        Default::default(),
        shutdown.clone(),
        readiness,
    )
    .await;
    let status = async || {
        router
            .clone()
            .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    };
    assert_eq!(status().await, StatusCode::SERVICE_UNAVAILABLE);
    observations.send_replace(Some(Instant::now()));
    assert_eq!(status().await, StatusCode::OK);
    observations.send_replace(Some(Instant::now() - Duration::from_secs(46)));
    assert_eq!(status().await, StatusCode::SERVICE_UNAVAILABLE);
    observations.send_replace(Some(Instant::now()));
    assert_eq!(status().await, StatusCode::OK);
    shutdown.cancel();
    assert_eq!(status().await, StatusCode::SERVICE_UNAVAILABLE);
}
