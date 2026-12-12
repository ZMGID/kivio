use std::env;
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use url::Url;

use kivio_link_proto::{normalize_relay_issuer, ManagedEndpointDto, OAuthProviderStatus};

pub const DEFAULT_GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const DEFAULT_GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_GOOGLE_USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";

pub const DEFAULT_GITHUB_AUTH_URL: &str = "https://github.com/login/oauth/authorize";
pub const DEFAULT_GITHUB_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
pub const DEFAULT_GITHUB_API_BASE_URL: &str = "https://api.github.com";

pub fn ensure_rustls_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[derive(Debug, Clone)]
pub struct PublicUrlConfig {
    pub relay_issuer: String,
    pub scheme: String,
    pub ws_scheme: String,
    pub host_authority: String,
    /// Empty `""` when mounted at root `/`, or `"/kivio-link"` when mounted on a sub-path.
    pub path_prefix: String,
}

impl PublicUrlConfig {
    pub fn parse(raw: &str) -> Result<Self, String> {
        ensure_rustls_crypto_provider();
        let normalized = normalize_relay_issuer(raw);
        let parsed =
            Url::parse(&normalized).map_err(|e| format!("invalid KIVIO_LINK_PUBLIC_URL '{raw}': {e}"))?;
        let scheme = parsed.scheme().to_string();
        let ws_scheme = match scheme.as_str() {
            "https" => "wss".to_string(),
            "http" => "ws".to_string(),
            other => {
                return Err(format!(
                    "unsupported KIVIO_LINK_PUBLIC_URL scheme '{other}' (expected http or https)"
                ))
            }
        };
        let host = parsed
            .host_str()
            .ok_or_else(|| "KIVIO_LINK_PUBLIC_URL must include a host".to_string())?;
        let host_authority = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        let trimmed_path = parsed.path().trim_end_matches('/');
        let path_prefix = if trimmed_path.is_empty() || trimmed_path == "/" {
            String::new()
        } else if trimmed_path.starts_with('/') {
            trimmed_path.to_string()
        } else {
            format!("/{trimmed_path}")
        };
        let relay_issuer = format!("{scheme}://{host_authority}{path_prefix}");

        Ok(Self {
            relay_issuer,
            scheme,
            ws_scheme,
            host_authority,
            path_prefix,
        })
    }

    /// Computes the canonical external DPoP `htu` for a server route (e.g. `/api/v1/environments/<id>/connect`).
    pub fn expected_dpop_htu(&self, canonical_route_path: &str) -> String {
        let route = if canonical_route_path.starts_with('/') {
            canonical_route_path.to_string()
        } else {
            format!("/{canonical_route_path}")
        };
        format!("{}{}", self.relay_issuer, route)
    }

    /// Builds `<PUBLIC_URL>/t/<environmentId>/` and `ws(s)://<HOST><PREFIX>/t/<environmentId>/`.
    pub fn environment_endpoint(&self, environment_id: &str) -> ManagedEndpointDto {
        let http_base_url = format!("{}/t/{environment_id}/", self.relay_issuer);
        let ws_base_url = format!(
            "{}://{}{}/t/{environment_id}/",
            self.ws_scheme, self.host_authority, self.path_prefix
        );
        ManagedEndpointDto {
            http_base_url,
            ws_base_url,
            provider_kind: "kivio_tunnel".to_string(),
        }
    }

    pub fn tunnel_connect_url(&self) -> String {
        format!(
            "{}://{}{}/api/v1/tunnel/connect",
            self.ws_scheme, self.host_authority, self.path_prefix
        )
    }

    pub fn tunnel_forwarded_prefix(&self, environment_id: &str) -> String {
        format!("{}/t/{environment_id}", self.path_prefix)
    }

    pub fn tunnel_original_url(&self, environment_id: &str, subpath_without_query: &str) -> String {
        let sub = if subpath_without_query.starts_with('/') {
            subpath_without_query.to_string()
        } else {
            format!("/{subpath_without_query}")
        };
        format!("{}/t/{environment_id}{sub}", self.relay_issuer)
    }
}

#[derive(Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub db_path: PathBuf,
    pub signing_key_path: PathBuf,
    pub public_url: PublicUrlConfig,
    /// Self-hosted email/password registration & login (`KIVIO_LINK_ALLOW_PASSWORD_AUTH`, default `false`).
    pub allow_password_auth: bool,
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub google_auth_url: String,
    pub google_token_url: String,
    pub google_userinfo_url: String,
    pub github_client_id: Option<String>,
    pub github_client_secret: Option<String>,
    pub github_auth_url: String,
    pub github_token_url: String,
    pub github_api_base_url: String,
    /// Disconnected tunnel idle duration before reaper sets `tunnel_released_at` (default 300s = 5 min).
    pub idle_reap_grace_secs: i64,
    /// Never-connected allocation grace period before reaper sets `tunnel_released_at` (default 3600s = 60 min).
    pub never_connected_reap_grace_secs: i64,
    /// Background reaper sweep interval in milliseconds (default 30_000ms).
    pub reap_sweep_interval_ms: u64,
}

impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("db_path", &self.db_path)
            .field("signing_key_path", &self.signing_key_path)
            .field("public_url", &self.public_url)
            .field("allow_password_auth", &self.allow_password_auth)
            .field("google_client_id", &self.google_client_id)
            .field(
                "google_client_secret",
                &self.google_client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("google_auth_url", &self.google_auth_url)
            .field("google_token_url", &self.google_token_url)
            .field("google_userinfo_url", &self.google_userinfo_url)
            .field("github_client_id", &self.github_client_id)
            .field(
                "github_client_secret",
                &self.github_client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("github_auth_url", &self.github_auth_url)
            .field("github_token_url", &self.github_token_url)
            .field("github_api_base_url", &self.github_api_base_url)
            .field("idle_reap_grace_secs", &self.idle_reap_grace_secs)
            .field(
                "never_connected_reap_grace_secs",
                &self.never_connected_reap_grace_secs,
            )
            .field("reap_sweep_interval_ms", &self.reap_sweep_interval_ms)
            .finish()
    }
}

fn read_non_empty_env(keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Ok(val) = env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn parse_bool_env(key: &str, default_val: bool) -> Result<bool, String> {
    let Ok(raw) = env::var(key) else {
        return Ok(default_val);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => Ok(default_val),
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(format!(
            "invalid {key} '{other}' (expected true/false or 1/0)"
        )),
    }
}

impl ServerConfig {
    pub fn new(
        bind_addr: SocketAddr,
        db_path: PathBuf,
        signing_key_path: PathBuf,
        public_url: PublicUrlConfig,
    ) -> Self {
        ensure_rustls_crypto_provider();
        Self {
            bind_addr,
            db_path,
            signing_key_path,
            public_url,
            allow_password_auth: false,
            google_client_id: None,
            google_client_secret: None,
            google_auth_url: DEFAULT_GOOGLE_AUTH_URL.to_string(),
            google_token_url: DEFAULT_GOOGLE_TOKEN_URL.to_string(),
            google_userinfo_url: DEFAULT_GOOGLE_USERINFO_URL.to_string(),
            github_client_id: None,
            github_client_secret: None,
            github_auth_url: DEFAULT_GITHUB_AUTH_URL.to_string(),
            github_token_url: DEFAULT_GITHUB_TOKEN_URL.to_string(),
            github_api_base_url: DEFAULT_GITHUB_API_BASE_URL.to_string(),
            idle_reap_grace_secs: 300,
            never_connected_reap_grace_secs: 3600,
            reap_sweep_interval_ms: 30_000,
        }
    }

    pub fn from_env() -> Result<Self, String> {
        ensure_rustls_crypto_provider();
        let bind_raw = env::var("KIVIO_LINK_BIND").unwrap_or_else(|_| "127.0.0.1:8795".to_string());
        let bind_addr: SocketAddr = bind_raw
            .parse()
            .map_err(|e| format!("invalid KIVIO_LINK_BIND '{bind_raw}': {e}"))?;
        let db_path = PathBuf::from(
            env::var("KIVIO_LINK_DB_PATH")
                .unwrap_or_else(|_| "./data/kivio-link.sqlite".to_string()),
        );
        let signing_key_path = PathBuf::from(
            env::var("KIVIO_LINK_SIGNING_KEY_PATH")
                .unwrap_or_else(|_| "./data/cloud_mint_signing_key.json".to_string()),
        );
        let public_raw = env::var("KIVIO_LINK_PUBLIC_URL")
            .unwrap_or_else(|_| format!("http://{bind_addr}"));
        let public_url = PublicUrlConfig::parse(&public_raw)?;

        let allow_password_auth = parse_bool_env("KIVIO_LINK_ALLOW_PASSWORD_AUTH", false)?;
        let google_client_id =
            read_non_empty_env(&["GOOGLE_CLIENT_ID", "KIVIO_LINK_GOOGLE_CLIENT_ID"]);
        let google_client_secret =
            read_non_empty_env(&["GOOGLE_CLIENT_SECRET", "KIVIO_LINK_GOOGLE_CLIENT_SECRET"]);
        let google_auth_url = read_non_empty_env(&["KIVIO_LINK_GOOGLE_AUTH_URL", "GOOGLE_AUTH_URL"])
            .unwrap_or_else(|| DEFAULT_GOOGLE_AUTH_URL.to_string());
        let google_token_url =
            read_non_empty_env(&["KIVIO_LINK_GOOGLE_TOKEN_URL", "GOOGLE_TOKEN_URL"])
                .unwrap_or_else(|| DEFAULT_GOOGLE_TOKEN_URL.to_string());
        let google_userinfo_url =
            read_non_empty_env(&["KIVIO_LINK_GOOGLE_USERINFO_URL", "GOOGLE_USERINFO_URL"])
                .unwrap_or_else(|| DEFAULT_GOOGLE_USERINFO_URL.to_string());

        let github_client_id =
            read_non_empty_env(&["GITHUB_CLIENT_ID", "KIVIO_LINK_GITHUB_CLIENT_ID"]);
        let github_client_secret =
            read_non_empty_env(&["GITHUB_CLIENT_SECRET", "KIVIO_LINK_GITHUB_CLIENT_SECRET"]);
        let github_auth_url = read_non_empty_env(&["KIVIO_LINK_GITHUB_AUTH_URL", "GITHUB_AUTH_URL"])
            .unwrap_or_else(|| DEFAULT_GITHUB_AUTH_URL.to_string());
        let github_token_url =
            read_non_empty_env(&["KIVIO_LINK_GITHUB_TOKEN_URL", "GITHUB_TOKEN_URL"])
                .unwrap_or_else(|| DEFAULT_GITHUB_TOKEN_URL.to_string());
        let github_api_base_url =
            read_non_empty_env(&["KIVIO_LINK_GITHUB_API_BASE_URL", "GITHUB_API_BASE_URL"])
                .unwrap_or_else(|| DEFAULT_GITHUB_API_BASE_URL.to_string());

        Ok(Self {
            bind_addr,
            db_path,
            signing_key_path,
            public_url,
            allow_password_auth,
            google_client_id,
            google_client_secret,
            google_auth_url,
            google_token_url,
            google_userinfo_url,
            github_client_id,
            github_client_secret,
            github_auth_url,
            github_token_url,
            github_api_base_url,
            idle_reap_grace_secs: 300,
            never_connected_reap_grace_secs: 3600,
            reap_sweep_interval_ms: 30_000,
        })
    }

    pub fn google_oauth_enabled(&self) -> bool {
        self.google_client_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && self
                .google_client_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn github_oauth_enabled(&self) -> bool {
        self.github_client_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && self
                .github_client_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn oauth_provider_statuses(&self) -> Vec<OAuthProviderStatus> {
        vec![
            OAuthProviderStatus {
                id: "google".to_string(),
                enabled: self.google_oauth_enabled(),
            },
            OAuthProviderStatus {
                id: "github".to_string(),
                enabled: self.github_oauth_enabled(),
            },
        ]
    }
}
