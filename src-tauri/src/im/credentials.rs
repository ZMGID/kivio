//! Protected local JSON secret storage and deterministic identity fingerprinting for IM channels.
//!
//! Raw credentials (`bot_token`, `app_token`, `app_secret`, `secret`, `wechat_bot_token`) NEVER touch
//! `im.sqlite`, `bots.sqlite`, `settings.json`, or frontend IPC snapshots. Instead, they live in
//! `<im_root>/credentials/<credential_ref>.json` (`0700` dir, `0600` file on Unix), matching
//! Kivio's local protected credential storage without triggering macOS Keychain prompts on rebuilds.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};

use super::types::{ImChannelSecrets, ImPlatform, ImPlatformOptions};

fn credential_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(Default::default)
}

fn credentials_dir(root: &Path) -> PathBuf {
    root.join("credentials")
}

fn validate_credential_ref(credential_ref: &str) -> Result<(), String> {
    if credential_ref.is_empty()
        || credential_ref.len() > 128
        || credential_ref == "."
        || credential_ref == ".."
        || credential_ref.contains("..")
        || !credential_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(format!("无效的渠道凭据标识: {credential_ref}"));
    }
    Ok(())
}

fn credential_path(root: &Path, credential_ref: &str) -> Result<PathBuf, String> {
    validate_credential_ref(credential_ref)?;
    Ok(credentials_dir(root).join(format!("{credential_ref}.json")))
}

fn ensure_credentials_dir(root: &Path) -> Result<PathBuf, String> {
    let dir = credentials_dir(root);
    fs::create_dir_all(&dir).map_err(|e| format!("创建渠道凭据目录失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("设置渠道凭据目录权限失败: {e}"))?;
    }
    Ok(dir)
}

pub fn new_credential_ref(channel_id: &str) -> String {
    format!("kivio.im.{channel_id}")
}

pub fn save_secrets(
    root: &Path,
    credential_ref: &str,
    secrets: &ImChannelSecrets,
) -> Result<(), String> {
    let _guard = credential_lock()
        .lock()
        .map_err(|_| "渠道凭据存储锁不可用".to_string())?;
    ensure_credentials_dir(root)?;
    let path = credential_path(root, credential_ref)?;
    let serialized = serde_json::to_vec(secrets).map_err(|e| format!("序列化渠道凭据失败: {e}"))?;
    crate::chat::storage::atomic_write_bytes(&path, &serialized, "IM channel credentials")
        .map_err(|e| format!("保存渠道凭据到本机私有目录失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("设置渠道凭据文件权限失败: {e}"))?;
    }
    Ok(())
}

pub fn load_secrets(root: &Path, credential_ref: &str) -> Result<Option<ImChannelSecrets>, String> {
    let _guard = credential_lock()
        .lock()
        .map_err(|_| "渠道凭据存储锁不可用".to_string())?;
    let path = credential_path(root, credential_ref)?;
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("读取本机渠道凭据失败: {err}")),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    let parsed: ImChannelSecrets = serde_json::from_reader(std::io::BufReader::new(file))
        .map_err(|e| format!("解析本机渠道凭据失败: {e}"))?;
    Ok(Some(parsed))
}

pub fn has_secrets(root: &Path, credential_ref: &str) -> bool {
    matches!(load_secrets(root, credential_ref), Ok(Some(s)) if !s.is_empty())
}

pub fn delete_secrets(root: &Path, credential_ref: &str) {
    let Ok(_guard) = credential_lock().lock() else {
        return;
    };
    if let Ok(path) = credential_path(root, credential_ref) {
        let _ = fs::remove_file(path);
    }
}

/// Computes a non-reversible identity fingerprint for an IM bot account so two enabled
/// channels cannot accidentally connect with the same upstream bot credentials.
pub fn compute_identity_fingerprint(
    platform: ImPlatform,
    secrets: &ImChannelSecrets,
    options: &ImPlatformOptions,
) -> Option<String> {
    let bot_token = || {
        secrets
            .bot_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let server_url = || {
        options
            .server_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let raw_key = match platform {
        ImPlatform::Telegram | ImPlatform::Discord => {
            // Both token formats start with a stable bot ID, followed by rotating material.
            let token = secrets.bot_token.as_deref()?.trim();
            if token.is_empty() {
                return None;
            }
            let separator = if platform == ImPlatform::Discord {
                '.'
            } else {
                ':'
            };
            token
                .split_once(separator)
                .map_or(token, |(id, _)| id)
                .to_string()
        }
        ImPlatform::Feishu | ImPlatform::Qq | ImPlatform::Dingtalk => {
            let app_id = secrets.app_id.as_deref()?.trim();
            if app_id.is_empty() {
                return None;
            }
            app_id.to_string()
        }
        ImPlatform::Wecom => {
            let bot_id = secrets.bot_id.as_deref()?.trim();
            if bot_id.is_empty() {
                return None;
            }
            bot_id.to_string()
        }
        ImPlatform::Slack | ImPlatform::Kook => bot_token()?.to_owned(),
        ImPlatform::Onebot => server_url()?.to_lowercase(),
        ImPlatform::Mattermost | ImPlatform::Matrix => {
            let url = server_url()?;
            format!("{}:{url}{}", url.len(), bot_token()?)
        }
        ImPlatform::Imessage => options
            .imessage_db_path
            .as_deref()
            .unwrap_or("default")
            .to_owned(),
        ImPlatform::Wechat => {
            let id = secrets
                .wechat_ilink_bot_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    secrets
                        .wechat_bot_token
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })?;
            id.to_string()
        }
    };
    let mut hasher = Sha256::new();
    hasher.update(platform.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(raw_key.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    Some(format!("{}:{hex}", platform.as_str()))
}

/// Merge partial secret updates onto existing secrets so editing a channel without re-typing
/// secrets preserves untouched fields cleanly.
pub fn merge_secrets(
    existing: Option<ImChannelSecrets>,
    patch: ImChannelSecrets,
) -> ImChannelSecrets {
    let mut base = existing.unwrap_or_default();
    let apply = |slot: &mut Option<String>, next: Option<String>| {
        if let Some(val) = next {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                *slot = Some(trimmed.to_string());
            }
        }
    };
    apply(&mut base.bot_token, patch.bot_token);
    apply(&mut base.app_token, patch.app_token);
    apply(&mut base.app_id, patch.app_id);
    apply(&mut base.app_secret, patch.app_secret);
    apply(&mut base.bot_id, patch.bot_id);
    apply(&mut base.secret, patch.secret);
    apply(&mut base.wechat_bot_token, patch.wechat_bot_token);
    apply(&mut base.wechat_ilink_bot_id, patch.wechat_ilink_bot_id);
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_distinguishes_platforms_and_accounts() {
        let tg1 = ImChannelSecrets {
            bot_token: Some("12345:secretA".into()),
            ..Default::default()
        };
        let tg1_rotated = ImChannelSecrets {
            bot_token: Some("12345:secretB".into()),
            ..Default::default()
        };
        let tg2 = ImChannelSecrets {
            bot_token: Some("67890:secretA".into()),
            ..Default::default()
        };
        assert_eq!(
            compute_identity_fingerprint(ImPlatform::Telegram, &tg1, &ImPlatformOptions::default()),
            compute_identity_fingerprint(
                ImPlatform::Telegram,
                &tg1_rotated,
                &ImPlatformOptions::default()
            )
        );
        assert_ne!(
            compute_identity_fingerprint(ImPlatform::Telegram, &tg1, &ImPlatformOptions::default()),
            compute_identity_fingerprint(ImPlatform::Telegram, &tg2, &ImPlatformOptions::default())
        );
    }

    #[test]
    fn dingtalk_and_discord_fingerprints_track_bot_identity_across_secret_rotation() {
        let dingtalk = |app_id: &str, secret: &str| {
            compute_identity_fingerprint(
                ImPlatform::Dingtalk,
                &ImChannelSecrets {
                    app_id: Some(app_id.into()),
                    app_secret: Some(secret.into()),
                    ..Default::default()
                },
                &ImPlatformOptions::default(),
            )
        };
        let discord = |token: &str| {
            compute_identity_fingerprint(
                ImPlatform::Discord,
                &ImChannelSecrets {
                    bot_token: Some(token.into()),
                    ..Default::default()
                },
                &ImPlatformOptions::default(),
            )
        };
        let ding = dingtalk("app-a", "secret-a").unwrap();
        assert!(ding.starts_with("dingtalk:"));
        assert_eq!(Some(ding.clone()), dingtalk(" app-a ", "secret-b"));
        assert_ne!(Some(ding), dingtalk("app-b", "secret-a"));
        assert_eq!(dingtalk(" ", "secret-a"), None);
        let disc = discord("bot-a.timestamp.secret").unwrap();
        assert!(disc.starts_with("discord:"));
        assert_eq!(Some(disc.clone()), discord(" bot-a.new.signature "));
        assert_eq!(Some(disc.clone()), discord("bot-a"));
        assert_ne!(Some(disc), discord("bot-b.timestamp.secret"));
        assert_eq!(discord(" "), None);
    }

    #[test]
    fn wave4_fingerprints_follow_account_or_server_identity() {
        use ImPlatform::*;
        let fp = |platform,
                  token: Option<&str>,
                  app_token: Option<&str>,
                  server: Option<&str>,
                  db: Option<&str>| {
            compute_identity_fingerprint(
                platform,
                &ImChannelSecrets {
                    bot_token: token.map(str::to_owned),
                    app_token: app_token.map(str::to_owned),
                    ..Default::default()
                },
                &ImPlatformOptions {
                    server_url: server.map(str::to_owned),
                    imessage_db_path: db.map(str::to_owned),
                    ..Default::default()
                },
            )
        };
        for platform in [Slack, Kook] {
            let original = fp(platform, Some("token-a"), Some("app-a"), None, None).unwrap();
            assert!(original.starts_with(&format!("{}:", platform.as_str())));
            assert_eq!(
                Some(original.clone()),
                fp(platform, Some(" token-a "), Some("app-b"), None, None)
            );
            assert_ne!(
                Some(original),
                fp(platform, Some("token-b"), Some("app-a"), None, None)
            );
            assert_eq!(fp(platform, None, None, None, None), None);
        }

        let original = fp(Onebot, None, None, Some("ws://bridge.test/onebot"), None).unwrap();
        assert_eq!(
            Some(original.clone()),
            fp(
                Onebot,
                Some("optional"),
                None,
                Some(" ws://BRIDGE.TEST/ONEBOT "),
                None
            )
        );
        assert_ne!(
            Some(original),
            fp(Onebot, None, None, Some("ws://bridge.test/other"), None)
        );
        assert_eq!(fp(Onebot, Some("optional"), None, None, None), None);

        for platform in [Mattermost, Matrix] {
            let original = fp(
                platform,
                Some("token-a"),
                None,
                Some("https://chat.test"),
                None,
            )
            .unwrap();
            assert_ne!(
                Some(original.clone()),
                fp(
                    platform,
                    Some("token-b"),
                    None,
                    Some("https://chat.test"),
                    None
                )
            );
            assert_ne!(
                Some(original),
                fp(
                    platform,
                    Some("token-a"),
                    None,
                    Some("https://other.test"),
                    None
                )
            );
            assert_eq!(
                fp(platform, None, None, Some("https://chat.test"), None),
                None
            );
        }

        let default = fp(Imessage, None, None, None, None).unwrap();
        assert_eq!(
            Some(default.clone()),
            fp(Imessage, Some("ignored"), None, None, Some("default"))
        );
        assert_ne!(
            Some(default),
            fp(Imessage, None, None, None, Some("/tmp/chat.db"))
        );
    }

    #[test]
    fn partial_slack_update_and_optional_onebot_token_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let slack = ImChannelSecrets {
            bot_token: Some("xoxb-old".into()),
            app_token: Some("xapp-keep".into()),
            ..Default::default()
        };
        let merged = merge_secrets(
            Some(slack),
            ImChannelSecrets {
                bot_token: Some(" xoxb-new ".into()),
                ..Default::default()
            },
        );
        save_secrets(dir.path(), "slack_local", &merged).unwrap();
        let loaded = load_secrets(dir.path(), "slack_local").unwrap().unwrap();
        assert_eq!(loaded.bot_token.as_deref(), Some("xoxb-new"));
        assert_eq!(loaded.app_token.as_deref(), Some("xapp-keep"));
        assert!(loaded.validate_for(ImPlatform::Slack).is_ok());

        assert_eq!(load_secrets(dir.path(), "onebot_local").unwrap(), None);
        let optional = ImChannelSecrets {
            bot_token: Some("onebot-secret".into()),
            ..Default::default()
        };
        save_secrets(dir.path(), "onebot_local", &optional).unwrap();
        assert_eq!(
            load_secrets(dir.path(), "onebot_local").unwrap(),
            Some(optional)
        );
    }

    #[test]
    fn merge_secrets_preserves_existing_fields_when_omitted() {
        let existing = ImChannelSecrets {
            app_id: Some("cli_old".into()),
            app_secret: Some("sec_old".into()),
            ..Default::default()
        };
        let merged = merge_secrets(
            Some(existing),
            ImChannelSecrets {
                app_id: Some("cli_new".into()),
                ..Default::default()
            },
        );
        assert_eq!(merged.app_id.as_deref(), Some("cli_new"));
        assert_eq!(merged.app_secret.as_deref(), Some("sec_old"));
    }

    #[test]
    fn local_store_round_trips_sets_permissions_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cred_ref = new_credential_ref("im_test123");

        assert!(!has_secrets(root, &cred_ref));
        assert_eq!(load_secrets(root, &cred_ref).unwrap(), None);

        let secrets = ImChannelSecrets {
            app_id: Some("1905627709".into()),
            app_secret: Some("super-secret".into()),
            ..Default::default()
        };
        save_secrets(root, &cred_ref, &secrets).unwrap();
        assert!(has_secrets(root, &cred_ref));
        assert_eq!(load_secrets(root, &cred_ref).unwrap(), Some(secrets));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(credentials_dir(root))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(credential_path(root, &cred_ref).unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        delete_secrets(root, &cred_ref);
        assert!(!has_secrets(root, &cred_ref));
        assert_eq!(load_secrets(root, &cred_ref).unwrap(), None);
    }

    #[test]
    fn rejects_invalid_or_traversal_credential_refs() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["", ".", "..", "../escape", "a/b", "a\\b", "bad ref"] {
            assert!(
                load_secrets(dir.path(), bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }
}
