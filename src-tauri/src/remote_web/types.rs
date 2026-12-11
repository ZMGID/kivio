use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteWebBindMode {
    #[default]
    Loopback,
    Lan,
}

impl RemoteWebBindMode {
    pub fn address(self) -> Ipv4Addr {
        match self {
            Self::Loopback => Ipv4Addr::LOCALHOST,
            Self::Lan => Ipv4Addr::UNSPECIFIED,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RemoteWebConfig {
    pub enabled: bool,
    pub auto_start: bool,
    pub bind_mode: RemoteWebBindMode,
    pub port: u16,
    pub ssh_host_hint: String,
}

impl Default for RemoteWebConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_start: false,
            bind_mode: RemoteWebBindMode::default(),
            port: 3773,
            ssh_host_hint: String::new(),
        }
    }
}

/// Session timestamps are Unix milliseconds.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteWebDeviceSession {
    pub session_id: Uuid,
    pub device_label: String,
    pub remote_addr: IpAddr,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
    pub online: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteWebNetworkInfo {
    pub username: String,
    pub hostname: String,
    pub lan_ips: Vec<String>,
    pub tailscale_ips: Vec<String>,
    pub ssh_command: String,
    pub local_url: String,
    pub lan_urls: Vec<String>,
}

/// Returned only when issuing a code. The expiry is Unix milliseconds.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteWebPairingInfo {
    pub code: String,
    pub expires_at: i64,
    pub pairing_url: String,
    pub qr_svg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_thumbprint: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteWebSnapshot {
    pub config: RemoteWebConfig,
    pub running: bool,
    pub bound_addr: Option<String>,
    pub last_error: Option<String>,
    pub active_ws_count: usize,
    pub master_token_masked: String,
    pub sessions: Vec<RemoteWebDeviceSession>,
    pub network: RemoteWebNetworkInfo,
}
