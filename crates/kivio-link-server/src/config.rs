use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use url::Url;

use kivio_link_proto::{normalize_relay_issuer, ManagedEndpointDto};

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

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub db_path: PathBuf,
    pub signing_key_path: PathBuf,
    pub public_url: PublicUrlConfig,
    /// Disconnected tunnel idle duration before reaper sets `tunnel_released_at` (default 300s = 5 min).
    pub idle_reap_grace_secs: i64,
    /// Never-connected allocation grace period before reaper sets `tunnel_released_at` (default 3600s = 60 min).
    pub never_connected_reap_grace_secs: i64,
    /// Background reaper sweep interval in milliseconds (default 30_000ms).
    pub reap_sweep_interval_ms: u64,
}

impl ServerConfig {
    pub fn from_env() -> Result<Self, String> {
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

        Ok(Self {
            bind_addr,
            db_path,
            signing_key_path,
            public_url,
            idle_reap_grace_secs: 300,
            never_connected_reap_grace_secs: 3600,
            reap_sweep_interval_ms: 30_000,
        })
    }
}
