use serde::Deserialize;
use std::{net::SocketAddr, path::PathBuf};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub metrics: MetricsConfig,
    pub traces: TraceConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetricsConfig {
    pub enabled: bool,
    pub mcp_listen_addr: SocketAddr,
    pub dashboard_listen_addr: SocketAddr,
}
impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mcp_listen_addr: "127.0.0.1:9464".parse().unwrap(),
            dashboard_listen_addr: "127.0.0.1:9465".parse().unwrap(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TraceConfig {
    pub enabled: bool,
    /// Full signal URL, including /v1/traces.
    pub endpoint: String,
    pub bearer_token_file: Option<PathBuf>,
    pub ca_certificate_file: Option<PathBuf>,
    pub sample_ratio: f64,
    pub queue_capacity: usize,
    pub batch_size: usize,
    pub batch_interval_ms: u64,
    pub export_timeout_ms: u64,
    pub shutdown_timeout_ms: u64,
}
impl Default for TraceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: "http://127.0.0.1:4318/v1/traces".into(),
            bearer_token_file: None,
            ca_certificate_file: None,
            sample_ratio: 1.0,
            queue_capacity: 2048,
            batch_size: 256,
            batch_interval_ms: 1000,
            export_timeout_ms: 3000,
            shutdown_timeout_ms: 5000,
        }
    }
}
impl Config {
    pub fn validate(&self) -> Result<(), String> {
        let m = &self.metrics;
        if m.enabled
            && (m.mcp_listen_addr.port() == 0
                || m.dashboard_listen_addr.port() == 0
                || m.mcp_listen_addr.port() == m.dashboard_listen_addr.port())
        {
            return Err("observability metrics require distinct nonzero ports".into());
        }
        let t = &self.traces;
        if !t.enabled {
            return Ok(());
        }
        let url =
            url::Url::parse(&t.endpoint).map_err(|_| "invalid observability.traces.endpoint")?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || (t.bearer_token_file.is_some() && url.scheme() != "https")
        {
            return Err("trace endpoint requires HTTP(S), no URL credentials/query/fragment, and HTTPS with bearer authentication".into());
        }
        if !t.sample_ratio.is_finite()
            || !(0.0..=1.0).contains(&t.sample_ratio)
            || !(1..=65536).contains(&t.queue_capacity)
            || t.batch_size == 0
            || t.batch_size > t.queue_capacity
            || [
                t.batch_interval_ms,
                t.export_timeout_ms,
                t.shutdown_timeout_ms,
            ]
            .iter()
            .any(|v| !(1..=60000).contains(v))
        {
            return Err("invalid observability trace sampling, queue or timing limits".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_export_is_disabled_and_invalid_enabled_settings_fail_closed() {
        let config: Config = toml::from_str("").unwrap();
        assert!(!config.metrics.enabled && !config.traces.enabled);
        assert!(config.validate().is_ok());
        for endpoint in [
            "file:///tmp/traces",
            "https://secret@collector.invalid/v1/traces",
            "https://collector.invalid/v1/traces?token=secret",
            "http://collector.invalid/v1/traces#secret",
        ] {
            let mut config = Config::default();
            config.traces.enabled = true;
            config.traces.endpoint = endpoint.into();
            let error = config.validate().unwrap_err();
            assert!(!error.contains("secret"));
        }
        let mut config = Config::default();
        config.traces.enabled = true;
        config.traces.bearer_token_file = Some("/synthetic/token".into());
        assert!(config.validate().is_err(), "bearer must require HTTPS");
        config.traces.endpoint = "https://collector.invalid/v1/traces".into();
        assert!(config.validate().is_ok());
        config.traces.sample_ratio = f64::NAN;
        assert!(config.validate().is_err());
        config.traces.sample_ratio = 1.;
        config.traces.batch_size = config.traces.queue_capacity + 1;
        assert!(config.validate().is_err());
        config.traces.enabled = false;
        config.metrics.enabled = true;
        config.metrics.dashboard_listen_addr = config.metrics.mcp_listen_addr;
        assert!(config.validate().is_err());
    }
}
