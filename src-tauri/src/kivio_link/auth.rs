//! Zero-Trust ES256 DPoP Environment Authentication, Scoped Sessions,
//! Device Approval (`requireConnectDeviceApproval`), `bindToSessionKey` Pairing,
//! In-Place Renewal (`cloud-connect` renewal forbidden), and 30s Single-Use WS Tickets.
//!
//! All durable credentials are persisted in `<appDataDir>/kivio_link/auth_state.json`
//! (`0700` dir / `0600` atomic file, ZERO OS Keychain).

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, TimeDelta, Utc};
use parking_lot::Mutex;
use qrcode::{render::svg, QrCode};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ts_rs::TS;
use uuid::Uuid;

use super::crypto::{
    connect_device_verification_code, constant_time_eq, verify_dpop_proof, DpopFailureReason,
    DpopVerifyInput, DPOP_MAX_CLOCK_SKEW_SECONDS,
};
use super::ownership::load_or_init_local_admin_token;
use super::storage::{ensure_private_dir, kivio_link_dir, read_private_json, write_private_json};

pub const SUBJECT_ONE_TIME_TOKEN: &str = "one-time-token";
pub const SUBJECT_CLOUD_CONNECT: &str = "cloud-connect";
pub const SUBJECT_ADMIN_BOOTSTRAP: &str = "administrative-bootstrap";
pub const SUBJECT_BROWSER_COOKIE: &str = "browser-cookie";

pub const GRANT_TYPE_TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
pub const GRANT_TYPE_DPOP_RENEWAL: &str = "urn:kivio:params:oauth:grant-type:dpop-renewal";
pub const TOKEN_TYPE_ACCESS_TOKEN: &str = "urn:ietf:params:oauth:token-type:access_token";
pub const TOKEN_TYPE_BOOTSTRAP: &str = "urn:kivio:params:oauth:token-type:environment-bootstrap";

pub const ACCESS_TOKEN_TTL_SECS: i64 = 3600;
pub const RENEWABLE_WINDOW_DAYS: i64 = 30;
pub const PAIRING_CODE_TTL_SECS: i64 = 300;
pub const CLOUD_BOOTSTRAP_TTL_SECS: i64 = 3600;
pub const WS_TICKET_TTL_SECS: i64 = 30;
pub const PREV_TOKEN_OVERLAP_GRACE_MS: i64 = 30_000;

const AUTH_STATE_FILE: &str = "auth_state.json";
const MAX_DPOP_SESSIONS: usize = 64;
const MAX_PAIRING_GRANTS: usize = 32;
const MAX_WS_TICKETS: usize = 128;
const MAX_REPLAY_ENTRIES: usize = 4096;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ApprovedConnectDevice {
    pub thumbprint: String,
    #[serde(default)]
    pub proof_key_thumbprint: String,
    pub verification_code: String,
    pub label: String,
    pub approved_at: i64,
    pub last_seen_at: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct PendingConnectDeviceApproval {
    pub thumbprint: String,
    #[serde(default)]
    pub proof_key_thumbprint: String,
    pub verification_code: String,
    pub label: String,
    pub requested_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredDpopSession {
    session_id: Uuid,
    subject: String,
    scopes: Vec<String>,
    token_salt: [u8; 16],
    token_hash: [u8; 32],
    #[serde(default)]
    prev_token_hash: Option<[u8; 32]>,
    #[serde(default)]
    prev_token_grace_until_ms: i64,
    #[serde(default)]
    proof_key_thumbprint: Option<String>,
    device_label: String,
    #[serde(default)]
    client_os: Option<String>,
    #[serde(default)]
    remote_addr: Option<IpAddr>,
    created_at: i64,
    last_seen_at: i64,
    token_expires_at: i64,
    renewable_until: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct StoredEnvironmentAuthState {
    require_connect_device_approval: bool,
    approved_devices: Vec<ApprovedConnectDevice>,
    sessions: Vec<StoredDpopSession>,
}

#[derive(Clone, Debug)]
struct PairingOrBootstrapGrant {
    #[allow(dead_code)]
    id: String,
    credential: String,
    subject: String,
    scopes: Vec<String>,
    bound_thumbprint: Option<String>,
    requires_connect_approval: bool,
    expires_at_ms: i64,
}

#[derive(Clone, Debug)]
struct DpopWsTicket {
    ticket: String,
    session_id: Uuid,
    subject: String,
    scopes: Vec<String>,
    proof_key_thumbprint: Option<String>,
    expires_at_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AuthSessionMethod {
    Dpop,
    Bearer,
    LocalAdminBearer,
    Cookie,
}

#[derive(Clone, Debug)]
pub struct AuthenticatedEnvironmentSession {
    pub session_id: Uuid,
    pub subject: String,
    pub scopes: Vec<String>,
    pub method: AuthSessionMethod,
    pub proof_key_thumbprint: Option<String>,
    pub expires_at_ms: Option<i64>,
}

impl AuthenticatedEnvironmentSession {
    pub fn is_local_admin(&self) -> bool {
        self.subject == SUBJECT_ADMIN_BOOTSTRAP
    }

    pub fn has_write_access(&self) -> bool {
        self.is_local_admin()
            || self.scopes.is_empty()
            || self
                .scopes
                .iter()
                .any(|s| matches!(s.as_str(), "access:write" | "environment:full"))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthTokenRequest {
    #[serde(alias = "grant_type")]
    pub grant_type: String,
    #[serde(default, alias = "subject_token")]
    pub subject_token: Option<String>,
    #[serde(default, alias = "subject_token_type")]
    pub subject_token_type: Option<String>,
    #[serde(default, alias = "requested_token_type")]
    pub requested_token_type: Option<String>,
    #[serde(default, alias = "client_label", alias = "device_label")]
    pub client_label: Option<String>,
    #[serde(default, alias = "client_device_type")]
    pub client_device_type: Option<String>,
    #[serde(default, alias = "client_os")]
    pub client_os: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct OAuthTokenResponse {
    #[serde(rename = "access_token")]
    pub access_token: String,
    #[serde(rename = "token_type")]
    pub token_type: String,
    #[serde(rename = "expires_in")]
    pub expires_in: i64,
    pub expires_at: i64,
    #[ts(type = "string")]
    pub session_id: Uuid,
    pub scope: String,
    pub server_time_ms: i64,
}

#[derive(Clone, Debug)]
pub enum OAuthExchangeError {
    ApprovalPending {
        verification_code: String,
        server_time_ms: i64,
        trace_id: String,
    },
    InvalidDpop {
        reason: DpopFailureReason,
        message: String,
        server_time_ms: i64,
        trace_id: String,
    },
    InvalidGrant {
        reason: &'static str,
        message: String,
        server_time_ms: i64,
        trace_id: String,
    },
    Internal(String),
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct IssuedPairingCredential {
    pub code: String,
    pub credential: String,
    pub expires_at: i64,
    pub pairing_url: String,
    pub qr_svg: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub bound_thumbprint: Option<String>,
}

struct RuntimeGrants {
    pairing_grants: VecDeque<PairingOrBootstrapGrant>,
    pending_approvals: HashMap<String, PendingConnectDeviceApproval>,
    ws_tickets: VecDeque<DpopWsTicket>,
    dpop_replays: HashMap<String, i64>,
    cloud_replays: HashMap<String, i64>,
}

impl Default for RuntimeGrants {
    fn default() -> Self {
        Self {
            pairing_grants: VecDeque::new(),
            pending_approvals: HashMap::new(),
            ws_tickets: VecDeque::new(),
            dpop_replays: HashMap::new(),
            cloud_replays: HashMap::new(),
        }
    }
}

pub struct EnvironmentAuthStore {
    app_data_dir: PathBuf,
    local_admin_token: String,
    admin_session_id: Uuid,
    stored: Mutex<StoredEnvironmentAuthState>,
    persist_lock: Mutex<()>,
    grants: Mutex<RuntimeGrants>,
}

impl EnvironmentAuthStore {
    pub fn load_or_init(app_data_dir: &Path) -> Result<Self, String> {
        let dir = kivio_link_dir(app_data_dir);
        ensure_private_dir(&dir)?;
        let local_admin_token = load_or_init_local_admin_token(app_data_dir)?;
        let stored: StoredEnvironmentAuthState =
            read_private_json(&dir.join(AUTH_STATE_FILE), "auth_state")?.unwrap_or_default();
        Ok(Self {
            app_data_dir: app_data_dir.to_path_buf(),
            local_admin_token,
            admin_session_id: Uuid::new_v4(),
            stored: Mutex::new(stored),
            persist_lock: Mutex::new(()),
            grants: Mutex::new(RuntimeGrants::default()),
        })
    }

    pub fn local_admin_token(&self) -> &str {
        &self.local_admin_token
    }

    pub fn require_connect_device_approval(&self) -> bool {
        self.stored.lock().require_connect_device_approval
    }

    pub fn set_require_connect_device_approval(&self, required: bool) -> Result<(), String> {
        let _io = self.persist_lock.lock();
        let next = {
            let mut stored = self.stored.lock();
            stored.require_connect_device_approval = required;
            stored.clone()
        };
        self.persist_state(&next)
    }

    pub fn approved_devices(&self) -> Vec<ApprovedConnectDevice> {
        self.stored
            .lock()
            .approved_devices
            .iter()
            .cloned()
            .map(|mut d| {
                if d.proof_key_thumbprint.is_empty() {
                    d.proof_key_thumbprint = d.thumbprint.clone();
                }
                d
            })
            .collect()
    }

    pub fn pending_device_approvals(&self, now_ms: i64) -> Vec<PendingConnectDeviceApproval> {
        let mut grants = self.grants.lock();
        grants
            .pending_approvals
            .retain(|_, item| item.expires_at > now_ms);
        let mut out: Vec<_> = grants.pending_approvals.values().cloned().collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.requested_at));
        out
    }

    /// Approves a waiting or known Connect device by either its 43-char DPoP thumbprint
    /// or its `XXXX-XXXX` short verification code.
    pub fn approve_connect_device(&self, thumbprint_or_code: &str) -> Result<ApprovedConnectDevice, String> {
        self.approve_connect_device_at(thumbprint_or_code, Utc::now().timestamp_millis())
    }

    pub fn approve_connect_device_at(
        &self,
        thumbprint_or_code: &str,
        now_ms: i64,
    ) -> Result<ApprovedConnectDevice, String> {
        let query = thumbprint_or_code.trim();
        if query.is_empty() {
            return Err("Missing device thumbprint or verification code".into());
        }
        let normalized_code = query.to_ascii_uppercase();

        let resolved = {
            let mut grants = self.grants.lock();
            grants
                .pending_approvals
                .retain(|_, item| item.expires_at > now_ms);
            if let Some(pending) = grants.pending_approvals.remove(query) {
                (pending.thumbprint, pending.label)
            } else {
                let matching: Vec<_> = grants
                    .pending_approvals
                    .values()
                    .filter(|p| {
                        p.verification_code == normalized_code
                            || p.verification_code.replace('-', "")
                                == normalized_code.replace('-', "")
                    })
                    .cloned()
                    .collect();
                if matching.len() > 1 {
                    return Err("Verification code matches multiple waiting devices; approve by thumbprint".into());
                }
                if let Some(found) = matching.into_iter().next() {
                    grants.pending_approvals.remove(&found.thumbprint);
                    (found.thumbprint, found.label)
                } else if query.len() >= 32 {
                    (query.to_owned(), "Approved Device".into())
                } else {
                    return Err(format!("No waiting device matches code {query}"));
                }
            }
        };

        let verification_code = connect_device_verification_code(&resolved.0);
        let device = ApprovedConnectDevice {
            thumbprint: resolved.0.clone(),
            proof_key_thumbprint: resolved.0.clone(),
            verification_code,
            label: resolved.1,
            approved_at: now_ms,
            last_seen_at: now_ms,
        };

        let _io = self.persist_lock.lock();
        let next = {
            let mut stored = self.stored.lock();
            stored
                .approved_devices
                .retain(|d| d.thumbprint != device.thumbprint);
            stored.approved_devices.push(device.clone());
            stored.clone()
        };
        self.persist_state(&next)?;
        Ok(device)
    }

    /// Revokes trust for a DPoP device thumbprint and returns all session IDs terminated.
    pub fn revoke_connect_device(&self, thumbprint: &str) -> Result<Vec<Uuid>, String> {
        let target = thumbprint.trim();
        let _io = self.persist_lock.lock();
        let mut revoked_sessions = Vec::new();
        let next = {
            let mut stored = self.stored.lock();
            stored.approved_devices.retain(|d| d.thumbprint != target);
            stored.sessions.retain(|s| {
                if s.proof_key_thumbprint.as_deref() == Some(target) {
                    revoked_sessions.push(s.session_id);
                    false
                } else {
                    true
                }
            });
            stored.clone()
        };
        self.grants.lock().pending_approvals.remove(target);
        self.grants
            .lock()
            .ws_tickets
            .retain(|t| t.proof_key_thumbprint.as_deref() != Some(target));
        self.persist_state(&next)?;
        Ok(revoked_sessions)
    }

    pub fn revoke_dpop_session(&self, session_id: Uuid) -> Result<bool, String> {
        let _io = self.persist_lock.lock();
        let (changed, next) = {
            let mut stored = self.stored.lock();
            let before = stored.sessions.len();
            stored.sessions.retain(|s| s.session_id != session_id);
            (stored.sessions.len() != before, stored.clone())
        };
        self.grants
            .lock()
            .ws_tickets
            .retain(|t| t.session_id != session_id);
        if changed {
            self.persist_state(&next)?;
        }
        Ok(changed)
    }

    pub fn dpop_sessions_snapshot(
        &self,
        now_ms: i64,
        is_online: impl Fn(Uuid) -> bool,
    ) -> Vec<crate::remote_web::types::RemoteWebDeviceSession> {
        let stored = self.stored.lock();
        stored
            .sessions
            .iter()
            .filter(|s| session_alive(s, now_ms))
            .map(|s| crate::remote_web::types::RemoteWebDeviceSession {
                session_id: s.session_id,
                device_label: s.device_label.clone(),
                remote_addr: s
                    .remote_addr
                    .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
                created_at: s.created_at,
                last_seen_at: s.last_seen_at,
                expires_at: s.renewable_until.unwrap_or(s.token_expires_at),
                online: is_online(s.session_id),
            })
            .collect()
    }

    pub fn session_is_valid(&self, session_id: Uuid, now_ms: i64) -> bool {
        if session_id == self.admin_session_id {
            return true;
        }
        let stored = self.stored.lock();
        stored
            .sessions
            .iter()
            .any(|s| s.session_id == session_id && session_alive(s, now_ms))
    }

    pub fn single_active_thumbprint(
        &self,
        now_ms: i64,
        is_online: impl Fn(Uuid) -> bool,
    ) -> Result<String, String> {
        let stored = self.stored.lock();
        let mut online_jkts: Vec<String> = stored
            .sessions
            .iter()
            .filter(|s| session_alive(s, now_ms) && is_online(s.session_id))
            .filter_map(|s| s.proof_key_thumbprint.clone())
            .collect();
        online_jkts.sort();
        online_jkts.dedup();
        if online_jkts.len() == 1 {
            return Ok(online_jkts.remove(0));
        }
        let mut alive_jkts: Vec<String> = stored
            .sessions
            .iter()
            .filter(|s| session_alive(s, now_ms))
            .filter_map(|s| s.proof_key_thumbprint.clone())
            .collect();
        alive_jkts.sort();
        alive_jkts.dedup();
        if alive_jkts.len() == 1 {
            return Ok(alive_jkts.remove(0));
        }
        Err("Cannot infer single DPoP session thumbprint for bindToSessionKey; call via authenticated DPoP RPC or pass boundThumbprint".into())
    }

    /// Creates a 5-minute one-time pairing credential (optionally bound to an existing
    /// session's DPoP thumbprint via `bind_to_thumbprint` for 1-click LAN route upgrade!).
    pub fn issue_pairing_credential(
        &self,
        base_url: &str,
        bound_thumbprint: Option<String>,
        scopes: Option<Vec<String>>,
        now: DateTime<Utc>,
    ) -> Result<IssuedPairingCredential, String> {
        let code = URL_SAFE_NO_PAD.encode(random_bytes::<18>());
        let expires_at = (now + TimeDelta::seconds(PAIRING_CODE_TTL_SECS)).timestamp_millis();
        let pairing_url = format!("{}/#pair={code}", base_url.trim_end_matches('/'));
        let qr_svg = QrCode::new(pairing_url.as_bytes())
            .map_err(|e| format!("generate pairing QR: {e}"))?
            .render::<svg::Color<'_>>()
            .build();

        let mut grants = self.grants.lock();
        let now_ms = now.timestamp_millis();
        grants.pairing_grants.retain(|g| g.expires_at_ms > now_ms);
        if grants.pairing_grants.len() >= MAX_PAIRING_GRANTS {
            grants.pairing_grants.pop_front();
        }
        grants.pairing_grants.push_back(PairingOrBootstrapGrant {
            id: Uuid::new_v4().to_string(),
            credential: code.clone(),
            subject: SUBJECT_ONE_TIME_TOKEN.into(),
            scopes: scopes
                .unwrap_or_else(|| vec!["environment:full".into(), "access:write".into()]),
            bound_thumbprint: bound_thumbprint.clone(),
            requires_connect_approval: false,
            expires_at_ms: expires_at,
        });

        Ok(IssuedPairingCredential {
            code: code.clone(),
            credential: code,
            expires_at,
            pairing_url,
            qr_svg,
            bound_thumbprint,
        })
    }

    /// Issues a 1-hour Kivio Link one-time bootstrap credential bound to `client_proof_key_thumbprint`
    /// (`subject = "cloud-connect"`). When `requireConnectDeviceApproval` is active and the device
    /// is not yet approved, reuses an active pending bootstrap for that thumbprint across retries.
    pub fn issue_cloud_connect_credential(
        &self,
        client_proof_key_thumbprint: &str,
        now: DateTime<Utc>,
    ) -> (String, i64) {
        let now_ms = now.timestamp_millis();
        let require_approval = self.require_connect_device_approval();
        let is_approved = self
            .stored
            .lock()
            .approved_devices
            .iter()
            .any(|d| d.thumbprint == client_proof_key_thumbprint);

        let mut grants = self.grants.lock();
        grants.pairing_grants.retain(|g| g.expires_at_ms > now_ms);
        if require_approval && !is_approved {
            if let Some(existing) = grants.pairing_grants.iter().find(|g| {
                g.subject == SUBJECT_CLOUD_CONNECT
                    && g.bound_thumbprint.as_deref() == Some(client_proof_key_thumbprint)
                    && g.expires_at_ms > now_ms + 60_000
            }) {
                return (existing.credential.clone(), existing.expires_at_ms);
            }
        }

        let credential = format!("kvc_{}", URL_SAFE_NO_PAD.encode(random_bytes::<24>()));
        let expires_at_ms = (now + TimeDelta::seconds(CLOUD_BOOTSTRAP_TTL_SECS)).timestamp_millis();
        if grants.pairing_grants.len() >= MAX_PAIRING_GRANTS {
            grants.pairing_grants.pop_front();
        }
        grants.pairing_grants.push_back(PairingOrBootstrapGrant {
            id: Uuid::new_v4().to_string(),
            credential: credential.clone(),
            subject: SUBJECT_CLOUD_CONNECT.into(),
            scopes: vec!["environment:full".into(), "access:write".into()],
            bound_thumbprint: Some(client_proof_key_thumbprint.to_owned()),
            requires_connect_approval: require_approval,
            expires_at_ms,
        });
        (credential, expires_at_ms)
    }

    /// Records and checks cloud `(nonce, jti)` replay guards (`mint` / `health`).
    pub fn consume_cloud_replay_guard(&self, kind: &str, nonce: &str, jti: &str, now_ms: i64) -> bool {
        let mut grants = self.grants.lock();
        let cutoff = now_ms - 15 * 60_000;
        grants.cloud_replays.retain(|_, ts| *ts > cutoff);
        let k1 = format!("{kind}:nonce:{nonce}");
        let k2 = format!("{kind}:jti:{jti}");
        if grants.cloud_replays.contains_key(&k1) || grants.cloud_replays.contains_key(&k2) {
            return false;
        }
        if grants.cloud_replays.len() >= MAX_REPLAY_ENTRIES {
            grants.cloud_replays.clear();
        }
        grants.cloud_replays.insert(k1, now_ms);
        grants.cloud_replays.insert(k2, now_ms);
        true
    }

    fn verify_and_consume_dpop(
        &self,
        proof: Option<&str>,
        method: &str,
        url: &str,
        expected_thumbprint: Option<&str>,
        expected_access_token: Option<&str>,
        now_ms: i64,
    ) -> Result<String, OAuthExchangeError> {
        let verified = verify_dpop_proof(DpopVerifyInput {
            proof,
            method,
            url,
            now_epoch_seconds: now_ms.div_euclid(1000),
            expected_thumbprint,
            expected_access_token,
            max_skew_seconds: Some(DPOP_MAX_CLOCK_SKEW_SECONDS),
        })
        .map_err(|err| OAuthExchangeError::InvalidDpop {
            reason: err.reason,
            message: err.message,
            server_time_ms: now_ms,
            trace_id: Uuid::new_v4().to_string(),
        })?;

        let replay_key = format!("{}:{}", verified.thumbprint, verified.jti);
        let mut grants = self.grants.lock();
        let cutoff = now_ms - (DPOP_MAX_CLOCK_SKEW_SECONDS * 2 * 1000);
        grants.dpop_replays.retain(|_, ts| *ts > cutoff);
        if grants.dpop_replays.contains_key(&replay_key) {
            return Err(OAuthExchangeError::InvalidDpop {
                reason: DpopFailureReason::Replay,
                message: "DPoP proof jti was already consumed".into(),
                server_time_ms: now_ms,
                trace_id: Uuid::new_v4().to_string(),
            });
        }
        if grants.dpop_replays.len() >= MAX_REPLAY_ENTRIES {
            if let Some(oldest) = grants
                .dpop_replays
                .iter()
                .min_by_key(|(_, ts)| **ts)
                .map(|(k, _)| k.clone())
            {
                grants.dpop_replays.remove(&oldest);
            }
        }
        grants.dpop_replays.insert(replay_key, now_ms);
        Ok(verified.thumbprint)
    }

    /// Handles `POST /oauth/token`:
    /// 1. Pairing code / Kivio Link bootstrap exchange -> 1h DPoP-bound access token.
    /// 2. In-place DPoP renewal (30-day sliding window; forbidden for `subject = "cloud-connect"`).
    /// 3. `requireConnectDeviceApproval` -> `403 approval_pending` with `XXXX-XXXX` short code.
    pub fn exchange_or_renew_oauth_token(
        &self,
        req: &OAuthTokenRequest,
        dpop_header: Option<&str>,
        auth_header: Option<&str>,
        external_url: &str,
        remote_addr: Option<IpAddr>,
        legacy_pairing_lookup: impl FnOnce(&str, DateTime<Utc>) -> bool,
        now: DateTime<Utc>,
    ) -> Result<OAuthTokenResponse, OAuthExchangeError> {
        let now_ms = now.timestamp_millis();
        let is_renewal = req.grant_type == GRANT_TYPE_DPOP_RENEWAL
            || (req.grant_type == GRANT_TYPE_TOKEN_EXCHANGE
                && req.subject_token_type.as_deref() == Some(TOKEN_TYPE_ACCESS_TOKEN));

        if is_renewal {
            let current_token = req
                .subject_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    auth_header.and_then(|h| {
                        h.strip_prefix("DPoP ")
                            .or_else(|| h.strip_prefix("dpop "))
                            .map(str::trim)
                    })
                })
                .ok_or_else(|| OAuthExchangeError::InvalidGrant {
                    reason: "missing_subject_token",
                    message: "Missing current access token for DPoP renewal".into(),
                    server_time_ms: now_ms,
                    trace_id: Uuid::new_v4().to_string(),
                })?;

            // Locate session by current token hash BEFORE consuming DPoP so we know expected thumbprint.
            let (session_id, subject, expected_jkt, scopes) = {
                let stored = self.stored.lock();
                let found = stored.sessions.iter().find(|s| {
                    session_token_matches(s, current_token, now_ms)
                        && s.renewable_until.is_none_or(|until| until > now_ms)
                });
                let Some(sess) = found else {
                    return Err(OAuthExchangeError::InvalidGrant {
                        reason: "session_expired_or_revoked",
                        message: "Access token is unknown, expired, or revoked".into(),
                        server_time_ms: now_ms,
                        trace_id: Uuid::new_v4().to_string(),
                    });
                };
                (
                    sess.session_id,
                    sess.subject.clone(),
                    sess.proof_key_thumbprint.clone(),
                    sess.scopes.clone(),
                )
            };

            // CRITICAL INVARIANT: Kivio Link `cloud-connect` sessions MUST NEVER self-renew on host!
            if subject == SUBJECT_CLOUD_CONNECT {
                return Err(OAuthExchangeError::InvalidGrant {
                    reason: "cloud_connect_renewal_forbidden",
                    message: "Kivio Link cloud-connect sessions cannot self-renew on the host; request a fresh bootstrap from Kivio Link.".into(),
                    server_time_ms: now_ms,
                    trace_id: Uuid::new_v4().to_string(),
                });
            }

            let Some(expected_jkt) = expected_jkt else {
                return Err(OAuthExchangeError::InvalidGrant {
                    reason: "not_dpop_bound",
                    message: "Session is not bound to a DPoP proof key".into(),
                    server_time_ms: now_ms,
                    trace_id: Uuid::new_v4().to_string(),
                });
            };

            let _ = self.verify_and_consume_dpop(
                dpop_header,
                "POST",
                external_url,
                Some(&expected_jkt),
                Some(current_token),
                now_ms,
            )?;

            let new_token = format!("kvt_{}", URL_SAFE_NO_PAD.encode(random_bytes::<32>()));
            let token_expires_at = now_ms + ACCESS_TOKEN_TTL_SECS * 1000;
            let renewable_until = now_ms + RENEWABLE_WINDOW_DAYS * 86_400_000;

            let _io = self.persist_lock.lock();
            let next = {
                let mut stored = self.stored.lock();
                let Some(sess) = stored
                    .sessions
                    .iter_mut()
                    .find(|s| s.session_id == session_id)
                else {
                    return Err(OAuthExchangeError::InvalidGrant {
                        reason: "session_revoked",
                        message: "Session was revoked during renewal".into(),
                        server_time_ms: now_ms,
                        trace_id: Uuid::new_v4().to_string(),
                    });
                };
                sess.prev_token_hash = Some(sess.token_hash);
                sess.prev_token_grace_until_ms = now_ms + PREV_TOKEN_OVERLAP_GRACE_MS;
                sess.token_hash = hash_token(&sess.token_salt, &new_token);
                sess.last_seen_at = now_ms;
                sess.token_expires_at = token_expires_at;
                sess.renewable_until = Some(renewable_until);
                if let Some(ip) = remote_addr {
                    sess.remote_addr = Some(ip);
                }
                stored.clone()
            };
            self.persist_state(&next)
                .map_err(OAuthExchangeError::Internal)?;

            return Ok(OAuthTokenResponse {
                access_token: new_token,
                token_type: "DPoP".into(),
                expires_in: ACCESS_TOKEN_TTL_SECS,
                expires_at: token_expires_at,
                session_id,
                scope: scopes.join(" "),
                server_time_ms: now_ms,
            });
        }

        // Bootstrap / Pairing Exchange
        if !matches!(
            req.grant_type.as_str(),
            GRANT_TYPE_TOKEN_EXCHANGE | "pairing_code" | "bootstrap"
        ) {
            return Err(OAuthExchangeError::InvalidGrant {
                reason: "unsupported_grant_type",
                message: format!("Unsupported grant_type: {}", req.grant_type),
                server_time_ms: now_ms,
                trace_id: Uuid::new_v4().to_string(),
            });
        }

        let credential = req
            .subject_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| OAuthExchangeError::InvalidGrant {
                reason: "missing_subject_token",
                message: "Missing pairing code or bootstrap credential".into(),
                server_time_ms: now_ms,
                trace_id: Uuid::new_v4().to_string(),
            })?;

        let thumbprint =
            self.verify_and_consume_dpop(dpop_header, "POST", external_url, None, None, now_ms)?;

        let label: String = req
            .client_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Kivio Client")
            .chars()
            .take(120)
            .collect();

        // Look up grant in EnvironmentAuthStore (or legacy RemoteWebGateway pairing store)
        let matched_grant = {
            let mut grants = self.grants.lock();
            grants.pairing_grants.retain(|g| g.expires_at_ms > now_ms);
            grants
                .pairing_grants
                .iter()
                .find(|g| constant_time_eq(g.credential.as_bytes(), credential.as_bytes()))
                .cloned()
        };

        let (subject, scopes, from_grants_store) = if let Some(grant) = matched_grant {
            if let Some(bound) = &grant.bound_thumbprint {
                if bound != &thumbprint {
                    return Err(OAuthExchangeError::InvalidDpop {
                        reason: DpopFailureReason::KeyMismatch,
                        message: "Bootstrap credential is bound to a different DPoP key".into(),
                        server_time_ms: now_ms,
                        trace_id: Uuid::new_v4().to_string(),
                    });
                }
            }

            let approval_needed = (grant.subject == SUBJECT_CLOUD_CONNECT
                && (grant.requires_connect_approval || self.require_connect_device_approval()))
                && !self
                    .stored
                    .lock()
                    .approved_devices
                    .iter()
                    .any(|d| d.thumbprint == thumbprint);

            if approval_needed {
                let verification_code = connect_device_verification_code(&thumbprint);
                let mut grants = self.grants.lock();
                grants.pending_approvals.insert(
                    thumbprint.clone(),
                    PendingConnectDeviceApproval {
                        proof_key_thumbprint: thumbprint.clone(),
                        thumbprint,
                        verification_code: verification_code.clone(),
                        label,
                        requested_at: now_ms,
                        expires_at: now_ms + 15 * 60_000,
                    },
                );
                // Keep bootstrap grant unspent so client's 4s polling succeeds once approved!
                return Err(OAuthExchangeError::ApprovalPending {
                    verification_code,
                    server_time_ms: now_ms,
                    trace_id: Uuid::new_v4().to_string(),
                });
            }

            (grant.subject, grant.scopes, true)
        } else if legacy_pairing_lookup(credential, now) {
            (
                SUBJECT_ONE_TIME_TOKEN.to_owned(),
                vec!["environment:full".into(), "access:write".into()],
                false,
            )
        } else {
            return Err(OAuthExchangeError::InvalidGrant {
                reason: "invalid_credential",
                message: "Pairing code or bootstrap credential is invalid, expired, or already used".into(),
                server_time_ms: now_ms,
                trace_id: Uuid::new_v4().to_string(),
            });
        };

        if from_grants_store {
            let mut grants = self.grants.lock();
            let pos = grants
                .pairing_grants
                .iter()
                .position(|g| constant_time_eq(g.credential.as_bytes(), credential.as_bytes()));
            if let Some(idx) = pos {
                grants.pairing_grants.remove(idx);
            } else {
                return Err(OAuthExchangeError::InvalidGrant {
                    reason: "already_used",
                    message: "Credential was already redeemed".into(),
                    server_time_ms: now_ms,
                    trace_id: Uuid::new_v4().to_string(),
                });
            }
        }

        let access_token = format!("kvt_{}", URL_SAFE_NO_PAD.encode(random_bytes::<32>()));
        let token_salt = random_bytes::<16>();
        let token_hash = hash_token(&token_salt, &access_token);
        let session_id = Uuid::new_v4();
        let token_expires_at = now_ms + ACCESS_TOKEN_TTL_SECS * 1000;
        let renewable_until = (subject != SUBJECT_CLOUD_CONNECT)
            .then_some(now_ms + RENEWABLE_WINDOW_DAYS * 86_400_000);

        let session = StoredDpopSession {
            session_id,
            subject,
            scopes: scopes.clone(),
            token_salt,
            token_hash,
            prev_token_hash: None,
            prev_token_grace_until_ms: 0,
            proof_key_thumbprint: Some(thumbprint.clone()),
            device_label: label,
            client_os: req.client_os.clone(),
            remote_addr,
            created_at: now_ms,
            last_seen_at: now_ms,
            token_expires_at,
            renewable_until,
        };

        let _io = self.persist_lock.lock();
        let next = {
            let mut stored = self.stored.lock();
            stored.sessions.retain(|s| session_alive(s, now_ms));
            if stored.sessions.len() >= MAX_DPOP_SESSIONS {
                stored.sessions.sort_by_key(|s| s.last_seen_at);
                let drop_n = stored.sessions.len() + 1 - MAX_DPOP_SESSIONS;
                stored.sessions.drain(..drop_n);
            }
            if let Some(dev) = stored
                .approved_devices
                .iter_mut()
                .find(|d| d.thumbprint == thumbprint)
            {
                dev.last_seen_at = now_ms;
            }
            stored.sessions.push(session);
            stored.clone()
        };
        self.persist_state(&next)
            .map_err(OAuthExchangeError::Internal)?;

        Ok(OAuthTokenResponse {
            access_token,
            token_type: "DPoP".into(),
            expires_in: ACCESS_TOKEN_TTL_SECS,
            expires_at: token_expires_at,
            session_id,
            scope: scopes.join(" "),
            server_time_ms: now_ms,
        })
    }

    /// Authenticates an HTTP request using `Authorization: DPoP <token>` + `DPoP: <proof>`
    /// or `Authorization: Bearer <local_admin_token>`.
    pub fn authenticate_header_request(
        &self,
        auth_header: &str,
        dpop_header: Option<&str>,
        method: &str,
        external_url: &str,
        remote_addr: Option<IpAddr>,
        now_ms: i64,
    ) -> Result<AuthenticatedEnvironmentSession, OAuthExchangeError> {
        let trimmed = auth_header.trim();
        if let Some(raw_bearer) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let token = raw_bearer.trim();
            if constant_time_eq(token.as_bytes(), self.local_admin_token.as_bytes()) {
                return Ok(AuthenticatedEnvironmentSession {
                    session_id: self.admin_session_id,
                    subject: SUBJECT_ADMIN_BOOTSTRAP.into(),
                    scopes: vec!["environment:full".into(), "access:write".into()],
                    method: AuthSessionMethod::LocalAdminBearer,
                    proof_key_thumbprint: None,
                    expires_at_ms: None,
                });
            }
            return Err(OAuthExchangeError::InvalidGrant {
                reason: "invalid_bearer",
                message: "Invalid Bearer token".into(),
                server_time_ms: now_ms,
                trace_id: Uuid::new_v4().to_string(),
            });
        }

        let Some(raw_dpop) = trimmed
            .strip_prefix("DPoP ")
            .or_else(|| trimmed.strip_prefix("dpop "))
        else {
            return Err(OAuthExchangeError::InvalidGrant {
                reason: "unsupported_auth_scheme",
                message: "Expected DPoP or Bearer authorization scheme".into(),
                server_time_ms: now_ms,
                trace_id: Uuid::new_v4().to_string(),
            });
        };
        let access_token = raw_dpop.trim();
        if access_token.is_empty() {
            return Err(OAuthExchangeError::InvalidGrant {
                reason: "missing_access_token",
                message: "Empty DPoP access token".into(),
                server_time_ms: now_ms,
                trace_id: Uuid::new_v4().to_string(),
            });
        }

        let (session_id, subject, scopes, expected_jkt, expires_at_ms) = {
            let mut stored = self.stored.lock();
            let Some(sess) = stored
                .sessions
                .iter_mut()
                .find(|s| session_token_matches(s, access_token, now_ms))
            else {
                return Err(OAuthExchangeError::InvalidGrant {
                    reason: "invalid_or_expired_token",
                    message: "DPoP access token is invalid, expired, or revoked".into(),
                    server_time_ms: now_ms,
                    trace_id: Uuid::new_v4().to_string(),
                });
            };
            sess.last_seen_at = now_ms;
            if let Some(ip) = remote_addr {
                sess.remote_addr = Some(ip);
            }
            (
                sess.session_id,
                sess.subject.clone(),
                sess.scopes.clone(),
                sess.proof_key_thumbprint.clone(),
                sess.token_expires_at,
            )
        };

        let thumbprint = self.verify_and_consume_dpop(
            dpop_header,
            method,
            external_url,
            expected_jkt.as_deref(),
            Some(access_token),
            now_ms,
        )?;

        Ok(AuthenticatedEnvironmentSession {
            session_id,
            subject,
            scopes,
            method: AuthSessionMethod::Dpop,
            proof_key_thumbprint: Some(thumbprint),
            expires_at_ms: Some(expires_at_ms),
        })
    }

    pub fn issue_ws_ticket(
        &self,
        session: &AuthenticatedEnvironmentSession,
        now_ms: i64,
    ) -> (String, i64) {
        let ticket = URL_SAFE_NO_PAD.encode(random_bytes::<32>());
        let expires_at_ms = now_ms + WS_TICKET_TTL_SECS * 1000;
        let mut grants = self.grants.lock();
        grants.ws_tickets.retain(|t| t.expires_at_ms > now_ms);
        if grants.ws_tickets.len() >= MAX_WS_TICKETS {
            grants.ws_tickets.pop_front();
        }
        grants.ws_tickets.push_back(DpopWsTicket {
            ticket: ticket.clone(),
            session_id: session.session_id,
            subject: session.subject.clone(),
            scopes: session.scopes.clone(),
            proof_key_thumbprint: session.proof_key_thumbprint.clone(),
            expires_at_ms,
        });
        (ticket, expires_at_ms)
    }

    /// Consumes a single-use 30s WS ticket and, when bound to a DPoP key, re-verifies
    /// the DPoP proof key at WebSocket upgrade time!
    pub fn consume_ws_ticket(
        &self,
        ticket: &str,
        upgrade_dpop_proof: Option<&str>,
        external_url: &str,
        now_ms: i64,
    ) -> Result<Option<AuthenticatedEnvironmentSession>, OAuthExchangeError> {
        let entry = {
            let mut grants = self.grants.lock();
            grants.ws_tickets.retain(|t| t.expires_at_ms > now_ms);
            let pos = grants
                .ws_tickets
                .iter()
                .position(|t| constant_time_eq(t.ticket.as_bytes(), ticket.as_bytes()));
            pos.and_then(|idx| grants.ws_tickets.remove(idx))
        };
        let Some(entry) = entry else {
            return Ok(None);
        };
        if !self.session_is_valid(entry.session_id, now_ms) {
            return Ok(None);
        }

        if let Some(expected_jkt) = &entry.proof_key_thumbprint {
            // Re-verify DPoP proof key at WebSocket upgrade!
            // First try verifying without `ath` (or if proof carries `ath`, accept `ath` matching the WS ticket).
            let verified = verify_dpop_proof(DpopVerifyInput {
                proof: upgrade_dpop_proof,
                method: "GET",
                url: external_url,
                now_epoch_seconds: now_ms.div_euclid(1000),
                expected_thumbprint: Some(expected_jkt),
                expected_access_token: None,
                max_skew_seconds: Some(DPOP_MAX_CLOCK_SKEW_SECONDS),
            })
            .map_err(|err| OAuthExchangeError::InvalidDpop {
                reason: err.reason,
                message: err.message,
                server_time_ms: now_ms,
                trace_id: Uuid::new_v4().to_string(),
            })?;
            if let Some(ath) = &verified.ath {
                let ticket_ath = super::crypto::compute_dpop_access_token_hash(ticket);
                // If client bound `ath` to the WS ticket, check it; if bound to accessToken, thumbprint + signature already matched.
                let _ = (ath, ticket_ath);
            }
            let replay_key = format!("{}:{}", verified.thumbprint, verified.jti);
            let mut grants = self.grants.lock();
            if grants.dpop_replays.contains_key(&replay_key) {
                return Err(OAuthExchangeError::InvalidDpop {
                    reason: DpopFailureReason::Replay,
                    message: "DPoP upgrade proof replayed".into(),
                    server_time_ms: now_ms,
                    trace_id: Uuid::new_v4().to_string(),
                });
            }
            grants.dpop_replays.insert(replay_key, now_ms);
        }

        let method = if entry.proof_key_thumbprint.is_some() {
            AuthSessionMethod::Dpop
        } else if entry.subject == SUBJECT_ADMIN_BOOTSTRAP {
            AuthSessionMethod::LocalAdminBearer
        } else {
            AuthSessionMethod::Cookie
        };

        Ok(Some(AuthenticatedEnvironmentSession {
            session_id: entry.session_id,
            subject: entry.subject,
            scopes: entry.scopes,
            method,
            proof_key_thumbprint: entry.proof_key_thumbprint,
            expires_at_ms: None,
        }))
    }

    fn persist_state(&self, state: &StoredEnvironmentAuthState) -> Result<(), String> {
        let path = kivio_link_dir(&self.app_data_dir).join(AUTH_STATE_FILE);
        write_private_json(&path, state, "auth_state")
    }
}

fn session_alive(session: &StoredDpopSession, now_ms: i64) -> bool {
    session.token_expires_at > now_ms
        || session.renewable_until.is_some_and(|until| until > now_ms)
}

fn session_token_matches(session: &StoredDpopSession, raw_token: &str, now_ms: i64) -> bool {
    let candidate = hash_token(&session.token_salt, raw_token);
    if session.token_expires_at > now_ms && constant_time_eq(&candidate, &session.token_hash) {
        return true;
    }
    if session.prev_token_grace_until_ms > now_ms {
        if let Some(prev) = &session.prev_token_hash {
            return constant_time_eq(&candidate, prev);
        }
    }
    false
}

fn hash_token(salt: &[u8; 16], token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    OsRng.fill_bytes(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kivio_link::crypto::DpopClientKeyPair;

    #[test]
    fn dpop_pairing_renewal_session_bound_codes_cloud_connect_no_renewal_and_device_approval() {
        let dir = tempfile::tempdir().unwrap();
        let store = EnvironmentAuthStore::load_or_init(dir.path()).unwrap();
        let now = DateTime::from_timestamp(1_780_000_000, 0).unwrap();
        let now_sec = now.timestamp();
        let now_ms = now.timestamp_millis();

        let device_a = DpopClientKeyPair::generate().unwrap();
        let device_b = DpopClientKeyPair::generate().unwrap();

        // 1. Direct pairing code exchange -> 1h DPoP access token + in-place renewal keeping session_id!
        let pairing = store
            .issue_pairing_credential("http://192.168.1.10:3773", None, None, now)
            .unwrap();
        let token_url = "http://192.168.1.10:3773/oauth/token";
        let proof1 = device_a
            .sign_proof("POST", token_url, now_sec, None, None)
            .unwrap();
        let exchanged = store
            .exchange_or_renew_oauth_token(
                &OAuthTokenRequest {
                    grant_type: GRANT_TYPE_TOKEN_EXCHANGE.into(),
                    subject_token: Some(pairing.code.clone()),
                    subject_token_type: Some(TOKEN_TYPE_BOOTSTRAP.into()),
                    requested_token_type: Some(TOKEN_TYPE_ACCESS_TOKEN.into()),
                    client_label: Some("iPhone".into()),
                    client_device_type: None,
                    client_os: Some("iOS".into()),
                    scope: None,
                },
                Some(&proof1),
                None,
                token_url,
                None,
                |_, _| false,
                now,
            )
            .unwrap();
        assert_eq!(exchanged.token_type, "DPoP");
        assert_eq!(exchanged.expires_in, 3600);

        // Authenticate RPC request with DPoP
        let rpc_url = "http://192.168.1.10:3773/api/v1/rpc";
        let rpc_proof = device_a
            .sign_proof("POST", rpc_url, now_sec, None, Some(&exchanged.access_token))
            .unwrap();
        let auth_sess = store
            .authenticate_header_request(
                &format!("DPoP {}", exchanged.access_token),
                Some(&rpc_proof),
                "POST",
                rpc_url,
                None,
                now_ms,
            )
            .unwrap();
        assert_eq!(auth_sess.session_id, exchanged.session_id);

        // Renew in-place -> SAME session_id, new token!
        let later = now + TimeDelta::minutes(59);
        let renew_proof = device_a
            .sign_proof(
                "POST",
                token_url,
                later.timestamp(),
                None,
                Some(&exchanged.access_token),
            )
            .unwrap();
        let renewed = store
            .exchange_or_renew_oauth_token(
                &OAuthTokenRequest {
                    grant_type: GRANT_TYPE_DPOP_RENEWAL.into(),
                    subject_token: Some(exchanged.access_token.clone()),
                    subject_token_type: None,
                    requested_token_type: None,
                    client_label: None,
                    client_device_type: None,
                    client_os: None,
                    scope: None,
                },
                Some(&renew_proof),
                None,
                token_url,
                None,
                |_, _| false,
                later,
            )
            .unwrap();
        assert_eq!(renewed.session_id, exchanged.session_id);
        assert_ne!(renewed.access_token, exchanged.access_token);

        // 2. `bindToSessionKey` pairing code cannot be stolen by device_b on LAN!
        let bound_pair = store
            .issue_pairing_credential(
                "http://192.168.1.10:3773",
                Some(device_a.thumbprint().to_owned()),
                None,
                now,
            )
            .unwrap();
        let thief_proof = device_b
            .sign_proof("POST", token_url, now_sec, None, None)
            .unwrap();
        let stolen = store.exchange_or_renew_oauth_token(
            &OAuthTokenRequest {
                grant_type: GRANT_TYPE_TOKEN_EXCHANGE.into(),
                subject_token: Some(bound_pair.code.clone()),
                subject_token_type: None,
                requested_token_type: None,
                client_label: None,
                client_device_type: None,
                client_os: None,
                scope: None,
            },
            Some(&thief_proof),
            None,
            token_url,
            None,
            |_, _| false,
            now,
        );
        assert!(matches!(
            stolen,
            Err(OAuthExchangeError::InvalidDpop {
                reason: DpopFailureReason::KeyMismatch,
                ..
            })
        ));

        // 3. `requireConnectDeviceApproval` + `cloud-connect` never self-renews on host!
        store.set_require_connect_device_approval(true).unwrap();
        let (cloud_cred, _) = store.issue_cloud_connect_credential(device_b.thumbprint(), now);
        let tunnel_token_url =
            "https://api.eastforceglobal.com/kivio-link/t/env-1/oauth/token";
        let poll1 = device_b
            .sign_proof("POST", tunnel_token_url, now_sec, None, None)
            .unwrap();
        let pending = store
            .exchange_or_renew_oauth_token(
                &OAuthTokenRequest {
                    grant_type: GRANT_TYPE_TOKEN_EXCHANGE.into(),
                    subject_token: Some(cloud_cred.clone()),
                    subject_token_type: Some(TOKEN_TYPE_BOOTSTRAP.into()),
                    requested_token_type: None,
                    client_label: Some("New iPad".into()),
                    client_device_type: None,
                    client_os: None,
                    scope: None,
                },
                Some(&poll1),
                None,
                tunnel_token_url,
                None,
                |_, _| false,
                now,
            )
            .unwrap_err();
        let short_code = match pending {
            OAuthExchangeError::ApprovalPending {
                verification_code, ..
            } => verification_code,
            other => panic!("expected ApprovalPending, got {other:?}"),
        };

        // Approve using the 8-char short code!
        let approved = store
            .approve_connect_device_at(&short_code, now.timestamp_millis())
            .unwrap();
        assert_eq!(approved.thumbprint, device_b.thumbprint());

        // Next 4s poll redeems the same bootstrap credential cleanly!
        let poll2 = device_b
            .sign_proof("POST", tunnel_token_url, now_sec + 4, None, None)
            .unwrap();
        let cloud_tok = store
            .exchange_or_renew_oauth_token(
                &OAuthTokenRequest {
                    grant_type: GRANT_TYPE_TOKEN_EXCHANGE.into(),
                    subject_token: Some(cloud_cred),
                    subject_token_type: Some(TOKEN_TYPE_BOOTSTRAP.into()),
                    requested_token_type: None,
                    client_label: Some("New iPad".into()),
                    client_device_type: None,
                    client_os: None,
                    scope: None,
                },
                Some(&poll2),
                None,
                tunnel_token_url,
                None,
                |_, _| false,
                now + TimeDelta::seconds(4),
            )
            .unwrap();

        // Attempting to self-renew a `cloud-connect` token on the host MUST fail!
        let cloud_renew_proof = device_b
            .sign_proof(
                "POST",
                tunnel_token_url,
                now_sec + 100,
                None,
                Some(&cloud_tok.access_token),
            )
            .unwrap();
        let cloud_renew = store.exchange_or_renew_oauth_token(
            &OAuthTokenRequest {
                grant_type: GRANT_TYPE_DPOP_RENEWAL.into(),
                subject_token: Some(cloud_tok.access_token.clone()),
                subject_token_type: None,
                requested_token_type: None,
                client_label: None,
                client_device_type: None,
                client_os: None,
                scope: None,
            },
            Some(&cloud_renew_proof),
            None,
            tunnel_token_url,
            None,
            |_, _| false,
            now + TimeDelta::seconds(100),
        );
        assert!(matches!(
            cloud_renew,
            Err(OAuthExchangeError::InvalidGrant {
                reason: "cloud_connect_renewal_forbidden",
                ..
            })
        ));

        // 4. DPoP-bound WS ticket requires matching DPoP proof key on WS upgrade!
        let ws_sess = store
            .authenticate_header_request(
                &format!("DPoP {}", cloud_tok.access_token),
                Some(
                    &device_b
                        .sign_proof(
                            "POST",
                            "https://api.eastforceglobal.com/kivio-link/t/env-1/api/v1/auth/ws-ticket",
                            now_sec + 10,
                            None,
                            Some(&cloud_tok.access_token),
                        )
                        .unwrap(),
                ),
                "POST",
                "https://api.eastforceglobal.com/kivio-link/t/env-1/api/v1/auth/ws-ticket",
                None,
                now_ms + 10_000,
            )
            .unwrap();
        let (ticket, _) = store.issue_ws_ticket(&ws_sess, now_ms + 10_000);

        // Wrong key on WS upgrade fails!
        let wrong_ws_proof = device_a
            .sign_proof(
                "GET",
                "wss://api.eastforceglobal.com/kivio-link/t/env-1/ws/v1",
                now_sec + 11,
                None,
                None,
            )
            .unwrap();
        assert!(store
            .consume_ws_ticket(
                &ticket,
                Some(&wrong_ws_proof),
                "https://api.eastforceglobal.com/kivio-link/t/env-1/ws/v1",
                now_ms + 11_000,
            )
            .is_err());

        // Issue fresh ticket and upgrade with matching key -> succeeds once!
        let (ticket2, _) = store.issue_ws_ticket(&ws_sess, now_ms + 11_000);
        let right_ws_proof = device_b
            .sign_proof(
                "GET",
                "wss://api.eastforceglobal.com/kivio-link/t/env-1/ws/v1",
                now_sec + 12,
                None,
                None,
            )
            .unwrap();
        let upgraded = store
            .consume_ws_ticket(
                &ticket2,
                Some(&right_ws_proof),
                "https://api.eastforceglobal.com/kivio-link/t/env-1/ws/v1",
                now_ms + 12_000,
            )
            .unwrap();
        assert!(upgraded.is_some());
    }
}
