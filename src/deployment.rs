//! Local probes, Kubernetes volumes and tunnel client configuration.
use std::{io::Write, net::SocketAddr, path::Path, time::Duration};

use proton_mcp::{auth::AuthMode, config::Config};
use serde_json::json;

fn private_directory(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::{fs, io::ErrorKind};

    match fs::DirBuilder::new().mode(0o700).create(path) {
        // Clear setgid inherited from the fsGroup mount only on fresh directories.
        Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|_| format!("cannot secure {}", path.display()))?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return Err(format!("cannot create {}", path.display())),
    }
    let meta =
        fs::symlink_metadata(path).map_err(|_| format!("cannot inspect {}", path.display()))?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o7777 != 0o700 {
        return Err(format!(
            "invalid volume ownership or permissions: {}",
            path.display()
        ));
    }
    Ok(())
}

pub fn prepare_server_volumes(config: &Config) -> Result<(), String> {
    if config.kubernetes {
        for file in [
            &config.reference_key_file,
            &config.dashboard.token_file,
            &config.index.database_file,
            &config.index.status_file,
        ] {
            private_directory(file.parent().ok_or("missing volume directory")?)?;
        }
        private_directory(&config.write.receipt_directory)?;
    }
    Ok(())
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Target {
    Mcp,
    Dashboard,
}

pub async fn healthcheck(config: &Config, target: Target) -> Result<(), String> {
    let (listen, path, host) = match target {
        Target::Mcp => (config.listen_addr, "/healthz", "localhost".to_owned()),
        Target::Dashboard => {
            let origin = url::Url::parse(&config.dashboard.origin)
                .map_err(|_| "invalid dashboard origin")?;
            (
                config.dashboard.listen_addr,
                "/",
                origin[url::Position::BeforeHost..url::Position::AfterPort].to_owned(),
            )
        }
    };
    // Never use proxy environment variables, credentials, or an external address.
    let loopback = if listen.is_ipv4() {
        "127.0.0.1"
    } else {
        "[::1]"
    };
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|_| "cannot construct local probe")?
        .get(format!("http://{loopback}:{}{path}", listen.port()))
        .header(reqwest::header::HOST, host)
        .send()
        .await
        .map_err(|_| "local listener is unavailable")?;
    if response.status() != reqwest::StatusCode::OK {
        return Err("local listener is not ready".into());
    }
    Ok(())
}

fn setting<'a>(config: &'a Config, key: &str) -> Result<&'a str, String> {
    config
        .deployment
        .get(key)
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("deployment.{key} is required for the tunnel"))
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or("invalid tunnel output")?)
        .map_err(|_| "cannot stage tunnel output")?;
    // NamedTempFile creates owner-only files; persist atomically replaces a stale copy.
    file.write_all(bytes)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|_| "cannot write tunnel output")?;
    file.persist(path)
        .map_err(|_| "cannot publish tunnel output")?;
    Ok(())
}

pub fn prepare_tunnel(config: &Config, output: &Path) -> Result<(), String> {
    if setting(config, "route")? != "tunnel" || !config.listen_addr.ip().is_loopback() {
        return Err(
            "tunnel component requires deployment.route=tunnel and a loopback MCP listener".into(),
        );
    }
    let id = setting(config, "tunnel_id")?;
    if id.is_empty()
        || id.len() > 256
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        return Err("invalid deployment.tunnel_id".into());
    }
    let health: SocketAddr = setting(config, "tunnel_health_listen_addr")?
        .parse()
        .map_err(|_| "invalid tunnel health listener")?;
    if !health.ip().is_loopback() || health.port() == 0 || health == config.listen_addr {
        return Err("tunnel health listener must use a separate loopback port".into());
    }
    // This directory is a dedicated disposable volume, never persistent key storage.
    let output = output
        .canonicalize()
        .map_err(|_| "tunnel output directory must exist")?;
    if !output.is_dir() {
        return Err("tunnel output directory must exist".into());
    }
    let mut protected = vec![
        config.reference_key_file.as_path(),
        config.index.key_file.as_path(),
        config.index.database_file.as_path(),
        config.index.status_file.as_path(),
    ];
    if let Some(token) = &config.static_token {
        protected.push(&token.token_file);
    }
    if let Some(token) = &config.dashboard_token_file {
        protected.push(token);
    }
    for path in protected {
        let parent = path.parent().ok_or("invalid protected path")?;
        let parent = parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf());
        if output.starts_with(&parent) || parent.starts_with(&output) {
            return Err(
                "tunnel output must be separate from persistent data and dashboard files".into(),
            );
        }
    }
    for directory in [
        Some(&config.write.receipt_directory),
        config.guided_mailbox.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        let directory = directory
            .canonicalize()
            .unwrap_or_else(|_| directory.clone());
        if output.starts_with(&directory) || directory.starts_with(&output) {
            return Err(
                "tunnel output must be separate from mailbox state and send receipts".into(),
            );
        }
    }
    let mut mcp = json!({
        "server_urls": [{"channel": "main", "url": format!("http://{}/mcp", config.listen_addr)}],
        "oauth_discovery": if config.auth_mode == AuthMode::OAuth { "auto" } else { "disabled" },
    });
    if config.auth_mode == AuthMode::OAuth {
        let origins: Vec<_> = setting(config, "oauth_trusted_origins")?
            .lines()
            .filter(|s| !s.is_empty())
            .collect();
        if origins.is_empty()
            || origins.len() > 32
            || origins.iter().any(|value| {
                url::Url::parse(value).map_or(true, |url| {
                    url.scheme() != "https"
                        || url.host_str().is_none()
                        || !url.username().is_empty()
                        || url.password().is_some()
                        || url.query().is_some()
                        || url.fragment().is_some()
                        || url.path() != "/"
                })
            })
        {
            return Err("OAuth tunnel requires valid HTTPS discovery origins".into());
        }
        mcp["oauth_trusted_origins"] = json!(origins);
    }
    let header = output.join("mcp-authorization");
    if config.auth_mode == AuthMode::StaticToken {
        let token = config
            .static_token
            .as_ref()
            .ok_or("static token settings are required")?;
        if config.kubernetes {
            private_directory(token.token_file.parent().ok_or("missing key directory")?)?;
        }
        proton_mcp::guided::ensure_key(&token.token_file)?;
        let token = token
            .read_token_with_limit(config.auth_limits.max_token_bytes)
            .map_err(|e| e.to_string())?;
        write_private(&header, format!("Bearer {token}\n").as_bytes())?;
        mcp["extra_headers"] = json!({"Authorization": format!("file:{}", header.display())});
    } else {
        match std::fs::remove_file(&header) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("cannot clear stale tunnel header".into()),
        }
    }
    let document = json!({
        "config_version": 1,
        "control_plane": {"tunnel_id": id, "api_key": "file:/run/tunnel-secrets/runtime-key"},
        "health": {"listen_addr": health.to_string()},
        "log": {"level": "warn", "format": "json"},
        "mcp": mcp,
    });
    // JSON is a YAML subset accepted by the upstream YAML loader; no hand-escaped scalars.
    write_private(
        &output.join("config.yaml"),
        &serde_json::to_vec_pretty(&document).map_err(|_| "cannot encode tunnel configuration")?,
    )?;
    // A nonsecret URL lets the image's shell wrapper wait without parsing TOML/YAML.
    write_private(
        &output.join("health-url"),
        format!("http://{}/healthz\n", config.listen_addr).as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_volumes_reuse_state_and_reject_unsafe_paths() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("data");
        private_directory(&path).unwrap();
        std::fs::write(path.join("marker"), "retained").unwrap();
        private_directory(&path).unwrap();
        assert_eq!(std::fs::read(path.join("marker")).unwrap(), b"retained");
        let link = root.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(private_directory(&link).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
        assert!(private_directory(&path).is_err());
    }

    fn config(root: &Path) -> Config {
        let mut c: Config =
            toml::from_str(include_str!("../tests/fixtures/operator-config.toml")).unwrap();
        for name in [
            "keys",
            "output",
            "dashboard",
            "index",
            "status",
            "mailbox",
            "receipts",
        ] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        c.reference_key_file = root.join("keys/reference-key");
        c.static_token.as_mut().unwrap().token_file = root.join("keys/mcp-token");
        c.index.key_file = root.join("keys/index-key");
        c.index.database_file = root.join("index/search.db");
        c.index.status_file = root.join("status/status.json");
        c.dashboard_token_file = Some(root.join("dashboard/mcp-token"));
        c.write.receipt_directory = root.join("receipts");
        c.guided_mailbox = Some(root.join("mailbox"));
        c.listen_addr = "127.0.0.1:8765".parse().unwrap();
        c.deployment.insert("route".into(), "tunnel".into());
        c
    }

    #[test]
    fn tunnel_modes_reuse_token_and_remove_stale_header_without_leaking_keys() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut c = config(dir.path());
        let output = dir.path().join("output");
        prepare_tunnel(&c, &output).unwrap();
        let token = std::fs::read(c.static_token.as_ref().unwrap().token_file.clone()).unwrap();
        let header = std::fs::read_to_string(output.join("mcp-authorization")).unwrap();
        assert_eq!(
            header,
            format!("Bearer {}\n", String::from_utf8_lossy(&token))
        );
        assert_eq!(
            std::fs::metadata(output.join("mcp-authorization"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        prepare_tunnel(&c, &output).unwrap();
        assert_eq!(
            std::fs::read(c.static_token.as_ref().unwrap().token_file.clone()).unwrap(),
            token
        );
        assert!(
            !std::fs::read_to_string(output.join("config.yaml"))
                .unwrap()
                .contains(&String::from_utf8_lossy(&token).to_string())
        );
        for mode in [AuthMode::OAuth, AuthMode::None] {
            c.auth_mode = mode;
            prepare_tunnel(&c, &output).unwrap();
            let value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(output.join("config.yaml")).unwrap())
                    .unwrap();
            assert!(value["mcp"].get("extra_headers").is_none());
            assert!(!output.join("mcp-authorization").exists());
            assert_eq!(
                value["mcp"]["oauth_discovery"],
                if mode == AuthMode::OAuth {
                    "auto"
                } else {
                    "disabled"
                }
            );
        }
    }

    #[test]
    fn rejects_wrong_route_exposure_origins_and_shared_output() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = config(dir.path());
        let output = dir.path().join("output");
        assert!(prepare_tunnel(&c, &dir.path().join("keys")).is_err());
        assert!(prepare_tunnel(&c, &dir.path().join("receipts")).is_err());
        c.listen_addr = "0.0.0.0:8765".parse().unwrap();
        assert!(prepare_tunnel(&c, &output).is_err());
        c.listen_addr = "127.0.0.1:8765".parse().unwrap();
        c.deployment.insert("route".into(), "direct".into());
        assert!(prepare_tunnel(&c, &output).is_err());
        c.deployment.insert("route".into(), "tunnel".into());
        c.auth_mode = AuthMode::OAuth;
        c.deployment.insert(
            "oauth_trusted_origins".into(),
            "https://user:secret@example.com/path".into(),
        );
        assert!(prepare_tunnel(&c, &output).is_err());
    }

    #[tokio::test]
    async fn probes_use_loopback_and_dashboard_host_without_mailbox_or_credentials() {
        use axum::{Router, http::HeaderMap, routing::get};
        let dir = tempfile::tempdir().unwrap();
        let mut c = config(dir.path());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        c.listen_addr = format!("0.0.0.0:{port}").parse().unwrap();
        c.dashboard.listen_addr = c.listen_addr;
        c.dashboard.origin = "https://operator.example.com".into();
        let router = Router::new()
            .route("/healthz", get(|| async { "ok" }))
            .route(
                "/",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers["host"], "operator.example.com");
                    assert!(!headers.contains_key("authorization"));
                    "dashboard"
                }),
            );
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        healthcheck(&c, Target::Mcp).await.unwrap();
        healthcheck(&c, Target::Dashboard).await.unwrap();
        task.abort();
        let _ = task.await;
        assert!(healthcheck(&c, Target::Mcp).await.is_err());
    }
}
