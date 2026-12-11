use std::collections::{HashMap, VecDeque};
use std::env;
use std::fmt;
use std::fs::{self, File};
use std::io::{BufReader, ErrorKind};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, TimeDelta, Utc};
use qrcode::{render::svg, QrCode};
use rand::{rngs::OsRng, RngCore};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::chat::storage::atomic_write_bytes;

use super::types::{
    RemoteWebConfig, RemoteWebDeviceSession, RemoteWebNetworkInfo, RemoteWebPairingInfo,
};

pub(super) const SESSION_TTL: TimeDelta = TimeDelta::days(30);
const ACTIVITY_FLUSH_INTERVAL: TimeDelta = TimeDelta::minutes(5);
const PAIRING_TTL: TimeDelta = TimeDelta::minutes(5);
pub(super) const WS_TICKET_TTL: TimeDelta = TimeDelta::seconds(30);
const FAILURE_WINDOW: TimeDelta = TimeDelta::seconds(60);
const MAX_SESSIONS: usize = 32;
const MAX_PAIRING_CODES: usize = 8;
const MAX_WS_TICKETS: usize = 64;
const MAX_LOGIN_FAILURES: usize = 10;
const MAX_LOGIN_FAILURE_ENTRIES: usize = 4096;
const MASTER_TOKEN_PREFIX: &str = "kv_";
const MASTER_TOKEN_BYTES: usize = 24;

#[derive(Debug, Eq, PartialEq)]
pub enum AuthError {
    InvalidPort,
    InvalidCredential,
    RateLimited,
    PairingQr,
    Storage(String),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPort => f.write_str("Remote Web port must be between 1024 and 65535"),
            Self::InvalidCredential => f.write_str("Invalid Remote Web credential"),
            Self::RateLimited => f.write_str("Too many Remote Web login attempts"),
            Self::PairingQr => f.write_str("Could not generate the Remote Web pairing QR code"),
            Self::Storage(error) => f.write_str(error),
        }
    }
}

impl std::error::Error for AuthError {}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct StoredAuth {
    master_token: String,
    sessions: Vec<StoredSession>,
}

pub(super) struct PreparedLogin {
    pub(super) candidate: StoredAuth,
    session: StoredSession,
    raw_token: String,
    pairing_code: Option<String>,
    now: DateTime<Utc>,
}

#[derive(Clone, Deserialize, Serialize)]
struct StoredSession {
    session_id: Uuid,
    token_salt: [u8; 16],
    token_hash: [u8; 32],
    device_label: String,
    remote_addr: IpAddr,
    created_at: i64,
    last_seen_at: i64,
    expires_at: i64,
}

struct PairingCode {
    code: String,
    expires_at: DateTime<Utc>,
}

struct WsTicket {
    ticket: String,
    session_id: Uuid,
    expires_at: DateTime<Utc>,
}

/// Owns the durable credentials and the in-memory grants for one gateway.
pub struct AuthStore {
    root: PathBuf,
    stored: StoredAuth,
    pairing_codes: VecDeque<PairingCode>,
    ws_tickets: VecDeque<WsTicket>,
    login_failures: HashMap<IpAddr, VecDeque<DateTime<Utc>>>,
    next_failure_cleanup: Option<DateTime<Utc>>,
    next_activity_flush: Option<DateTime<Utc>>,
}

impl AuthStore {
    pub fn load_or_init(root: &Path) -> Result<(Self, RemoteWebConfig), AuthError> {
        ensure_private_dir(root)?;
        let config =
            normalize_config(read_json(&root.join("config.json"), false)?.unwrap_or_default())?;
        let auth_path = root.join("auth.json");
        let stored: StoredAuth = match read_json(&auth_path, true)? {
            Some(stored) => stored,
            None => {
                let stored = StoredAuth {
                    master_token: new_master_token(),
                    sessions: Vec::new(),
                };
                write_json(&auth_path, &stored, "Remote Web auth")?;
                stored
            }
        };
        if !stored
            .master_token
            .strip_prefix(MASTER_TOKEN_PREFIX)
            .and_then(|token| URL_SAFE_NO_PAD.decode(token).ok())
            .is_some_and(|bytes| bytes.len() == MASTER_TOKEN_BYTES)
        {
            return Err(AuthError::Storage("Invalid Remote Web auth file".into()));
        }

        Ok((
            Self {
                root: root.to_owned(),
                stored,
                pairing_codes: VecDeque::new(),
                ws_tickets: VecDeque::new(),
                login_failures: HashMap::new(),
                next_failure_cleanup: None,
                next_activity_flush: None,
            },
            config,
        ))
    }

    /// Call only from the desktop command that explicitly reveals the master token.
    pub fn reveal_master_token(&self) -> &str {
        &self.stored.master_token
    }

    pub fn master_token_masked(&self) -> String {
        let token = &self.stored.master_token;
        let tail = &token[token.len() - 4..];
        format!("{MASTER_TOKEN_PREFIX}****…{tail}")
    }

    pub fn create_pairing(
        &mut self,
        base_url: &str,
        now: DateTime<Utc>,
    ) -> Result<RemoteWebPairingInfo, AuthError> {
        let code = URL_SAFE_NO_PAD.encode(random_bytes::<12>());
        let expires_at = now + PAIRING_TTL;
        let pairing_url = format!("{}/#pair={code}", base_url.trim_end_matches('/'));
        let qr_svg = QrCode::new(pairing_url.as_bytes())
            .map_err(|_| AuthError::PairingQr)?
            .render::<svg::Color<'_>>()
            .build();

        self.pairing_codes
            .retain(|pairing| pairing.expires_at > now);
        if self.pairing_codes.len() == MAX_PAIRING_CODES {
            self.pairing_codes.pop_front();
        }
        self.pairing_codes.push_back(PairingCode {
            code: code.clone(),
            expires_at,
        });
        Ok(RemoteWebPairingInfo {
            code,
            expires_at: expires_at.timestamp_millis(),
            pairing_url,
            qr_svg,
            bound_thumbprint: None,
        })
    }

    /// Consumes a one-time pairing code (or accepts the durable master token) for DPoP `/oauth/token`.
    pub(super) fn consume_pairing_or_master(
        &mut self,
        credential: &str,
        now: DateTime<Utc>,
    ) -> bool {
        self.pairing_codes
            .retain(|pairing| pairing.expires_at > now);
        if let Some(index) = self
            .pairing_codes
            .iter()
            .position(|pairing| secret_eq(credential.as_bytes(), pairing.code.as_bytes()))
        {
            self.pairing_codes.remove(index);
            return true;
        }
        secret_eq(credential.as_bytes(), self.stored.master_token.as_bytes())
    }

    pub fn verify_login(
        &mut self,
        credential: &str,
        device_label: &str,
        remote_addr: IpAddr,
        now: DateTime<Utc>,
    ) -> Result<(Uuid, String), AuthError> {
        let prepared = self.prepare_login(credential, device_label, remote_addr, now)?;
        persist_auth(&self.root, &prepared.candidate)?;
        Ok(self.commit_login(prepared))
    }

    pub(super) fn prepare_login(
        &mut self,
        credential: &str,
        device_label: &str,
        remote_addr: IpAddr,
        now: DateTime<Utc>,
    ) -> Result<PreparedLogin, AuthError> {
        let remote_addr = remote_addr.to_canonical();
        let cutoff = now - FAILURE_WINDOW;
        if self
            .next_failure_cleanup
            .is_none_or(|cleanup| now >= cleanup)
        {
            self.prune_expired_failures(cutoff);
            self.next_failure_cleanup = Some(now + FAILURE_WINDOW);
        }
        if let Some(attempts) = self.login_failures.get_mut(&remote_addr) {
            attempts.retain(|attempt| *attempt > cutoff);
            if attempts.len() >= MAX_LOGIN_FAILURES {
                return Err(AuthError::RateLimited);
            }
        }

        self.pairing_codes
            .retain(|pairing| pairing.expires_at > now);
        let pairing_code = self
            .pairing_codes
            .iter()
            .find(|pairing| secret_eq(credential.as_bytes(), pairing.code.as_bytes()))
            .map(|pairing| pairing.code.clone());
        if pairing_code.is_none()
            && !secret_eq(credential.as_bytes(), self.stored.master_token.as_bytes())
        {
            self.record_login_failure(remote_addr, now, cutoff);
            return Err(AuthError::InvalidCredential);
        }

        let raw_token = URL_SAFE_NO_PAD.encode(random_bytes::<32>());
        let token_salt = random_bytes();
        let session_id = Uuid::new_v4();
        let session = StoredSession {
            session_id,
            token_salt,
            token_hash: hash_token(&token_salt, &raw_token),
            device_label: device_label.trim().to_owned(),
            remote_addr,
            created_at: now.timestamp_millis(),
            last_seen_at: now.timestamp_millis(),
            expires_at: (now + SESSION_TTL).timestamp_millis(),
        };
        let mut candidate = self.stored.clone();
        append_session(&mut candidate.sessions, session.clone(), now);
        Ok(PreparedLogin {
            candidate,
            session,
            raw_token,
            pairing_code,
            now,
        })
    }

    pub(super) fn commit_login(&mut self, prepared: PreparedLogin) -> (Uuid, String) {
        let session_id = prepared.session.session_id;
        append_session(&mut self.stored.sessions, prepared.session, prepared.now);
        self.next_activity_flush = Some(prepared.now + ACTIVITY_FLUSH_INTERVAL);
        if let Some(code) = prepared.pairing_code {
            if let Some(index) = self
                .pairing_codes
                .iter()
                .position(|pairing| secret_eq(code.as_bytes(), pairing.code.as_bytes()))
            {
                self.pairing_codes.remove(index);
            }
        }
        (session_id, prepared.raw_token)
    }

    fn prune_expired_failures(&mut self, cutoff: DateTime<Utc>) {
        self.login_failures.retain(|_, attempts| {
            attempts.retain(|attempt| *attempt > cutoff);
            !attempts.is_empty()
        });
    }

    fn record_login_failure(
        &mut self,
        remote_addr: IpAddr,
        now: DateTime<Utc>,
        cutoff: DateTime<Utc>,
    ) {
        if !self.login_failures.contains_key(&remote_addr)
            && self.login_failures.len() >= MAX_LOGIN_FAILURE_ENTRIES
        {
            self.prune_expired_failures(cutoff);
            if self.login_failures.len() >= MAX_LOGIN_FAILURE_ENTRIES {
                if let Some(oldest_ip) = self
                    .login_failures
                    .iter()
                    .min_by_key(|(_, attempts)| attempts.back().copied())
                    .map(|(ip, _)| *ip)
                {
                    self.login_failures.remove(&oldest_ip);
                }
            }
        }
        self.login_failures
            .entry(remote_addr)
            .or_default()
            .push_back(now);
    }

    pub fn verify_session_cookie(
        &mut self,
        raw_token: &str,
        remote_addr: IpAddr,
        now: DateTime<Utc>,
    ) -> Option<Uuid> {
        let (session_id, should_flush) =
            self.verify_session_cookie_in_memory(raw_token, remote_addr, now);
        if should_flush {
            // Activity is best effort. Login, revocation and reset require a successful write.
            let _ = persist_auth(&self.root, &self.stored);
        }
        session_id
    }

    pub(super) fn verify_session_cookie_in_memory(
        &mut self,
        raw_token: &str,
        remote_addr: IpAddr,
        now: DateTime<Utc>,
    ) -> (Option<Uuid>, bool) {
        let now_ms = now.timestamp_millis();
        let Some(session) = self.stored.sessions.iter_mut().find(|session| {
            session.expires_at > now_ms
                && secret_eq(
                    &hash_token(&session.token_salt, raw_token),
                    &session.token_hash,
                )
        }) else {
            return (None, false);
        };

        session.remote_addr = remote_addr.to_canonical();
        if now_ms >= session.last_seen_at {
            session.last_seen_at = now_ms;
            session.expires_at = (now + SESSION_TTL).timestamp_millis();
        }
        let session_id = session.session_id;
        let should_flush = if self.next_activity_flush.is_none_or(|flush| now >= flush) {
            self.next_activity_flush = Some(now + ACTIVITY_FLUSH_INTERVAL);
            true
        } else {
            false
        };
        (Some(session_id), should_flush)
    }

    pub(super) fn stored_snapshot(&self) -> StoredAuth {
        self.stored.clone()
    }

    pub fn issue_ws_ticket(&mut self, session_id: Uuid, now: DateTime<Utc>) -> Option<String> {
        if !self.session_is_valid(session_id, now) {
            return None;
        }
        let ticket = URL_SAFE_NO_PAD.encode(random_bytes::<32>());
        self.ws_tickets.retain(|ticket| ticket.expires_at > now);
        if self.ws_tickets.len() == MAX_WS_TICKETS {
            self.ws_tickets.pop_front();
        }
        self.ws_tickets.push_back(WsTicket {
            ticket: ticket.clone(),
            session_id,
            expires_at: now + WS_TICKET_TTL,
        });
        Some(ticket)
    }

    pub fn consume_ws_ticket(&mut self, ticket: &str, now: DateTime<Utc>) -> Option<Uuid> {
        self.ws_tickets.retain(|ticket| ticket.expires_at > now);
        let index = self
            .ws_tickets
            .iter()
            .position(|grant| secret_eq(ticket.as_bytes(), grant.ticket.as_bytes()))?;
        let session_id = self.ws_tickets.remove(index)?.session_id;
        self.session_is_valid(session_id, now).then_some(session_id)
    }

    pub fn revoke_session(&mut self, session_id: Uuid) -> Result<bool, AuthError> {
        let Some(next) = self.prepare_revoke_session(session_id) else {
            return Ok(false);
        };
        persist_auth(&self.root, &next)?;
        self.commit_revoke_session(session_id);
        Ok(true)
    }

    pub(super) fn prepare_revoke_session(&self, session_id: Uuid) -> Option<StoredAuth> {
        let mut next = self.stored.clone();
        next.sessions
            .retain(|session| session.session_id != session_id);
        (next.sessions.len() != self.stored.sessions.len()).then_some(next)
    }

    pub(super) fn commit_revoke_session(&mut self, session_id: Uuid) {
        self.stored
            .sessions
            .retain(|session| session.session_id != session_id);
        self.ws_tickets
            .retain(|ticket| ticket.session_id != session_id);
    }

    pub fn reset_master_token(&mut self) -> Result<(), AuthError> {
        let next = self.prepare_reset_master_token();
        persist_auth(&self.root, &next)?;
        self.commit_reset_master_token(next);
        Ok(())
    }

    pub(super) fn prepare_reset_master_token(&self) -> StoredAuth {
        StoredAuth {
            master_token: new_master_token(),
            sessions: Vec::new(),
        }
    }

    pub(super) fn commit_reset_master_token(&mut self, next: StoredAuth) {
        self.stored = next;
        self.pairing_codes.clear();
        self.ws_tickets.clear();
    }

    pub(super) fn sessions(
        &self,
        now: DateTime<Utc>,
        online: impl Fn(Uuid) -> bool,
    ) -> Vec<RemoteWebDeviceSession> {
        let mut sessions: Vec<_> = self
            .stored
            .sessions
            .iter()
            .filter(|session| session.expires_at > now.timestamp_millis())
            .map(|session| RemoteWebDeviceSession {
                session_id: session.session_id,
                device_label: session.device_label.clone(),
                remote_addr: session.remote_addr,
                created_at: session.created_at,
                last_seen_at: session.last_seen_at,
                expires_at: session.expires_at,
                online: online(session.session_id),
            })
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.last_seen_at));
        sessions
    }

    pub(super) fn session_is_valid(&self, session_id: Uuid, now: DateTime<Utc>) -> bool {
        self.stored.sessions.iter().any(|session| {
            session.session_id == session_id && session.expires_at > now.timestamp_millis()
        })
    }
}

fn append_session(sessions: &mut Vec<StoredSession>, session: StoredSession, now: DateTime<Utc>) {
    sessions.retain(|existing| existing.expires_at > now.timestamp_millis());
    if sessions.len() >= MAX_SESSIONS {
        sessions.sort_by_key(|existing| existing.last_seen_at);
        let evictions = sessions.len() + 1 - MAX_SESSIONS;
        sessions.drain(..evictions);
    }
    sessions.push(session);
}

pub(super) fn persist_auth(root: &Path, data: &StoredAuth) -> Result<(), AuthError> {
    ensure_private_dir(root)?;
    write_json(&root.join("auth.json"), data, "Remote Web auth")
}

pub fn save_config(root: &Path, config: RemoteWebConfig) -> Result<RemoteWebConfig, AuthError> {
    let config = normalize_config(config)?;
    ensure_private_dir(root)?;
    write_json(&root.join("config.json"), &config, "Remote Web config")?;
    Ok(config)
}

fn normalize_config(mut config: RemoteWebConfig) -> Result<RemoteWebConfig, AuthError> {
    if config.port < 1024 {
        return Err(AuthError::InvalidPort);
    }
    config.ssh_host_hint = config.ssh_host_hint.trim().to_owned();
    Ok(config)
}

fn ensure_private_dir(root: &Path) -> Result<(), AuthError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(root)
        .map_err(|e| AuthError::Storage(format!("Create Remote Web directory: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))
            .map_err(|e| AuthError::Storage(format!("Protect Remote Web directory: {e}")))?;
    }
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: &Path, private: bool) -> Result<Option<T>, AuthError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(AuthError::Storage(format!("Read Remote Web data: {e}"))),
    };
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| AuthError::Storage(format!("Protect Remote Web auth file: {e}")))?;
    }
    #[cfg(not(unix))]
    let _ = private;

    serde_json::from_reader(BufReader::new(file))
        .map(Some)
        .map_err(|e| {
            AuthError::Storage(format!(
                "Parse Remote Web data at line {}, column {}",
                e.line(),
                e.column()
            ))
        })
}

fn write_json(path: &Path, data: &impl Serialize, label: &str) -> Result<(), AuthError> {
    let serialized =
        serde_json::to_vec(data).map_err(|_| AuthError::Storage(format!("Serialize {label}")))?;
    // The shared writer applies mode 0600 to the temporary inode before the atomic rename.
    atomic_write_bytes(path, &serialized, label).map_err(AuthError::Storage)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

fn new_master_token() -> String {
    format!(
        "{MASTER_TOKEN_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(random_bytes::<MASTER_TOKEN_BYTES>())
    )
}

fn hash_token(salt: &[u8; 16], token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

fn secret_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0, |difference, (&left, &right)| difference | (left ^ right))
            == 0
}

pub(super) fn hostname() -> String {
    local_hostname()
        .or_else(|| env::var("HOSTNAME").ok().filter(|name| !name.is_empty()))
        .or_else(|| {
            env::var("COMPUTERNAME")
                .ok()
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_default()
}

pub fn detect_network_info(
    config: &RemoteWebConfig,
    active_port: Option<u16>,
) -> RemoteWebNetworkInfo {
    let username = ["USER", "USERNAME"]
        .into_iter()
        .filter_map(|key| env::var(key).ok())
        .find(|value| !value.trim().is_empty())
        .unwrap_or_default();
    let hostname = hostname();
    let mut addresses = local_ipv4_addresses();
    addresses.retain(|ip| {
        !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()
    });
    addresses.sort_unstable();
    addresses.dedup();
    let (tailscale, lan): (Vec<_>, Vec<_>) = addresses
        .into_iter()
        .partition(|ip| matches!(ip.octets(), [100, 64..=127, _, _]));
    let lan_ips: Vec<_> = lan.iter().map(ToString::to_string).collect();
    let tailscale_ips: Vec<_> = tailscale.iter().map(ToString::to_string).collect();

    let port = active_port.unwrap_or(config.port);
    let hint = config.ssh_host_hint.trim();
    let target = if hint.is_empty() {
        let host = match hostname.as_str() {
            "" => lan_ips
                .first()
                .or_else(|| tailscale_ips.first())
                .map_or("localhost", String::as_str),
            host => host,
        };
        if username.is_empty() {
            host.to_owned()
        } else {
            format!("{username}@{host}")
        }
    } else {
        hint.to_owned()
    };

    let end_options = if target.starts_with('-') { "-- " } else { "" };
    let target_arg = if target
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'-' | b':'))
    {
        target
    } else {
        // Copy the destination as a single literal shell argument.
        format!("'{}'", target.replace('\'', "'\\''"))
    };
    RemoteWebNetworkInfo {
        username,
        hostname,
        lan_urls: lan_ips
            .iter()
            .chain(&tailscale_ips)
            .map(|ip| format!("http://{ip}:{port}"))
            .collect(),
        lan_ips,
        tailscale_ips,
        ssh_command: format!("ssh -N -L {port}:127.0.0.1:{port} {end_options}{target_arg}"),
        local_url: format!("http://127.0.0.1:{port}"),
    }
}

#[cfg(unix)]
fn local_hostname() -> Option<String> {
    let mut name = [0u8; 256];
    // SAFETY: the buffer is writable for the length supplied to gethostname.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return None;
    }
    let end = name
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(name.len());
    (end != 0).then(|| String::from_utf8_lossy(&name[..end]).into_owned())
}

#[cfg(not(unix))]
fn local_hostname() -> Option<String> {
    None
}

#[cfg(unix)]
fn local_ipv4_addresses() -> Vec<Ipv4Addr> {
    let mut head = std::ptr::null_mut();
    // SAFETY: getifaddrs initializes head on success and owns the list until freeifaddrs.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Vec::new();
    }
    let mut addresses = Vec::new();
    let mut current = head;
    // SAFETY: each list pointer belongs to getifaddrs. AF_INET entries supply a sockaddr_in.
    unsafe {
        while let Some(interface) = current.as_ref() {
            if let Some(addr) = interface.ifa_addr.as_ref() {
                if interface.ifa_flags & libc::IFF_UP as u32 != 0
                    && addr.sa_family as libc::c_int == libc::AF_INET
                {
                    let addr = &*interface.ifa_addr.cast::<libc::sockaddr_in>();
                    addresses.push(Ipv4Addr::from(addr.sin_addr.s_addr.to_ne_bytes()));
                }
            }
            current = interface.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    addresses
}

#[cfg(not(unix))]
fn local_ipv4_addresses() -> Vec<Ipv4Addr> {
    // UDP connect selects a source address locally without sending a packet.
    use std::net::{SocketAddr, UdpSocket};

    let probe = |destination| -> std::io::Result<_> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.connect((destination, 9))?;
        socket.local_addr()
    };
    [
        Ipv4Addr::new(192, 0, 2, 1),
        Ipv4Addr::new(100, 100, 100, 100),
    ]
    .into_iter()
    .filter_map(|destination| match probe(destination) {
        Ok(SocketAddr::V4(addr)) => Some(*addr.ip()),
        _ => None,
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_web::types::RemoteWebBindMode;

    const BASE_URL: &str = "http://127.0.0.1:3773";
    const CLIENT: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2));

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_780_000_000, 0).unwrap()
    }

    fn store() -> (tempfile::TempDir, AuthStore) {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = AuthStore::load_or_init(dir.path()).unwrap();
        (dir, store)
    }

    #[test]
    fn initializes_private_auth_and_reloads_the_same_master_token() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("remote_web");
        let (auth, config) = AuthStore::load_or_init(&root).unwrap();
        assert_eq!(config, RemoteWebConfig::default());

        let master = auth.reveal_master_token();
        let suffix = master.strip_prefix("kv_").unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(suffix).unwrap().len(), 24);
        assert_eq!(
            auth.master_token_masked(),
            format!("kv_****…{}", &suffix[28..])
        );
        assert!(auth.sessions(now(), |_| false).is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(root.clone()), 0o700);
            assert_eq!(mode(root.join("auth.json")), 0o600);
        }

        let (reloaded, _) = AuthStore::load_or_init(&root).unwrap();
        assert_eq!(reloaded.reveal_master_token(), master);
    }

    #[test]
    fn invalid_stored_master_token_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let contents = br#"{"master_token":"","sessions":[]}"#;
        fs::write(&path, contents).unwrap();
        assert!(matches!(
            AuthStore::load_or_init(dir.path()),
            Err(AuthError::Storage(_))
        ));
        assert_eq!(fs::read(path).unwrap(), contents);
    }

    #[test]
    fn saves_normalized_config_and_preserves_previous_config_on_invalid_port() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut config = RemoteWebConfig {
            enabled: true,
            auto_start: true,
            bind_mode: RemoteWebBindMode::Lan,
            port: 1024,
            ssh_host_hint: "  user@desktop  ".into(),
        };
        assert_eq!(
            save_config(root, config.clone()).unwrap().ssh_host_hint,
            "user@desktop"
        );
        config.ssh_host_hint = "user@desktop".into();
        assert_eq!(AuthStore::load_or_init(root).unwrap().1, config);
        config.port = u16::MAX;
        assert_eq!(save_config(root, config.clone()).unwrap(), config);
        assert_eq!(
            save_config(
                root,
                RemoteWebConfig {
                    port: 1023,
                    ..config.clone()
                }
            ),
            Err(AuthError::InvalidPort)
        );
        assert_eq!(AuthStore::load_or_init(root).unwrap().1, config);

        let json: serde_json::Value = read_json(&root.join("config.json"), false)
            .unwrap()
            .unwrap();
        assert_eq!(json["bindMode"], "lan");
        assert_eq!(json["autoStart"], true);
        assert_eq!(json["sshHostHint"], "user@desktop");
    }

    #[test]
    fn persists_only_session_hashes_and_durably_revokes_the_session() {
        let (dir, mut auth) = store();
        let master = auth.reveal_master_token().to_owned();
        let (session_id, token) = auth.verify_login(&master, "Phone", CLIENT, now()).unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(&token).unwrap().len(), 32);

        let auth_json = fs::read_to_string(dir.path().join("auth.json")).unwrap();
        assert!(!auth_json.contains(&token));
        let auth_json: serde_json::Value = serde_json::from_str(&auth_json).unwrap();
        assert_eq!(
            auth_json["sessions"][0]["token_hash"]
                .as_array()
                .unwrap()
                .len(),
            32
        );
        assert_eq!(
            auth_json["sessions"][0]["token_salt"]
                .as_array()
                .unwrap()
                .len(),
            16
        );

        let (mut auth, _) = AuthStore::load_or_init(dir.path()).unwrap();
        assert_eq!(
            auth.verify_session_cookie(&token, CLIENT, now()),
            Some(session_id)
        );
        let ticket = auth.issue_ws_ticket(session_id, now()).unwrap();
        assert!(auth.revoke_session(session_id).unwrap());
        assert!(!auth.revoke_session(session_id).unwrap());
        assert_eq!(auth.consume_ws_ticket(&ticket, now()), None);
        assert_eq!(auth.verify_session_cookie(&token, CLIENT, now()), None);

        let (mut reloaded, _) = AuthStore::load_or_init(dir.path()).unwrap();
        assert_eq!(reloaded.verify_session_cookie(&token, CLIENT, now()), None);
    }

    #[test]
    fn master_reset_invalidates_sessions_pairing_codes_and_ws_tickets() {
        let (dir, mut auth) = store();
        let old_master = auth.reveal_master_token().to_owned();
        let (session_id, token) = auth
            .verify_login(&old_master, "Phone", CLIENT, now())
            .unwrap();
        let pairing = auth.create_pairing(BASE_URL, now()).unwrap();
        let ticket = auth.issue_ws_ticket(session_id, now()).unwrap();

        auth.reset_master_token().unwrap();
        let new_master = auth.reveal_master_token().to_owned();
        assert_ne!(new_master, old_master);
        assert_eq!(auth.consume_ws_ticket(&ticket, now()), None);
        assert_eq!(auth.verify_session_cookie(&token, CLIENT, now()), None);
        for credential in [&old_master, &pairing.code] {
            assert_eq!(
                auth.verify_login(credential, "Phone", CLIENT, now()),
                Err(AuthError::InvalidCredential)
            );
        }

        let (mut reloaded, _) = AuthStore::load_or_init(dir.path()).unwrap();
        assert_eq!(reloaded.reveal_master_token(), new_master);
        assert_eq!(reloaded.verify_session_cookie(&token, CLIENT, now()), None);
        assert!(reloaded
            .verify_login(&new_master, "Phone", CLIENT, now())
            .is_ok());
    }

    #[test]
    fn pairing_fragment_and_qr_are_issued_with_single_use_and_a_five_minute_expiry() {
        let (_dir, mut auth) = store();
        let code = auth.create_pairing(&format!("{BASE_URL}/"), now()).unwrap();
        assert_eq!(code.pairing_url, format!("{BASE_URL}/#pair={}", code.code));
        assert!(code.qr_svg.contains("<svg "));
        assert_eq!(
            code.expires_at,
            (now() + TimeDelta::minutes(5)).timestamp_millis()
        );

        let just_before_expiry = now() + TimeDelta::milliseconds(299_999);
        assert!(auth
            .verify_login(&code.code, "Tablet", CLIENT, just_before_expiry)
            .is_ok());
        assert_eq!(
            auth.verify_login(&code.code, "Tablet", CLIENT, just_before_expiry),
            Err(AuthError::InvalidCredential)
        );

        let expiring = auth.create_pairing(BASE_URL, now()).unwrap();
        assert_eq!(
            auth.verify_login(
                &expiring.code,
                "Tablet",
                CLIENT,
                now() + TimeDelta::minutes(5)
            ),
            Err(AuthError::InvalidCredential)
        );
    }

    #[test]
    fn ws_ticket_is_single_use_bound_to_a_live_session_and_expires_after_thirty_seconds() {
        let (_dir, mut auth) = store();
        assert_eq!(auth.issue_ws_ticket(Uuid::new_v4(), now()), None);
        let master = auth.reveal_master_token().to_owned();
        let (session, _) = auth.verify_login(&master, "Phone", CLIENT, now()).unwrap();
        let ticket = auth.issue_ws_ticket(session, now()).unwrap();
        let expiring = auth.issue_ws_ticket(session, now()).unwrap();

        let before_expiry = now() + TimeDelta::milliseconds(29_999);
        assert_eq!(
            auth.consume_ws_ticket(&ticket, before_expiry),
            Some(session)
        );
        assert_eq!(auth.consume_ws_ticket(&ticket, before_expiry), None);
        assert_eq!(
            auth.consume_ws_ticket(&expiring, now() + TimeDelta::seconds(30)),
            None
        );
    }

    #[test]
    fn rate_limits_an_ip_after_ten_failures_in_a_sliding_window() {
        let (_dir, mut auth) = store();
        let master = auth.reveal_master_token().to_owned();
        for seconds in 0..10 {
            assert_eq!(
                auth.verify_login(
                    "wrong",
                    "Phone",
                    CLIENT,
                    now() + TimeDelta::seconds(seconds)
                ),
                Err(AuthError::InvalidCredential)
            );
        }
        let other_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 3));
        let mapped = IpAddr::V6(Ipv4Addr::new(192, 168, 1, 2).to_ipv6_mapped());
        let before_window = now() + TimeDelta::seconds(59);
        assert_eq!(
            auth.verify_login(&master, "Phone", mapped, before_window),
            Err(AuthError::RateLimited)
        );
        assert!(auth
            .verify_login(&master, "Phone", other_ip, before_window)
            .is_ok());
        assert!(auth
            .verify_login(&master, "Phone", CLIENT, now() + TimeDelta::seconds(60))
            .is_ok());
    }

    #[test]
    fn session_activity_rolls_expiry_forward_and_is_persisted() {
        let (dir, mut auth) = store();
        let master = auth.reveal_master_token().to_owned();
        let (id, token) = auth.verify_login(&master, "Phone", CLIENT, now()).unwrap();
        let last_used = now() + TimeDelta::days(29);
        let next_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9));
        assert_eq!(
            auth.verify_session_cookie(&token, next_ip, last_used),
            Some(id)
        );
        let (mut reloaded, _) = AuthStore::load_or_init(dir.path()).unwrap();
        let sessions = reloaded.sessions(last_used, |_| false);
        assert_eq!(sessions[0].remote_addr, next_ip);
        assert_eq!(sessions[0].last_seen_at, last_used.timestamp_millis());
        assert_eq!(
            sessions[0].expires_at,
            (last_used + TimeDelta::days(30)).timestamp_millis()
        );
        assert_eq!(
            reloaded.verify_session_cookie(&token, next_ip, last_used + TimeDelta::days(30)),
            None
        );
    }

    #[test]
    fn new_sessions_evict_the_least_recently_used_device() {
        let (_dir, mut auth) = store();
        let master = auth.reveal_master_token().to_owned();
        let (active, active_token) = auth.verify_login(&master, "Active", CLIENT, now()).unwrap();
        let (idle, idle_token) = auth.verify_login(&master, "Idle", CLIENT, now()).unwrap();
        let ticket = auth.issue_ws_ticket(idle, now()).unwrap();
        for _ in 0..30 {
            auth.verify_login(&master, "Other", CLIENT, now()).unwrap();
        }
        let later = now() + TimeDelta::seconds(10);
        assert_eq!(
            auth.verify_session_cookie(&active_token, CLIENT, later),
            Some(active)
        );
        auth.verify_login(&master, "Newest", CLIENT, later).unwrap();
        assert_eq!(auth.verify_session_cookie(&idle_token, CLIENT, later), None);
        assert_eq!(auth.consume_ws_ticket(&ticket, later), None);
        assert_eq!(
            auth.verify_session_cookie(&active_token, CLIENT, later),
            Some(active)
        );
        assert_eq!(auth.sessions(later, |_| false).len(), 32);
    }

    #[test]
    fn ephemeral_grants_evict_the_oldest_entry_at_capacity() {
        let (_dir, mut auth) = store();
        let pairings: Vec<_> = (0..9)
            .map(|_| auth.create_pairing(BASE_URL, now()).unwrap())
            .collect();
        assert_eq!(
            auth.verify_login(&pairings[0].code, "Phone", CLIENT, now()),
            Err(AuthError::InvalidCredential)
        );
        let (id, _) = auth
            .verify_login(&pairings[1].code, "Phone", CLIENT, now())
            .unwrap();

        let tickets: Vec<_> = (0..65)
            .map(|_| auth.issue_ws_ticket(id, now()).unwrap())
            .collect();
        assert_eq!(auth.consume_ws_ticket(&tickets[0], now()), None);
        assert_eq!(auth.consume_ws_ticket(&tickets[1], now()), Some(id));
    }

    #[test]
    fn failed_auth_write_leaves_the_pairing_code_usable_for_a_retry() {
        let (dir, mut auth) = store();
        let pairing = auth.create_pairing(BASE_URL, now()).unwrap();
        let path = dir.path().join("auth.json");
        let backup = dir.path().join("auth.backup");
        fs::rename(&path, &backup).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(matches!(
            auth.verify_login(&pairing.code, "Phone", CLIENT, now()),
            Err(AuthError::Storage(_))
        ));
        assert!(auth.sessions(now(), |_| false).is_empty());

        fs::remove_dir(&path).unwrap();
        fs::rename(&backup, &path).unwrap();
        assert!(auth
            .verify_login(&pairing.code, "Phone", CLIENT, now())
            .is_ok());
    }

    #[test]
    fn network_probe_uses_ssh_hint_or_detected_host_and_the_active_port() {
        let config = RemoteWebConfig {
            ssh_host_hint: "  desktop-alias  ".into(),
            ..Default::default()
        };
        let network = detect_network_info(&config, Some(4800));
        assert_eq!(
            network.ssh_command,
            "ssh -N -L 4800:127.0.0.1:4800 desktop-alias"
        );
        assert_eq!(network.local_url, "http://127.0.0.1:4800");
        for ip in network.lan_ips.iter().chain(&network.tailscale_ips) {
            assert!(network.lan_urls.contains(&format!("http://{ip}:4800")));
        }

        let auto = detect_network_info(&RemoteWebConfig::default(), None);
        let host = if auto.hostname.is_empty() {
            auto.lan_ips
                .first()
                .or_else(|| auto.tailscale_ips.first())
                .map_or("localhost", String::as_str)
        } else {
            &auto.hostname
        };
        assert!(auto
            .ssh_command
            .starts_with("ssh -N -L 3773:127.0.0.1:3773 "));
        assert!(auto.ssh_command.contains(host));
        if !auto.username.is_empty() {
            assert!(auto.ssh_command.contains(&format!("{}@", auto.username)));
        }
    }

    #[test]
    fn caps_login_failure_tracking_entries_by_evicting_expired_then_oldest() {
        let (_dir, mut auth) = store();
        let base = now();
        let make_ip = |index: usize| {
            let a = ((index >> 8) & 0xff) as u8;
            let b = (index & 0xff) as u8;
            IpAddr::V4(Ipv4Addr::new(10, 0, a, b))
        };

        // Insert MAX_LOGIN_FAILURE_ENTRIES distinct IPs within the active window.
        for i in 0..MAX_LOGIN_FAILURE_ENTRIES {
            assert_eq!(
                auth.verify_login(
                    "wrong",
                    "Probe",
                    make_ip(i),
                    base + TimeDelta::milliseconds(i as i64),
                ),
                Err(AuthError::InvalidCredential)
            );
        }
        assert_eq!(auth.login_failures.len(), MAX_LOGIN_FAILURE_ENTRIES);

        // One more distinct IP inside the window evicts the oldest entry (index 0) and stays capped.
        let extra = make_ip(MAX_LOGIN_FAILURE_ENTRIES);
        assert_eq!(
            auth.verify_login("wrong", "Probe", extra, base + TimeDelta::seconds(30)),
            Err(AuthError::InvalidCredential)
        );
        assert_eq!(auth.login_failures.len(), MAX_LOGIN_FAILURE_ENTRIES);
        assert!(!auth.login_failures.contains_key(&make_ip(0)));
        assert!(auth.login_failures.contains_key(&extra));

        // After the window expires, expired entries are evicted first before accepting new entries.
        let after_window = base + TimeDelta::seconds(120);
        assert_eq!(
            auth.verify_login("wrong", "Probe", make_ip(0), after_window),
            Err(AuthError::InvalidCredential)
        );
        assert_eq!(auth.login_failures.len(), 1);
    }
}
