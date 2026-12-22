//! Both the challenge and deliveries use the same restricted HTTPS transport.
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{
    Client, Response,
    dns::{Addrs, Name, Resolve, Resolving},
};
use sha2::Sha256;
use std::{io::Read, net::IpAddr, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use url::{Host, Url};

type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn random_id() -> Result<String> {
    let mut bytes = [0; 24];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| "randomness_unavailable")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(super) fn key(secret: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(secret.strip_prefix("whsec_")?)
        .ok()
        .filter(|v| (24..=64).contains(&v.len()))
}

fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && !matches!(
                    v.octets(),
                    [0, ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18..=19, ..]
                        | [224..=255, ..]
                )
        }
        IpAddr::V6(v) => {
            matches!(v.segments(), [0x2000..=0x3fff, ..])
                && !matches!(
                    v.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
                )
        }
    }
}

pub(super) fn destination(input: &str) -> Result<Url> {
    let url = Url::parse(input).map_err(|_| "invalid_url")?;
    let allowed = match url.host() {
        Some(Host::Domain(name)) => !name.is_empty(),
        Some(Host::Ipv4(ip)) => public(ip.into()),
        Some(Host::Ipv6(ip)) => public(ip.into()),
        None => false,
    };
    if input.len() > 4096
        || url.scheme() != "https"
        || !allowed
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
    {
        return Err("invalid_url");
    }
    Ok(url)
}

// Supply the exact validated addresses to the connector. Never perform a second
// lookup between validation and dialing. The URI hostname remains the TLS name.
struct PublicDns;
impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if addresses.is_empty() || addresses.iter().any(|a| !public(a.ip())) {
                return Err("invalid destination".into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

pub(super) fn client() -> std::result::Result<Client, String> {
    Client::builder()
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PublicDns))
        .pool_max_idle_per_host(0)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "cannot initialize event HTTPS client".into())
}

fn signature(key: &[u8], id: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(format!("{id}.{timestamp}.").as_bytes());
    mac.update(body);
    format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()))
}

pub(super) struct Target {
    pub id: String,
    pub url: String,
    pub secret: Vec<u8>,
    pub previous: Option<Vec<u8>>,
}

impl Target {
    async fn post(&self, client: &Client, id: &str, body: Vec<u8>) -> Result<Response> {
        if body.len() > 256 * 1024 {
            return Err("too_large");
        }
        let timestamp = chrono::Utc::now().timestamp();
        let mut signatures = signature(&self.secret, id, timestamp, &body);
        if let Some(old) = &self.previous {
            signatures.push(' ');
            signatures.push_str(&signature(old, id, timestamp, &body));
        }
        client
            .post(destination(&self.url)?)
            .header("Content-Type", "application/json")
            .header("webhook-id", id)
            .header("webhook-timestamp", timestamp)
            .header("webhook-signature", signatures)
            .header("X-MCP-Subscription-Id", &self.id)
            .body(body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "timeout"
                } else {
                    "connection_failed"
                }
            })
    }

    pub(super) async fn verify(&self, client: &Client) -> Result<()> {
        let challenge = random_id()?;
        let body = serde_json::json!({"type":"verification","challenge":challenge}).to_string();
        let mut response = self
            .post(
                client,
                &format!("verify_{}", random_id()?),
                body.into_bytes(),
            )
            .await?;
        if !response.status().is_success() {
            return Err("challenge_failed");
        }
        let mut reply = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "challenge_failed")? {
            if reply.len() + chunk.len() > 4096 {
                return Err("challenge_failed");
            }
            reply.extend_from_slice(&chunk);
        }
        let result: serde_json::Value =
            serde_json::from_slice(&reply).map_err(|_| "challenge_failed")?;
        let echoed = result["challenge"].as_str().ok_or("challenge_failed")?;
        if !bool::from(echoed.as_bytes().ct_eq(challenge.as_bytes())) {
            return Err("challenge_failed");
        }
        Ok(())
    }

    pub(super) async fn deliver(&self, client: &Client, id: &str, body: Vec<u8>) -> Outcome {
        match self.post(client, id, body).await {
            Ok(reply) => match reply.status().as_u16() {
                200..=299 => Outcome::Accepted,
                410 => Outcome::Gone,
                408 | 429 | 500..=599 => {
                    let delay = reply
                        .headers()
                        .get("retry-after")
                        .and_then(|h| h.to_str().ok())
                        .and_then(|s| s.parse::<u32>().ok())
                        .unwrap_or_default();
                    Outcome::Retry(delay)
                }
                _ => Outcome::Rejected,
            },
            Err("invalid_url" | "too_large") => Outcome::Rejected,
            Err(_) => Outcome::Retry(0),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Outcome {
    Accepted,
    Gone,
    Rejected,
    Retry(u32),
}
