use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::Rng;
use sha2::{Digest, Sha256};

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
pub const PAIRING_CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
pub const CROCKFORD_CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Derives a short `XXXX-XXXX` device verification code from a DPoP JWK SHA-256 thumbprint.
/// Both the waiting client and the approving host/device compute the exact same code locally.
pub fn connect_device_verification_code(proof_key_thumbprint: &str) -> String {
    let mut chars = String::with_capacity(9);
    for (idx, b) in proof_key_thumbprint.bytes().take(8).enumerate() {
        if idx == 4 {
            chars.push('-');
        }
        let pos = BASE64URL_ALPHABET
            .iter()
            .position(|&c| c == b)
            .unwrap_or(0);
        let mapped = PAIRING_CODE_ALPHABET[pos % PAIRING_CODE_ALPHABET.len()] as char;
        chars.push(mapped);
    }
    // Pad deterministically if callers ever pass a shorter string in edge tests.
    while chars.len() < 9 {
        if chars.len() == 4 {
            chars.push('-');
        } else {
            chars.push(PAIRING_CODE_ALPHABET[0] as char);
        }
    }
    chars
}

/// Derives a 40-bit `XXXX-XXXX` Crockford Base32 verification code for `kivio link --for <email>`
/// bound to both server-assigned `request_id` and `host_key_thumbprint`.
pub fn host_request_verification_code(request_id: &str, host_key_thumbprint: &str) -> String {
    let input = format!("kivio-host-request-code-v1:{request_id}:{host_key_thumbprint}");
    let digest = Sha256::digest(input.as_bytes());
    let mut bits: u64 = 0;
    for &byte in &digest[..5] {
        bits = (bits << 8) | u64::from(byte);
    }
    let mut out = String::with_capacity(9);
    for idx in 0..8 {
        if idx == 4 {
            out.push('-');
        }
        let shift = 35 - (idx * 5);
        let symbol = CROCKFORD_CODE_ALPHABET[((bits >> shift) & 0x1f) as usize] as char;
        out.push(symbol);
    }
    out
}

/// Computes a privacy-preserving digest of a normalized recipient email address.
pub fn host_request_address_digest(email: &str) -> String {
    let normalized = email.trim().to_ascii_lowercase();
    let input = format!("kivio-host-request-address-v1:{normalized}");
    URL_SAFE_NO_PAD.encode(Sha256::digest(input.as_bytes()))
}

/// Masks an email address for CLI/log display (e.g. `z***@example.com`).
pub fn mask_email_address(email: &str) -> String {
    let trimmed = email.trim();
    match trimmed.rfind('@') {
        Some(at) if at > 0 => {
            let first = trimmed.chars().next().unwrap_or('*');
            format!("{first}***{}", &trimmed[at..])
        }
        _ => "***".to_string(),
    }
}

/// Generates a random human-friendly `XXXX-XXXX` code for OAuth Device Authorization Grant.
pub fn generate_user_device_code() -> String {
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(9);
    for idx in 0..8 {
        if idx == 4 {
            out.push('-');
        }
        let symbol = PAIRING_CODE_ALPHABET[rng.gen_range(0..PAIRING_CODE_ALPHABET.len())] as char;
        out.push(symbol);
    }
    out
}
