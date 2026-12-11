use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::der::pem::LineEnding;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use p256::EncodedPoint;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use url::Url;

pub const DPOP_TYP: &str = "dpop+jwt";
pub const DPOP_ALG: &str = "ES256";
pub const DPOP_MAX_CLOCK_SKEW_SECONDS: i64 = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DpopPublicJwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DpopPrivateJwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
    pub d: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DpopFailureCode {
    MissingProof,
    MalformedProof,
    KeyMismatch,
    MethodMismatch,
    UrlMismatch,
    AccessTokenHashMismatch,
    InvalidSignature,
    ClockSkew,
    Replay,
    InvalidProof,
}

impl DpopFailureCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MissingProof => "missing_proof",
            Self::MalformedProof => "malformed_proof",
            Self::KeyMismatch => "key_mismatch",
            Self::MethodMismatch => "method_mismatch",
            Self::UrlMismatch => "url_mismatch",
            Self::AccessTokenHashMismatch => "access_token_hash_mismatch",
            Self::InvalidSignature => "invalid_signature",
            Self::ClockSkew => "clock_skew",
            Self::Replay => "replay",
            Self::InvalidProof => "invalid_proof",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpopVerifyError {
    pub code: DpopFailureCode,
    pub reason: String,
    pub server_time_ms: i64,
}

impl fmt::Display for DpopVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.reason, self.code.as_str())
    }
}

impl std::error::Error for DpopVerifyError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDpopProof {
    pub thumbprint: String,
    pub jti: String,
    pub iat: i64,
    pub htm: String,
    pub htu: String,
    pub ath: Option<String>,
    pub jwk: DpopPublicJwk,
}

#[derive(Debug, Clone)]
pub struct DpopVerifyInput<'a> {
    pub proof: Option<&'a str>,
    pub method: &'a str,
    pub url: &'a str,
    pub now_epoch_seconds: i64,
    pub expected_thumbprint: Option<&'a str>,
    pub expected_access_token: Option<&'a str>,
    pub max_skew_seconds: i64,
}

impl<'a> DpopVerifyInput<'a> {
    pub fn new(
        proof: Option<&'a str>,
        method: &'a str,
        url: &'a str,
        now_epoch_seconds: i64,
    ) -> Self {
        Self {
            proof,
            method,
            url,
            now_epoch_seconds,
            expected_thumbprint: None,
            expected_access_token: None,
            max_skew_seconds: DPOP_MAX_CLOCK_SKEW_SECONDS,
        }
    }
}

fn canonical_base64url_decode(value: &str) -> Option<Vec<u8>> {
    let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
    if URL_SAFE_NO_PAD.encode(&bytes) != value {
        return None;
    }
    Some(bytes)
}

fn verifying_key_from_jwk(jwk: &DpopPublicJwk) -> Option<VerifyingKey> {
    if jwk.kty != "EC" || jwk.crv != "P-256" {
        return None;
    }
    let x = canonical_base64url_decode(&jwk.x)?;
    let y = canonical_base64url_decode(&jwk.y)?;
    if x.len() != 32 || y.len() != 32 {
        return None;
    }
    let mut uncompressed = [0u8; 65];
    uncompressed[0] = 0x04;
    uncompressed[1..33].copy_from_slice(&x);
    uncompressed[33..65].copy_from_slice(&y);
    let point = EncodedPoint::from_bytes(uncompressed).ok()?;
    VerifyingKey::from_encoded_point(&point).ok()
}

/// Computes the RFC 7638 JWK SHA-256 thumbprint for an EC P-256 public JWK:
/// `base64url_no_pad(SHA-256('{"crv":"P-256","kty":"EC","x":"<x>","y":"<y>"}'))`.
pub fn compute_dpop_jwk_thumbprint(jwk: &DpopPublicJwk) -> Result<String, DpopVerifyError> {
    if verifying_key_from_jwk(jwk).is_none() {
        return Err(DpopVerifyError {
            code: DpopFailureCode::MalformedProof,
            reason: "Invalid P-256 public JWK.".to_string(),
            server_time_ms: 0,
        });
    }
    // Lexicographical RFC 7638 canonical JSON without whitespace: crv, kty, x, y.
    // x and y are verified canonical base64url strings (A-Za-z0-9-_), so no JSON escaping occurs.
    let canonical = format!(
        r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
        jwk.crv, jwk.kty, jwk.x, jwk.y
    );
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes())))
}

/// Computes the RFC 9449 `ath` claim: `base64url_no_pad(SHA-256(access_token))`.
pub fn compute_dpop_ath(access_token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(access_token.as_bytes()))
}

/// Normalizes an HTTP URI for RFC 9449 `htu` comparison by stripping query and fragment.
pub fn normalize_dpop_htu(raw_url: &str) -> Option<String> {
    let mut parsed = Url::parse(raw_url.trim()).ok()?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return None,
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    Some(parsed.to_string())
}

#[derive(Clone)]
pub struct DpopKeyPair {
    signing_key: SigningKey,
    public_jwk: DpopPublicJwk,
    thumbprint: String,
}

impl fmt::Debug for DpopKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DpopKeyPair")
            .field("thumbprint", &self.thumbprint)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct OutboundDpopHeader<'a> {
    typ: &'static str,
    alg: &'static str,
    jwk: &'a DpopPublicJwk,
}

#[derive(Serialize)]
struct OutboundDpopPayload<'a> {
    htm: &'a str,
    htu: &'a str,
    iat: i64,
    jti: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    ath: Option<String>,
}

impl DpopKeyPair {
    pub fn generate() -> Self {
        let signing_key = SigningKey::random(&mut OsRng);
        Self::from_signing_key(signing_key)
    }

    pub fn from_signing_key(signing_key: SigningKey) -> Self {
        let verifying_key = signing_key.verifying_key();
        let point = verifying_key.to_encoded_point(false);
        let x = URL_SAFE_NO_PAD.encode(point.x().expect("uncompressed P-256 point has x"));
        let y = URL_SAFE_NO_PAD.encode(point.y().expect("uncompressed P-256 point has y"));
        let public_jwk = DpopPublicJwk {
            kty: "EC".to_string(),
            crv: "P-256".to_string(),
            x,
            y,
        };
        let thumbprint =
            compute_dpop_jwk_thumbprint(&public_jwk).expect("generated P-256 JWK is valid");
        Self {
            signing_key,
            public_jwk,
            thumbprint,
        }
    }

    pub fn from_pkcs8_pem(pem: &str) -> Result<Self, String> {
        let normalized = pem.replace("\\n", "\n").trim().to_string();
        let signing_key =
            SigningKey::from_pkcs8_pem(&normalized).map_err(|e| format!("invalid P-256 PEM: {e}"))?;
        Ok(Self::from_signing_key(signing_key))
    }

    pub fn to_pkcs8_pem(&self) -> Result<String, String> {
        let pem = self
            .signing_key
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|e| format!("failed to encode P-256 PEM: {e}"))?;
        Ok(pem.trim().to_string())
    }

    pub fn from_private_jwk(jwk: &DpopPrivateJwk) -> Result<Self, String> {
        if jwk.kty != "EC" || jwk.crv != "P-256" {
            return Err("unsupported JWK curve".to_string());
        }
        let d_bytes = canonical_base64url_decode(&jwk.d)
            .ok_or_else(|| "invalid canonical base64url 'd' parameter".to_string())?;
        let signing_key = SigningKey::from_slice(&d_bytes)
            .map_err(|e| format!("invalid P-256 scalar: {e}"))?;
        let pair = Self::from_signing_key(signing_key);
        if pair.public_jwk.x != jwk.x || pair.public_jwk.y != jwk.y {
            return Err("private JWK scalar does not match public coordinates".to_string());
        }
        Ok(pair)
    }

    pub fn to_private_jwk(&self) -> DpopPrivateJwk {
        let d = URL_SAFE_NO_PAD.encode(self.signing_key.to_bytes());
        DpopPrivateJwk {
            kty: self.public_jwk.kty.clone(),
            crv: self.public_jwk.crv.clone(),
            x: self.public_jwk.x.clone(),
            y: self.public_jwk.y.clone(),
            d,
        }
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
        jti: &str,
        access_token: Option<&str>,
    ) -> Result<String, String> {
        let htu = normalize_dpop_htu(url).ok_or_else(|| format!("invalid DPoP htu URL: {url}"))?;
        let header = OutboundDpopHeader {
            typ: DPOP_TYP,
            alg: DPOP_ALG,
            jwk: &self.public_jwk,
        };
        let payload = OutboundDpopPayload {
            htm: &method.to_ascii_uppercase(),
            htu: &htu,
            iat,
            jti,
            ath: access_token.map(compute_dpop_ath),
        };
        let h_b64 = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&header).map_err(|e| format!("serialize DPoP header: {e}"))?,
        );
        let p_b64 = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&payload).map_err(|e| format!("serialize DPoP payload: {e}"))?,
        );
        let signing_input = format!("{h_b64}.{p_b64}");
        let sig: Signature = self.signing_key.sign(signing_input.as_bytes());
        let s_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        Ok(format!("{signing_input}.{s_b64}"))
    }
}

#[derive(Deserialize)]
struct InboundDpopPayload {
    htm: String,
    htu: String,
    jti: String,
    iat: i64,
    #[serde(default)]
    ath: Option<String>,
}

/// Verifies an ES256 DPoP proof JWT against request method, URL, optional expected JWK thumbprint,
/// optional bound access token (`ath`), and time window.
/// Verifies ECDSA P-256 signature BEFORE time-window check so clock skew returns `DpopFailureCode::ClockSkew`.
pub fn verify_dpop_proof(input: &DpopVerifyInput<'_>) -> Result<VerifiedDpopProof, DpopVerifyError> {
    let server_time_ms = input.now_epoch_seconds.saturating_mul(1_000);
    let fail = |code: DpopFailureCode, reason: &str| DpopVerifyError {
        code,
        reason: reason.to_string(),
        server_time_ms,
    };

    let Some(raw_proof) = input.proof.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(fail(DpopFailureCode::MissingProof, "Missing DPoP proof."));
    };

    let mut parts = raw_proof.split('.');
    let (Some(h_b64), Some(p_b64), Some(s_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(fail(
            DpopFailureCode::MalformedProof,
            "Invalid DPoP compact JWT.",
        ));
    };
    if h_b64.is_empty() || p_b64.is_empty() || s_b64.is_empty() {
        return Err(fail(
            DpopFailureCode::MalformedProof,
            "Invalid DPoP compact JWT.",
        ));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(h_b64)
        .map_err(|_| fail(DpopFailureCode::MalformedProof, "Invalid DPoP JWT header."))?;
    let header_val: serde_json::Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| fail(DpopFailureCode::MalformedProof, "Invalid DPoP JWT header."))?;
    let Some(header_obj) = header_val.as_object() else {
        return Err(fail(
            DpopFailureCode::MalformedProof,
            "Invalid DPoP JWT header.",
        ));
    };
    if header_obj.get("typ").and_then(|v| v.as_str()) != Some(DPOP_TYP)
        || header_obj.get("alg").and_then(|v| v.as_str()) != Some(DPOP_ALG)
    {
        return Err(fail(
            DpopFailureCode::MalformedProof,
            "Invalid DPoP JWT header typ or alg.",
        ));
    }
    let Some(jwk_val) = header_obj.get("jwk") else {
        return Err(fail(
            DpopFailureCode::MalformedProof,
            "Missing JWK in DPoP header.",
        ));
    };
    // Private parameter 'd' must NEVER appear in a public DPoP header JWK.
    if jwk_val.as_object().is_none_or(|o| o.contains_key("d")) {
        return Err(fail(
            DpopFailureCode::MalformedProof,
            "Private key material forbidden in DPoP header JWK.",
        ));
    }
    let jwk: DpopPublicJwk = serde_json::from_value(jwk_val.clone())
        .map_err(|_| fail(DpopFailureCode::MalformedProof, "Invalid DPoP public JWK."))?;

    let Some(verifying_key) = verifying_key_from_jwk(&jwk) else {
        return Err(fail(
            DpopFailureCode::MalformedProof,
            "Invalid P-256 public key coordinates.",
        ));
    };
    let thumbprint = compute_dpop_jwk_thumbprint(&jwk).map_err(|mut e| {
        e.server_time_ms = server_time_ms;
        e
    })?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(p_b64)
        .map_err(|_| fail(DpopFailureCode::MalformedProof, "Invalid DPoP JWT payload."))?;
    let payload: InboundDpopPayload = serde_json::from_slice(&payload_bytes)
        .map_err(|_| fail(DpopFailureCode::MalformedProof, "Invalid DPoP JWT payload."))?;
    if payload.htm.trim().is_empty()
        || payload.htu.trim().is_empty()
        || payload.jti.trim().is_empty()
    {
        return Err(fail(
            DpopFailureCode::MalformedProof,
            "DPoP htm, htu, and jti must be non-empty.",
        ));
    }

    if let Some(expected) = input.expected_thumbprint {
        if thumbprint != expected {
            return Err(fail(
                DpopFailureCode::KeyMismatch,
                "DPoP key thumbprint mismatch.",
            ));
        }
    }
    if !payload.htm.eq_ignore_ascii_case(input.method) {
        return Err(fail(
            DpopFailureCode::MethodMismatch,
            "DPoP method mismatch.",
        ));
    }
    let Some(normalized_htu) = normalize_dpop_htu(input.url) else {
        return Err(fail(
            DpopFailureCode::UrlMismatch,
            "Invalid expected DPoP URL.",
        ));
    };
    if payload.htu != normalized_htu {
        return Err(fail(DpopFailureCode::UrlMismatch, "DPoP URL mismatch."));
    }
    if let Some(expected_token) = input.expected_access_token {
        let expected_ath = compute_dpop_ath(expected_token);
        if payload.ath.as_deref() != Some(expected_ath.as_str()) {
            return Err(fail(
                DpopFailureCode::AccessTokenHashMismatch,
                "DPoP access token hash mismatch.",
            ));
        }
    }

    let Some(sig_bytes) = canonical_base64url_decode(s_b64) else {
        return Err(fail(
            DpopFailureCode::InvalidProof,
            "Non-canonical DPoP signature encoding.",
        ));
    };
    let Ok(signature) = Signature::from_slice(&sig_bytes) else {
        return Err(fail(
            DpopFailureCode::InvalidSignature,
            "Invalid DPoP signature length.",
        ));
    };

    let signing_input = format!("{h_b64}.{p_b64}");
    if verifying_key
        .verify(signing_input.as_bytes(), &signature)
        .is_err()
    {
        return Err(fail(
            DpopFailureCode::InvalidSignature,
            "Invalid DPoP signature.",
        ));
    }

    let max_skew = input.max_skew_seconds.max(0);
    if (input.now_epoch_seconds - payload.iat).abs() > max_skew {
        return Err(fail(
            DpopFailureCode::ClockSkew,
            "DPoP proof is outside the allowed clock skew window.",
        ));
    }

    Ok(VerifiedDpopProof {
        thumbprint,
        jti: payload.jti,
        iat: payload.iat,
        htm: payload.htm,
        htu: payload.htu,
        ath: payload.ath,
        jwk,
    })
}
