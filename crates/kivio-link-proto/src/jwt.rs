use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD};
use base64::Engine;
use ed25519_dalek::pkcs8::spki::der::pem::LineEnding;
use ed25519_dalek::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

use crate::dto::{AgentActivityStateDto, HostRequestReportedDto};

pub const LINK_CHALLENGE_TYP: &str = "kivio-link-challenge+jwt";
pub const LINK_PROOF_TYP: &str = "kivio-env-link+jwt";
pub const MINT_REQUEST_TYP: &str = "kivio-cloud-mint+jwt";
pub const MINT_RESPONSE_TYP: &str = "kivio-env-mint+jwt";
pub const HEALTH_REQUEST_TYP: &str = "kivio-cloud-health+jwt";
pub const HEALTH_RESPONSE_TYP: &str = "kivio-env-health+jwt";
pub const ACTIVITY_PUBLISH_TYP: &str = "kivio-env-activity+jwt";
pub const HOST_REQUEST_TYP: &str = "kivio-env-host-request+jwt";
pub const TUNNEL_AUTH_TYP: &str = "kivio-env-tunnel-auth+jwt";
pub const HOOK_DELIVERY_TYP: &str = "kivio-relay-hook-delivery+jwt";
pub const HOOK_DELIVERY_HEADER: &str = "x-kivio-relay-delivery";

pub const DEFAULT_MAX_TOKEN_AGE_SECONDS: i64 = 300;
pub const DEFAULT_CLOCK_TOLERANCE_SECONDS: i64 = 60;

pub fn normalize_relay_issuer(value: &str) -> String {
    value.trim().trim_end_matches('/').to_string()
}

pub fn env_issuer(environment_id: &str) -> String {
    format!("kivio-env:{}", environment_id.trim())
}

fn normalize_pem(pem: &str) -> String {
    pem.replace("\\n", "\n").trim().to_string()
}

/// Computes `base64url_no_pad(SHA-256(spki_der_bytes))` for an SPKI PEM public key.
pub fn host_key_thumbprint(public_key_pem: &str) -> Option<String> {
    let normalized = normalize_pem(public_key_pem);
    // Validate it parses as a real Ed25519 SPKI public key so garbage PEMs never produce thumbprints.
    let verifying_key = VerifyingKey::from_public_key_pem(&normalized).ok()?;
    let der = verifying_key.to_public_key_der().ok()?;
    let _ = BASE64_STD; // keep import explicit for clarity
    Some(URL_SAFE_NO_PAD.encode(Sha256::digest(der.as_bytes())))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwtHeader {
    pub alg: String,
    pub typ: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwtRegisteredClaims {
    pub iss: String,
    pub aud: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JwtVerifyError {
    Malformed(&'static str),
    Encoding(String),
    UnsupportedAlg(String),
    UnexpectedTyp {
        expected: String,
        actual: String,
    },
    InvalidKey(String),
    InvalidSignature,
    ClaimMismatch(&'static str),
    ClockSkew {
        server_time_ms: i64,
        iat: i64,
        exp: i64,
    },
    Expired {
        server_time_ms: i64,
        iat: i64,
        exp: i64,
    },
}

impl JwtVerifyError {
    pub fn failure_reason(&self) -> &'static str {
        match self {
            Self::Malformed(_) | Self::Encoding(_) => "malformed",
            Self::UnsupportedAlg(_) => "unsupported_alg",
            Self::UnexpectedTyp { .. } => "unexpected_typ",
            Self::InvalidKey(_) => "invalid_key",
            Self::InvalidSignature => "invalid_signature",
            Self::ClaimMismatch(_) => "claim_mismatch",
            Self::ClockSkew { .. } => "clock_skew",
            Self::Expired { .. } => "expired",
        }
    }

    pub fn is_clock_skew(&self) -> bool {
        matches!(self, Self::ClockSkew { .. })
    }

    pub fn is_expired(&self) -> bool {
        matches!(self, Self::Expired { .. })
    }
}

impl fmt::Display for JwtVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(msg) => write!(f, "malformed JWT: {msg}"),
            Self::Encoding(msg) => write!(f, "JWT encoding error: {msg}"),
            Self::UnsupportedAlg(alg) => write!(f, "unsupported JWT algorithm: {alg}"),
            Self::UnexpectedTyp { expected, actual } => {
                write!(f, "unexpected JWT typ '{actual}', expected '{expected}'")
            }
            Self::InvalidKey(msg) => write!(f, "invalid Ed25519 key: {msg}"),
            Self::InvalidSignature => write!(f, "invalid Ed25519 JWT signature"),
            Self::ClaimMismatch(msg) => write!(f, "JWT claim validation failed: {msg}"),
            Self::ClockSkew { iat, .. } => write!(f, "JWT clock skew detected (iat={iat})"),
            Self::Expired { exp, .. } => write!(f, "JWT expired (exp={exp})"),
        }
    }
}

impl std::error::Error for JwtVerifyError {}

#[derive(Clone)]
pub struct Ed25519KeyPair {
    signing_key: SigningKey,
    public_key_pem: String,
    thumbprint: String,
}

impl fmt::Debug for Ed25519KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ed25519KeyPair")
            .field("thumbprint", &self.thumbprint)
            .finish_non_exhaustive()
    }
}

impl Ed25519KeyPair {
    pub fn generate() -> Result<Self, JwtVerifyError> {
        let signing_key = SigningKey::generate(&mut OsRng);
        Self::from_signing_key(signing_key)
    }

    pub fn from_signing_key(signing_key: SigningKey) -> Result<Self, JwtVerifyError> {
        let verifying_key = signing_key.verifying_key();
        let public_key_pem = verifying_key
            .to_public_key_pem(LineEnding::LF)
            .map_err(|e| JwtVerifyError::InvalidKey(e.to_string()))?
            .trim()
            .to_string();
        let der = verifying_key
            .to_public_key_der()
            .map_err(|e| JwtVerifyError::InvalidKey(e.to_string()))?;
        let thumbprint = URL_SAFE_NO_PAD.encode(Sha256::digest(der.as_bytes()));
        Ok(Self {
            signing_key,
            public_key_pem,
            thumbprint,
        })
    }

    pub fn from_pkcs8_pem(pem: &str) -> Result<Self, JwtVerifyError> {
        let normalized = normalize_pem(pem);
        let signing_key = SigningKey::from_pkcs8_pem(&normalized)
            .map_err(|e| JwtVerifyError::InvalidKey(e.to_string()))?;
        Self::from_signing_key(signing_key)
    }

    pub fn to_pkcs8_pem(&self) -> Result<String, JwtVerifyError> {
        let pem = self
            .signing_key
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|e| JwtVerifyError::InvalidKey(e.to_string()))?;
        Ok(pem.trim().to_string())
    }

    pub fn public_key_pem(&self) -> &str {
        &self.public_key_pem
    }

    pub fn thumbprint(&self) -> &str {
        &self.thumbprint
    }

    pub fn sign_jwt<T: Serialize>(&self, typ: &str, claims: &T) -> Result<String, JwtVerifyError> {
        let header = JwtHeader {
            alg: "EdDSA".to_string(),
            typ: typ.to_string(),
        };
        let header_json =
            serde_json::to_vec(&header).map_err(|e| JwtVerifyError::Encoding(e.to_string()))?;
        let claims_json =
            serde_json::to_vec(claims).map_err(|e| JwtVerifyError::Encoding(e.to_string()))?;
        let header_b64 = URL_SAFE_NO_PAD.encode(&header_json);
        let claims_b64 = URL_SAFE_NO_PAD.encode(&claims_json);
        let signing_input = format!("{header_b64}.{claims_b64}");
        let sig: Signature = self.signing_key.sign(signing_input.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        Ok(format!("{signing_input}.{sig_b64}"))
    }
}

/// Decodes a JWT header and payload without verifying the signature.
/// NEVER authorize solely on unverified claims; use only to locate the environment key before calling `verify_ed25519_jwt`.
pub fn decode_unverified_jwt<T: DeserializeOwned>(
    token: &str,
) -> Result<(JwtHeader, T), JwtVerifyError> {
    let trimmed = token.trim();
    let mut parts = trimmed.split('.');
    let (Some(h_b64), Some(p_b64), Some(s_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(JwtVerifyError::Malformed(
            "expected compact 3-part JWS token",
        ));
    };
    if h_b64.is_empty() || p_b64.is_empty() || s_b64.is_empty() {
        return Err(JwtVerifyError::Malformed("empty JWS segment"));
    }
    let header_bytes = URL_SAFE_NO_PAD
        .decode(h_b64)
        .map_err(|_| JwtVerifyError::Malformed("invalid base64url header"))?;
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(p_b64)
        .map_err(|_| JwtVerifyError::Malformed("invalid base64url payload"))?;
    let header: JwtHeader = serde_json::from_slice(&header_bytes)
        .map_err(|_| JwtVerifyError::Malformed("invalid JSON header"))?;
    let claims: T = serde_json::from_slice(&payload_bytes)
        .map_err(|_| JwtVerifyError::Malformed("invalid JSON claims"))?;
    Ok((header, claims))
}

#[derive(Debug, Clone)]
pub struct JwtVerifyOptions<'a> {
    pub public_key_pem: &'a str,
    pub expected_typ: &'a str,
    pub expected_issuer: &'a str,
    pub expected_audience: &'a str,
    pub now_epoch_seconds: i64,
    pub max_token_age_seconds: i64,
    pub clock_tolerance_seconds: i64,
}

impl<'a> JwtVerifyOptions<'a> {
    pub fn new(
        public_key_pem: &'a str,
        expected_typ: &'a str,
        expected_issuer: &'a str,
        expected_audience: &'a str,
        now_epoch_seconds: i64,
    ) -> Self {
        Self {
            public_key_pem,
            expected_typ,
            expected_issuer,
            expected_audience,
            now_epoch_seconds,
            max_token_age_seconds: DEFAULT_MAX_TOKEN_AGE_SECONDS,
            clock_tolerance_seconds: DEFAULT_CLOCK_TOLERANCE_SECONDS,
        }
    }
}

/// Verifies an Ed25519-signed relay JWT with strict `alg`, `typ`, signature, `iss`, `aud`, `jti`,
/// `iat`/`exp`, and explicit `clock_skew` vs `expired` classification.
pub fn verify_ed25519_jwt<T: DeserializeOwned>(
    token: &str,
    options: &JwtVerifyOptions<'_>,
) -> Result<T, JwtVerifyError> {
    let trimmed = token.trim();
    let mut parts = trimmed.split('.');
    let (Some(h_b64), Some(p_b64), Some(s_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(JwtVerifyError::Malformed(
            "expected compact 3-part JWS token",
        ));
    };
    if h_b64.is_empty() || p_b64.is_empty() || s_b64.is_empty() {
        return Err(JwtVerifyError::Malformed("empty JWS segment"));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(h_b64)
        .map_err(|_| JwtVerifyError::Malformed("invalid base64url header"))?;
    let header: JwtHeader = serde_json::from_slice(&header_bytes)
        .map_err(|_| JwtVerifyError::Malformed("invalid JSON header"))?;
    if header.alg != "EdDSA" {
        return Err(JwtVerifyError::UnsupportedAlg(header.alg));
    }
    if header.typ != options.expected_typ {
        return Err(JwtVerifyError::UnexpectedTyp {
            expected: options.expected_typ.to_string(),
            actual: header.typ,
        });
    }

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(s_b64)
        .map_err(|_| JwtVerifyError::Malformed("invalid base64url signature"))?;
    if URL_SAFE_NO_PAD.encode(&sig_bytes) != s_b64 {
        return Err(JwtVerifyError::Malformed(
            "non-canonical base64url signature",
        ));
    }
    let signature = Signature::from_slice(&sig_bytes)
        .map_err(|_| JwtVerifyError::Malformed("invalid Ed25519 signature length"))?;

    let normalized_key = normalize_pem(options.public_key_pem);
    let verifying_key = VerifyingKey::from_public_key_pem(&normalized_key)
        .map_err(|e| JwtVerifyError::InvalidKey(e.to_string()))?;

    // Verify cryptographic signature BEFORE checking time window so clock skew is accurately identified.
    let signing_input = format!("{h_b64}.{p_b64}");
    verifying_key
        .verify(signing_input.as_bytes(), &signature)
        .map_err(|_| JwtVerifyError::InvalidSignature)?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(p_b64)
        .map_err(|_| JwtVerifyError::Malformed("invalid base64url payload"))?;
    let registered: JwtRegisteredClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| JwtVerifyError::Malformed("missing required registered JWT claims"))?;

    if registered.iss.trim() != options.expected_issuer.trim() {
        return Err(JwtVerifyError::ClaimMismatch("iss mismatch"));
    }
    if normalize_relay_issuer(&registered.aud) != normalize_relay_issuer(options.expected_audience)
    {
        return Err(JwtVerifyError::ClaimMismatch("aud mismatch"));
    }
    if registered.jti.trim().is_empty() {
        return Err(JwtVerifyError::ClaimMismatch("jti must be non-empty"));
    }
    if registered.exp <= registered.iat {
        return Err(JwtVerifyError::ClaimMismatch("exp must be greater than iat"));
    }

    let now = options.now_epoch_seconds;
    let server_time_ms = now.saturating_mul(1_000);
    let tol = options.clock_tolerance_seconds.max(0);
    let max_age = options.max_token_age_seconds.max(1);

    if registered.iat > now + tol {
        return Err(JwtVerifyError::ClockSkew {
            server_time_ms,
            iat: registered.iat,
            exp: registered.exp,
        });
    }
    if now >= registered.exp + tol {
        return Err(JwtVerifyError::Expired {
            server_time_ms,
            iat: registered.iat,
            exp: registered.exp,
        });
    }
    if now - registered.iat > max_age + tol {
        return Err(JwtVerifyError::ClockSkew {
            server_time_ms,
            iat: registered.iat,
            exp: registered.exp,
        });
    }

    serde_json::from_slice(&payload_bytes)
        .map_err(|_| JwtVerifyError::ClaimMismatch("payload schema mismatch"))
}

// ---------------------------------------------------------------------------
// Typed Relay Proof Claim Payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkChallengeClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub nonce: String,
    #[serde(default)]
    pub managed_tunnels_enabled: bool,
    #[serde(default)]
    pub notifications_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkProofClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub environment_id: String,
    pub environment_public_key: String,
    #[serde(default)]
    pub descriptor: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CnfJkt {
    pub jkt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MintRequestClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub environment_id: String,
    pub client_proof_key_thumbprint: String,
    pub cnf: CnfJkt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub nonce: String,
    pub scope: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MintResponseClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub environment_id: String,
    pub client_proof_key_thumbprint: String,
    pub request_nonce: String,
    pub credential: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthRequestClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub environment_id: String,
    pub nonce: String,
    pub scope: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponseClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub environment_id: String,
    pub request_nonce: String,
    pub status: String,
    pub descriptor: serde_json::Value,
    pub checked_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPublishClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub environment_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    pub state: Option<AgentActivityStateDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRequestCreateClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub action: String,
    pub environment_id: String,
    pub environment_public_key: String,
    pub address: String,
    #[serde(default = "default_true")]
    pub managed_tunnels_enabled: bool,
    pub reported: HostRequestReportedDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRequestActionClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub action: String,
    pub request_id: String,
    pub environment_id: String,
    pub environment_public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelAuthClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub environment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(default)]
    pub update_restart: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookDeliveryClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub environment_id: String,
    pub delivery_id: String,
    pub received_at: String,
    pub hook_id: String,
}

fn default_true() -> bool {
    true
}
