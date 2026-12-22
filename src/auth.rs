//! Authenticate the HTTP request before an MCP session or mail operation can run.
use std::{
    fmt,
    io::Read,
    path::PathBuf,
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
use url::Url;

#[derive(Clone)]
pub struct AuthLimits {
    pub max_token_bytes: usize,
    pub max_metadata_bytes: usize,
    pub max_jwks_keys: usize,
    pub key_ttl_secs: u64,
    pub refresh_interval_secs: u64,
    pub connect_timeout_secs: u64,
    pub request_timeout_secs: u64,
    pub verify_timeout_secs: u64,
}
impl Default for AuthLimits {
    fn default() -> Self {
        Self {
            max_token_bytes: 16 * 1024,
            max_metadata_bytes: 256 * 1024,
            max_jwks_keys: 64,
            key_ttl_secs: 300,
            refresh_interval_secs: 60,
            connect_timeout_secs: 5,
            request_timeout_secs: 10,
            verify_timeout_secs: 12,
        }
    }
}
impl AuthLimits {
    pub fn validate(&self) -> Result<(), AuthConfigError> {
        if [
            self.max_token_bytes,
            self.max_metadata_bytes,
            self.max_jwks_keys,
        ]
        .iter()
        .any(|v| *v > i32::MAX as usize)
            || [
                self.key_ttl_secs,
                self.refresh_interval_secs,
                self.connect_timeout_secs,
                self.request_timeout_secs,
                self.verify_timeout_secs,
            ]
            .iter()
            .any(|v| *v > 86400)
            || self.max_token_bytes < 32
            || self.max_token_bytes == usize::MAX
            || self.max_metadata_bytes == 0
            || self.max_jwks_keys == 0
            || self.key_ttl_secs == 0
            || self.refresh_interval_secs == 0
            || self.refresh_interval_secs > self.key_ttl_secs
            || self.connect_timeout_secs == 0
            || self.request_timeout_secs == 0
            || self.verify_timeout_secs == 0
        {
            return Err(AuthConfigError(
                "auth_limits must be positive; refresh interval must not exceed key TTL",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMode {
    None,
    StaticToken,
    #[serde(rename = "oauth")]
    OAuth,
}

impl FromStr for AuthMode {
    type Err = AuthConfigError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "none" => Ok(Self::None),
            "static-token" => Ok(Self::StaticToken),
            "oauth" => Ok(Self::OAuth),
            _ => Err(AuthConfigError(
                "auth-mode must be oauth, static-token, or none",
            )),
        }
    }
}

#[derive(Clone)]
pub struct StaticTokenConfig {
    pub token_file: PathBuf,
}

impl StaticTokenConfig {
    /// Read a bounded bearer secret without including its contents in diagnostics.
    pub fn read_token(&self) -> Result<String, AuthConfigError> {
        self.read_token_with_limit(AuthLimits::default().max_token_bytes)
    }
    pub fn read_token_with_limit(&self, max_token_bytes: usize) -> Result<String, AuthConfigError> {
        let file = std::fs::File::open(&self.token_file)
            .map_err(|_| AuthConfigError("MCP token file cannot be read"))?;
        let mut bytes = Vec::new();
        file.take(max_token_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| AuthConfigError("MCP token file cannot be read"))?;
        if bytes.len() > max_token_bytes {
            return Err(AuthConfigError("MCP token file exceeds the size limit"));
        }
        let token = std::str::from_utf8(&bytes)
            .map_err(|_| AuthConfigError("MCP token file must contain a bearer token"))?
            .trim_end_matches(['\r', '\n']);
        if token.len() < 32 || !token.bytes().all(is_bearer_byte) {
            return Err(AuthConfigError(
                "MCP token file must contain at least 32 bearer-token characters",
            ));
        }
        Ok(token.to_owned())
    }
}

#[derive(Clone)]
pub struct OAuthConfig {
    pub issuer: String,
    pub subject: String,
    pub resource: String,
    pub metadata_url: String,
}

#[derive(Debug)]
pub struct AuthConfigError(pub &'static str);
impl fmt::Display for AuthConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for AuthConfigError {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Capability {
    Read,
    Write,
    ReadState,
    Send,
}

/// Independent server capabilities; client approval prompts are a separate policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub write: bool,
    pub read_state: bool,
    pub send: bool,
}
impl Permissions {
    fn from_scope(scope: &str) -> Self {
        let has = |name| scope.split_ascii_whitespace().any(|s| s == name);
        Self {
            write: has("mail.write"),
            read_state: has("mail.read_state"),
            send: has("mail.send"),
        }
    }
    fn intersect(self, other: Self) -> Self {
        Self {
            write: self.write && other.write,
            read_state: self.read_state && other.read_state,
            send: self.send && other.send,
        }
    }
    pub fn allows(&self, tool: &str) -> bool {
        crate::mcp::tool_spec(tool).is_some_and(|spec| self.permits(spec.capability))
    }
    pub(crate) fn permits(&self, capability: Capability) -> bool {
        match capability {
            Capability::Read => true,
            Capability::Write => self.write,
            Capability::ReadState => self.read_state,
            Capability::Send => self.send,
        }
    }
    pub fn any(self) -> bool {
        self.write || self.read_state || self.send
    }
}

/// Fixed access policy resolved by the server, never from tool input or identity headers.
#[derive(Clone, Debug)]
pub struct Access {
    // Effective end of the authenticated grant. Never retain the bearer token.
    pub(crate) authorized_until_ms: i64,
    pub mailbox_owner: String,
    pub mail_read: bool,
    pub permissions: Permissions,
}

#[derive(Clone)]
pub struct Auth {
    owner: Arc<str>,
    mode: Mode,
    limits: AuthLimits,
    permissions: Permissions,
}

#[derive(Clone)]
enum Mode {
    None,
    StaticToken([u8; 32]),
    OAuth(Arc<OAuth>),
}

struct OAuth {
    limits: AuthLimits,
    config: OAuthConfig,
    client: Client,
    jwks_url: Url,
    keys: Mutex<KeyCache>,
    refresh: Mutex<()>,
}

struct KeyCache {
    keys: Vec<TrustedKey>,
    loaded_at: Instant,
    attempted_at: Instant,
}
#[derive(Clone)]
struct TrustedKey {
    kid: Option<String>,
    algorithm: Option<String>,
    key: DecodingKey,
}

#[derive(Clone, Deserialize)]
struct Claims {
    sub: String,
    exp: i64,
    #[serde(default)]
    scope: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rejection {
    Unauthorized,
    Forbidden,
    InsufficientScope,
}

impl Auth {
    pub async fn new(
        mode: AuthMode,
        mailbox_owner: String,
        static_token: Option<StaticTokenConfig>,
        oauth: Option<OAuthConfig>,
    ) -> Result<Self, AuthConfigError> {
        Self::new_with_limits(
            mode,
            mailbox_owner,
            static_token,
            oauth,
            AuthLimits::default(),
        )
        .await
    }

    pub async fn new_with_limits(
        mode: AuthMode,
        mailbox_owner: String,
        static_token: Option<StaticTokenConfig>,
        oauth: Option<OAuthConfig>,
        limits: AuthLimits,
    ) -> Result<Self, AuthConfigError> {
        limits.validate()?;
        if mailbox_owner.trim().is_empty() {
            return Err(AuthConfigError("mailbox_owner must not be empty"));
        }
        let mode = match mode {
            AuthMode::None => Mode::None,
            AuthMode::StaticToken => {
                let config = static_token
                    .ok_or(AuthConfigError("static_token configuration is required"))?;
                let token = config.read_token_with_limit(limits.max_token_bytes)?;
                Mode::StaticToken(Sha256::digest(token.as_bytes()).into())
            }
            AuthMode::OAuth => {
                let config = oauth.ok_or(AuthConfigError("oauth configuration is required"))?;
                validate_oauth_config(&config)?;
                let client = Client::builder()
                    .https_only(true)
                    .redirect(reqwest::redirect::Policy::none())
                    .connect_timeout(Duration::from_secs(limits.connect_timeout_secs))
                    .timeout(Duration::from_secs(limits.request_timeout_secs))
                    .build()
                    .map_err(|_| AuthConfigError("oauth HTTP client could not be initialized"))?;
                Mode::OAuth(Arc::new(
                    OAuth::load_with_limits(config, client, limits.clone()).await?,
                ))
            }
        };
        Ok(Self {
            owner: mailbox_owner.into(),
            mode,
            limits,
            permissions: Permissions::default(),
        })
    }

    pub fn with_permissions(mut self, permissions: Permissions) -> Result<Self, AuthConfigError> {
        if matches!(self.mode, Mode::None) && permissions.any() {
            return Err(AuthConfigError("no-auth mode cannot enable mail writes"));
        }
        self.permissions = permissions;
        Ok(self)
    }

    /// Local discovery route and its public RFC 9728 metadata, only in OAuth mode.
    pub fn metadata(&self) -> Option<(String, Value)> {
        let Mode::OAuth(oauth) = &self.mode else {
            return None;
        };
        let config = &oauth.config;
        let path = Url::parse(&config.metadata_url).ok()?.path().to_owned();
        let mut scopes = vec!["mail.read"];
        if self.permissions.write {
            scopes.push("mail.write");
        }
        if self.permissions.read_state {
            scopes.push("mail.read_state");
        }
        if self.permissions.send {
            scopes.push("mail.send");
        }
        Some((
            path,
            json!({"resource": config.resource, "authorization_servers": [config.issuer], "scopes_supported": scopes, "bearer_methods_supported": ["header"]}),
        ))
    }

    /// One configured principal per deployment. Bind subscriptions to the credential
    /// generation for static auth, and to the stable grant identity for renewable JWTs.
    pub(crate) fn event_principal(&self) -> Result<String, String> {
        let mut digest = Sha256::new();
        match &self.mode {
            Mode::None => return Err("events require authentication".into()),
            Mode::StaticToken(hash) => {
                digest.update(b"static-token");
                digest.update(hash);
            }
            Mode::OAuth(oauth) => {
                let c = &oauth.config;
                digest.update(json!(["oauth", c.issuer, c.subject, c.resource]).to_string());
            }
        }
        Ok(hex::encode(digest.finalize()))
    }

    async fn check(&self, headers: &HeaderMap) -> Result<Access, Rejection> {
        let mut authorized_until_ms = i64::MAX;
        let permissions = match &self.mode {
            Mode::None => {
                authorized_until_ms = 0;
                Permissions::default()
            }
            Mode::StaticToken(expected) => {
                let token = bearer_with_limit(headers, self.limits.max_token_bytes)
                    .ok_or(Rejection::Unauthorized)?;
                let presented: [u8; 32] = Sha256::digest(token.as_bytes()).into();
                if !bool::from(expected.ct_eq(&presented)) {
                    return Err(Rejection::Unauthorized);
                }
                self.permissions
            }
            Mode::OAuth(oauth) => {
                let (permissions, exp) = tokio::time::timeout(
                    Duration::from_secs(self.limits.verify_timeout_secs),
                    oauth.verify_permissions(
                        bearer_with_limit(headers, self.limits.max_token_bytes)
                            .ok_or(Rejection::Unauthorized)?,
                    ),
                )
                .await
                .map_err(|_| Rejection::Unauthorized)??;
                authorized_until_ms = exp.saturating_mul(1000);
                permissions.intersect(self.permissions)
            }
        };
        Ok(Access {
            authorized_until_ms,
            mailbox_owner: self.owner.to_string(),
            mail_read: true,
            permissions,
        })
    }

    fn reject(&self, rejection: Rejection) -> Response {
        let (status, error) = match rejection {
            Rejection::Unauthorized => (StatusCode::UNAUTHORIZED, "invalid_token"),
            Rejection::Forbidden => (StatusCode::FORBIDDEN, "access_denied"),
            Rejection::InsufficientScope => (StatusCode::FORBIDDEN, "insufficient_scope"),
        };
        let mut challenge = format!("Bearer error=\"{error}\"");
        if let Mode::OAuth(oauth) = &self.mode {
            challenge.push_str(&format!(
                ", resource_metadata=\"{}\"",
                oauth.config.metadata_url
            ));
            if rejection == Rejection::InsufficientScope {
                challenge.push_str(", scope=\"mail.read\"");
            }
        }
        let mut response = (status, axum::Json(json!({"error": error}))).into_response();
        // The metadata URL is validated at startup and cannot inject a header.
        if let Ok(value) = HeaderValue::from_str(&challenge) {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, value);
        }
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}

pub async fn authorize(State(auth): State<Auth>, mut request: Request, next: Next) -> Response {
    match crate::observability::stage("authorization", auth.check(request.headers())).await {
        Ok(access) => {
            request.extensions_mut().insert(access);
            next.run(request).await
        }
        Err(rejection) => auth.reject(rejection),
    }
}

fn is_bearer_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte)
}

#[cfg(test)]
fn bearer(headers: &HeaderMap) -> Option<&str> {
    bearer_with_limit(headers, AuthLimits::default().max_token_bytes)
}
fn bearer_with_limit(headers: &HeaderMap, max_token_bytes: usize) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() || value.len() > max_token_bytes.saturating_add(7) {
        return None;
    }
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer")
        || token.is_empty()
        || token.len() > max_token_bytes
        || !token.bytes().all(is_bearer_byte)
    {
        return None;
    }
    Some(token)
}

fn https_url(value: &str) -> Result<Url, ()> {
    let url = Url::parse(value).map_err(|_| ())?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
        || value.contains(['"', '\\', '\r', '\n'])
    {
        return Err(());
    }
    Ok(url)
}

fn validate_oauth_config(config: &OAuthConfig) -> Result<(), AuthConfigError> {
    https_url(&config.issuer).map_err(|_| {
        AuthConfigError(
            "oauth.issuer must be an absolute HTTPS URL without user info, query or fragment",
        )
    })?;
    https_url(&config.resource).map_err(|_| {
        AuthConfigError(
            "oauth.resource must be an absolute HTTPS URL without user info, query or fragment",
        )
    })?;
    if !config.metadata_url.is_ascii()
        || config
            .metadata_url
            .contains(['"', '\\', '\r', '\n', '{', '}', '*'])
    {
        return Err(AuthConfigError("oauth.metadata_url is invalid"));
    }
    let metadata = Url::parse(&config.metadata_url)
        .map_err(|_| AuthConfigError("oauth.metadata_url is invalid"))?;
    if metadata
        .path()
        .split('/')
        .any(|segment| segment.starts_with(':'))
    {
        return Err(AuthConfigError(
            "oauth.metadata_url must use a literal discovery path",
        ));
    }
    let loopback = match metadata.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    let mut secure_metadata = metadata.clone();
    if metadata.scheme() == "http" && loopback {
        secure_metadata
            .set_scheme("https")
            .map_err(|_| AuthConfigError("oauth.metadata_url is invalid"))?;
    }
    https_url(secure_metadata.as_str()).map_err(|_| {
        AuthConfigError(
            "oauth.metadata_url requires HTTPS, or HTTP on loopback for the tunnel route",
        )
    })?;
    if !(metadata.path() == "/.well-known/oauth-protected-resource"
        || metadata
            .path()
            .starts_with("/.well-known/oauth-protected-resource/"))
    {
        return Err(AuthConfigError(
            "oauth.metadata_url must use a protected-resource discovery path",
        ));
    }
    if config.subject.trim().is_empty() {
        return Err(AuthConfigError("oauth.subject must not be empty"));
    }
    Ok(())
}

async fn bounded_json(client: &Client, url: Url, max_metadata_bytes: usize) -> Result<Value, ()> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|_| ())?
        .error_for_status()
        .map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    if response
        .content_length()
        .is_some_and(|size| size > max_metadata_bytes as u64)
    {
        return Err(());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
        if bytes.len().saturating_add(chunk.len()) > max_metadata_bytes {
            return Err(());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| ())
}

async fn discover_keys(
    client: &Client,
    issuer: &str,
    limits: &AuthLimits,
) -> Result<Url, AuthConfigError> {
    let issuer_url = https_url(issuer).map_err(|_| AuthConfigError("oauth.issuer is invalid"))?;
    let openid = Url::parse(&format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    ))
    .map_err(|_| AuthConfigError("oauth.issuer is invalid"))?;
    let mut authorization = issuer_url.clone();
    let issuer_path = if issuer_url.path() == "/" {
        ""
    } else {
        issuer_url.path()
    };
    authorization.set_path(&format!(
        "/.well-known/oauth-authorization-server{}",
        issuer_path
    ));
    for url in [openid, authorization] {
        if let Ok(metadata) = bounded_json(client, url, limits.max_metadata_bytes).await {
            if metadata.get("issuer").and_then(Value::as_str) != Some(issuer) {
                continue;
            }
            if let Some(jwks) = metadata
                .get("jwks_uri")
                .and_then(Value::as_str)
                .and_then(|value| https_url(value).ok())
            {
                return Ok(jwks);
            }
        }
    }
    Err(AuthConfigError(
        "oauth issuer discovery failed or returned invalid metadata",
    ))
}

async fn fetch_keys(
    client: &Client,
    url: &Url,
    limits: &AuthLimits,
) -> Result<Vec<TrustedKey>, ()> {
    let document = bounded_json(client, url.clone(), limits.max_metadata_bytes).await?;
    parse_keys_with_limit(&document, limits.max_jwks_keys)
}

#[cfg(test)]
fn parse_keys(document: &Value) -> Result<Vec<TrustedKey>, ()> {
    parse_keys_with_limit(document, AuthLimits::default().max_jwks_keys)
}
fn parse_keys_with_limit(document: &Value, max_jwks_keys: usize) -> Result<Vec<TrustedKey>, ()> {
    let values = document.get("keys").and_then(Value::as_array).ok_or(())?;
    if values.len() > max_jwks_keys {
        return Err(());
    }
    let mut keys = Vec::new();
    for value in values {
        if !matches!(
            value.get("kty").and_then(Value::as_str),
            Some("RSA" | "EC" | "OKP")
        ) {
            continue;
        }
        if value
            .get("use")
            .is_some_and(|usage| usage.as_str() != Some("sig"))
        {
            continue;
        }
        if value.get("key_ops").is_some_and(|ops| {
            !ops.as_array()
                .is_some_and(|ops| ops.iter().any(|op| op.as_str() == Some("verify")))
        }) {
            continue;
        }
        let jwk = serde_json::from_value(value.clone()).map_err(|_| ())?;
        let key = DecodingKey::from_jwk(&jwk).map_err(|_| ())?;
        keys.push(TrustedKey {
            kid: value.get("kid").and_then(Value::as_str).map(str::to_owned),
            algorithm: value.get("alg").and_then(Value::as_str).map(str::to_owned),
            key,
        });
    }
    if keys.is_empty() {
        return Err(());
    }
    Ok(keys)
}

impl OAuth {
    #[cfg(test)]
    async fn load(config: OAuthConfig, client: Client) -> Result<Self, AuthConfigError> {
        Self::load_with_limits(config, client, AuthLimits::default()).await
    }
    async fn load_with_limits(
        config: OAuthConfig,
        client: Client,
        limits: AuthLimits,
    ) -> Result<Self, AuthConfigError> {
        let jwks_url = discover_keys(&client, &config.issuer, &limits).await?;
        let keys = fetch_keys(&client, &jwks_url, &limits)
            .await
            .map_err(|_| AuthConfigError("oauth signing keys could not be loaded"))?;
        let now = Instant::now();
        Ok(Self {
            limits,
            config,
            client,
            jwks_url,
            refresh: Mutex::new(()),
            keys: Mutex::new(KeyCache {
                keys,
                loaded_at: now,
                attempted_at: now,
            }),
        })
    }

    #[cfg(test)]
    async fn verify(&self, token: &str) -> Result<(), Rejection> {
        self.verify_permissions(token).await.map(|_| ())
    }
    async fn verify_permissions(&self, token: &str) -> Result<(Permissions, i64), Rejection> {
        let header = decode_header(token).map_err(|_| Rejection::Unauthorized)?;
        // This resource server implements no JOSE critical-header extensions.
        if header
            .crit
            .as_ref()
            .is_some_and(|fields| !fields.is_empty())
        {
            return Err(Rejection::Unauthorized);
        }
        if !matches!(
            header.alg,
            Algorithm::RS256
                | Algorithm::RS384
                | Algorithm::RS512
                | Algorithm::PS256
                | Algorithm::PS384
                | Algorithm::PS512
                | Algorithm::ES256
                | Algorithm::ES384
                | Algorithm::EdDSA
        ) {
            return Err(Rejection::Unauthorized);
        }
        let algorithm = format!("{:?}", header.alg);
        let matches_key = |key: &&TrustedKey| {
            (header.kid.is_none() || key.kid.as_deref() == header.kid.as_deref())
                && key.algorithm.as_ref().is_none_or(|alg| alg == &algorithm)
        };
        let needs_refresh = |cache: &KeyCache| {
            cache.loaded_at.elapsed() >= Duration::from_secs(self.limits.key_ttl_secs)
                || !cache.keys.iter().any(|key| matches_key(&key))
        };
        let mut cache = self.keys.lock().await;
        if needs_refresh(&cache) {
            // Refreshes are single-flight, but fresh known keys never wait for network I/O.
            drop(cache);
            let _refresh = self.refresh.lock().await;
            cache = self.keys.lock().await;
            if needs_refresh(&cache)
                && cache.attempted_at.elapsed()
                    >= Duration::from_secs(self.limits.refresh_interval_secs)
            {
                cache.attempted_at = Instant::now();
                drop(cache);
                let fetched = crate::observability::stage(
                    "oauth_key_refresh",
                    fetch_keys(&self.client, &self.jwks_url, &self.limits),
                )
                .await;
                cache = self.keys.lock().await;
                if let Ok(keys) = fetched {
                    cache.keys = keys;
                    cache.loaded_at = Instant::now();
                }
            }
        }
        if cache.loaded_at.elapsed() >= Duration::from_secs(self.limits.key_ttl_secs) {
            return Err(Rejection::Unauthorized);
        }
        let mut matches = cache.keys.iter().filter(matches_key);
        let key = matches.next().ok_or(Rejection::Unauthorized)?.key.clone();
        if matches.next().is_some() {
            return Err(Rejection::Unauthorized);
        }
        drop(cache);
        let mut validation = Validation::new(header.alg);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.set_issuer(&[&self.config.issuer]);
        validation.set_audience(&[&self.config.resource]);
        validation.validate_nbf = true;
        validation.leeway = 0;
        let claims = decode::<Claims>(token, &key, &validation)
            .map_err(|_| Rejection::Unauthorized)?
            .claims;
        if claims.sub != self.config.subject {
            return Err(Rejection::Forbidden);
        }
        if !claims
            .scope
            .split_ascii_whitespace()
            .any(|scope| scope == "mail.read")
        {
            return Err(Rejection::InsufficientScope);
        }
        Ok((Permissions::from_scope(&claims.scope), claims.exp))
    }
}

/// Inject only the disposable issuer's trust root in the integration test binary.
#[cfg(test)]
pub(crate) async fn test_issuer(owner: String, config: OAuthConfig, pem: &[u8]) -> Auth {
    validate_oauth_config(&config).unwrap();
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_certs_only([reqwest::Certificate::from_pem(pem).unwrap()])
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let limits = AuthLimits {
        refresh_interval_secs: 1,
        ..Default::default()
    };
    let oauth = OAuth::load_with_limits(config, client, limits.clone())
        .await
        .unwrap();
    Auth {
        owner: owner.into(),
        mode: Mode::OAuth(Arc::new(oauth)),
        limits,
        permissions: Permissions::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, extract::Extension, middleware, routing::get};
    use jsonwebtoken::{EncodingKey, Header, encode};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tower::ServiceExt;

    const TEST_KEY: &[u8] = include_bytes!("../tests/fixtures/auth/test-key.pem");
    const TEST_JWKS: &str = include_str!("../tests/fixtures/auth/test-jwks.json");

    fn config() -> OAuthConfig {
        OAuthConfig {
            issuer: "https://issuer.example.test".into(),
            subject: "synthetic-owner".into(),
            resource: "https://mail.example.test/mcp".into(),
            metadata_url: "https://mail.example.test/.well-known/oauth-protected-resource/mcp"
                .into(),
        }
    }

    fn oauth() -> OAuth {
        let now = Instant::now();
        OAuth {
            limits: AuthLimits::default(),
            config: config(),
            client: Client::new(),
            jwks_url: Url::parse("https://issuer.example.test/keys").unwrap(),
            refresh: Mutex::new(()),
            keys: Mutex::new(KeyCache {
                keys: parse_keys(&serde_json::from_str(TEST_JWKS).unwrap()).unwrap(),
                loaded_at: now,
                attempted_at: now,
            }),
        }
    }

    fn claims() -> Value {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        json!({"iss": "https://issuer.example.test", "sub": "synthetic-owner", "aud": "https://mail.example.test/mcp", "exp": now + 300, "scope": "profile mail.read"})
    }

    fn sign(claims: &Value) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("synthetic-test-key".into());
        encode(
            &header,
            claims,
            &EncodingKey::from_rsa_pem(TEST_KEY).unwrap(),
        )
        .unwrap()
    }

    /// Synthetic HTTPS issuer: no external account, credentials, or network.
    async fn issuer_fixture() -> (
        String,
        Client,
        Arc<std::sync::atomic::AtomicBool>,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let certificate =
            rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
                .unwrap();
        let server_config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der())
                .into(),
        )
        .unwrap();
        let client = Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .add_root_certificate(
                reqwest::Certificate::from_pem(certificate.cert.pem().as_bytes()).unwrap(),
            )
            .build()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!(
            "https://127.0.0.1:{}",
            listener.local_addr().unwrap().port()
        );
        let fixture_issuer = issuer.clone();
        let rotated = Arc::new(AtomicBool::new(false));
        let key_requests = Arc::new(AtomicUsize::new(0));
        let fixture_rotated = rotated.clone();
        let fixture_requests = key_requests.clone();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_config));
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let issuer = fixture_issuer.clone();
                let rotated = fixture_rotated.clone();
                let key_requests = fixture_requests.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut request = Vec::new();
                    let mut byte = [0];
                    while request.len() < 16 * 1024 && !request.ends_with(b"\r\n\r\n") {
                        if stream.read_exact(&mut byte).await.is_err() {
                            return;
                        }
                        request.push(byte[0]);
                    }
                    let request = String::from_utf8_lossy(&request);
                    let path = request.split_whitespace().nth(1).unwrap_or_default();
                    let (status, body) = match path {
                        // Force the supported RFC 8414 fallback instead of OpenID discovery.
                        "/.well-known/openid-configuration" => ("404 Not Found", "{}".into()),
                        "/.well-known/oauth-authorization-server" => (
                            "200 OK",
                            json!({"issuer":issuer,"jwks_uri":format!("{issuer}/keys")})
                                .to_string(),
                        ),
                        "/keys" => {
                            key_requests.fetch_add(1, Ordering::SeqCst);
                            let mut jwks: Value = serde_json::from_str(TEST_JWKS).unwrap();
                            if rotated.load(Ordering::SeqCst) {
                                jwks["keys"][0]["kid"] = json!("rotated-key");
                            }
                            ("200 OK", jwks.to_string())
                        }
                        "/oversize" => (
                            "200 OK",
                            " ".repeat(AuthLimits::default().max_metadata_bytes + 1),
                        ),
                        "/redirect" => ("302 Found\r\nLocation: /keys", "{}".into()),
                        _ => ("404 Not Found", "{}".into()),
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (issuer, client, rotated, key_requests, task)
    }

    #[tokio::test]
    async fn https_discovery_jwks_refresh_and_response_bounds() {
        use std::sync::atomic::Ordering;
        let (issuer, client, rotated, requests, task) = issuer_fixture().await;
        let oauth = OAuth::load(
            OAuthConfig {
                issuer: issuer.clone(),
                ..config()
            },
            client.clone(),
        )
        .await
        .unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        let mut token_claims = claims();
        token_claims["iss"] = json!(issuer);
        assert_eq!(oauth.verify(&sign(&token_claims)).await, Ok(()));

        rotated.store(true, Ordering::SeqCst);
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("rotated-key".into());
        let token = encode(
            &header,
            &token_claims,
            &EncodingKey::from_rsa_pem(TEST_KEY).unwrap(),
        )
        .unwrap();
        assert_eq!(oauth.verify(&token).await, Err(Rejection::Unauthorized));
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        oauth.keys.lock().await.attempted_at = Instant::now()
            - Duration::from_secs(AuthLimits::default().refresh_interval_secs)
            - Duration::from_secs(1);
        assert_eq!(oauth.verify(&token).await, Ok(()));
        assert_eq!(requests.load(Ordering::SeqCst), 2);

        assert!(
            bounded_json(
                &client,
                Url::parse(&format!("{issuer}/oversize")).unwrap(),
                AuthLimits::default().max_metadata_bytes
            )
            .await
            .is_err()
        );
        let redirect = bounded_json(
            &client,
            Url::parse(&format!("{issuer}/redirect")).unwrap(),
            AuthLimits::default().max_metadata_bytes,
        )
        .await;
        assert!(redirect.is_err()); // No redirect followed, hence no extra key request.
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        task.abort();
    }

    #[tokio::test]
    async fn oauth_capabilities_are_independent_and_intersect_deployment_grants() {
        let auth = Auth {
            owner: "owner".into(),
            mode: Mode::OAuth(Arc::new(oauth())),
            limits: AuthLimits::default(),
            permissions: Permissions {
                write: true,
                read_state: false,
                send: true,
            },
        };
        let mut token_claims = claims();
        token_claims["scope"] = json!("mail.read mail.write mail.read_state");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", sign(&token_claims))).unwrap(),
        );
        let access = auth.check(&headers).await.unwrap();
        assert_eq!(
            access.authorized_until_ms,
            token_claims["exp"].as_i64().unwrap() * 1000
        );
        assert_eq!(
            access.permissions,
            Permissions {
                write: true,
                read_state: false,
                send: false
            }
        );
        let supported = auth.metadata().unwrap().1;
        assert_eq!(
            supported["scopes_supported"],
            json!(["mail.read", "mail.write", "mail.send"])
        );
        token_claims["scope"] = json!("mail.send");
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", sign(&token_claims))).unwrap(),
        );
        assert!(matches!(
            auth.check(&headers).await,
            Err(Rejection::InsufficientScope)
        ));
        assert!(
            Auth::new(AuthMode::None, "owner".into(), None, None)
                .await
                .unwrap()
                .with_permissions(Permissions {
                    read_state: true,
                    ..Default::default()
                })
                .is_err()
        );
    }

    #[tokio::test]
    async fn oauth_checks_signature_issuer_audience_expiry_and_required_claims() {
        let oauth = oauth();
        assert_eq!(oauth.verify(&sign(&claims())).await, Ok(()));
        for (field, invalid) in [
            ("iss", json!("https://other.example.test")),
            ("aud", json!("https://other.example.test/mcp")),
            ("exp", json!(1)),
            ("nbf", json!(u64::MAX / 2)),
        ] {
            let mut changed = claims();
            changed[field] = invalid;
            assert_eq!(
                oauth.verify(&sign(&changed)).await,
                Err(Rejection::Unauthorized),
                "{field}"
            );
        }
        for required in ["iss", "aud", "exp", "sub"] {
            let mut changed = claims();
            changed.as_object_mut().unwrap().remove(required);
            assert_eq!(
                oauth.verify(&sign(&changed)).await,
                Err(Rejection::Unauthorized),
                "{required}"
            );
        }
        let mut tampered = sign(&claims()).into_bytes();
        let position = tampered.len() - 10;
        tampered[position] = if tampered[position] == b'A' {
            b'B'
        } else {
            b'A'
        };
        assert_eq!(
            oauth.verify(std::str::from_utf8(&tampered).unwrap()).await,
            Err(Rejection::Unauthorized)
        );
    }

    #[tokio::test]
    async fn valid_oauth_credentials_still_require_the_owner_and_read_scope() {
        let oauth = oauth();
        let mut other_owner = claims();
        other_owner["sub"] = json!("another-owner");
        assert_eq!(
            oauth.verify(&sign(&other_owner)).await,
            Err(Rejection::Forbidden)
        );
        for scope in ["", "mail.read.extra", "mail.send", "MAIL.READ"] {
            let mut changed = claims();
            changed["scope"] = json!(scope);
            assert_eq!(
                oauth.verify(&sign(&changed)).await,
                Err(Rejection::InsufficientScope)
            );
        }
        let mut absent_scope = claims();
        absent_scope.as_object_mut().unwrap().remove("scope");
        assert_eq!(
            oauth.verify(&sign(&absent_scope)).await,
            Err(Rejection::InsufficientScope)
        );
    }

    #[tokio::test]
    async fn asymmetric_algorithm_allowlist_and_key_selection_are_enforced() {
        let oauth = oauth();
        let mut header = Header::new(Algorithm::HS256);
        header.kid = Some("synthetic-test-key".into());
        let confused = encode(
            &header,
            &claims(),
            &EncodingKey::from_secret(include_bytes!("../tests/fixtures/auth/test-public.pem"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(oauth.verify(&confused).await, Err(Rejection::Unauthorized));
        header.alg = Algorithm::RS256;
        header.kid = Some("unknown-key".into());
        let unknown = encode(
            &header,
            &claims(),
            &EncodingKey::from_rsa_pem(TEST_KEY).unwrap(),
        )
        .unwrap();
        assert_eq!(oauth.verify(&unknown).await, Err(Rejection::Unauthorized));
        header.kid = None;
        let kidless = encode(
            &header,
            &claims(),
            &EncodingKey::from_rsa_pem(TEST_KEY).unwrap(),
        )
        .unwrap();
        assert_eq!(oauth.verify(&kidless).await, Ok(()));
        header.crit = Some(vec!["unsupported".into()]);
        let critical = encode(
            &header,
            &claims(),
            &EncodingKey::from_rsa_pem(TEST_KEY).unwrap(),
        )
        .unwrap();
        assert_eq!(oauth.verify(&critical).await, Err(Rejection::Unauthorized));
        let mut keys = oauth.keys.lock().await;
        keys.keys[0].algorithm = Some("RS512".into());
        drop(keys);
        assert_eq!(
            oauth.verify(&sign(&claims())).await,
            Err(Rejection::Unauthorized)
        );
    }

    #[tokio::test]
    async fn expired_key_cache_fails_closed_during_refresh_backoff() {
        let oauth = oauth();
        oauth.keys.lock().await.loaded_at = Instant::now()
            - Duration::from_secs(AuthLimits::default().key_ttl_secs)
            - Duration::from_secs(1);
        assert_eq!(
            oauth.verify(&sign(&claims())).await,
            Err(Rejection::Unauthorized)
        );
    }

    #[test]
    fn jwks_rejects_non_signing_and_symmetric_keys() {
        for change in [
            json!({"use":"enc"}),
            json!({"key_ops":["encrypt"]}),
            json!({"kty":"oct","k":"c3ludGhldGlj"}),
        ] {
            let mut document: Value = serde_json::from_str(TEST_JWKS).unwrap();
            for (key, value) in change.as_object().unwrap() {
                document["keys"][0][key] = value.clone();
            }
            assert!(parse_keys(&document).is_err());
        }
    }

    #[tokio::test]
    async fn none_uses_configured_owner_and_ignores_asserted_identity() {
        let auth = Auth::new(AuthMode::None, "configured-owner".into(), None, None)
            .await
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-mailbox-owner", HeaderValue::from_static("someone-else"));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer arbitrary"),
        );
        let access = auth.check(&headers).await.unwrap();
        assert_eq!(access.mailbox_owner, "configured-owner");
        assert!(access.mail_read);
        assert!(auth.metadata().is_none());
    }

    #[tokio::test]
    async fn static_token_authenticates_every_http_request_before_handler() {
        let token = "synthetic-test-token-at-least-thirty-two-characters";
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), format!("{token}\n")).unwrap();
        let auth = Auth::new(
            AuthMode::StaticToken,
            "configured-owner".into(),
            Some(StaticTokenConfig {
                token_file: file.path().into(),
            }),
            None,
        )
        .await
        .unwrap();
        assert!(auth.metadata().is_none());
        let app = Router::new()
            .route(
                "/mcp",
                get(|Extension(access): Extension<Access>| async move { access.mailbox_owner }),
            )
            .layer(middleware::from_fn_with_state(auth, authorize));
        for authorization in [None, Some("Bearer wrong"), Some("Basic invalid")] {
            let mut request = Request::builder().uri("/mcp");
            if let Some(value) = authorization {
                request = request.header(header::AUTHORIZATION, value);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
        }
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 100)
            .await
            .unwrap();
        assert_eq!(&body[..], b"configured-owner");
    }

    #[test]
    fn configured_auth_limits_reject_oversized_tokens_and_key_sets() {
        let token = "x".repeat(32);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        assert_eq!(bearer_with_limit(&headers, 32), Some(token.as_str()));
        assert!(bearer_with_limit(&headers, 31).is_none());
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), &token).unwrap();
        let config = StaticTokenConfig {
            token_file: file.path().into(),
        };
        assert!(config.read_token_with_limit(32).is_ok());
        assert!(config.read_token_with_limit(31).is_err());
        let mut keys: Value = serde_json::from_str(TEST_JWKS).unwrap();
        let key = keys["keys"][0].clone();
        keys["keys"].as_array_mut().unwrap().push(key);
        assert!(parse_keys_with_limit(&keys, 1).is_err());
        assert!(parse_keys_with_limit(&keys, 2).is_ok());
        assert!(
            AuthLimits {
                verify_timeout_secs: u64::MAX,
                ..AuthLimits::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn bearer_rejects_ambiguous_headers_and_other_credential_locations() {
        let mut headers = HeaderMap::new();
        assert!(bearer(&headers).is_none());
        for invalid in [
            "Bearer",
            "Bearer ",
            "Bearer one two",
            "Basic abc",
            "Bearer \tabc",
        ] {
            headers.insert(
                header::AUTHORIZATION,
                HeaderValue::from_str(invalid).unwrap(),
            );
            assert!(bearer(&headers).is_none());
        }
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("bearer token"),
        );
        assert_eq!(bearer(&headers), Some("token"));
        headers.append(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer another"),
        );
        assert!(bearer(&headers).is_none());
    }

    #[tokio::test]
    async fn invalid_configuration_does_not_fall_back_to_none() {
        assert!("".parse::<AuthMode>().is_err());
        assert!("automatic".parse::<AuthMode>().is_err());
        assert!(
            Auth::new(AuthMode::StaticToken, "owner".into(), None, None)
                .await
                .is_err()
        );
        assert!(
            Auth::new(AuthMode::OAuth, "owner".into(), None, None)
                .await
                .is_err()
        );
        assert!(
            Auth::new(AuthMode::None, " ".into(), None, None)
                .await
                .is_err()
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        for token in [
            "short".to_owned(),
            "spaces are not a valid token even when long".into(),
            "a".repeat(AuthLimits::default().max_token_bytes + 1),
        ] {
            std::fs::write(file.path(), token).unwrap();
            assert!(
                Auth::new(
                    AuthMode::StaticToken,
                    "owner".into(),
                    Some(StaticTokenConfig {
                        token_file: file.path().into()
                    }),
                    None
                )
                .await
                .is_err()
            );
        }
    }

    #[test]
    fn oauth_configuration_permits_tunnel_discovery_only_on_loopback_http() {
        assert!(validate_oauth_config(&config()).is_ok());
        for metadata_url in [
            "http://127.0.0.1:8765/.well-known/oauth-protected-resource/mcp",
            "http://[::1]:8765/.well-known/oauth-protected-resource/mcp",
            "http://localhost:8765/.well-known/oauth-protected-resource/mcp",
        ] {
            assert!(
                validate_oauth_config(&OAuthConfig {
                    metadata_url: metadata_url.into(),
                    ..config()
                })
                .is_ok()
            );
        }
        for metadata_url in [
            "http://mail.example.test/.well-known/oauth-protected-resource/mcp",
            "https://mail.example.test/mcp",
            "https://mail.example.test/.well-known/oauth-protected-resourceevil",
            "https://mail.example.test/.well-known/oauth-protected-resource/{wildcard}",
            "https://mail.example.test/.well-known/oauth-protected-resource/:wildcard",
            "https://mail.example.test/.well-known/oauth-protected-resource/mcp?query=1",
            "https://mail.example.test/.well-known/oauth-protected-resource/\"bad",
        ] {
            assert!(
                validate_oauth_config(&OAuthConfig {
                    metadata_url: metadata_url.into(),
                    ..config()
                })
                .is_err(),
                "{metadata_url}"
            );
        }
    }

    #[test]
    fn oauth_discovery_and_challenges_advertise_the_selected_resource() {
        let auth = Auth {
            permissions: Permissions::default(),
            limits: AuthLimits::default(),
            owner: "owner".into(),
            mode: Mode::OAuth(Arc::new(oauth())),
        };
        let (path, metadata) = auth.metadata().unwrap();
        assert_eq!(path, "/.well-known/oauth-protected-resource/mcp");
        assert_eq!(metadata["resource"], "https://mail.example.test/mcp");
        let response = auth.reject(Rejection::InsufficientScope);
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let challenge = response.headers()[header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap();
        assert!(challenge.contains("scope=\"mail.read\""));
        assert!(challenge.contains("resource_metadata=\"https://mail.example.test/.well-known/oauth-protected-resource/mcp\""));
    }

    #[tokio::test]
    async fn oauth_http_router_exposes_public_metadata_and_protects_mcp() {
        use crate::{
            mail::{BridgeConfig, MailAdapter},
            mcp::ProtonMcp,
            server,
        };
        let files = tempfile::tempdir().unwrap();
        let certificate = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let certificate_file = files.path().join("certificate.pem");
        let credential_file = files.path().join("credential.toml");
        std::fs::write(&certificate_file, certificate.cert.pem()).unwrap();
        std::fs::write(
            &credential_file,
            "username = 'synthetic'\npassword = 'synthetic-test-only'\n",
        )
        .unwrap();
        let mail = MailAdapter::new(
            BridgeConfig {
                address: "127.0.0.1:9".into(),
                tls_server_name: "localhost".into(),
                certificate_file,
                credential_file,
            },
            "configured-owner".into(),
            vec![7; 32],
            crate::index::Index::for_test(files.path(), "configured-owner").await,
        )
        .unwrap();
        let auth = Auth {
            permissions: Permissions::default(),
            limits: AuthLimits::default(),
            owner: "configured-owner".into(),
            mode: Mode::OAuth(Arc::new(oauth())),
        };
        let mail = Arc::new(mail);
        let events = crate::events::Events::open(
            mail.clone(),
            auth.event_principal().unwrap(),
            crate::storage::State::open(
                files.path().join("state"),
                files.path().join("keys/state-key"),
                "synthetic-account".into(),
            )
            .await
            .unwrap(),
        )
        .await
        .unwrap();
        let app = server::router(
            ProtonMcp::new(mail, "configured-owner".into()).with_events(Some(events)),
            auth,
            vec!["localhost".into()],
            vec![],
            tokio_util::sync::CancellationToken::new(),
        );

        let discovery = app
            .clone()
            .oneshot(
                Request::get("/.well-known/oauth-protected-resource/mcp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(discovery.status(), StatusCode::OK);
        let metadata: Value = serde_json::from_slice(
            &axum::body::to_bytes(discovery.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            metadata["authorization_servers"],
            json!(["https://issuer.example.test"])
        );
        let anonymous = app
            .clone()
            .oneshot(Request::post("/mcp").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        assert!(
            anonymous.headers()[header::WWW_AUTHENTICATE]
                .to_str()
                .unwrap()
                .contains("resource_metadata=")
        );

        for (claim, value, error) in [
            ("sub", "other-owner", "access_denied"),
            ("scope", "mail.send", "insufficient_scope"),
        ] {
            let mut denied = claims();
            denied[claim] = json!(value);
            let response = app
                .clone()
                .oneshot(
                    Request::post("/mcp")
                        .header(header::AUTHORIZATION, format!("Bearer {}", sign(&denied)))
                        .body(Body::from(
                            json!({"jsonrpc":"2.0","id":2,"method":"events/list"}).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(
                response.headers()[header::WWW_AUTHENTICATE]
                    .to_str()
                    .unwrap()
                    .contains(error)
            );
        }
        let request = |method: &str| {
            Request::post("/mcp")
                .header("host", "localhost")
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .header("mcp-protocol-version", "2025-03-26")
                .header(header::AUTHORIZATION, format!("Bearer {}", sign(&claims())))
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":method}).to_string(),
                ))
                .unwrap()
        };
        let events = app.clone().oneshot(request("events/list")).await.unwrap();
        assert_eq!(events.status(), StatusCode::OK);
        let catalog: Value = serde_json::from_slice(
            &axum::body::to_bytes(events.into_body(), 8192)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(catalog["result"]["events"][0]["name"], "mail.received");
        let response = app.oneshot(request("tools/list")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 32 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 6);
    }
    #[tokio::test]
    async fn slow_unknown_key_refresh_does_not_block_valid_cached_keys() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut provider = oauth();
        provider.jwks_url =
            Url::parse(&format!("https://{}/keys", listener.local_addr().unwrap())).unwrap();
        provider.keys.lock().await.attempted_at = Instant::now() - Duration::from_secs(61);
        let provider = Arc::new(provider);
        let valid = sign(&claims());
        assert_eq!(provider.verify(&valid).await, Ok(()));
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("unknown-review-key".into());
        let unknown = encode(
            &header,
            &claims(),
            &EncodingKey::from_rsa_pem(TEST_KEY).unwrap(),
        )
        .unwrap();
        let refresh = tokio::spawn({
            let provider = provider.clone();
            async move { provider.verify(&unknown).await }
        });
        let (_socket, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(150), provider.verify(&valid))
                .await
                .unwrap(),
            Ok(())
        );
        refresh.abort();
        let _ = refresh.await;
        assert_eq!(provider.verify(&valid).await, Ok(()));
    }
}
