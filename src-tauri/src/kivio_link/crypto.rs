//! Cryptographic primitives for Multi-Device Auth & Kivio Link:
//! - ES256 (ECDSA P-256) DPoP proofs, RFC 7638 JWK thumbprints, `ath` binding,
//!   signature-before-time-window `clock_skew` detection, and short device codes.
//! - Ed25519 `EnvironmentSigningKey` (`0600` private JSON in `kivio_link/`, zero OS Keychain)
//!   and EdDSA relay JWT signing/verification matching `kivio-link-proto` wire types.

use std::path::Path;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{
    EcdsaKeyPair, Ed25519KeyPair, KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED,
    ECDSA_P256_SHA256_FIXED_SIGNING, ED25519,
};
use base64::{
    engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD},
    Engine as _,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::storage::{ensure_private_dir, kivio_link_dir, read_private_json, write_private_json};

pub const DPOP_TYP: &str = "dpop+jwt";
pub const DPOP_ALG: &str = "ES256";
pub const DPOP_MAX_CLOCK_SKEW_SECONDS: i64 = 300;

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

const ENVIRONMENT_SIGNING_KEY_FILE: &str = "environment_signing_key.json";
const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const DEVICE_CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub fn env_issuer(environment_id: &str) -> String {
    format!("kivio-env:{environment_id}")
}

pub fn normalize_relay_issuer(url: &str) -> String {
    url.trim().trim_end_matches('/').to_owned()
}

pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |acc, (&a, &b)| acc | (a ^ b))
            == 0
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DpopPublicJwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DpopFailureReason {
    MissingProof,
    InvalidProof,
    KeyMismatch,
    RequestMismatch,
    TokenMismatch,
    ClockSkew,
    Replay,
}

impl DpopFailureReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingProof => "missing_proof",
            Self::InvalidProof => "invalid_proof",
            Self::KeyMismatch => "key_mismatch",
            Self::RequestMismatch => "request_mismatch",
            Self::TokenMismatch => "token_mismatch",
            Self::ClockSkew => "clock_skew",
            Self::Replay => "replay",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DpopVerifyError {
    pub reason: DpopFailureReason,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct VerifiedDpopProof {
    pub thumbprint: String,
    pub jti: String,
    pub iat: i64,
    pub ath: Option<String>,
}

/// Computes RFC 7638 SHA-256 JWK thumbprint with lexicographically ordered keys:
/// `{"crv":"P-256","kty":"EC","x":"...","y":"..."}`.
pub fn compute_dpop_jwk_thumbprint(jwk: &DpopPublicJwk) -> String {
    let canonical = format!(
        r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
        jwk.crv, jwk.kty, jwk.x, jwk.y
    );
    let digest = Sha256::digest(canonical.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn compute_dpop_access_token_hash(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

/// Derives the 8-character `XXXX-XXXX` device approval code from a DPoP thumbprint:
/// first 8 base64url chars mapped via `BASE64URL_ALPHABET.indexOf(c) % 32` into
/// `"23456789ABCDEFGHJKLMNPQRSTUVWXYZ"`.
pub fn connect_device_verification_code(thumbprint: &str) -> String {
    let mut chars = String::with_capacity(9);
    for (idx, byte) in thumbprint.bytes().take(8).enumerate() {
        if idx == 4 {
            chars.push('-');
        }
        let pos = BASE64URL_ALPHABET
            .iter()
            .position(|&b| b == byte)
            .unwrap_or(0);
        chars.push(DEVICE_CODE_ALPHABET[pos % 32] as char);
    }
    while chars.len() < 9 {
        if chars.len() == 4 {
            chars.push('-');
        } else {
            chars.push('2');
        }
    }
    chars
}

/// Derives the 8-character `XXXX-XXXX` host request verification code:
/// first 40 bits of `SHA256("kivio-host-request-code-v1:{request_id}:{host_key_thumbprint}")`
/// encoded in Crockford base32 (`0123456789ABCDEFGHJKMNPQRSTVWXYZ`).
pub fn host_request_verification_code(request_id: &str, host_key_thumbprint: &str) -> String {
    let input = format!("kivio-host-request-code-v1:{request_id}:{host_key_thumbprint}");
    let digest = Sha256::digest(input.as_bytes());
    let bits: u64 = (u64::from(digest[0]) << 32)
        | (u64::from(digest[1]) << 24)
        | (u64::from(digest[2]) << 16)
        | (u64::from(digest[3]) << 8)
        | u64::from(digest[4]);
    let mut out = String::with_capacity(9);
    for i in 0..8 {
        if i == 4 {
            out.push('-');
        }
        let idx = ((bits >> (35 - i * 5)) & 0x1f) as usize;
        out.push(CROCKFORD_ALPHABET[idx] as char);
    }
    out
}

pub fn host_request_email_digest(email: &str) -> String {
    let normalized = email.trim().to_ascii_lowercase();
    let input = format!("kivio-host-request-address-v1:{normalized}");
    URL_SAFE_NO_PAD.encode(Sha256::digest(input.as_bytes()))
}

/// Normalizes a DPoP `htu` target URL by stripping `?query` and `#fragment` and
/// mapping `ws://` -> `http://` and `wss://` -> `https://` for canonical comparison.
pub fn normalize_dpop_htu(raw: &str) -> Option<String> {
    let mut parsed = url::Url::parse(raw.trim()).ok()?;
    let mapped_scheme = match parsed.scheme() {
        "http" | "ws" => "http",
        "https" | "wss" => "https",
        _ => return None,
    };
    if parsed.scheme() != mapped_scheme {
        // url::Url::set_scheme supports ws->http and wss->https via string rebuild
        let rest = &raw.trim()[parsed.scheme().len()..];
        parsed = url::Url::parse(&format!("{mapped_scheme}{rest}")).ok()?;
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    Some(parsed.to_string())
}

fn canonical_b64url_decode(input: &str) -> Result<Vec<u8>, ()> {
    let bytes = URL_SAFE_NO_PAD.decode(input).map_err(|_| ())?;
    if URL_SAFE_NO_PAD.encode(&bytes) != input {
        return Err(());
    }
    Ok(bytes)
}

#[derive(Deserialize)]
struct RawDpopHeader {
    typ: String,
    alg: String,
    jwk: Value,
}

#[derive(Deserialize)]
struct RawDpopPayload {
    htm: String,
    htu: String,
    jti: String,
    iat: i64,
    #[serde(default)]
    ath: Option<String>,
}

pub struct DpopVerifyInput<'a> {
    pub proof: Option<&'a str>,
    pub method: &'a str,
    pub url: &'a str,
    pub now_epoch_seconds: i64,
    pub expected_thumbprint: Option<&'a str>,
    pub expected_access_token: Option<&'a str>,
    pub max_skew_seconds: Option<i64>,
}

pub fn verify_dpop_proof(input: DpopVerifyInput<'_>) -> Result<VerifiedDpopProof, DpopVerifyError> {
    let Some(raw_proof) = input.proof.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::MissingProof,
            message: "Missing DPoP proof".into(),
        });
    };

    let parts: Vec<&str> = raw_proof.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "Malformed DPoP compact JWT".into(),
        });
    }

    let header_bytes = canonical_b64url_decode(parts[0]).map_err(|_| DpopVerifyError {
        reason: DpopFailureReason::InvalidProof,
        message: "Non-canonical DPoP header encoding".into(),
    })?;
    let payload_bytes = canonical_b64url_decode(parts[1]).map_err(|_| DpopVerifyError {
        reason: DpopFailureReason::InvalidProof,
        message: "Non-canonical DPoP payload encoding".into(),
    })?;
    let sig_bytes = canonical_b64url_decode(parts[2]).map_err(|_| DpopVerifyError {
        reason: DpopFailureReason::InvalidProof,
        message: "Non-canonical DPoP signature encoding".into(),
    })?;

    let header: RawDpopHeader =
        serde_json::from_slice(&header_bytes).map_err(|_| DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "Invalid DPoP JWT header".into(),
        })?;
    if !header.typ.eq_ignore_ascii_case(DPOP_TYP) || header.alg != DPOP_ALG {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "DPoP header must have typ=dpop+jwt and alg=ES256".into(),
        });
    }
    let Some(jwk_obj) = header.jwk.as_object() else {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "DPoP header jwk must be an object".into(),
        });
    };
    // Reject private key material in public header!
    if jwk_obj.contains_key("d") {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "DPoP header jwk must not contain private scalar d".into(),
        });
    }
    let jwk: DpopPublicJwk =
        serde_json::from_value(header.jwk).map_err(|_| DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "Invalid P-256 JWK fields".into(),
        })?;
    if jwk.kty != "EC" || jwk.crv != "P-256" {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "DPoP JWK must be EC P-256".into(),
        });
    }
    let x = canonical_b64url_decode(&jwk.x).map_err(|_| DpopVerifyError {
        reason: DpopFailureReason::InvalidProof,
        message: "Invalid JWK x coordinate".into(),
    })?;
    let y = canonical_b64url_decode(&jwk.y).map_err(|_| DpopVerifyError {
        reason: DpopFailureReason::InvalidProof,
        message: "Invalid JWK y coordinate".into(),
    })?;
    if x.len() != 32 || y.len() != 32 || sig_bytes.len() != 64 {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "Invalid P-256 coordinate or ES256 signature length".into(),
        });
    }

    let payload: RawDpopPayload =
        serde_json::from_slice(&payload_bytes).map_err(|_| DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "Invalid DPoP JWT payload".into(),
        })?;
    if payload.jti.trim().is_empty() || payload.htm.trim().is_empty() || payload.htu.trim().is_empty()
    {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "Empty DPoP claims".into(),
        });
    }

    let thumbprint = compute_dpop_jwk_thumbprint(&jwk);
    if let Some(expected) = input.expected_thumbprint {
        if thumbprint != expected {
            return Err(DpopVerifyError {
                reason: DpopFailureReason::KeyMismatch,
                message: "DPoP key thumbprint mismatch".into(),
            });
        }
    }
    if !payload.htm.eq_ignore_ascii_case(input.method) {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::RequestMismatch,
            message: "DPoP HTTP method mismatch".into(),
        });
    }
    let expected_htu = normalize_dpop_htu(input.url).ok_or_else(|| DpopVerifyError {
        reason: DpopFailureReason::RequestMismatch,
        message: "Invalid request URL for DPoP verification".into(),
    })?;
    let actual_htu = normalize_dpop_htu(&payload.htu).ok_or_else(|| DpopVerifyError {
        reason: DpopFailureReason::RequestMismatch,
        message: "Invalid htu URL in DPoP proof".into(),
    })?;
    if actual_htu != expected_htu {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::RequestMismatch,
            message: format!("DPoP htu mismatch (expected {expected_htu}, got {actual_htu})"),
        });
    }

    if let Some(token) = input.expected_access_token {
        let expected_ath = compute_dpop_access_token_hash(token);
        if payload.ath.as_deref() != Some(expected_ath.as_str()) {
            return Err(DpopVerifyError {
                reason: DpopFailureReason::TokenMismatch,
                message: "DPoP access token hash (ath) mismatch".into(),
            });
        }
    }

    // Verify ES256 signature BEFORE time-window check so valid keys with skewed clocks
    // consistently surface `clock_skew` diagnostics!
    let mut uncompressed_pub = [0u8; 65];
    uncompressed_pub[0] = 0x04;
    uncompressed_pub[1..33].copy_from_slice(&x);
    uncompressed_pub[33..65].copy_from_slice(&y);
    let verifier = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &uncompressed_pub);
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    verifier
        .verify(signing_input.as_bytes(), &sig_bytes)
        .map_err(|_| DpopVerifyError {
            reason: DpopFailureReason::InvalidProof,
            message: "Invalid ES256 DPoP signature".into(),
        })?;

    let max_skew = input
        .max_skew_seconds
        .unwrap_or(DPOP_MAX_CLOCK_SKEW_SECONDS);
    if (input.now_epoch_seconds - payload.iat).abs() > max_skew {
        return Err(DpopVerifyError {
            reason: DpopFailureReason::ClockSkew,
            message: "DPoP proof iat is outside the allowed 300s clock window".into(),
        });
    }

    Ok(VerifiedDpopProof {
        thumbprint,
        jti: payload.jti,
        iat: payload.iat,
        ath: payload.ath,
    })
}

/// Local ES256 DPoP keypair helper (used by tests and optional CLI DPoP client requests).
pub struct DpopClientKeyPair {
    key_pair: EcdsaKeyPair,
    public_jwk: DpopPublicJwk,
    thumbprint: String,
}

impl DpopClientKeyPair {
    pub fn generate() -> Result<Self, String> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| "generate P-256 PKCS#8 failed".to_owned())?;
        Self::from_pkcs8(pkcs8.as_ref())
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, String> {
        let key_pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8)
                .map_err(|_| "parse P-256 PKCS#8 failed".to_owned())?;
        let pub_bytes = key_pair.public_key().as_ref();
        if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
            return Err("unexpected P-256 public key representation".into());
        }
        let public_jwk = DpopPublicJwk {
            kty: "EC".into(),
            crv: "P-256".into(),
            x: URL_SAFE_NO_PAD.encode(&pub_bytes[1..33]),
            y: URL_SAFE_NO_PAD.encode(&pub_bytes[33..65]),
        };
        let thumbprint = compute_dpop_jwk_thumbprint(&public_jwk);
        Ok(Self {
            key_pair,
            public_jwk,
            thumbprint,
        })
    }

    pub fn public_jwk(&self) -> &DpopPublicJwk {
        &self.public_jwk
    }

    pub fn thumbprint(&self) -> &str {
        &self.thumbprint
    }

    pub fn sign_proof(
        &self,
        method: &str,
        url: &str,
        iat: i64,
        jti: Option<&str>,
        access_token: Option<&str>,
    ) -> Result<String, String> {
        let htu = normalize_dpop_htu(url).ok_or_else(|| format!("invalid DPoP url: {url}"))?;
        let header = json!({
            "typ": DPOP_TYP,
            "alg": DPOP_ALG,
            "jwk": self.public_jwk,
        });
        let jti_val = jti
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let mut payload = json!({
            "htm": method.to_ascii_uppercase(),
            "htu": htu,
            "iat": iat,
            "jti": jti_val,
        });
        if let Some(tok) = access_token {
            payload["ath"] = Value::String(compute_dpop_access_token_hash(tok));
        }
        let h_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).map_err(|e| e.to_string())?);
        let p_b64 =
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).map_err(|e| e.to_string())?);
        let signing_input = format!("{h_b64}.{p_b64}");
        let rng = SystemRandom::new();
        let sig = self
            .key_pair
            .sign(&rng, signing_input.as_bytes())
            .map_err(|_| "sign DPoP proof failed".to_owned())?;
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(sig.as_ref())
        ))
    }
}

// Ed25519 SPKI DER prefix for a 32-byte raw Ed25519 public key (RFC 8410):
// SEQUENCE (42 bytes) { SEQUENCE { OID 1.3.101.112 }, BIT STRING (33 bytes, 0 unused bits) }
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn encode_pem(tag: &str, der: &[u8]) -> String {
    let b64 = BASE64_STD.encode(der);
    let mut out = format!("-----BEGIN {tag}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(chunk));
        out.push('\n');
    }
    out.push_str(&format!("-----END {tag}-----"));
    out
}

pub fn decode_pem_or_b64_ed25519_public_key(input: &str) -> Result<[u8; 32], String> {
    let trimmed = input.trim().replace("\\n", "\n");
    let der = if trimmed.contains("-----BEGIN") {
        let body: String = trimmed
            .lines()
            .filter(|line| !line.trim_start().starts_with("-----"))
            .map(str::trim)
            .collect();
        BASE64_STD
            .decode(body)
            .map_err(|e| format!("decode Ed25519 SPKI PEM: {e}"))?
    } else {
        URL_SAFE_NO_PAD
            .decode(&trimmed)
            .or_else(|_| BASE64_STD.decode(&trimmed))
            .map_err(|e| format!("decode Ed25519 public key: {e}"))?
    };

    if der.len() == 32 {
        let mut raw = [0u8; 32];
        raw.copy_from_slice(&der);
        return Ok(raw);
    }
    if der.len() == 44 && der.starts_with(&ED25519_SPKI_PREFIX) {
        let mut raw = [0u8; 32];
        raw.copy_from_slice(&der[12..]);
        return Ok(raw);
    }
    Err(format!(
        "unsupported Ed25519 public key DER length: {}",
        der.len()
    ))
}

pub fn ed25519_spki_der_from_raw(raw_pub: &[u8; 32]) -> [u8; 44] {
    let mut spki = [0u8; 44];
    spki[..12].copy_from_slice(&ED25519_SPKI_PREFIX);
    spki[12..].copy_from_slice(raw_pub);
    spki
}

pub fn ed25519_spki_pem_from_raw(raw_pub: &[u8; 32]) -> String {
    encode_pem("PUBLIC KEY", &ed25519_spki_der_from_raw(raw_pub))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredEd25519Key {
    pkcs8_base64: String,
    public_key_pem: String,
    created_at: i64,
}

/// Host Ed25519 signing key persisted in `<appDataDir>/kivio_link/environment_signing_key.json`
/// (`0700` dir / `0600` atomic file, zero OS Keychain).
pub struct EnvironmentSigningKey {
    pkcs8_der: Vec<u8>,
    raw_public: [u8; 32],
    spki_der: [u8; 44],
    public_key_pem: String,
    thumbprint: String,
}

impl Clone for EnvironmentSigningKey {
    fn clone(&self) -> Self {
        Self {
            pkcs8_der: self.pkcs8_der.clone(),
            raw_public: self.raw_public,
            spki_der: self.spki_der,
            public_key_pem: self.public_key_pem.clone(),
            thumbprint: self.thumbprint.clone(),
        }
    }
}

impl EnvironmentSigningKey {
    pub fn load_or_init(app_data_dir: &Path) -> Result<Self, String> {
        let dir = kivio_link_dir(app_data_dir);
        ensure_private_dir(&dir)?;
        let path = dir.join(ENVIRONMENT_SIGNING_KEY_FILE);
        if let Some(stored) =
            read_private_json::<StoredEd25519Key>(&path, "environment_signing_key")?
        {
            let pkcs8 = URL_SAFE_NO_PAD
                .decode(&stored.pkcs8_base64)
                .or_else(|_| BASE64_STD.decode(&stored.pkcs8_base64))
                .map_err(|e| format!("decode stored Ed25519 PKCS#8: {e}"))?;
            return Self::from_pkcs8_der(pkcs8);
        }

        let key = Self::generate()?;
        write_private_json(
            &path,
            &StoredEd25519Key {
                pkcs8_base64: URL_SAFE_NO_PAD.encode(&key.pkcs8_der),
                public_key_pem: key.public_key_pem.clone(),
                created_at: chrono::Utc::now().timestamp_millis(),
            },
            "environment_signing_key",
        )?;
        Ok(key)
    }

    pub fn generate() -> Result<Self, String> {
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| "generate Ed25519 PKCS#8 failed".to_owned())?;
        Self::from_pkcs8_der(doc.as_ref().to_vec())
    }

    pub fn from_pkcs8_der(pkcs8_der: Vec<u8>) -> Result<Self, String> {
        let pair = Ed25519KeyPair::from_pkcs8(&pkcs8_der)
            .map_err(|_| "parse Ed25519 PKCS#8 failed".to_owned())?;
        let pub_slice = pair.public_key().as_ref();
        let mut raw_public = [0u8; 32];
        raw_public.copy_from_slice(pub_slice);
        let spki_der = ed25519_spki_der_from_raw(&raw_public);
        let public_key_pem = ed25519_spki_pem_from_raw(&raw_public);
        let thumbprint = URL_SAFE_NO_PAD.encode(Sha256::digest(spki_der));
        Ok(Self {
            pkcs8_der,
            raw_public,
            spki_der,
            public_key_pem,
            thumbprint,
        })
    }

    pub fn public_key_pem(&self) -> &str {
        &self.public_key_pem
    }

    pub fn raw_public_key(&self) -> &[u8; 32] {
        &self.raw_public
    }

    pub fn spki_der(&self) -> &[u8; 44] {
        &self.spki_der
    }

    pub fn host_key_thumbprint(&self) -> &str {
        &self.thumbprint
    }

    pub fn sign_jwt<T: Serialize>(&self, typ: &str, claims: &T) -> Result<String, String> {
        let pair = Ed25519KeyPair::from_pkcs8(&self.pkcs8_der)
            .map_err(|_| "load Ed25519 keypair for signing".to_owned())?;
        let header = json!({
            "alg": "EdDSA",
            "typ": typ,
        });
        let h_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).map_err(|e| e.to_string())?);
        let p_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).map_err(|e| e.to_string())?);
        let input = format!("{h_b64}.{p_b64}");
        let sig = pair.sign(input.as_bytes());
        Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref())))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayJwtFailureReason {
    Malformed,
    InvalidSignature,
    WrongTyp,
    IssuerMismatch,
    AudienceMismatch,
    ClockSkew,
    Expired,
}

#[derive(Clone, Debug)]
pub struct RelayJwtVerifyError {
    pub reason: RelayJwtFailureReason,
    pub message: String,
}

#[derive(Deserialize)]
struct RelayJwtHeader {
    alg: String,
    typ: String,
}

#[derive(Deserialize)]
struct RegisteredRelayClaims {
    iss: String,
    aud: Value,
    #[allow(dead_code)]
    sub: Option<String>,
    jti: String,
    iat: i64,
    exp: i64,
}

fn audience_matches(aud: &Value, expected: &str) -> bool {
    match aud {
        Value::String(s) => s.trim_end_matches('/') == expected.trim_end_matches('/'),
        Value::Array(items) => items.iter().any(|item| {
            item.as_str()
                .is_some_and(|s| s.trim_end_matches('/') == expected.trim_end_matches('/'))
        }),
        _ => false,
    }
}

/// Verifies an Ed25519 (`EdDSA`) relay JWT, checking signature BEFORE `iat`/`exp`
/// so valid tokens from a skewed clock report `ClockSkew`.
pub fn verify_relay_ed25519_jwt<T: DeserializeOwned>(
    token: &str,
    public_key_pem_or_b64: &str,
    expected_typ: &str,
    expected_iss: Option<&str>,
    expected_aud: Option<&str>,
    now_epoch_seconds: i64,
    max_skew_seconds: i64,
) -> Result<(T, String), RelayJwtVerifyError> {
    let parts: Vec<&str> = token.trim().split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
        return Err(RelayJwtVerifyError {
            reason: RelayJwtFailureReason::Malformed,
            message: "Malformed compact JWT".into(),
        });
    }
    let header_bytes = URL_SAFE_NO_PAD
        .decode(parts[0])
        .map_err(|_| RelayJwtVerifyError {
            reason: RelayJwtFailureReason::Malformed,
            message: "Invalid base64url JWT header".into(),
        })?;
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|_| RelayJwtVerifyError {
            reason: RelayJwtFailureReason::Malformed,
            message: "Invalid base64url JWT payload".into(),
        })?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|_| RelayJwtVerifyError {
            reason: RelayJwtFailureReason::Malformed,
            message: "Invalid base64url JWT signature".into(),
        })?;

    let header: RelayJwtHeader =
        serde_json::from_slice(&header_bytes).map_err(|_| RelayJwtVerifyError {
            reason: RelayJwtFailureReason::Malformed,
            message: "Invalid JWT header JSON".into(),
        })?;
    if header.alg != "EdDSA" {
        return Err(RelayJwtVerifyError {
            reason: RelayJwtFailureReason::Malformed,
            message: "Relay JWT alg must be EdDSA".into(),
        });
    }
    if header.typ != expected_typ {
        return Err(RelayJwtVerifyError {
            reason: RelayJwtFailureReason::WrongTyp,
            message: format!("Expected JWT typ {expected_typ}, got {}", header.typ),
        });
    }

    let raw_pub =
        decode_pem_or_b64_ed25519_public_key(public_key_pem_or_b64).map_err(|e| {
            RelayJwtVerifyError {
                reason: RelayJwtFailureReason::Malformed,
                message: e,
            }
        })?;
    let verifier = UnparsedPublicKey::new(&ED25519, &raw_pub);
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    verifier
        .verify(signing_input.as_bytes(), &sig_bytes)
        .map_err(|_| RelayJwtVerifyError {
            reason: RelayJwtFailureReason::InvalidSignature,
            message: "Invalid Ed25519 JWT signature".into(),
        })?;

    let reg: RegisteredRelayClaims =
        serde_json::from_slice(&payload_bytes).map_err(|e| RelayJwtVerifyError {
            reason: RelayJwtFailureReason::Malformed,
            message: format!("Missing registered JWT claims: {e}"),
        })?;
    if reg.jti.trim().is_empty() {
        return Err(RelayJwtVerifyError {
            reason: RelayJwtFailureReason::Malformed,
            message: "Empty JWT jti".into(),
        });
    }
    if let Some(iss) = expected_iss {
        if reg.iss.trim_end_matches('/') != iss.trim_end_matches('/') {
            return Err(RelayJwtVerifyError {
                reason: RelayJwtFailureReason::IssuerMismatch,
                message: format!("JWT issuer mismatch: expected {iss}, got {}", reg.iss),
            });
        }
    }
    if let Some(aud) = expected_aud {
        if !audience_matches(&reg.aud, aud) {
            return Err(RelayJwtVerifyError {
                reason: RelayJwtFailureReason::AudienceMismatch,
                message: format!("JWT audience mismatch: expected {aud}"),
            });
        }
    }

    if reg.iat > now_epoch_seconds + max_skew_seconds {
        return Err(RelayJwtVerifyError {
            reason: RelayJwtFailureReason::ClockSkew,
            message: "JWT iat is in the future beyond clock skew tolerance".into(),
        });
    }
    if now_epoch_seconds > reg.exp + max_skew_seconds {
        let reason = if (now_epoch_seconds - reg.iat).abs() > max_skew_seconds && reg.exp >= reg.iat
        {
            RelayJwtFailureReason::ClockSkew
        } else {
            RelayJwtFailureReason::Expired
        };
        return Err(RelayJwtVerifyError {
            reason,
            message: "JWT has expired or clock is skewed".into(),
        });
    }

    let claims: T = serde_json::from_slice(&payload_bytes).map_err(|e| RelayJwtVerifyError {
        reason: RelayJwtFailureReason::Malformed,
        message: format!("Invalid JWT claims payload: {e}"),
    })?;
    Ok((claims, reg.jti))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpop_es256_verifies_thumbprint_ath_and_detects_clock_skew_only_when_signature_valid() {
        let client = DpopClientKeyPair::generate().unwrap();
        let now = 1_780_000_000i64;
        let url = "https://api.eastforceglobal.com/kivio-link/t/env-1/oauth/token?foo=bar";
        let proof = client
            .sign_proof("POST", url, now, Some("jti-1"), Some("tok_abc"))
            .unwrap();

        let verified = verify_dpop_proof(DpopVerifyInput {
            proof: Some(&proof),
            method: "POST",
            url: "https://api.eastforceglobal.com/kivio-link/t/env-1/oauth/token",
            now_epoch_seconds: now + 10,
            expected_thumbprint: Some(client.thumbprint()),
            expected_access_token: Some("tok_abc"),
            max_skew_seconds: None,
        })
        .unwrap();
        assert_eq!(verified.thumbprint, client.thumbprint());
        assert_eq!(verified.jti, "jti-1");

        // Valid signature + skewed iat (>300s) -> ClockSkew!
        let skewed_err = verify_dpop_proof(DpopVerifyInput {
            proof: Some(&proof),
            method: "POST",
            url: "https://api.eastforceglobal.com/kivio-link/t/env-1/oauth/token",
            now_epoch_seconds: now + 600,
            expected_thumbprint: Some(client.thumbprint()),
            expected_access_token: Some("tok_abc"),
            max_skew_seconds: None,
        })
        .unwrap_err();
        assert_eq!(skewed_err.reason, DpopFailureReason::ClockSkew);

        // Tampered signature + skewed iat -> InvalidProof (never leaks ClockSkew on bad signature!)
        let mut tampered = proof.clone();
        let last = if tampered.ends_with('A') { 'B' } else { 'A' };
        tampered.pop();
        tampered.push(last);
        let bad_sig_err = verify_dpop_proof(DpopVerifyInput {
            proof: Some(&tampered),
            method: "POST",
            url: "https://api.eastforceglobal.com/kivio-link/t/env-1/oauth/token",
            now_epoch_seconds: now + 600,
            expected_thumbprint: None,
            expected_access_token: Some("tok_abc"),
            max_skew_seconds: None,
        })
        .unwrap_err();
        assert_eq!(bad_sig_err.reason, DpopFailureReason::InvalidProof);

        let code = connect_device_verification_code(client.thumbprint());
        assert_eq!(code.len(), 9);
        assert_eq!(&code[4..5], "-");
    }

    #[test]
    fn ed25519_environment_signing_key_persists_privately_and_roundtrips_relay_jwt() {
        let dir = tempfile::tempdir().unwrap();
        let key = EnvironmentSigningKey::load_or_init(dir.path()).unwrap();
        let reloaded = EnvironmentSigningKey::load_or_init(dir.path()).unwrap();
        assert_eq!(key.public_key_pem(), reloaded.public_key_pem());
        assert_eq!(key.host_key_thumbprint(), reloaded.host_key_thumbprint());

        let now = 1_780_000_000i64;
        let claims = json!({
            "iss": env_issuer("env-42"),
            "aud": "https://api.eastforceglobal.com/kivio-link",
            "sub": "env-42",
            "jti": "jti-ed-1",
            "iat": now,
            "exp": now + 300,
            "environmentId": "env-42",
            "nonce": "n-123",
        });
        let jwt = key.sign_jwt(MINT_RESPONSE_TYP, &claims).unwrap();
        let (decoded, jti): (Value, String) = verify_relay_ed25519_jwt(
            &jwt,
            key.public_key_pem(),
            MINT_RESPONSE_TYP,
            Some("kivio-env:env-42"),
            Some("https://api.eastforceglobal.com/kivio-link/"),
            now + 5,
            60,
        )
        .unwrap();
        assert_eq!(jti, "jti-ed-1");
        assert_eq!(decoded["nonce"], "n-123");

        let hr_code = host_request_verification_code("hr_123", key.host_key_thumbprint());
        assert_eq!(hr_code.len(), 9);
        assert_eq!(&hr_code[4..5], "-");
    }
}
