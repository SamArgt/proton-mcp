use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{
    auth::{AuthLimits, AuthMode, OAuthConfig, StaticTokenConfig},
    index::IndexConfig,
    mail::{BridgeConfig, MailLimits},
};

mod operator;

/// Resolved runtime settings. Only operator::Settings is accepted from TOML.
#[derive(Deserialize)]
#[serde(try_from = "operator::Settings")]
pub struct Config {
    pub events_enabled: bool,
    pub kubernetes: bool,
    pub observability: crate::observability::Config,
    pub auth_mode: AuthMode,
    pub listen_addr: std::net::SocketAddr,
    pub guided_mailbox: Option<PathBuf>,
    pub dashboard_token_file: Option<PathBuf>,
    pub http: HttpConfig,
    pub auth_limits: AuthLimits,
    pub dashboard: DashboardConfig,
    pub guided: GuidedConfig,
    pub mail: MailLimits,
    pub write: crate::mail::write::WriteConfig,
    pub index: IndexConfig,
    // Consumed by tunnel preparation and dashboard route guidance.
    pub deployment: toml::Table,
    pub mailbox_owner: String,
    pub reference_key_file: PathBuf,
    pub bridge: BridgeConfig,
    pub static_token: Option<StaticTokenConfig>,
    pub oauth: Option<OAuthConfig>,
    pub allowed_hosts: Vec<String>,
    pub allowed_origins: Vec<String>,
}

fn default_listen_addr() -> std::net::SocketAddr {
    "127.0.0.1:8765".parse().unwrap()
}

#[derive(Clone)]
pub struct HttpConfig {
    pub max_request_body_bytes: usize,
}
impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            max_request_body_bytes: 64 * 1024,
        }
    }
}

#[derive(Clone)]
pub struct DashboardConfig {
    pub listen_addr: std::net::SocketAddr,
    pub origin: String,
    pub mcp_url: String,
    pub socket: PathBuf,
    pub token_file: PathBuf,
    pub max_concurrent_requests: usize,
    pub max_request_body_bytes: usize,
    pub helper_timeout_secs: u64,
    pub helper_response_bytes: usize,
    pub poll_interval_ms: u64,
    pub index_status_bytes: usize,
    pub index_stale_seconds: u64,
}
impl Default for DashboardConfig {
    fn default() -> Self {
        Self {
            listen_addr: "127.0.0.1:8766".parse().unwrap(),
            origin: "http://127.0.0.1:8766".into(),
            mcp_url: "http://127.0.0.1:8765/mcp".into(),
            socket: "/run/bridge-control/control.sock".into(),
            token_file: "/run/dashboard-token/mcp-token".into(),
            max_concurrent_requests: 12,
            max_request_body_bytes: 16 * 1024,
            helper_timeout_secs: 8,
            helper_response_bytes: 8192,
            poll_interval_ms: 3000,
            index_status_bytes: 16384,
            index_stale_seconds: 120,
        }
    }
}

#[derive(Clone)]
pub struct GuidedConfig {
    pub poll_interval_ms: u64,
    pub mailbox_file_bytes: usize,
}
impl Default for GuidedConfig {
    fn default() -> Self {
        Self {
            poll_interval_ms: 1000,
            mailbox_file_bytes: 16 * 1024,
        }
    }
}

fn default_hosts() -> Vec<String> {
    ["localhost", "127.0.0.1", "::1"]
        .map(str::to_owned)
        .to_vec()
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = read_bounded(path, 64 * 1024, "config")?;
        let text = std::str::from_utf8(&bytes).map_err(|_| "config must be UTF-8")?;
        // TOML's diagnostic includes source text; never forward it to stderr.
        let settings: operator::Settings =
            toml::from_str(text).map_err(|_| "config contains invalid TOML or unknown settings")?;
        let kubernetes = match std::env::var("PROTON_MCP_KUBERNETES") {
            Err(std::env::VarError::NotPresent) => false,
            Ok(value) if value == "1" => true,
            _ => return Err("invalid Kubernetes volume selection".into()),
        };
        Self::resolve(settings, kubernetes)
    }

    fn validate(&self) -> Result<(), String> {
        if self.events_enabled
            && (self.auth_mode == AuthMode::None || self.guided_mailbox.is_none())
        {
            return Err("events.enabled requires a managed deployment with static-token or OAuth authentication".into());
        }
        self.observability.validate()?;
        if self.observability.metrics.enabled {
            for metrics in [
                self.observability.metrics.mcp_listen_addr,
                self.observability.metrics.dashboard_listen_addr,
            ] {
                if [self.listen_addr.port(), self.dashboard.listen_addr.port()]
                    .contains(&metrics.port())
                {
                    return Err(
                        "observability metrics ports must differ from application ports".into(),
                    );
                }
            }
        }
        self.auth_limits.validate().map_err(|e| e.to_string())?;
        self.mail.validate()?;
        self.write.validate()?;
        if matches!(self.auth_mode, AuthMode::None) && self.write.permissions.any() {
            return Err("no-auth mode is read-only".into());
        }
        if self.write.permissions.any()
            && self.guided_mailbox.is_none()
            && !crate::mail::write::valid_sender(&self.write.sender)
        {
            return Err("standalone.sender must be a literal mailbox address".into());
        }
        self.index.validate()?;
        if [
            self.http.max_request_body_bytes,
            self.dashboard.max_request_body_bytes,
            self.dashboard.helper_response_bytes,
            self.dashboard.index_status_bytes,
            self.guided.mailbox_file_bytes,
        ]
        .iter()
        .any(|v| *v > i32::MAX as usize)
            || self.dashboard.helper_timeout_secs > 86400
            || self.dashboard.index_stale_seconds > 86400
            || self.dashboard.poll_interval_ms > 86400000
            || self.guided.poll_interval_ms > 86400000
            || self.http.max_request_body_bytes == 0
            || self.dashboard.max_concurrent_requests == 0
            || self.dashboard.max_concurrent_requests > tokio::sync::Semaphore::MAX_PERMITS
            || self.dashboard.max_request_body_bytes == 0
            || self.dashboard.helper_timeout_secs == 0
            || self.dashboard.helper_response_bytes == 0
            || self.dashboard.helper_response_bytes == usize::MAX
            || self.dashboard.index_status_bytes == 0
            || self.dashboard.index_status_bytes == usize::MAX
            || self.dashboard.index_stale_seconds == 0
            || self.dashboard.poll_interval_ms == 0
            || self.guided.poll_interval_ms == 0
            || self.guided.mailbox_file_bytes == 0
        {
            return Err(
                "HTTP, dashboard and guided limits must be positive and representable".into(),
            );
        }
        if matches!(self.auth_mode, AuthMode::StaticToken) && self.static_token.is_none() {
            return Err("static_token configuration is required".into());
        }
        if matches!(self.auth_mode, AuthMode::OAuth) && self.oauth.is_none() {
            return Err("oauth configuration is required".into());
        }
        let mcp_url = url::Url::parse(&self.dashboard.mcp_url)
            .map_err(|_| "dashboard.mcp_url must be an HTTP(S) URL")?;
        if !matches!(mcp_url.scheme(), "http" | "https")
            || mcp_url.host_str().is_none()
            || !mcp_url.username().is_empty()
            || mcp_url.password().is_some()
            || mcp_url.query().is_some()
            || mcp_url.fragment().is_some()
        {
            return Err(
                "dashboard.mcp_url must be an HTTP(S) URL without credentials, query or fragment"
                    .into(),
            );
        }
        if self.index.enabled {
            if self.guided_mailbox.is_none() {
                return Err(
                    "index.enabled requires a managed deployment with a published Proton account binding"
                        .into(),
                );
            }
            if self.index.fetch_bytes > self.mail.wire_bytes {
                return Err("index.fetch_bytes must not exceed mail.wire_bytes".into());
            }
        }
        // Offline rebuild remains available when indexing is disabled, so its
        // deletable paths must always be isolated from credentials and keys.
        self.validate_index_paths()?;
        if self.mailbox_owner.is_empty()
            || self.mailbox_owner.len() > 256
            || self.mailbox_owner.chars().any(char::is_control)
        {
            return Err("mailbox_owner must contain 1–256 bytes without control characters".into());
        }
        if self.allowed_hosts.is_empty()
            || self.allowed_hosts.iter().any(|host| {
                host.is_empty()
                    || host.len() > 256
                    || host.contains(['/', '@', '*', '?', '#'])
                    || host.chars().any(char::is_whitespace)
                    || host.chars().any(char::is_control)
                    || (host != "::1" && host.parse::<axum::http::uri::Authority>().is_err())
            })
        {
            return Err(
                "allowed_hosts must contain explicit hostnames or host:port authorities".into(),
            );
        }
        for origin in &self.allowed_origins {
            let url = url::Url::parse(origin)
                .map_err(|_| "allowed_origins must contain HTTP(S) origins")?;
            if !matches!(url.scheme(), "https" | "http")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || url.path() != "/"
                || origin.ends_with('/')
            {
                return Err(
                    "allowed_origins must contain HTTP(S) origins without paths or credentials"
                        .into(),
                );
            }
            // The SDK treats portless entries as any port. Require explicit ports.
            let authority = origin
                .split_once("://")
                .map(|(_, value)| value)
                .unwrap_or_default();
            if authority
                .parse::<axum::http::uri::Authority>()
                .ok()
                .and_then(|a| a.port_u16())
                .is_none()
            {
                return Err(
                    "allowed_origins entries require an explicit port, including :443 or :80"
                        .into(),
                );
            }
        }
        Ok(())
    }

    fn validate_index_paths(&self) -> Result<(), String> {
        let derived: Vec<PathBuf> = [".lock", ".generation", "-journal", "-wal", "-shm"]
            .iter()
            .map(|suffix| {
                let mut name = self.index.database_file.as_os_str().to_owned();
                name.push(suffix);
                PathBuf::from(name)
            })
            .collect();
        let mut paths = vec![
            &self.index.key_file,
            &self.index.database_file,
            &self.index.status_file,
            &self.reference_key_file,
            &self.bridge.credential_file,
            &self.bridge.certificate_file,
        ];
        paths.extend(derived.iter());
        let receipts = [
            self.write.receipt_directory.join("receipts.json"),
            self.write.receipt_directory.join("lock"),
        ];
        paths.extend(receipts.iter());
        let events = self.write.receipt_directory.join("events");
        let event_key = self.reference_key_file.with_file_name("events-key");
        paths.push(&event_key);
        if let Some(token) = &self.static_token {
            paths.push(&token.token_file);
        }
        if let Some(copy) = &self.dashboard_token_file {
            paths.push(copy);
        }
        for (position, path) in paths.iter().enumerate() {
            if normalized_path(path)?.starts_with(normalized_path(&events)?) {
                return Err("event storage must use a separate directory".into());
            }
            for other in &paths[..position] {
                if normalized_path(path)? == normalized_path(other)? {
                    return Err("index data, status, encryption key, reference key and tokens must use separate files".into());
                }
            }
        }
        Ok(())
    }

    pub fn reference_key(&self) -> Result<Vec<u8>, String> {
        let key = read_bounded(&self.reference_key_file, 4096, "reference_key_file")?;
        if key.len() < 32 {
            return Err("reference_key_file must contain at least 32 random bytes".into());
        }
        Ok(key)
    }
}

fn normalized_path(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|_| "cannot resolve configuration paths")?
            .join(path)
    };
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            component => {
                resolved.push(component.as_os_str());
                if let Ok(canonical) = std::fs::canonicalize(&resolved) {
                    resolved = canonical;
                }
            }
        }
    }
    Ok(resolved)
}

pub(crate) fn read_bounded(path: &Path, max: usize, setting: &str) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|_| format!("cannot read {setting}"))?;
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("cannot read {setting}"))?;
    if bytes.len() > max {
        return Err(format!("{setting} exceeds its size limit"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Config {
        toml::from_str(include_str!("../tests/fixtures/operator-config.toml")).unwrap()
    }

    #[test]
    fn events_are_opt_in_and_require_a_managed_authenticated_mailbox() {
        assert!(!example().events_enabled);
        for mode in ["static-token", "none"] {
            let source = format!("auth_mode='{mode}'\n[events]\nenabled=true");
            let config = toml::from_str::<Config>(&source);
            if mode == "none" {
                assert!(config.is_err());
                continue;
            }
            let mut config = config.unwrap();
            assert!(config.events_enabled);
            config.guided_mailbox = None;
            assert!(config.validate().is_err());
        }
        assert!(
            toml::from_str::<Config>("auth_mode='static-token'\n[events]\ninterval=1").is_err()
        );
    }

    #[test]
    fn checked_in_example_and_http_boundaries() {
        let mut config = example();
        config.validate().unwrap();
        config.allowed_hosts = vec!["*".into()];
        assert!(config.validate().is_err());
        config.allowed_hosts = default_hosts();
        config.allowed_origins = vec!["https://client.example.org".into()];
        assert!(config.validate().is_err());
        config.allowed_origins = vec!["https://client.example.org:443".into()];
        config.validate().unwrap();
    }

    #[test]
    fn rejects_invalid_runtime_limits_and_aliased_index_files() {
        let mut config = example();
        config.dashboard.poll_interval_ms = 0;
        assert!(config.validate().is_err());
        config.dashboard.poll_interval_ms = 3000;
        config.index.enabled = true;
        config.index.key_file = config.reference_key_file.clone();
        assert!(config.validate().is_err());
        let root = tempfile::tempdir().unwrap();
        config.index.key_file = root.path().join("child/../reference-key");
        config.reference_key_file = root.path().join("reference-key");
        assert!(config.validate().is_err());
        config.index.key_file = root.path().join("index-key");
        config.validate().unwrap();
        config.auth_mode = AuthMode::OAuth;
        config.oauth = None;
        assert!(config.validate().is_err());
    }

    #[test]
    fn persistent_index_requires_authoritative_account_binding() {
        let mut config = example();
        config.guided_mailbox = None;
        config.index.enabled = false;
        config.validate().unwrap();
        config.index.enabled = true;
        let error = config.validate().unwrap_err();
        assert_eq!(
            error,
            "index.enabled requires a managed deployment with a published Proton account binding"
        );
        config.guided_mailbox = Some("/run/guided-mail".into());
        config.validate().unwrap();
    }

    #[test]
    fn disabled_index_rebuild_paths_cannot_alias_secrets() {
        let mut config = example();
        config.guided_mailbox = None;
        config.index.enabled = false;
        config.validate().unwrap();
        config.index.database_file = config.reference_key_file.clone();
        assert!(config.validate().is_err());
        config.index.database_file = "/var/lib/proton-mcp/index/search.db".into();
        config.reference_key_file = "/var/lib/proton-mcp/index/search.db-journal".into();
        assert!(config.validate().is_err());
        config.reference_key_file = "/var/lib/proton-mcp/index/search.db.generation".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn dashboard_token_copy_cannot_replace_persistent_keys_in_any_mode() {
        for mode in [AuthMode::None, AuthMode::StaticToken, AuthMode::OAuth] {
            for guided in [false, true] {
                let mut config = example();
                config.auth_mode = mode;
                config.index.enabled = false;
                if !guided {
                    config.guided_mailbox = None;
                }
                config.validate().unwrap();
                config.dashboard_token_file = Some(config.reference_key_file.clone());
                assert!(config.validate().is_err());
                config.dashboard_token_file =
                    Some(config.static_token.as_ref().unwrap().token_file.clone());
                assert!(config.validate().is_err());
            }
        }
    }

    #[test]
    fn auth_selection_is_explicit_and_unknown_settings_are_rejected() {
        let text = include_str!("../deploy/config.example.toml");
        let mut value: toml::Value = toml::from_str(text).unwrap();
        value.as_table_mut().unwrap().remove("auth_mode");
        assert!(value.try_into::<Config>().is_err());
        assert!(toml::from_str::<Config>(&format!("unknown_setting = true\n{text}")).is_err());
    }

    #[test]
    fn invalid_config_does_not_echo_secrets() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "password = 'sensitive-test-value'\ninvalid").unwrap();
        let error = Config::load(file.path()).err().unwrap();
        assert!(!error.contains("sensitive-test-value"));
        assert!(read_bounded(file.path(), 2, "config").is_err());
    }

    #[test]
    fn compact_configs_resolve_all_routes_without_moving_persistent_state() {
        for route in ["direct", "tunnel"] {
            for mode in ["static-token", "oauth", "none"] {
                let source = include_str!("../tests/fixtures/operator-config.toml")
                    .replace(
                        "auth_mode = \"static-token\"",
                        &format!("auth_mode = \"{mode}\""),
                    )
                    .replace("route = \"direct\"", &format!("route = \"{route}\""));
                let c: Config = toml::from_str(&source).unwrap();
                let enabled = format!("{source}\n[events]\nenabled = true");
                assert_eq!(
                    toml::from_str::<Config>(&enabled).is_ok_and(|config| config.events_enabled),
                    mode != "none"
                );
                assert_eq!(c.listen_addr.ip().is_loopback(), route == "tunnel");
                assert_eq!(c.listen_addr.port(), 8765);
                assert_eq!(
                    c.reference_key_file,
                    Path::new("/etc/proton-mcp/reference-key")
                );
                assert_eq!(
                    c.static_token.unwrap().token_file,
                    Path::new("/etc/proton-mcp/mcp-token")
                );
                assert_eq!(c.index.key_file, Path::new("/etc/proton-mcp/index-key"));
                assert_eq!(
                    c.index.database_file,
                    Path::new("/var/lib/proton-mcp/index/search.db")
                );
                assert_eq!(
                    c.write.receipt_directory,
                    Path::new("/var/lib/proton-mcp/sends")
                );
                assert_eq!(c.mailbox_owner, "personal");
                assert!(!c.write.permissions.any());
                assert_eq!(
                    c.oauth.unwrap().metadata_url,
                    "https://proton.example.com/.well-known/oauth-protected-resource/mcp"
                );
            }
        }
        for source in [
            include_str!("../deploy/config.example.toml"),
            include_str!("../deploy/kubernetes/example/config.toml"),
        ] {
            let c: Config = toml::from_str(source).unwrap();
            assert!(!c.index.enabled && !c.observability.metrics.enabled);
            assert_eq!(c.dashboard.origin, "http://127.0.0.1:8766");
            assert_eq!(c.dashboard.mcp_url, "http://127.0.0.1:8765/mcp");
        }
    }

    #[test]
    fn internal_options_are_rejected_at_every_operator_boundary() {
        for field in [
            "listen_addr = '127.0.0.1:9999'",
            "mailbox_owner = 'other'",
            "reference_key_file = '/tmp/key'",
            "guided_mailbox = '/tmp/mail'",
            "dashboard_token_file = '/tmp/token'",
            "[http]",
            "[auth_limits]",
            "[mail]",
            "[guided]",
            "[bridge_helper]",
            "[static_token]",
            "[bridge]",
            "[deployment]\nproject_name = 'other'",
            "[deployment]\nmcp_port = 9876",
            "[deployment]\nmcp_image = 'custom'",
            "[deployment]\nmonitoring_network = 'shared'",
            "[deployment]\nbridge_platform = 'linux/arm64'",
            "[deployment]\ntunnel_health_listen_addr = '127.0.0.1:9'",
            "[dashboard]\npoll_interval_ms = 1",
            "[dashboard]\nsocket = '/tmp/socket'",
            "[index]\nkey_file = '/tmp/key'",
            "[index]\nqueue_capacity = 1",
            "[write]\nreceipt_directory = '/tmp/receipts'",
            "[write]\nsender = 'sender@example.org'",
            "[write]\nmessage_bytes = 9999",
            "[observability.metrics]\nmcp_listen_addr = '0.0.0.0:9'",
            "[observability.traces]\nqueue_capacity = 1",
            "[observability.traces]\nbearer_token_file = '/tmp/token'",
        ] {
            assert!(
                toml::from_str::<Config>(&format!("auth_mode = 'static-token'\n{field}")).is_err(),
                "{field}"
            );
        }
        assert!(
            toml::from_str::<Config>("auth_mode = 'none'\n[write.permissions]\nsend = true")
                .is_err()
        );
        assert!(toml::from_str::<Config>("auth_mode = 'oauth'").is_err());
        assert!(
            toml::from_str::<Config>("auth_mode = 'static-token'\n[deployment]\nroute = 'tunnel'")
                .is_err()
        );
    }

    #[test]
    fn optional_urls_and_secret_inputs_resolve_without_internal_overrides() {
        let c: Config = toml::from_str("auth_mode = 'static-token'\n[dashboard]\nmcp_url = 'http://[::1]:9876/mcp'\norigin = 'http://127.0.0.1:9877'\n[observability.traces]\nenabled = true\nendpoint = 'https://collector.example.org/v1/traces'\nbearer_token = true\ncustom_ca = true").unwrap();
        assert_eq!(c.dashboard.origin, "http://127.0.0.1:9877");
        assert_eq!(c.dashboard.mcp_url, "http://[::1]:9876/mcp");
        assert_eq!(c.listen_addr.port(), 8765);
        assert_eq!(
            c.observability.traces.bearer_token_file.unwrap(),
            Path::new("/run/telemetry-secrets/bearer-token")
        );
        assert_eq!(
            c.observability.traces.ca_certificate_file.unwrap(),
            Path::new("/run/telemetry-secrets/ca.pem")
        );
        let source = include_str!("../deploy/config.standalone.toml");
        let c: Config = toml::from_str(source).unwrap();
        assert!(c.guided_mailbox.is_none() && c.dashboard_token_file.is_none());
        assert!(c.listen_addr.ip().is_loopback());
        assert_eq!(
            c.reference_key_file,
            Path::new("/var/lib/proton-mcp/keys/reference-key")
        );
        assert!(toml::from_str::<Config>(&format!("{source}\n[index]\nenabled = true")).is_err());
    }
}
