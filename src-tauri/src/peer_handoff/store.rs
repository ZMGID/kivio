//! Durable multi-route peer link storage, URL security validation, `/api/v1/descriptor`
//! pre-authentication probing, 30-day sliding expiry, downward permission ceilings,
//! `linkOrigin` fencing, and namespaced idempotency keys.
//!
//! Credentials are persisted exclusively in `<appDataDir>/kivio_link/peers.json` using
//! `0700` directory and `0600` atomic (`temp + fsync + rename`) file permissions.
//! OS Keychain (`keyring`) is strictly never used.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{BufReader, ErrorKind, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, TimeZone, Utc};
use parking_lot::Mutex;
use rand::{rngs::OsRng, RngCore};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use url::Url;
use uuid::Uuid;

use crate::chat::storage::atomic_write_bytes;

pub const PEER_V1_PATH: &str = "/peer/v1";
pub const DESCRIPTOR_PATH: &str = "/api/v1/descriptor";

pub const MODE_LIMIT_HEADER: &str = "x-kivio-mode-limit";
pub const LINK_EXPIRES_AT_HEADER: &str = "x-kivio-link-expires-at";
pub const LINK_LABEL_HEADER: &str = "x-kivio-link-label";
pub const SENDER_THREAD_HEADER: &str = "x-kivio-sender-thread";

/// 5-minute TTL for one-time peer link invitations.
pub const PEER_INVITE_TTL_MS: i64 = 5 * 60 * 1000;
/// 3-minute TTL for one-time client pairing credentials minted over a full-access peer link.
pub const CLIENT_PAIRING_TTL_MS: i64 = 3 * 60 * 1000;
/// 30-day sliding TTL for paired peer links.
pub const PEER_LINK_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Auto-renew incoming/outgoing peer links in 1-day steps when used.
pub const PEER_LINK_RENEWAL_STEP_MS: i64 = 24 * 60 * 60 * 1000;

pub const MAX_PEER_LINKS: usize = 32;
pub const MAX_PENDING_INVITES: usize = 16;
pub const LOOPBACK_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
pub const REMOTE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
pub const LIST_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Downward-ordered access levels for linked environments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PeerAccessLevel {
    #[serde(alias = "read-only", alias = "readonly")]
    ReadOnly = 0,
    #[serde(alias = "approval-required", alias = "prompted")]
    ApprovalRequired = 1,
    #[serde(
        alias = "workspace-write",
        alias = "auto-accept-edits",
        alias = "auto_accept_edits",
        alias = "auto"
    )]
    WorkspaceWrite = 2,
    #[default]
    #[serde(alias = "full-access", alias = "unrestricted")]
    FullAccess = 3,
}

impl PeerAccessLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ApprovalRequired => "approval_required",
            Self::WorkspaceWrite => "workspace_write",
            Self::FullAccess => "full_access",
        }
    }

    pub fn parse_header(raw: &str) -> Option<Self> {
        let token = raw.trim().split('/').next().unwrap_or("").trim();
        match token {
            "read_only" | "read-only" | "readonly" | "plan" => Some(Self::ReadOnly),
            "approval_required" | "approval-required" | "prompted" | "ask" | "default" => {
                Some(Self::ApprovalRequired)
            }
            "workspace_write"
            | "workspace-write"
            | "auto_accept_edits"
            | "auto-accept-edits"
            | "auto"
            | "sandbox" => Some(Self::WorkspaceWrite),
            "full_access" | "full-access" | "unrestricted" | "danger-full-access"
            | "bypassPermissions" | "always-proceed" => Some(Self::FullAccess),
            _ => None,
        }
    }

    /// Strict downward intersection: never exceeds `self` (the link's approved ceiling).
    pub fn narrow(self, requested_limit: Option<Self>) -> Self {
        match requested_limit {
            Some(limit) if limit < self => limit,
            _ => self,
        }
    }

    pub fn can_write(self) -> bool {
        self > Self::ReadOnly
    }

    pub fn is_fenced(self) -> bool {
        self < Self::FullAccess
    }
}

impl fmt::Display for PeerAccessLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Recorded on conversations created or imported over a peer link.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationLinkOrigin {
    pub link_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    pub label: String,
    pub access: PeerAccessLevel,
    /// True when the link was below `FullAccess` and the local user has not adopted the thread yet.
    #[serde(default)]
    pub fenced: bool,
}

impl ConversationLinkOrigin {
    pub fn is_fenced(&self) -> bool {
        self.fenced
    }
}

/// Recorded on the source conversation once it has been handed off to another environment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMovedTarget {
    pub handoff_id: String,
    pub moved_to_environment_id: String,
    pub moved_to_label: String,
    pub moved_to_thread_id: String,
    pub moved_at: i64,
}

/// Recorded on the destination conversation when imported from another environment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMovedSource {
    pub handoff_id: String,
    pub source_environment_id: String,
    pub source_label: String,
    pub source_thread_id: String,
    pub moved_at: i64,
}

/// Durable peer & handoff metadata attached to a local conversation ID in `peers.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoredPeerThreadMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_origin: Option<ConversationLinkOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<ConversationMovedTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<ConversationMovedSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved_subagent_branches: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PeerCapabilities {
    #[serde(default = "default_true")]
    pub mcp_mode_limit_header: bool,
    #[serde(default = "default_true")]
    pub link_fence: bool,
    #[serde(default = "default_true")]
    pub link_thread_stream: bool,
    #[serde(default = "default_true")]
    pub link_client_pairing: bool,
    #[serde(default = "default_true")]
    pub link_pairing_for_link: bool,
    #[serde(default = "default_true")]
    pub thread_handoff: bool,
}

impl Default for PeerCapabilities {
    fn default() -> Self {
        Self {
            mcp_mode_limit_header: true,
            link_fence: true,
            link_thread_stream: true,
            link_client_pairing: true,
            link_pairing_for_link: true,
            thread_handoff: true,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerDescriptor {
    pub environment_id: Uuid,
    pub label: String,
    #[serde(default)]
    pub server_version: Option<String>,
    #[serde(default)]
    pub protocol_version: Option<u32>,
    #[serde(default)]
    pub always_on: Option<bool>,
    #[serde(default)]
    pub capabilities: PeerCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerLinkErrorReason {
    Disabled,
    Unreachable,
    NotAKivioEnvironment,
    Incompatible,
    PairingRejected,
    SelfLink,
    UnknownLink,
    Expired,
    Fenced,
    PermissionDenied,
    Storage,
}

impl PeerLinkErrorReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Unreachable => "unreachable",
            Self::NotAKivioEnvironment => "not_a_kivio_environment",
            Self::Incompatible => "incompatible",
            Self::PairingRejected => "pairing_rejected",
            Self::SelfLink => "self",
            Self::UnknownLink => "unknown_link",
            Self::Expired => "expired",
            Self::Fenced => "link_fenced",
            Self::PermissionDenied => "permission_denied",
            Self::Storage => "storage",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PeerLinkError {
    pub reason: PeerLinkErrorReason,
    pub message: String,
    pub answered_as: Option<String>,
}

impl PeerLinkError {
    pub fn new(reason: PeerLinkErrorReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
            answered_as: None,
        }
    }
}

impl fmt::Display for PeerLinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PeerLinkError {}

/// Safe public view of an outgoing link (never exposes the raw bearer token).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkRecord {
    pub environment_id: Uuid,
    pub label: String,
    pub urls: Vec<String>,
    pub access: PeerAccessLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeatable_task: Option<String>,
    pub linked_at: String,
    pub expires_at: String,
    pub last_reached_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkSummary {
    #[serde(flatten)]
    pub link: PeerLinkRecord,
    /// `"reachable" | "unreachable" | "expired"`
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedPeerLink {
    pub link: PeerLinkRecord,
    pub url: String,
    pub token: String,
    pub capabilities: PeerCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkCreateInput {
    pub url: String,
    #[serde(default)]
    pub alternate_urls: Vec<String>,
    pub pairing_code: String,
    #[serde(default)]
    pub access: PeerAccessLevel,
    #[serde(default)]
    pub expected_environment_id: Option<Uuid>,
    #[serde(default)]
    pub expected_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredOutgoingLink {
    environment_id: Uuid,
    label: String,
    urls: Vec<String>,
    token: String,
    access: PeerAccessLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repeatable_task: Option<String>,
    linked_at_ms: i64,
    expires_at_ms: i64,
    #[serde(default)]
    last_reached_at_ms: Option<i64>,
    #[serde(default)]
    last_error: Option<String>,
}

impl StoredOutgoingLink {
    fn to_record(&self) -> PeerLinkRecord {
        PeerLinkRecord {
            environment_id: self.environment_id,
            label: self.label.clone(),
            urls: self.urls.clone(),
            access: self.access,
            repeatable_task: self.repeatable_task.clone(),
            linked_at: format_rfc3339_ms(self.linked_at_ms),
            expires_at: format_rfc3339_ms(self.expires_at_ms),
            last_reached_at: self.last_reached_at_ms.map(format_rfc3339_ms),
            last_error: self.last_error.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredIncomingLink {
    pub link_id: Uuid,
    #[serde(default)]
    pub peer_environment_id: Option<Uuid>,
    pub peer_label: String,
    pub token_salt: [u8; 16],
    pub token_hash: [u8; 32],
    pub access: PeerAccessLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeatable_task: Option<String>,
    pub created_at_ms: i64,
    pub last_seen_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedPeersFile {
    #[serde(default)]
    outgoing: Vec<StoredOutgoingLink>,
    #[serde(default)]
    incoming: Vec<StoredIncomingLink>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    threads: HashMap<String, StoredPeerThreadMetadata>,
}

#[derive(Debug, Clone)]
pub struct PendingPeerInvite {
    pub invite_id: Uuid,
    pub code: String,
    pub access: PeerAccessLevel,
    pub anchor_thread_id: Option<String>,
    pub anchor_name: String,
    pub repeatable_task: Option<String>,
    pub urls: Vec<String>,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct AuthenticatedIncomingLink {
    pub link_id: Uuid,
    pub peer_environment_id: Option<Uuid>,
    pub peer_label: String,
    pub link_access: PeerAccessLevel,
    /// Intersected with `X-Kivio-Mode-Limit` header on this request.
    pub effective_access: PeerAccessLevel,
    pub anchor_thread_id: Option<String>,
    pub repeatable_task: Option<String>,
    pub expires_at_ms: i64,
    pub expires_at_rfc3339: String,
    pub sender_thread: Option<LinkedSenderThread>,
    pub revocation_rx: watch::Receiver<bool>,
}

impl AuthenticatedIncomingLink {
    pub fn link_origin(&self) -> ConversationLinkOrigin {
        ConversationLinkOrigin {
            link_id: self.link_id.to_string(),
            environment_id: self.peer_environment_id.map(|id| id.to_string()),
            label: self.peer_label.clone(),
            access: self.link_access,
            fenced: self.effective_access.is_fenced(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LinkedSenderThread {
    pub environment_id: String,
    pub thread_id: String,
    pub title: String,
}

impl LinkedSenderThread {
    pub fn encode_header(&self) -> String {
        let enc = |s: &str| {
            percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
        };
        format!(
            "{}/{}/{}",
            enc(&self.environment_id),
            enc(&self.thread_id),
            enc(&self.title)
        )
    }

    pub fn decode_header(raw: &str) -> Option<Self> {
        let mut parts = raw.splitn(3, '/');
        let env_id = percent_encoding::percent_decode_str(parts.next()?)
            .decode_utf8()
            .ok()?
            .trim()
            .to_owned();
        let thread_id = percent_encoding::percent_decode_str(parts.next()?)
            .decode_utf8()
            .ok()?
            .trim()
            .to_owned();
        let title = percent_encoding::percent_decode_str(parts.next().unwrap_or(""))
            .decode_utf8()
            .ok()?
            .trim()
            .chars()
            .take(200)
            .collect::<String>();
        if env_id.is_empty() || thread_id.is_empty() {
            return None;
        }
        Some(Self {
            environment_id: env_id,
            thread_id,
            title,
        })
    }
}

pub fn format_rfc3339_ms(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(Utc::now)
        .to_rfc3339()
}

pub fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.timestamp_millis())
}

pub fn generate_secret_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn random_salt() -> [u8; 16] {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

pub fn hash_token(salt: &[u8; 16], token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |acc, (&a, &b)| acc | (a ^ b))
            == 0
}

/// Namespaces a client/caller retry or idempotency key before sending over a shared peer link
/// so distinct callers on the source host never collide on the destination host.
pub fn scoped_idempotency_key(namespace: &str, request_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(namespace.as_bytes());
    hasher.update(b"\n");
    hasher.update(request_id.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(68);
    hex.push_str("fwd:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| format!("Failed to create private directory {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
            format!(
                "Failed to enforce 0700 permissions on {}: {e}",
                dir.display()
            )
        })?;
    }
    Ok(())
}

/// Atomically reads or initializes `<kivio_link_dir>/environment_id` using hard-link publication
/// and `.recovery` convergence so concurrent startups never clobber an established UUIDv4.
pub fn read_or_init_environment_id(kivio_link_dir: &Path) -> Result<Uuid, String> {
    ensure_private_dir(kivio_link_dir)?;
    let id_path = kivio_link_dir.join("environment_id");
    let recovery_path = kivio_link_dir.join("environment_id.recovery");

    if let Some(existing) = read_uuid_file(&id_path)? {
        let _ = fs::remove_file(&recovery_path);
        return Ok(existing);
    }

    let candidate = match read_uuid_file(&recovery_path)? {
        Some(recovered) => recovered,
        None => {
            let fresh = Uuid::new_v4();
            atomic_write_bytes(
                &recovery_path,
                fresh.to_string().as_bytes(),
                "environment_id.recovery",
            )?;
            fresh
        }
    };

    let tmp_path = kivio_link_dir.join(format!(".environment_id.tmp.{}", Uuid::new_v4()));
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("open temp environment_id: {e}"))?;
        file.write_all(candidate.to_string().as_bytes())
            .map_err(|e| format!("write temp environment_id: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("fsync temp environment_id: {e}"))?;
    }

    match fs::hard_link(&tmp_path, &id_path) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => {
            if !id_path.exists() {
                let _ = fs::rename(&tmp_path, &id_path);
            }
        }
    }
    let _ = fs::remove_file(&tmp_path);

    let settled = read_uuid_file(&id_path)?
        .ok_or_else(|| "Failed to read settled environment_id after initialization".to_string())?;
    let _ = fs::remove_file(&recovery_path);
    Ok(settled)
}

fn read_uuid_file(path: &Path) -> Result<Option<Uuid>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("read {}: {err}", path.display())),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(Uuid::parse_str(raw.trim()).ok())
}

fn read_private_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Read {}: {e}", path.display())),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Protect {}: {e}", path.display()))?;
    }
    serde_json::from_reader(BufReader::new(file))
        .map(Some)
        .map_err(|e| format!("Parse {} at line {}: {e}", path.display(), e.line()))
}

fn write_private_json(path: &Path, value: &impl Serialize, label: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|e| format!("Serialize {label}: {e}"))?;
    atomic_write_bytes(path, &bytes, label)
}

pub fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if bare == "localhost" || bare.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6
                        .to_ipv4_mapped()
                        .is_some_and(|mapped| mapped.is_loopback())
            }
        };
    }
    false
}

pub fn is_tailnet_host(host: &str) -> bool {
    let bare = host
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if bare.ends_with(".ts.net") {
        return true;
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => is_tailnet_ipv4(v4),
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    is_tailnet_ipv4(mapped)
                } else {
                    is_tailnet_ipv6(v6)
                }
            }
        };
    }
    false
}

fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    matches!(ip.octets(), [100, 64..=127, _, _])
}

fn is_tailnet_ipv6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
}

/// Validates and normalizes a peer base URL, preserving sub-path prefixes (such as
/// `https://host/kivio-link/t/<envId>`) while rejecting userinfo, queries, fragments,
/// and unencrypted plain `http://` outside loopback or Tailscale networks.
pub fn normalize_peer_base_url(raw: &str) -> Result<String, PeerLinkError> {
    let parsed = Url::parse(raw.trim()).map_err(|_| {
        PeerLinkError::new(
            PeerLinkErrorReason::Unreachable,
            "That address is not a valid HTTP or HTTPS URL.",
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(PeerLinkError::new(
            PeerLinkErrorReason::Unreachable,
            "Peer addresses must use https:// or http://.",
        ));
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(PeerLinkError::new(
            PeerLinkErrorReason::Unreachable,
            "Peer base URLs must not contain credentials, query parameters, or fragments.",
        ));
    }
    let host = parsed.host_str().ok_or_else(|| {
        PeerLinkError::new(
            PeerLinkErrorReason::Unreachable,
            "Peer address is missing a host.",
        )
    })?;
    if parsed.scheme() == "http" && !is_loopback_host(host) && !is_tailnet_host(host) {
        return Err(PeerLinkError::new(
            PeerLinkErrorReason::Unreachable,
            format!(
                "{}://{} is unencrypted plain HTTP outside loopback or Tailscale. Use HTTPS, Kivio Link, or Tailscale.",
                parsed.scheme(),
                host
            ),
        ));
    }
    let mut normalized = parsed.to_string();
    while normalized.ends_with('/') {
        normalized.pop();
    }
    Ok(normalized)
}

pub fn probe_timeout_for_url(base_url: &str) -> Duration {
    Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(is_loopback_host))
        .filter(|&is_local| is_local)
        .map(|_| LOOPBACK_PROBE_TIMEOUT)
        .unwrap_or(REMOTE_PROBE_TIMEOUT)
}

/// Builds an HTTP client for peer calls with `redirect: Policy::none()` so bearer tokens
/// and pairing codes are never redirected to untrusted or unencrypted origins.
pub fn peer_http_client(base_url: &str) -> reqwest::Client {
    static LOOPBACK_CLIENT: std::sync::LazyLock<reqwest::Client> =
        std::sync::LazyLock::new(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("loopback peer HTTP client")
        });
    static REMOTE_CLIENT: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("remote peer HTTP client")
    });
    let is_local = Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(is_loopback_host))
        .unwrap_or(false);
    if is_local {
        LOOPBACK_CLIENT.clone()
    } else {
        REMOTE_CLIENT.clone()
    }
}

/// Sends a zero-credential `GET <base_url>/api/v1/descriptor` probe before any secret
/// or bearer token is transmitted to `base_url`.
pub async fn probe_peer_descriptor(
    base_url: &str,
    timeout: Duration,
) -> Result<PeerDescriptor, PeerLinkError> {
    let normalized = normalize_peer_base_url(base_url)?;
    let client = peer_http_client(&normalized);
    let url = format!("{normalized}{DESCRIPTOR_PATH}");
    let response = client
        .get(&url)
        .header("cache-control", "no-store")
        .timeout(timeout)
        .send()
        .await
        .map_err(|err| {
            PeerLinkError::new(
                PeerLinkErrorReason::Unreachable,
                format!("{normalized} did not answer ({err})."),
            )
        })?;
    if response.status().is_redirection() {
        return Err(PeerLinkError::new(
            PeerLinkErrorReason::Unreachable,
            format!("{normalized} attempted an HTTP redirect, which is refused for peer links."),
        ));
    }
    if !response.status().is_success() {
        return Err(PeerLinkError::new(
            PeerLinkErrorReason::NotAKivioEnvironment,
            format!(
                "{normalized} answered HTTP {} instead of a Kivio environment descriptor.",
                response.status().as_u16()
            ),
        ));
    }
    response
        .json::<PeerDescriptor>()
        .await
        .map_err(|_| {
            PeerLinkError::new(
                PeerLinkErrorReason::NotAKivioEnvironment,
                format!("{normalized} answered, but not as a compatible Kivio environment."),
            )
        })
}

/// Races multiple candidate URLs concurrently and returns the first URL whose
/// zero-credential `/api/v1/descriptor` answers with `expected_environment_id`.
pub async fn race_matching_peer_urls(
    urls: &[String],
    expected_environment_id: Uuid,
    timeout_override: Option<Duration>,
) -> Result<(String, PeerDescriptor), PeerLinkError> {
    if urls.is_empty() {
        return Err(PeerLinkError::new(
            PeerLinkErrorReason::Unreachable,
            "No addresses are configured for this linked environment.",
        ));
    }
    let mut normalized_urls = Vec::new();
    let mut errors = Vec::new();
    for raw in urls {
        match normalize_peer_base_url(raw) {
            Ok(u) => {
                if !normalized_urls.contains(&u) {
                    normalized_urls.push(u);
                }
            }
            Err(e) => errors.push(e.message),
        }
    }
    if normalized_urls.is_empty() {
        return Err(PeerLinkError::new(
            PeerLinkErrorReason::Unreachable,
            errors.join(" "),
        ));
    }

    let futures: Vec<_> = normalized_urls
        .into_iter()
        .map(|url| {
            let timeout = timeout_override.unwrap_or_else(|| probe_timeout_for_url(&url));
            Box::pin(async move {
                let descriptor = probe_peer_descriptor(&url, timeout).await?;
                if descriptor.environment_id != expected_environment_id {
                    let mut mismatch = PeerLinkError::new(
                        PeerLinkErrorReason::Unreachable,
                        format!(
                            "{url} answered as a different environment ({}).",
                            descriptor.label
                        ),
                    );
                    mismatch.answered_as = Some(descriptor.label);
                    return Err(mismatch);
                }
                Ok::<_, PeerLinkError>((url, descriptor))
            })
        })
        .collect();

    match futures::future::select_ok(futures).await {
        Ok((matched, _remaining)) => Ok(matched),
        Err(last_err) => Err(last_err),
    }
}

struct StoreInner {
    kivio_link_dir: PathBuf,
    peers_path: PathBuf,
    environment_id: Uuid,
    label: String,
    persisted: PersistedPeersFile,
    pending_invites: HashMap<Uuid, PendingPeerInvite>,
    /// Per-incoming-link revocation channels so open SSE streams terminate immediately on revoke.
    revocation_senders: HashMap<Uuid, watch::Sender<bool>>,
    /// Per-incoming-link idempotency cache `(link_id, request_key) -> cached JSON response`.
    idempotency_receipts: HashMap<(Uuid, String), Value>,
}

/// Thread-safe persistent owner of `<appDataDir>/kivio_link/peers.json`.
#[derive(Clone)]
pub struct PeerLinkStore {
    inner: Arc<Mutex<StoreInner>>,
}

impl PeerLinkStore {
    pub fn load_or_init(kivio_link_dir: PathBuf, label: String) -> Result<Self, String> {
        let environment_id = read_or_init_environment_id(&kivio_link_dir)?;
        let peers_path = kivio_link_dir.join("peers.json");
        let mut persisted: PersistedPeersFile =
            read_private_json(&peers_path)?.unwrap_or_default();
        let now_ms = Utc::now().timestamp_millis();
        // Retain outgoing links even if expired so UI can show `"expired"` status until unlinked;
        // prune expired incoming sessions on startup.
        persisted.incoming.retain(|inc| inc.expires_at_ms > now_ms);
        if !peers_path.exists() {
            write_private_json(&peers_path, &persisted, "kivio_link/peers.json")?;
        }
        let mut revocation_senders = HashMap::new();
        for inc in &persisted.incoming {
            let (tx, _rx) = watch::channel(false);
            revocation_senders.insert(inc.link_id, tx);
        }
        let label = if label.trim().is_empty() {
            default_machine_label()
        } else {
            label.trim().to_owned()
        };
        Ok(Self {
            inner: Arc::new(Mutex::new(StoreInner {
                kivio_link_dir,
                peers_path,
                environment_id,
                label,
                persisted,
                pending_invites: HashMap::new(),
                revocation_senders,
                idempotency_receipts: HashMap::new(),
            })),
        })
    }

    pub fn environment_id(&self) -> Uuid {
        self.inner.lock().environment_id
    }

    pub fn label(&self) -> String {
        self.inner.lock().label.clone()
    }

    pub fn set_label(&self, label: String) {
        let trimmed = label.trim();
        if !trimmed.is_empty() {
            self.inner.lock().label = trimmed.to_owned();
        }
    }

    pub fn kivio_link_dir(&self) -> PathBuf {
        self.inner.lock().kivio_link_dir.clone()
    }

    pub fn peers_file_path(&self) -> PathBuf {
        self.inner.lock().peers_path.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_incoming_expiry_for_test(&self, link_id: Uuid, expires_at_ms: i64) {
        let mut guard = self.inner.lock();
        if let Some(inc) = guard
            .persisted
            .incoming
            .iter_mut()
            .find(|inc| inc.link_id == link_id)
        {
            inc.expires_at_ms = expires_at_ms;
        }
        let _ = write_private_json(&guard.peers_path, &guard.persisted, "peers.json");
    }

    pub fn descriptor(&self) -> PeerDescriptor {
        let guard = self.inner.lock();
        PeerDescriptor {
            environment_id: guard.environment_id,
            label: guard.label.clone(),
            server_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            protocol_version: Some(1),
            always_on: None,
            capabilities: PeerCapabilities::default(),
        }
    }

    /// Creates a 5-minute single-use pairing code for another environment to link here.
    pub fn create_invite(
        &self,
        access: PeerAccessLevel,
        anchor_thread_id: Option<String>,
        anchor_name: String,
        repeatable_task: Option<String>,
        urls: Vec<String>,
    ) -> Result<PendingPeerInvite, String> {
        if repeatable_task
            .as_ref()
            .is_some_and(|t| t.trim().is_empty() || t.len() > 16 * 1024)
        {
            return Err("Approved repeatable task must be 1 to 16384 bytes".into());
        }
        let mut normalized_urls = Vec::new();
        for url in urls {
            let norm = normalize_peer_base_url(&url).map_err(|e| e.message)?;
            if !normalized_urls.contains(&norm) {
                normalized_urls.push(norm);
            }
        }
        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self.inner.lock();
        guard
            .pending_invites
            .retain(|_, inv| inv.expires_at_ms > now_ms);
        if guard.pending_invites.len() >= MAX_PENDING_INVITES
            || guard.persisted.incoming.len() >= MAX_PEER_LINKS
        {
            return Err("Peer link capacity reached; revoke an existing link first.".into());
        }
        let invite_id = Uuid::new_v4();
        let code = format!("kvpeer1.{}", generate_secret_token());
        let invite = PendingPeerInvite {
            invite_id,
            code,
            access,
            anchor_thread_id,
            anchor_name,
            repeatable_task,
            urls: normalized_urls,
            expires_at_ms: now_ms + PEER_INVITE_TTL_MS,
        };
        guard.pending_invites.insert(invite_id, invite.clone());
        Ok(invite)
    }

    /// Redeems a 5-minute single-use pairing code on the receiving host and persists
    /// a 30-day salted-hash incoming peer session in `peers.json`.
    pub fn redeem_invite_on_host(
        &self,
        pairing_code: &str,
        peer_environment_id: Option<Uuid>,
        peer_label: Option<&str>,
        requested_access: Option<PeerAccessLevel>,
    ) -> Result<(StoredIncomingLink, String, Uuid, String), PeerLinkError> {
        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self.inner.lock();
        if let Some(peer_env) = peer_environment_id {
            if peer_env == guard.environment_id {
                return Err(PeerLinkError::new(
                    PeerLinkErrorReason::SelfLink,
                    "An environment cannot link to itself.",
                ));
            }
        }
        guard
            .pending_invites
            .retain(|_, inv| inv.expires_at_ms > now_ms);
        let matched_id = guard
            .pending_invites
            .iter()
            .find(|(_, inv)| constant_time_eq(inv.code.as_bytes(), pairing_code.trim().as_bytes()))
            .map(|(id, _)| *id)
            .ok_or_else(|| {
                PeerLinkError::new(
                    PeerLinkErrorReason::PairingRejected,
                    "Invalid, expired, or already-used peer pairing code.",
                )
            })?;
        let invite = guard
            .pending_invites
            .remove(&matched_id)
            .expect("matched invite exists");

        let effective_access = invite.access.narrow(requested_access);
        let raw_token = generate_secret_token();
        let token_salt = random_salt();
        let token_hash = hash_token(&token_salt, &raw_token);
        let expires_at_ms = now_ms + PEER_LINK_TTL_MS;
        let label = peer_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Linked Kivio peer")
            .chars()
            .take(200)
            .collect::<String>();

        let incoming = StoredIncomingLink {
            link_id: invite.invite_id,
            peer_environment_id,
            peer_label: label,
            token_salt,
            token_hash,
            access: effective_access,
            anchor_thread_id: invite.anchor_thread_id,
            repeatable_task: invite.repeatable_task,
            created_at_ms: now_ms,
            last_seen_at_ms: now_ms,
            expires_at_ms,
        };

        let mut next = guard.persisted.clone();
        next.incoming.retain(|inc| {
            inc.expires_at_ms > now_ms
                && inc.link_id != incoming.link_id
                && (peer_environment_id.is_none()
                    || inc.peer_environment_id != peer_environment_id)
        });
        next.incoming.push(incoming.clone());
        write_private_json(&guard.peers_path, &next, "kivio_link/peers.json").map_err(|e| {
            PeerLinkError::new(
                PeerLinkErrorReason::Storage,
                format!("Could not persist incoming peer link: {e}"),
            )
        })?;
        guard.persisted = next;
        let (tx, _rx) = watch::channel(false);
        guard.revocation_senders.insert(incoming.link_id, tx);

        Ok((
            incoming,
            raw_token,
            guard.environment_id,
            guard.label.clone(),
        ))
    }

    /// Authenticates an incoming `/peer/v1*` request, intersects `X-Kivio-Mode-Limit`,
    /// updates peer label if `X-Kivio-Link-Label` was sent, and slides expiry by 1-day steps.
    pub fn authenticate_incoming(
        &self,
        authorization_header: Option<&str>,
        mode_limit_header: Option<&str>,
        link_label_header: Option<&str>,
        sender_thread_header: Option<&str>,
    ) -> Result<AuthenticatedIncomingLink, PeerLinkError> {
        let bearer = authorization_header
            .and_then(|h| h.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                PeerLinkError::new(
                    PeerLinkErrorReason::PermissionDenied,
                    "Missing peer Bearer credential.",
                )
            })?;

        let requested_limit = match mode_limit_header {
            Some(raw) if !raw.trim().is_empty() => Some(
                PeerAccessLevel::parse_header(raw).ok_or_else(|| {
                    PeerLinkError::new(
                        PeerLinkErrorReason::PermissionDenied,
                        "Unrecognized X-Kivio-Mode-Limit header value.",
                    )
                })?,
            ),
            _ => None,
        };

        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self.inner.lock();
        let idx = guard
            .persisted
            .incoming
            .iter()
            .position(|inc| {
                inc.expires_at_ms > now_ms
                    && constant_time_eq(&hash_token(&inc.token_salt, bearer), &inc.token_hash)
            })
            .ok_or_else(|| {
                PeerLinkError::new(
                    PeerLinkErrorReason::PermissionDenied,
                    "Invalid, expired, or revoked peer link credential.",
                )
            })?;

        let mut should_persist = false;
        let candidate_expires_ms = now_ms + PEER_LINK_TTL_MS;
        if candidate_expires_ms - guard.persisted.incoming[idx].expires_at_ms
            >= PEER_LINK_RENEWAL_STEP_MS
        {
            guard.persisted.incoming[idx].expires_at_ms = candidate_expires_ms;
            should_persist = true;
        }
        guard.persisted.incoming[idx].last_seen_at_ms = now_ms;

        if let Some(encoded_label) = link_label_header {
            if let Ok(decoded) = percent_encoding::percent_decode_str(encoded_label.trim()).decode_utf8() {
                let clean: String = decoded.trim().chars().take(200).collect();
                if !clean.is_empty() && clean != guard.persisted.incoming[idx].peer_label {
                    guard.persisted.incoming[idx].peer_label = clean;
                    should_persist = true;
                }
            }
        }

        if should_persist {
            let _ = write_private_json(
                &guard.peers_path,
                &guard.persisted,
                "kivio_link/peers.json",
            );
        }

        let inc = guard.persisted.incoming[idx].clone();
        let revocation_rx = guard
            .revocation_senders
            .entry(inc.link_id)
            .or_insert_with(|| watch::channel(false).0)
            .subscribe();

        let effective_access = inc.access.narrow(requested_limit);
        let sender_thread = sender_thread_header.and_then(LinkedSenderThread::decode_header);

        Ok(AuthenticatedIncomingLink {
            link_id: inc.link_id,
            peer_environment_id: inc.peer_environment_id,
            peer_label: inc.peer_label,
            link_access: inc.access,
            effective_access,
            anchor_thread_id: inc.anchor_thread_id,
            repeatable_task: inc.repeatable_task,
            expires_at_ms: inc.expires_at_ms,
            expires_at_rfc3339: format_rfc3339_ms(inc.expires_at_ms),
            sender_thread,
            revocation_rx,
        })
    }

    pub fn is_incoming_active(&self, link_id: Uuid) -> bool {
        let now_ms = Utc::now().timestamp_millis();
        self.inner
            .lock()
            .persisted
            .incoming
            .iter()
            .any(|inc| inc.link_id == link_id && inc.expires_at_ms > now_ms)
    }

    /// Revokes an incoming link or pending invite immediately and notifies any open SSE streams.
    pub fn revoke_incoming(&self, id: Uuid) -> bool {
        let mut guard = self.inner.lock();
        if guard.pending_invites.remove(&id).is_some() {
            return true;
        }
        let before = guard.persisted.incoming.len();
        let mut next = guard.persisted.clone();
        next.incoming.retain(|inc| inc.link_id != id);
        if next.incoming.len() == before {
            return false;
        }
        let _ = write_private_json(&guard.peers_path, &next, "kivio_link/peers.json");
        guard.persisted = next;
        if let Some(tx) = guard.revocation_senders.remove(&id) {
            let _ = tx.send(true);
        }
        guard
            .idempotency_receipts
            .retain(|(link_id, _), _| *link_id != id);
        true
    }

    pub fn incoming_views(&self) -> Vec<Value> {
        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self.inner.lock();
        guard
            .pending_invites
            .retain(|_, inv| inv.expires_at_ms > now_ms);
        let mut views = Vec::new();
        for inv in guard.pending_invites.values() {
            views.push(json!({
                "id": inv.invite_id,
                "name": inv.anchor_name,
                "paired": false,
                "access": inv.access,
                "urls": inv.urls,
                "repeatable_task": inv.repeatable_task,
                "expiresAt": format_rfc3339_ms(inv.expires_at_ms),
                "tasks": [],
            }));
        }
        for inc in guard
            .persisted
            .incoming
            .iter()
            .filter(|inc| inc.expires_at_ms > now_ms)
        {
            views.push(json!({
                "id": inc.link_id,
                "peerEnvironmentId": inc.peer_environment_id,
                "name": inc.peer_label,
                "paired": true,
                "access": inc.access,
                "anchorThreadId": inc.anchor_thread_id,
                "repeatable_task": inc.repeatable_task,
                "createdAt": format_rfc3339_ms(inc.created_at_ms),
                "lastSeenAt": format_rfc3339_ms(inc.last_seen_at_ms),
                "expiresAt": format_rfc3339_ms(inc.expires_at_ms),
                "tasks": [],
            }));
        }
        views
    }

    pub fn get_idempotency_receipt(&self, link_id: Uuid, request_key: &str) -> Option<Value> {
        self.inner
            .lock()
            .idempotency_receipts
            .get(&(link_id, request_key.to_owned()))
            .cloned()
    }

    pub fn put_idempotency_receipt(&self, link_id: Uuid, request_key: String, value: Value) {
        let mut guard = self.inner.lock();
        if guard.idempotency_receipts.len() >= 1024 {
            guard.idempotency_receipts.clear();
        }
        guard
            .idempotency_receipts
            .insert((link_id, request_key), value);
    }

    pub fn get_thread_metadata(&self, thread_id: &str) -> Option<StoredPeerThreadMetadata> {
        self.inner.lock().persisted.threads.get(thread_id).cloned()
    }

    pub fn update_thread_metadata<F>(&self, thread_id: &str, mutate: F) -> Result<StoredPeerThreadMetadata, String>
    where
        F: FnOnce(&mut StoredPeerThreadMetadata),
    {
        let mut guard = self.inner.lock();
        let mut next = guard.persisted.clone();
        let mut entry = next.threads.remove(thread_id).unwrap_or_default();
        mutate(&mut entry);
        let returned = entry.clone();
        if entry != StoredPeerThreadMetadata::default() {
            next.threads.insert(thread_id.to_owned(), entry);
        }
        write_private_json(&guard.peers_path, &next, "kivio_link/peers.json")?;
        guard.persisted = next;
        Ok(returned)
    }

    /// Links this environment to a remote peer after verifying `/api/v1/descriptor`
    /// and redeeming the one-time pairing code over `/peer/v1`.
    pub async fn link_peer(
        &self,
        input: PeerLinkCreateInput,
        keep_if_linked: bool,
    ) -> Result<(PeerLinkRecord, bool), PeerLinkError> {
        let mut raw_urls = Vec::with_capacity(1 + input.alternate_urls.len());
        raw_urls.push(input.url.clone());
        raw_urls.extend(input.alternate_urls.iter().cloned());

        let mut candidate_urls = Vec::new();
        for raw in &raw_urls {
            let norm = normalize_peer_base_url(raw)?;
            if !candidate_urls.contains(&norm) {
                candidate_urls.push(norm);
            }
        }

        let (primary_url, peer_descriptor) = match input.expected_environment_id {
            Some(expected_id) => race_matching_peer_urls(&candidate_urls, expected_id, None).await?,
            None => {
                let first = &candidate_urls[0];
                let desc =
                    probe_peer_descriptor(first, probe_timeout_for_url(first)).await?;
                (first.clone(), desc)
            }
        };

        let (self_id, self_label) = {
            let guard = self.inner.lock();
            if peer_descriptor.environment_id == guard.environment_id {
                return Err(PeerLinkError::new(
                    PeerLinkErrorReason::SelfLink,
                    "That address belongs to this environment.",
                ));
            }
            if !peer_descriptor.capabilities.mcp_mode_limit_header
                || !peer_descriptor.capabilities.link_fence
            {
                return Err(PeerLinkError::new(
                    PeerLinkErrorReason::Incompatible,
                    format!(
                        "{} runs an older version without link permission fencing. Update it first.",
                        peer_descriptor.label
                    ),
                ));
            }
            let now_ms = Utc::now().timestamp_millis();
            if let Some(existing) = guard
                .persisted
                .outgoing
                .iter()
                .find(|l| l.environment_id == peer_descriptor.environment_id && l.expires_at_ms > now_ms)
            {
                if keep_if_linked {
                    return Ok((existing.to_record(), true));
                }
                if input.expected_environment_id.is_none()
                    && !existing.urls.contains(&primary_url)
                {
                    return Err(PeerLinkError::new(
                        PeerLinkErrorReason::PairingRejected,
                        format!(
                            "{primary_url} answered as {}, which is already linked at another address. Unlink it first if it moved.",
                            existing.label
                        ),
                    ));
                }
            }
            (guard.environment_id, guard.label.clone())
        };

        // Keep only URLs that either match `peer_descriptor.environment_id` or haven't answered as a different machine.
        let mut verified_urls = vec![primary_url.clone()];
        for url in &candidate_urls {
            if url == &primary_url {
                continue;
            }
            match probe_peer_descriptor(url, LIST_PROBE_TIMEOUT).await {
                Ok(desc) if desc.environment_id == peer_descriptor.environment_id => {
                    verified_urls.push(url.clone());
                }
                Err(err) if err.reason == PeerLinkErrorReason::Unreachable => {
                    // Alternate route (e.g. Tailscale while on LAN, or LAN while on tunnel) may be temporarily unreachable.
                    verified_urls.push(url.clone());
                }
                _ => {}
            }
        }

        // Redeem pairing code on `primary_url`.
        let client = peer_http_client(&primary_url);
        let pair_body = json!({
            "action": "pair",
            "pairing_code": input.pairing_code.trim(),
            "client_environment_id": self_id,
            "client_label": self_label,
            "requested_access": input.access,
        });
        let response = client
            .post(format!("{primary_url}{PEER_V1_PATH}"))
            .timeout(probe_timeout_for_url(&primary_url))
            .json(&pair_body)
            .send()
            .await
            .map_err(|e| {
                PeerLinkError::new(
                    PeerLinkErrorReason::Unreachable,
                    format!("{primary_url} stopped answering while linking ({e})."),
                )
            })?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let detail = response
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v["error"].as_str().or_else(|| v["message"].as_str()).map(str::to_owned))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(PeerLinkError::new(
                PeerLinkErrorReason::PairingRejected,
                format!("The peer refused pairing: {detail}"),
            ));
        }

        let header_expiry_ms = response
            .headers()
            .get(LINK_EXPIRES_AT_HEADER)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_rfc3339_ms);

        let payload: Value = response.json().await.map_err(|_| {
            PeerLinkError::new(
                PeerLinkErrorReason::Incompatible,
                "The peer returned an unreadable pairing response.",
            )
        })?;

        let token = payload["token"]
            .as_str()
            .filter(|t| t.len() >= 32)
            .ok_or_else(|| {
                PeerLinkError::new(
                    PeerLinkErrorReason::Incompatible,
                    "The peer pairing response lacked a valid session token.",
                )
            })?
            .to_owned();

        let granted_access = payload
            .get("access")
            .and_then(|v| serde_json::from_value::<PeerAccessLevel>(v.clone()).ok())
            .unwrap_or(input.access);
        let repeatable_task = payload["repeatable_task"]
            .as_str()
            .or_else(|| payload["repeatableTask"].as_str())
            .map(str::to_owned);
        let now_ms = Utc::now().timestamp_millis();
        let expires_at_ms = payload["expiresAt"]
            .as_str()
            .and_then(parse_rfc3339_ms)
            .or(header_expiry_ms)
            .unwrap_or(now_ms + PEER_LINK_TTL_MS);

        let stored = StoredOutgoingLink {
            environment_id: peer_descriptor.environment_id,
            label: peer_descriptor.label,
            urls: verified_urls,
            token,
            access: granted_access,
            repeatable_task,
            linked_at_ms: now_ms,
            expires_at_ms,
            last_reached_at_ms: Some(now_ms),
            last_error: None,
        };

        let record = stored.to_record();
        {
            let mut guard = self.inner.lock();
            let mut next = guard.persisted.clone();
            next.outgoing
                .retain(|l| l.environment_id != stored.environment_id);
            if next.outgoing.len() >= MAX_PEER_LINKS {
                return Err(PeerLinkError::new(
                    PeerLinkErrorReason::Storage,
                    "Outgoing peer link capacity reached.",
                ));
            }
            next.outgoing.push(stored);
            write_private_json(&guard.peers_path, &next, "kivio_link/peers.json").map_err(|e| {
                PeerLinkError::new(
                    PeerLinkErrorReason::Storage,
                    format!("Failed to save peers.json: {e}"),
                )
            })?;
            guard.persisted = next;
        }
        Ok((record, false))
    }

    pub fn get_outgoing(&self, environment_id: Uuid) -> Option<PeerLinkRecord> {
        self.inner
            .lock()
            .persisted
            .outgoing
            .iter()
            .find(|l| l.environment_id == environment_id)
            .map(StoredOutgoingLink::to_record)
    }

    pub fn outgoing_names(&self) -> Vec<(Uuid, String)> {
        let now_ms = Utc::now().timestamp_millis();
        self.inner
            .lock()
            .persisted
            .outgoing
            .iter()
            .filter(|l| l.expires_at_ms > now_ms)
            .map(|l| (l.environment_id, l.label.clone()))
            .collect()
    }

    /// Resolves a live, descriptor-verified URL and bearer token for `environment_id`.
    pub async fn resolve(&self, environment_id: Uuid) -> Result<ResolvedPeerLink, PeerLinkError> {
        let stored = {
            let guard = self.inner.lock();
            guard
                .persisted
                .outgoing
                .iter()
                .find(|l| l.environment_id == environment_id)
                .cloned()
                .ok_or_else(|| {
                    PeerLinkError::new(
                        PeerLinkErrorReason::UnknownLink,
                        format!("This environment is not linked to {environment_id}."),
                    )
                })?
        };
        let now_ms = Utc::now().timestamp_millis();
        if stored.expires_at_ms <= now_ms {
            return Err(PeerLinkError::new(
                PeerLinkErrorReason::Expired,
                format!(
                    "The link to {} expired. Pair it again with a fresh code.",
                    stored.label
                ),
            ));
        }

        let (url, descriptor) =
            race_matching_peer_urls(&stored.urls, environment_id, None).await?;
        if !descriptor.capabilities.mcp_mode_limit_header || !descriptor.capabilities.link_fence {
            return Err(PeerLinkError::new(
                PeerLinkErrorReason::Incompatible,
                format!(
                    "{} runs an incompatible version without link fencing.",
                    descriptor.label
                ),
            ));
        }

        let mut record = stored.to_record();
        if descriptor.label != stored.label && !descriptor.label.trim().is_empty() {
            record.label = descriptor.label.clone();
            self.update_outgoing_label(environment_id, &descriptor.label);
        }

        Ok(ResolvedPeerLink {
            link: record,
            url,
            token: stored.token,
            capabilities: descriptor.capabilities,
        })
    }

    /// Lists all outgoing links and probes their reachability concurrently with a 3s timeout.
    pub async fn list_outgoing(&self) -> Vec<PeerLinkSummary> {
        let links: Vec<StoredOutgoingLink> = {
            let mut list = self.inner.lock().persisted.outgoing.clone();
            list.sort_by(|a, b| {
                a.label
                    .cmp(&b.label)
                    .then_with(|| a.environment_id.cmp(&b.environment_id))
            });
            list
        };
        let now_ms = Utc::now().timestamp_millis();
        let store = self.clone();
        futures::future::join_all(links.into_iter().map(|stored| {
            let store = store.clone();
            async move {
                let mut record = stored.to_record();
                if stored.expires_at_ms <= now_ms {
                    return PeerLinkSummary {
                        link: record,
                        status: "expired".into(),
                    };
                }
                match race_matching_peer_urls(
                    &stored.urls,
                    stored.environment_id,
                    Some(LIST_PROBE_TIMEOUT),
                )
                .await
                {
                    Ok((_url, desc)) => {
                        if !desc.label.trim().is_empty() && desc.label != record.label {
                            record.label = desc.label.clone();
                            store.update_outgoing_label(stored.environment_id, &desc.label);
                        }
                        PeerLinkSummary {
                            link: record,
                            status: "reachable".into(),
                        }
                    }
                    Err(_) => PeerLinkSummary {
                        link: record,
                        status: "unreachable".into(),
                    },
                }
            }
        }))
        .await
    }

    /// Removes the local outgoing link immediately, then best-effort revokes the session
    /// on the remote peer after verifying `/api/v1/descriptor` matches `environment_id`.
    pub async fn unlink_outgoing(&self, environment_id: Uuid) -> Result<(bool, bool), String> {
        let removed_entry = {
            let mut guard = self.inner.lock();
            let pos = guard
                .persisted
                .outgoing
                .iter()
                .position(|l| l.environment_id == environment_id);
            let Some(idx) = pos else {
                return Ok((false, false));
            };
            let mut next = guard.persisted.clone();
            let entry = next.outgoing.remove(idx);
            write_private_json(&guard.peers_path, &next, "kivio_link/peers.json")?;
            guard.persisted = next;
            entry
        };

        let mut ended_there = false;
        if let Ok((url, _desc)) = race_matching_peer_urls(
            &removed_entry.urls,
            environment_id,
            Some(LIST_PROBE_TIMEOUT),
        )
        .await
        {
            let client = peer_http_client(&url);
            if let Ok(resp) = client
                .post(format!("{url}{PEER_V1_PATH}"))
                .bearer_auth(&removed_entry.token)
                .timeout(probe_timeout_for_url(&url))
                .json(&json!({ "action": "unlink" }))
                .send()
                .await
            {
                ended_there = resp.status().is_success();
            }
        }
        Ok((true, ended_there))
    }

    pub fn record_outgoing_outcome(&self, environment_id: Uuid, error: Option<String>) {
        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self.inner.lock();
        let Some(link) = guard
            .persisted
            .outgoing
            .iter_mut()
            .find(|l| l.environment_id == environment_id)
        else {
            return;
        };
        if error.is_none() {
            link.last_reached_at_ms = Some(now_ms);
        }
        if link.last_error != error || error.is_none() {
            link.last_error = error;
            let _ = write_private_json(
                &guard.peers_path,
                &guard.persisted,
                "kivio_link/peers.json",
            );
        }
    }

    pub fn record_outgoing_expiry_header(&self, environment_id: Uuid, header_val: Option<&str>) {
        let Some(new_expires_ms) = header_val.and_then(parse_rfc3339_ms) else {
            return;
        };
        let mut guard = self.inner.lock();
        let Some(link) = guard
            .persisted
            .outgoing
            .iter_mut()
            .find(|l| l.environment_id == environment_id)
        else {
            return;
        };
        if new_expires_ms > link.expires_at_ms {
            link.expires_at_ms = new_expires_ms;
            let _ = write_private_json(
                &guard.peers_path,
                &guard.persisted,
                "kivio_link/peers.json",
            );
        }
    }

    fn update_outgoing_label(&self, environment_id: Uuid, new_label: &str) {
        let mut guard = self.inner.lock();
        if let Some(link) = guard
            .persisted
            .outgoing
            .iter_mut()
            .find(|l| l.environment_id == environment_id)
        {
            if link.label != new_label {
                link.label = new_label.to_owned();
                let _ = write_private_json(
                    &guard.peers_path,
                    &guard.persisted,
                    "kivio_link/peers.json",
                );
            }
        }
    }

    /// Test helper for advancing/setting outgoing expiry timestamps directly.
    #[cfg(test)]
    pub fn set_incoming_expires_at_for_test(&self, link_id: Uuid, expires_at_ms: i64) {
        let mut guard = self.inner.lock();
        if let Some(inc) = guard
            .persisted
            .incoming
            .iter_mut()
            .find(|l| l.link_id == link_id)
        {
            inc.expires_at_ms = expires_at_ms;
            let _ = write_private_json(&guard.peers_path, &guard.persisted, "kivio_link/peers.json");
        }
    }

    #[cfg(test)]
    pub fn set_outgoing_expires_at_for_test(&self, env_id: Uuid, expires_at_ms: i64) {
        let mut guard = self.inner.lock();
        if let Some(out) = guard
            .persisted
            .outgoing
            .iter_mut()
            .find(|l| l.environment_id == env_id)
        {
            out.expires_at_ms = expires_at_ms;
            let _ = write_private_json(&guard.peers_path, &guard.persisted, "kivio_link/peers.json");
        }
    }
}

/// Checks whether a caller operating under an optional `ConversationLinkOrigin` may mutate
/// `target_origin`. Fenced callers (below `FullAccess`) can only mutate threads started
/// by the exact same `link_id`.
pub fn assert_same_link_origin(
    caller_origin: Option<&ConversationLinkOrigin>,
    target_origin: Option<&ConversationLinkOrigin>,
) -> Result<(), String> {
    let Some(origin) = caller_origin.filter(|o| o.is_fenced()) else {
        return Ok(());
    };
    if target_origin.is_some_and(|target| target.link_id == origin.link_id) {
        Ok(())
    } else {
        Err(format!(
            "This work was started from {} over a fenced ({}) peer link, so it may only modify conversations created by that same link.",
            origin.label, origin.access
        ))
    }
}

/// Rejects host-level mutations (projects, scripts, schedules, automations, or chained links)
/// when the caller operates under a fenced `ConversationLinkOrigin`.
pub fn assert_not_fenced(
    caller_origin: Option<&ConversationLinkOrigin>,
    action_description: &str,
) -> Result<(), String> {
    let Some(origin) = caller_origin.filter(|o| o.is_fenced()) else {
        return Ok(());
    };
    Err(format!(
        "This work was started from {} over a fenced ({}) peer link, so it cannot {}. A full-access link or local user adoption is required.",
        origin.label, origin.access, action_description
    ))
}

/// Resolves the effective fencing `ConversationLinkOrigin` of `conversation_id` or any of its
/// delegating ancestors in `OrchestrationQueue`.
pub fn resolve_fencing_origin_in_app(
    app: &tauri::AppHandle,
    conversation_id: &str,
) -> Result<Option<ConversationLinkOrigin>, String> {
    use tauri::Manager as _;
    let Some(svc) = app
        .try_state::<Arc<super::PeerHandoffService>>()
        .map(|s| Arc::clone(&s))
        .or_else(|| super::ensure_service(app).ok())
    else {
        return Ok(None);
    };
    let store = svc.store();
    if let Some(origin) = store
        .get_thread_metadata(conversation_id)
        .and_then(|m| m.link_origin)
        .filter(|o| o.is_fenced())
    {
        return Ok(Some(origin));
    }
    let Some(queue) = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>() else {
        return Ok(None);
    };
    let mut visited = HashSet::from([conversation_id.to_owned()]);
    let mut current_id = conversation_id.to_owned();
    while let Some(parent_id) = queue.owner(&current_id) {
        if !visited.insert(parent_id.clone()) {
            break;
        }
        if let Some(origin) = store
            .get_thread_metadata(&parent_id)
            .and_then(|m| m.link_origin)
            .filter(|o| o.is_fenced())
        {
            return Ok(Some(origin));
        }
        current_id = parent_id;
    }
    Ok(None)
}

/// Resolves the `ConversationLinkOrigin` (fenced or unfenced) of `conversation_id` or any
/// delegating ancestor in `OrchestrationQueue`.
pub fn resolve_effective_link_origin_in_app(
    app: &tauri::AppHandle,
    conversation_id: &str,
) -> Option<ConversationLinkOrigin> {
    use tauri::Manager as _;
    let svc = app
        .try_state::<Arc<super::PeerHandoffService>>()
        .map(|s| Arc::clone(&s))
        .or_else(|| super::ensure_service(app).ok())?;
    let store = svc.store();
    if let Some(origin) = store
        .get_thread_metadata(conversation_id)
        .and_then(|m| m.link_origin)
    {
        return Some(origin);
    }
    let queue = app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()?;
    let mut visited = HashSet::from([conversation_id.to_owned()]);
    let mut current_id = conversation_id.to_owned();
    while let Some(parent_id) = queue.owner(&current_id) {
        if !visited.insert(parent_id.clone()) {
            break;
        }
        if let Some(origin) = store
            .get_thread_metadata(&parent_id)
            .and_then(|m| m.link_origin)
        {
            return Some(origin);
        }
        current_id = parent_id;
    }
    None
}

pub fn thread_moved_to_in_app(
    app: &tauri::AppHandle,
    conversation_id: &str,
) -> Option<ConversationMovedTarget> {
    use tauri::Manager as _;
    let svc = app
        .try_state::<Arc<super::PeerHandoffService>>()
        .map(|s| Arc::clone(&s))
        .or_else(|| super::ensure_service(app).ok())?;
    svc.store()
        .get_thread_metadata(conversation_id)
        .and_then(|m| m.moved_to)
}

pub fn attach_thread_peer_metadata(
    app: &tauri::AppHandle,
    conversation_id: &str,
    json_obj: &mut Value,
) {
    use tauri::Manager as _;
    let Some(svc) = app
        .try_state::<Arc<super::PeerHandoffService>>()
        .map(|s| Arc::clone(&s))
        .or_else(|| super::ensure_service(app).ok())
    else {
        return;
    };
    let Some(meta) = svc.store().get_thread_metadata(conversation_id) else {
        return;
    };
    let Some(map) = json_obj.as_object_mut() else {
        return;
    };
    if let Some(origin) = meta.link_origin {
        if let Ok(v) = serde_json::to_value(origin) {
            map.insert("link_origin".into(), v);
        }
    }
    if let Some(moved_to) = meta.moved_to {
        if let Ok(v) = serde_json::to_value(moved_to) {
            map.insert("moved_to".into(), v);
        }
    }
    if let Some(moved_from) = meta.moved_from {
        if let Ok(v) = serde_json::to_value(moved_from) {
            map.insert("moved_from".into(), v);
        }
    }
}

pub fn default_machine_label() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Kivio Host".to_owned())
}
