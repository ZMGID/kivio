//! HMAC-SHA256 signed asset URLs (`GET /api/v1/assets/:token/:filename`):
//! - 1-hour TTL rounded up to 30-minute time buckets (`1_800_000 ms`) for browser cache hits.
//! - `(dev, ino)` inode verification on serve so swapped symlinks or replaced files fail closed.
//! - Strict denylist blocking `kivio_link/`, `remote_web/`, `im/credentials/`, `provider-oauth/`,
//!   `external-cli-providers/`, `mcp-oauth/`, `*.sqlite*`, `settings.json`, and dotfiles.
//! - Relative static asset resolution sandbox for `html_render` HTML attachments.

use std::fs;
use std::path::{Component, Path, PathBuf};

use aws_lc_rs::hmac;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::crypto::constant_time_eq;
use super::storage::{ensure_private_dir, kivio_link_dir, read_private_json, write_private_json};

pub const ASSET_ROUTE_PREFIX: &str = "/api/v1/assets";
pub const PREVIEW_ROUTE_PREFIX: &str = "/api/v1/preview/signed";
pub const ASSET_TTL_MS: i64 = 60 * 60 * 1000;
pub const ASSET_BUCKET_MS: i64 = 30 * 60 * 1000;
const ASSET_SIGNING_KEY_FILE: &str = "asset_signing_key.json";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredAssetKey {
    secret_base64: String,
    created_at: i64,
}

#[derive(Clone)]
pub struct AssetSigner {
    secret: [u8; 32],
}

impl AssetSigner {
    pub fn load_or_init(app_data_dir: &Path) -> Result<Self, String> {
        let dir = kivio_link_dir(app_data_dir);
        ensure_private_dir(&dir)?;
        let path = dir.join(ASSET_SIGNING_KEY_FILE);
        if let Some(stored) = read_private_json::<StoredAssetKey>(&path, "asset_signing_key")? {
            if let Ok(bytes) = URL_SAFE_NO_PAD.decode(&stored.secret_base64) {
                if bytes.len() == 32 {
                    let mut secret = [0u8; 32];
                    secret.copy_from_slice(&bytes);
                    return Ok(Self { secret });
                }
            }
        }
        let mut secret = [0u8; 32];
        OsRng.fill_bytes(&mut secret);
        write_private_json(
            &path,
            &StoredAssetKey {
                secret_base64: URL_SAFE_NO_PAD.encode(secret),
                created_at: chrono::Utc::now().timestamp_millis(),
            },
            "asset_signing_key",
        )?;
        Ok(Self { secret })
    }

    pub fn sign_payload(&self, encoded_payload: &str) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.secret);
        let tag = hmac::sign(&key, encoded_payload.as_bytes());
        URL_SAFE_NO_PAD.encode(tag.as_ref())
    }

    pub fn verify_payload(&self, encoded_payload: &str, signature_b64: &str) -> bool {
        let Ok(given) = URL_SAFE_NO_PAD.decode(signature_b64) else {
            return false;
        };
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.secret);
        let expected = hmac::sign(&key, encoded_payload.as_bytes());
        constant_time_eq(expected.as_ref(), &given)
    }
}

/// Rounds `raw_expires_at_ms` UP to the nearest 30-minute boundary (`1_800_000 ms`).
pub fn bucket_asset_expiry_ms(now_ms: i64) -> i64 {
    let raw = now_ms.saturating_add(ASSET_TTL_MS);
    let rem = raw.rem_euclid(ASSET_BUCKET_MS);
    if rem == 0 {
        raw
    } else {
        raw.saturating_add(ASSET_BUCKET_MS - rem)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SignedAssetClaims {
    ExactFile {
        v: u8,
        path: String,
        dev: u64,
        ino: u64,
        exp_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_name: Option<String>,
        #[serde(default)]
        download: bool,
    },
    HtmlSandbox {
        v: u8,
        base_dir: String,
        entry_name: String,
        dev: u64,
        ino: u64,
        exp_ms: i64,
    },
    HtmlPreview {
        v: u8,
        preview_path: String,
        exp_ms: i64,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct SignedAssetUrlResult {
    pub url: String,
    pub relative_url: String,
    pub expires_at: i64,
    pub file_name: String,
}

#[derive(Clone, Debug)]
pub struct ResolvedSignedAsset {
    pub canonical_path: PathBuf,
    pub mime_type: String,
    pub is_html_document: bool,
    pub download_name: Option<String>,
    pub expires_at: i64,
}

/// Strict defense-in-depth denylist for any path relative to `app_data_dir` (or anywhere).
pub fn is_denied_sensitive_path(path: &Path) -> bool {
    path.components().any(|comp| {
        let name = comp.as_os_str().to_string_lossy().to_ascii_lowercase();
        name.starts_with('.')
            || name.contains(':')
            || name.starts_with("settings-recovery-")
            || name.contains(".sqlite")
            || matches!(
                name.as_str(),
                "kivio_link"
                    | "remote_web"
                    | "provider-oauth"
                    | "external-cli-providers"
                    | "credentials"
                    | "mcp-oauth"
                    | "auth.json"
                    | "settings.json"
                    | "webdav.json"
                    | "secrets.json"
                    | "server-runtime.json"
            )
    })
}

pub fn is_allowed_appdata_relative_asset(relative: &Path) -> bool {
    if is_denied_sensitive_path(relative) {
        return false;
    }
    let mut parts = Vec::new();
    for comp in relative.components() {
        match comp {
            Component::Normal(n) => parts.push(n.to_string_lossy().to_ascii_lowercase()),
            _ => return false,
        }
    }
    if parts.len() < 2 {
        return false;
    }
    match parts[0].as_str() {
        "assets" | "conversations" | "media-station" | "media_station" | "artifacts"
        | "lens-history" | "notes" | "reading" => true,
        "bots" => parts.len() >= 4 && matches!(parts[2].as_str(), "inbox" | "references" | "pages"),
        _ => false,
    }
}

fn is_allowed_html_subresource_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "css"
            | "js"
            | "mjs"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "svg"
            | "avif"
            | "ico"
            | "bmp"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "mp4"
            | "m4v"
            | "webm"
            | "ogv"
            | "mp3"
            | "m4a"
            | "wav"
            | "ogg"
            | "opus"
            | "flac"
            | "aac"
            | "json"
    )
}

fn file_dev_ino(meta: &fs::Metadata) -> (u64, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        (0, meta.len())
    }
}

fn is_html_attachment(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "html" | "htm"))
}

fn validate_target_within_allowed_roots(
    canonical_file: &Path,
    canonical_data_root: &Path,
    allowed_workspace_roots: &[PathBuf],
) -> bool {
    if let Ok(rel) = canonical_file.strip_prefix(canonical_data_root) {
        return is_allowed_appdata_relative_asset(rel);
    }
    for ws_root in allowed_workspace_roots {
        if let Ok(canon_ws) = ws_root.canonicalize() {
            if !canon_ws.starts_with(canonical_data_root)
                && !canonical_data_root.starts_with(&canon_ws)
            {
                if let Ok(rel) = canonical_file.strip_prefix(&canon_ws) {
                    if !is_denied_sensitive_path(rel) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub fn issue_signed_asset_url(
    signer: &AssetSigner,
    app_data_dir: &Path,
    requested_path: &str,
    allowed_workspace_roots: &[PathBuf],
    download: bool,
    now_ms: i64,
) -> Result<SignedAssetUrlResult, String> {
    let trimmed = requested_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Invalid asset path".into());
    }
    if let Some(preview_raw) = trimmed
        .strip_prefix("kivio-preview:")
        .or_else(|| trimmed.strip_prefix("preview:"))
    {
        let preview_path = preview_raw.trim().trim_start_matches('/');
        if preview_path.is_empty()
            || preview_path.contains(['\r', '\n', '\\', '\0'])
            || Path::new(preview_path)
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err("Invalid HTML preview path".into());
        }
        let exp_ms = bucket_asset_expiry_ms(now_ms);
        let claims = SignedAssetClaims::HtmlPreview {
            v: 1,
            preview_path: preview_path.to_owned(),
            exp_ms,
        };
        let payload_json =
            serde_json::to_vec(&claims).map_err(|e| format!("encode preview claims: {e}"))?;
        let encoded_payload = URL_SAFE_NO_PAD.encode(&payload_json);
        let sig = signer.sign_payload(&encoded_payload);
        let token = format!("{encoded_payload}.{sig}");
        let relative_url = format!("{PREVIEW_ROUTE_PREFIX}/{token}");
        return Ok(SignedAssetUrlResult {
            url: relative_url.clone(),
            relative_url,
            expires_at: exp_ms,
            file_name: "preview.html".into(),
        });
    }
    let raw_path = Path::new(trimmed);
    if raw_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("Parent directory traversal is forbidden".into());
    }
    let canonical_data_root = app_data_dir
        .canonicalize()
        .map_err(|e| format!("canonicalize app_data_dir: {e}"))?;
    let candidate = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        canonical_data_root.join(raw_path)
    };
    if let Ok(rel_pre) = candidate.strip_prefix(&canonical_data_root) {
        if is_denied_sensitive_path(rel_pre) {
            return Err("Access to private application path is forbidden".into());
        }
    }
    let canonical_file = candidate
        .canonicalize()
        .map_err(|_| "Asset file not found or inaccessible".to_owned())?;
    let meta =
        fs::metadata(&canonical_file).map_err(|_| "Asset metadata unavailable".to_owned())?;
    if !meta.is_file() {
        return Err("Asset must be a regular file".into());
    }
    if !validate_target_within_allowed_roots(
        &canonical_file,
        &canonical_data_root,
        allowed_workspace_roots,
    ) {
        return Err("Asset path is outside permitted directories".into());
    }

    let (dev, ino) = file_dev_ino(&meta);
    let exp_ms = bucket_asset_expiry_ms(now_ms);
    let file_name = canonical_file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Invalid asset filename".to_owned())?
        .to_owned();

    let claims = if !download && is_html_attachment(&canonical_file) {
        let base_dir = canonical_file
            .parent()
            .ok_or_else(|| "Missing HTML attachment directory".to_owned())?;
        SignedAssetClaims::HtmlSandbox {
            v: 1,
            base_dir: base_dir.to_string_lossy().into_owned(),
            entry_name: file_name.clone(),
            dev,
            ino,
            exp_ms,
        }
    } else {
        SignedAssetClaims::ExactFile {
            v: 1,
            path: canonical_file.to_string_lossy().into_owned(),
            dev,
            ino,
            exp_ms,
            file_name: Some(file_name.clone()),
            download,
        }
    };

    let payload_json =
        serde_json::to_vec(&claims).map_err(|e| format!("encode asset claims: {e}"))?;
    let encoded_payload = URL_SAFE_NO_PAD.encode(&payload_json);
    let sig = signer.sign_payload(&encoded_payload);
    let token = format!("{encoded_payload}.{sig}");
    const ASSET_FILENAME_ENCODE_SET: &percent_encoding::AsciiSet =
        &percent_encoding::NON_ALPHANUMERIC
            .remove(b'-')
            .remove(b'.')
            .remove(b'_')
            .remove(b'~');
    let encoded_name = percent_encoding::utf8_percent_encode(&file_name, ASSET_FILENAME_ENCODE_SET);
    let relative_url = format!("{ASSET_ROUTE_PREFIX}/{token}/{encoded_name}");

    Ok(SignedAssetUrlResult {
        url: relative_url.clone(),
        relative_url,
        expires_at: exp_ms,
        file_name,
    })
}

pub fn resolve_signed_asset(
    signer: &AssetSigner,
    app_data_dir: &Path,
    allowed_workspace_roots: &[PathBuf],
    token: &str,
    tail_path: Option<&str>,
    now_ms: i64,
) -> Option<ResolvedSignedAsset> {
    let (encoded_payload, sig) = token.split_once('.')?;
    if encoded_payload.is_empty() || sig.is_empty() {
        return None;
    }
    if !signer.verify_payload(encoded_payload, sig) {
        return None;
    }
    let payload_bytes = URL_SAFE_NO_PAD.decode(encoded_payload).ok()?;
    let claims: SignedAssetClaims = serde_json::from_slice(&payload_bytes).ok()?;
    let canonical_data_root = app_data_dir.canonicalize().ok()?;

    match claims {
        SignedAssetClaims::ExactFile {
            v,
            path,
            dev,
            ino,
            exp_ms,
            file_name,
            download,
        } => {
            if v != 1 || exp_ms <= now_ms {
                return None;
            }
            let expected_path = PathBuf::from(&path);
            let canonical_file = expected_path.canonicalize().ok()?;
            if canonical_file != expected_path {
                return None;
            }
            if let Some(tail) = tail_path.filter(|t| !t.is_empty()) {
                let decoded_tail = percent_encoding::percent_decode_str(tail)
                    .decode_utf8()
                    .ok()?;
                let actual_name = canonical_file.file_name()?.to_str()?;
                if decoded_tail != actual_name {
                    return None;
                }
            }
            if !validate_target_within_allowed_roots(
                &canonical_file,
                &canonical_data_root,
                allowed_workspace_roots,
            ) {
                return None;
            }
            let meta = fs::metadata(&canonical_file).ok()?;
            if !meta.is_file() {
                return None;
            }
            let (actual_dev, actual_ino) = file_dev_ino(&meta);
            if actual_dev != dev || actual_ino != ino {
                return None;
            }
            let is_html = !download && is_html_attachment(&canonical_file);
            let mime_type = if download {
                "application/octet-stream".to_owned()
            } else {
                mime_guess::from_path(&canonical_file)
                    .first_or_octet_stream()
                    .to_string()
            };
            Some(ResolvedSignedAsset {
                canonical_path: canonical_file,
                mime_type,
                is_html_document: is_html,
                download_name: download.then(|| file_name.unwrap_or_else(|| "download".into())),
                expires_at: exp_ms,
            })
        }
        SignedAssetClaims::HtmlSandbox {
            v,
            base_dir,
            entry_name,
            dev,
            ino,
            exp_ms,
        } => {
            if v != 1 || exp_ms <= now_ms {
                return None;
            }
            let canonical_base = PathBuf::from(&base_dir).canonicalize().ok()?;
            let raw_tail = tail_path.filter(|t| !t.is_empty()).unwrap_or(&entry_name);
            let decoded_tail = percent_encoding::percent_decode_str(raw_tail)
                .decode_utf8()
                .ok()?;
            if decoded_tail.contains(['\\', '\0']) {
                return None;
            }
            let rel_tail = Path::new(decoded_tail.as_ref());
            if rel_tail
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            {
                return None;
            }

            if decoded_tail == entry_name {
                let canonical_entry = canonical_base.join(&entry_name).canonicalize().ok()?;
                if !canonical_entry.starts_with(&canonical_base) {
                    return None;
                }
                if !validate_target_within_allowed_roots(
                    &canonical_entry,
                    &canonical_data_root,
                    allowed_workspace_roots,
                ) {
                    return None;
                }
                let meta = fs::metadata(&canonical_entry).ok()?;
                if !meta.is_file() || file_dev_ino(&meta) != (dev, ino) {
                    return None;
                }
                return Some(ResolvedSignedAsset {
                    canonical_path: canonical_entry,
                    mime_type: "text/html; charset=utf-8".into(),
                    is_html_document: true,
                    download_name: None,
                    expires_at: exp_ms,
                });
            }

            // Relative static dependency inside the HTML attachment's directory!
            if is_denied_sensitive_path(rel_tail)
                || !is_allowed_html_subresource_extension(rel_tail)
            {
                return None;
            }
            let canonical_dep = canonical_base.join(rel_tail).canonicalize().ok()?;
            if !canonical_dep.starts_with(&canonical_base) {
                return None;
            }
            if !validate_target_within_allowed_roots(
                &canonical_dep,
                &canonical_data_root,
                allowed_workspace_roots,
            ) {
                return None;
            }
            let meta = fs::metadata(&canonical_dep).ok()?;
            if !meta.is_file() {
                return None;
            }
            let mime_type = mime_guess::from_path(&canonical_dep)
                .first_or_octet_stream()
                .to_string();
            Some(ResolvedSignedAsset {
                canonical_path: canonical_dep,
                mime_type,
                is_html_document: false,
                download_name: None,
                expires_at: exp_ms,
            })
        }
        SignedAssetClaims::HtmlPreview { .. } => None,
    }
}

pub fn resolve_signed_preview(signer: &AssetSigner, token: &str, now_ms: i64) -> Option<String> {
    let (encoded_payload, sig) = token.split_once('.')?;
    if encoded_payload.is_empty() || sig.is_empty() || !signer.verify_payload(encoded_payload, sig)
    {
        return None;
    }
    let payload_bytes = URL_SAFE_NO_PAD.decode(encoded_payload).ok()?;
    match serde_json::from_slice::<SignedAssetClaims>(&payload_bytes).ok()? {
        SignedAssetClaims::HtmlPreview {
            v,
            preview_path,
            exp_ms,
        } if v == 1
            && exp_ms > now_ms
            && !preview_path.is_empty()
            && !preview_path.contains(['\r', '\n', '\\', '\0'])
            && !Path::new(&preview_path)
                .components()
                .any(|c| matches!(c, Component::ParentDir)) =>
        {
            Some(preview_path)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_assets_bucket_to_30_minutes_verify_inode_block_secrets_and_sandbox_html_deps() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("conversations/conv_1/attachments/sub")).unwrap();
        fs::create_dir_all(root.join("kivio_link")).unwrap();
        fs::create_dir_all(root.join("im/credentials")).unwrap();
        fs::create_dir_all(root.join("provider-oauth")).unwrap();
        fs::create_dir_all(root.join("external-cli-providers")).unwrap();

        let img = root.join("conversations/conv_1/attachments/plot.png");
        let html = root.join("conversations/conv_1/attachments/htmlrender-1.html");
        let css = root.join("conversations/conv_1/attachments/sub/chart.css");
        let secret1 = root.join("kivio_link/auth_state.json");
        let secret2 = root.join("im/credentials/feishu.json");
        let sqlite = root.join("conversations/conv_1/chat.sqlite");

        fs::write(&img, b"png-bytes").unwrap();
        fs::write(
            &html,
            b"<!doctype html><html><link rel='stylesheet' href='sub/chart.css'></html>",
        )
        .unwrap();
        fs::write(&css, b"body { color: green; }").unwrap();
        fs::write(&secret1, b"{}").unwrap();
        fs::write(&secret2, b"{}").unwrap();
        fs::write(&sqlite, b"sqlite").unwrap();

        let signer = AssetSigner::load_or_init(root).unwrap();

        // 1. Sensitive paths are strictly blocked at mint time
        for denied in [
            "kivio_link/auth_state.json",
            "im/credentials/feishu.json",
            "conversations/conv_1/chat.sqlite",
            "../outside.png",
        ] {
            assert!(
                issue_signed_asset_url(&signer, root, denied, &[], false, 1_000_000).is_err(),
                "must reject {denied}"
            );
        }

        // 2. 30-minute time bucket produces identical signed URL across requests in the same bucket!
        let t1 = 1_800_000 * 10 + 10_000;
        let t2 = 1_800_000 * 10 + 900_000;
        let signed_a = issue_signed_asset_url(
            &signer,
            root,
            "conversations/conv_1/attachments/plot.png",
            &[],
            false,
            t1,
        )
        .unwrap();
        let signed_b = issue_signed_asset_url(
            &signer,
            root,
            "conversations/conv_1/attachments/plot.png",
            &[],
            false,
            t2,
        )
        .unwrap();
        assert_eq!(signed_a.url, signed_b.url);
        assert_eq!(signed_a.expires_at % ASSET_BUCKET_MS, 0);

        let token = signed_a
            .relative_url
            .strip_prefix("/api/v1/assets/")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let resolved =
            resolve_signed_asset(&signer, root, &[], token, Some("plot.png"), t2).unwrap();
        assert_eq!(resolved.mime_type, "image/png");

        // 3. Replacing `plot.png` with a new inode (atomic rename / swapped file) invalidates `(dev, ino)`!
        let replacement = root.join("conversations/conv_1/attachments/plot-new.png");
        fs::write(&replacement, b"swapped-inode").unwrap();
        fs::rename(&replacement, &img).unwrap();
        assert!(
            resolve_signed_asset(&signer, root, &[], token, Some("plot.png"), t2).is_none(),
            "swapped inode must fail (dev, ino) verification"
        );

        // 4. HTML attachment sandbox resolves entry HTML + relative `sub/chart.css` but blocks `.env` / traversal!
        let html_signed = issue_signed_asset_url(
            &signer,
            root,
            "conversations/conv_1/attachments/htmlrender-1.html",
            &[],
            false,
            t1,
        )
        .unwrap();
        let html_token = html_signed
            .relative_url
            .strip_prefix("/api/v1/assets/")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let entry_res = resolve_signed_asset(
            &signer,
            root,
            &[],
            html_token,
            Some("htmlrender-1.html"),
            t1,
        )
        .unwrap();
        assert!(entry_res.is_html_document);

        let dep_res =
            resolve_signed_asset(&signer, root, &[], html_token, Some("sub/chart.css"), t1)
                .unwrap();
        assert!(!dep_res.is_html_document);
        assert!(dep_res.mime_type.contains("css"));

        assert!(
            resolve_signed_asset(&signer, root, &[], html_token, Some("../chat.sqlite"), t1)
                .is_none()
        );

        // 5. 30m-bucketed signed HTML preview tokens resolve cleanly and reject traversal / expiry!
        let preview_a = issue_signed_asset_url(
            &signer,
            root,
            "preview:render/conv_1/htmlrender-12345678-1234-1234-1234-123456789abc",
            &[],
            false,
            t1,
        )
        .unwrap();
        let preview_b = issue_signed_asset_url(
            &signer,
            root,
            "kivio-preview:render/conv_1/htmlrender-12345678-1234-1234-1234-123456789abc",
            &[],
            false,
            t2,
        )
        .unwrap();
        assert_eq!(preview_a.url, preview_b.url);
        assert_eq!(preview_a.expires_at % ASSET_BUCKET_MS, 0);
        let preview_token = preview_a
            .relative_url
            .strip_prefix("/api/v1/preview/signed/")
            .unwrap();
        assert_eq!(
            resolve_signed_preview(&signer, preview_token, t2).as_deref(),
            Some("render/conv_1/htmlrender-12345678-1234-1234-1234-123456789abc")
        );
        assert!(resolve_signed_preview(&signer, preview_token, preview_a.expires_at + 1).is_none());
        assert!(
            issue_signed_asset_url(&signer, root, "preview:../secret", &[], false, t1).is_err()
        );
    }
}
