use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{
    auth::{OAuthConfig, StaticTokenConfig},
    mail::BridgeConfig,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub mailbox_owner: String,
    pub reference_key_file: PathBuf,
    pub bridge: BridgeConfig,
    pub static_token: Option<StaticTokenConfig>,
    pub oauth: Option<OAuthConfig>,
    #[serde(default = "default_hosts")]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub allowed_origins: Vec<String>,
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
        let config: Self =
            toml::from_str(text).map_err(|_| "config contains invalid TOML or unknown settings")?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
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

    pub fn reference_key(&self) -> Result<Vec<u8>, String> {
        let key = read_bounded(&self.reference_key_file, 4096, "reference_key_file")?;
        if key.len() < 32 {
            return Err("reference_key_file must contain at least 32 random bytes".into());
        }
        Ok(key)
    }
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
        toml::from_str(include_str!("../deploy/config.example.toml")).unwrap()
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
    fn invalid_config_does_not_echo_secrets() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "password = 'sensitive-test-value'\ninvalid").unwrap();
        let error = Config::load(file.path()).err().unwrap();
        assert!(!error.contains("sensitive-test-value"));
        assert!(read_bounded(file.path(), 2, "config").is_err());
    }
}
