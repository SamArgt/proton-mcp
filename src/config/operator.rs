//! Operator choices, deliberately separate from internal limits and state paths.
use super::*;
use crate::{auth::Permissions, mail::write::WriteConfig, observability};
use serde::Serialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    auth_mode: AuthMode,
    #[serde(default)]
    deployment: Deployment,
    #[serde(default)]
    dashboard: Dashboard,
    #[serde(default)]
    index: Index,
    #[serde(default)]
    write: Write,
    #[serde(default)]
    observability: Observability,
    oauth: Option<OAuth>,
    standalone: Option<Standalone>,
    #[serde(default = "default_hosts")]
    allowed_hosts: Vec<String>,
    #[serde(default)]
    allowed_origins: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Deployment {
    route: String,
    project_name: String,
    mcp_image: Option<String>,
    bridge_image: Option<String>,
    tunnel_image: Option<String>,
    dashboard_host: String,
    dashboard_port: u16,
    mcp_host: String,
    mcp_port: u16,
    tunnel_id: Option<String>,
    tunnel_secrets_directory: PathBuf,
    oauth_trusted_origins: Option<String>,
    monitoring_network: Option<String>,
    metrics_host: String,
    mcp_metrics_port: u16,
    dashboard_metrics_port: u16,
    telemetry_secrets_directory: PathBuf,
}
impl Default for Deployment {
    fn default() -> Self {
        Self {
            route: "direct".into(),
            project_name: "proton-mcp".into(),
            mcp_image: None,
            bridge_image: None,
            tunnel_image: None,
            dashboard_host: "127.0.0.1".into(),
            dashboard_port: 8766,
            mcp_host: "127.0.0.1".into(),
            mcp_port: 8765,
            tunnel_id: None,
            tunnel_secrets_directory: "private/tunnel".into(),
            oauth_trusted_origins: None,
            monitoring_network: None,
            metrics_host: "127.0.0.1".into(),
            mcp_metrics_port: 0,
            dashboard_metrics_port: 0,
            telemetry_secrets_directory: "private/telemetry".into(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Dashboard {
    origin: Option<String>,
    mcp_url: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Index {
    enabled: bool,
    rebuild_generation: u64,
    max_database_bytes: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Write {
    permissions: Permissions,
    max_receipts: Option<usize>,
    writes_per_minute: Option<usize>,
    sends_per_minute: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OAuth {
    issuer: String,
    subject: String,
    resource: String,
    metadata_url: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Observability {
    metrics: Metrics,
    traces: Traces,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Metrics {
    enabled: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Traces {
    enabled: bool,
    endpoint: Option<String>,
    sample_ratio: Option<f64>,
    bearer_token: bool,
    custom_ca: bool,
}

/// Native processes supply external Bridge inputs and one root for owned files.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Standalone {
    state_directory: PathBuf,
    #[serde(default = "default_listen_addr")]
    listen_addr: std::net::SocketAddr,
    bridge: BridgeConfig,
    smtp_address: Option<String>,
    sender: Option<String>,
}

fn local_url(host: &str, port: u16, path: &str) -> String {
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.into()
    };
    format!("http://{host}:{port}{path}")
}

impl TryFrom<Settings> for Config {
    type Error = String;

    fn try_from(settings: Settings) -> Result<Self, String> {
        let d = &settings.deployment;
        if !matches!(d.route.as_str(), "direct" | "tunnel") {
            return Err("deployment.route must be direct or tunnel".into());
        }
        for host in [&d.mcp_host, &d.dashboard_host, &d.metrics_host] {
            if !host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
            {
                return Err("deployment host bindings must use loopback".into());
            }
        }
        if d.mcp_port == 0 || d.dashboard_port == 0 || d.mcp_port == d.dashboard_port {
            return Err("deployment requires distinct nonzero host ports".into());
        }
        if d.route == "tunnel" {
            let id = d.tunnel_id.as_deref().unwrap_or_default();
            if id.is_empty()
                || id.len() > 256
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            {
                return Err("tunnel route requires a valid deployment.tunnel_id".into());
            }
            if settings.auth_mode == AuthMode::OAuth
                && d.oauth_trusted_origins
                    .as_deref()
                    .unwrap_or_default()
                    .is_empty()
            {
                return Err("OAuth tunnel requires deployment.oauth_trusted_origins".into());
            }
        }
        let mut deployment = toml::Value::try_from(d)
            .map_err(|_| "invalid deployment settings")?
            .as_table()
            .ok_or("invalid deployment settings")?
            .clone();
        // Internal consumers receive resolved values; these are not TOML options.
        deployment.insert("tunnel_health_listen_addr".into(), "127.0.0.1:8080".into());
        let dashboard = DashboardConfig {
            listen_addr: "0.0.0.0:8766".parse().unwrap(),
            origin: settings
                .dashboard
                .origin
                .unwrap_or_else(|| local_url(&d.dashboard_host, d.dashboard_port, "")),
            mcp_url: settings
                .dashboard
                .mcp_url
                .unwrap_or_else(|| local_url(&d.mcp_host, d.mcp_port, "/mcp")),
            ..DashboardConfig::default()
        };
        let mut config = Self {
            auth_mode: settings.auth_mode,
            listen_addr: if d.route == "tunnel" {
                "127.0.0.1:8765"
            } else {
                "0.0.0.0:8765"
            }
            .parse()
            .unwrap(),
            guided_mailbox: Some("/run/guided-mail".into()),
            dashboard_token_file: Some("/run/dashboard-token/mcp-token".into()),
            mailbox_owner: "personal".into(),
            reference_key_file: "/etc/proton-mcp/reference-key".into(),
            bridge: BridgeConfig {
                address: "127.0.0.1:1143".into(),
                tls_server_name: "127.0.0.1".into(),
                certificate_file: "/run/guided-mail/cert.pem".into(),
                credential_file: "/run/guided-mail/credential.toml".into(),
            },
            static_token: Some(StaticTokenConfig {
                token_file: "/etc/proton-mcp/mcp-token".into(),
            }),
            oauth: settings
                .oauth
                .map(|o| {
                    let metadata_url = match o.metadata_url {
                        Some(value) => value,
                        None => {
                            let mut url = url::Url::parse(&o.resource)
                                .map_err(|_| "invalid oauth.resource")?;
                            url.set_path(&format!(
                                "/.well-known/oauth-protected-resource{}",
                                url.path()
                            ));
                            url.to_string()
                        }
                    };
                    Ok::<_, String>(OAuthConfig {
                        issuer: o.issuer,
                        subject: o.subject,
                        resource: o.resource,
                        metadata_url,
                    })
                })
                .transpose()?,
            dashboard,
            deployment,
            http: HttpConfig::default(),
            auth_limits: AuthLimits::default(),
            guided: GuidedConfig::default(),
            mail: MailLimits::default(),
            index: IndexConfig {
                enabled: settings.index.enabled,
                rebuild_generation: settings.index.rebuild_generation,
                max_database_bytes: settings
                    .index
                    .max_database_bytes
                    .unwrap_or(IndexConfig::default().max_database_bytes),
                ..IndexConfig::default()
            },
            write: WriteConfig {
                permissions: settings.write.permissions,
                max_receipts: settings
                    .write
                    .max_receipts
                    .unwrap_or(WriteConfig::default().max_receipts),
                writes_per_minute: settings
                    .write
                    .writes_per_minute
                    .unwrap_or(WriteConfig::default().writes_per_minute),
                sends_per_minute: settings
                    .write
                    .sends_per_minute
                    .unwrap_or(WriteConfig::default().sends_per_minute),
                ..WriteConfig::default()
            },
            observability: observability::Config::default(),
            allowed_hosts: settings.allowed_hosts,
            allowed_origins: settings.allowed_origins,
        };
        config.observability.metrics.enabled = settings.observability.metrics.enabled;
        config.observability.metrics.mcp_listen_addr = "0.0.0.0:9464".parse().unwrap();
        config.observability.metrics.dashboard_listen_addr = "0.0.0.0:9465".parse().unwrap();
        let t = settings.observability.traces;
        config.observability.traces.enabled = t.enabled;
        if t.enabled && t.endpoint.is_none() {
            return Err("trace export requires observability.traces.endpoint".into());
        }
        if let Some(endpoint) = t.endpoint {
            config.observability.traces.endpoint = endpoint;
        }
        if let Some(ratio) = t.sample_ratio {
            config.observability.traces.sample_ratio = ratio;
        }
        let mut telemetry_secrets = PathBuf::from("/run/telemetry-secrets");
        if let Some(s) = settings.standalone {
            if d.route != "direct" {
                return Err("standalone operation requires the direct route".into());
            }
            if !s.state_directory.is_absolute() {
                return Err("standalone.state_directory must be absolute".into());
            }
            config.guided_mailbox = None;
            config.dashboard_token_file = None;
            config.listen_addr = s.listen_addr;
            config.bridge = s.bridge;
            config.reference_key_file = s.state_directory.join("keys/reference-key");
            config.static_token.as_mut().unwrap().token_file =
                s.state_directory.join("keys/mcp-token");
            config.index.database_file = s.state_directory.join("index/search.db");
            config.index.key_file = s.state_directory.join("keys/index-key");
            config.index.status_file = s.state_directory.join("index-status/status.json");
            config.write.receipt_directory = s.state_directory.join("sends");
            if let Some(address) = s.smtp_address {
                config.write.smtp_address = address;
            }
            if let Some(sender) = s.sender {
                config.write.sender = sender;
            }
            config.dashboard.listen_addr = "127.0.0.1:8766".parse().unwrap();
            config.observability.metrics = observability::MetricsConfig {
                enabled: config.observability.metrics.enabled,
                ..observability::MetricsConfig::default()
            };
            telemetry_secrets = d.telemetry_secrets_directory.clone();
        }
        if t.bearer_token {
            config.observability.traces.bearer_token_file =
                Some(telemetry_secrets.join("bearer-token"));
        }
        if t.custom_ca {
            config.observability.traces.ca_certificate_file =
                Some(telemetry_secrets.join("ca.pem"));
        }
        config.validate()?;
        Ok(config)
    }
}
