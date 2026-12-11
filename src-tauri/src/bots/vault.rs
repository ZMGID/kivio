use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use base64::{engine::general_purpose, Engine};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

static VAULT_IO: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VaultSecretMeta {
    pub id: String,
    pub name: String,
    pub description: String,
    pub masked_preview: String,
    pub allowed_bot_ids: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultSecretUpsertInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub allowed_bot_ids: Vec<String>,
}

impl std::fmt::Debug for VaultSecretUpsertInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultSecretUpsertInput")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("allowed_bot_ids", &self.allowed_bot_ids)
            .finish_non_exhaustive()
    }
}

// This type is private to the file store and deliberately has no Debug implementation.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSecret {
    id: String,
    name: String,
    value: String,
    description: String,
    allowed_bot_ids: Vec<String>,
    created_at: i64,
    updated_at: i64,
}

impl StoredSecret {
    fn handle(&self) -> String {
        format!("KIVIO_SECRET_{}", self.name)
    }

    fn public_description(&self) -> String {
        if self.description == self.value {
            return format!("[REDACTED:{}]", self.handle());
        }
        VaultRedactions::new([(self.handle(), self.value.as_str())]).redact(&self.description)
    }

    fn meta(&self) -> VaultSecretMeta {
        let mut suffix = self.value.chars().rev();
        let tail: Vec<char> = suffix.by_ref().take(4).collect();
        let masked_preview = if suffix.next().is_some() {
            format!("••••{}", tail.into_iter().rev().collect::<String>())
        } else {
            "••••".into()
        };
        VaultSecretMeta {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.public_description(),
            masked_preview,
            allowed_bot_ids: self.allowed_bot_ids.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

fn vault_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|path| path.join("vault"))
        .map_err(|err| format!("定位本机凭据箱目录失败：{err}"))
}

fn private_path(path: &Path, directory: bool) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let ty = meta.file_type();
    if (directory && !ty.is_dir()) || (!directory && !ty.is_file()) {
        return Err(std::io::Error::other("Unexpected vault file type"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if directory { 0o700 } else { 0o600 };
        if meta.permissions().mode() & 0o7777 != mode {
            fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

fn load(dir: &Path) -> Result<Vec<StoredSecret>, String> {
    let path = dir.join("secrets.json");
    match private_path(dir, true).and_then(|()| private_path(&path, false)) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("检查本机凭据箱权限失败：{err}")),
    }
    let bytes = fs::read(path).map_err(|err| format!("读取本机凭据箱失败：{err}"))?;
    serde_json::from_slice(&bytes).map_err(|_| "本机凭据箱 JSON 无效".to_owned())
}

fn save(dir: &Path, secrets: &[StoredSecret]) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        match builder.create(dir) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
        private_path(dir, true)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        private_path(temp.path(), false)?;
        serde_json::to_writer(temp.as_file_mut(), secrets)
            .map_err(|_| std::io::Error::other("Could not serialize vault"))?;
        temp.as_file_mut().flush()?;
        temp.as_file().sync_all()?;
        temp.persist(dir.join("secrets.json"))?;
        Ok(())
    };
    write().map_err(|err| format!("保存本机凭据箱失败：{err}"))
}

fn normalize_name(raw: &str) -> Result<String, String> {
    static NAME: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^[A-Z][A-Z0-9_]{1,63}$").unwrap());
    let name = raw.trim().to_ascii_uppercase();
    NAME.is_match(&name)
        .then_some(name)
        .ok_or_else(|| "凭据名称须为 2–64 位大写英文字母、数字或下划线，并以字母开头".into())
}

fn upsert(
    secrets: &mut Vec<StoredSecret>,
    input: VaultSecretUpsertInput,
    now: i64,
) -> Result<VaultSecretMeta, String> {
    let name = normalize_name(&input.name)?;
    let mut value = input.value.filter(|value| !value.is_empty());
    if value.as_ref().is_some_and(|value| value.contains('\0')) {
        return Err("凭据值不能包含 NUL 字符".into());
    }
    if secrets
        .iter()
        .any(|secret| secret.name == name && Some(secret.id.as_str()) != input.id.as_deref())
    {
        return Err("此环境变量名称已存在".into());
    }
    let mut allowed_bot_ids = input.allowed_bot_ids;
    allowed_bot_ids.sort();
    allowed_bot_ids.dedup();

    let secret = if let Some(id) = input.id {
        let secret = secrets
            .iter_mut()
            .find(|secret| secret.id == id)
            .ok_or("凭据不存在")?;
        secret.name = name;
        if let Some(value) = value.take() {
            secret.value = value;
        }
        if let Some(description) = input.description {
            secret.description = description;
        }
        secret.allowed_bot_ids = allowed_bot_ids;
        secret.updated_at = now;
        secret
    } else {
        let value = value.ok_or("新建凭据需要填写凭据值")?;
        secrets.push(StoredSecret {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            value,
            description: input.description.unwrap_or_default(),
            allowed_bot_ids,
            created_at: now,
            updated_at: now,
        });
        secrets.last().unwrap()
    };
    Ok(secret.meta())
}

pub(super) fn list(app: &AppHandle) -> Result<Vec<VaultSecretMeta>, String> {
    let _lock = VAULT_IO.lock();
    Ok(load(&vault_dir(app)?)?
        .iter()
        .map(StoredSecret::meta)
        .collect())
}

pub(super) fn save_secret(
    app: &AppHandle,
    mut input: VaultSecretUpsertInput,
) -> Result<VaultSecretMeta, String> {
    let _lock = VAULT_IO.lock();
    let bots = super::service(app);
    for id in &mut input.allowed_bot_ids {
        *id = id.trim().to_owned();
        bots.ensure_available(id)?;
    }
    let dir = vault_dir(app)?;
    let mut secrets = load(&dir)?;
    let result = upsert(&mut secrets, input, super::store::now_secs())?;
    save(&dir, &secrets)?;
    Ok(result)
}

pub(super) fn delete(app: &AppHandle, id: &str) -> Result<(), String> {
    let _lock = VAULT_IO.lock();
    let dir = vault_dir(app)?;
    let mut secrets = load(&dir)?;
    let previous = secrets.len();
    secrets.retain(|secret| secret.id != id);
    if secrets.len() != previous {
        save(&dir, &secrets)?;
    }
    Ok(())
}

pub(super) fn remove_bot_access(app: &AppHandle, bot_id: &str) -> Result<(), String> {
    let _lock = VAULT_IO.lock();
    let dir = vault_dir(app)?;
    let mut secrets = load(&dir)?;
    let mut changed = false;
    for secret in &mut secrets {
        let previous = secret.allowed_bot_ids.len();
        secret.allowed_bot_ids.retain(|id| id != bot_id);
        if secret.allowed_bot_ids.len() != previous {
            secret.updated_at = super::store::now_secs();
            changed = true;
        }
    }
    if changed {
        save(&dir, &secrets)?;
    }
    Ok(())
}

fn allowed(app: &AppHandle, bot_id: &str) -> Result<Vec<StoredSecret>, String> {
    let _lock = VAULT_IO.lock();
    Ok(allowed_for_bot(load(&vault_dir(app)?)?, bot_id))
}

fn allowed_for_bot(mut secrets: Vec<StoredSecret>, bot_id: &str) -> Vec<StoredSecret> {
    secrets.retain(|secret| secret.allowed_bot_ids.iter().any(|id| id == bot_id));
    secrets.sort_by(|a, b| a.name.cmp(&b.name));
    secrets
}

pub(crate) fn prompt_handles(app: &AppHandle, bot_id: &str) -> Vec<(String, String)> {
    let secrets = allowed(app, bot_id).unwrap_or_default();
    let redactions = VaultRedactions::new(
        secrets
            .iter()
            .map(|secret| (secret.handle(), secret.value.as_str())),
    );
    secrets
        .into_iter()
        .map(|secret| (secret.handle(), redactions.redact(&secret.description)))
        .collect()
}

pub(crate) type VaultEnvironment = Vec<(String, String)>;

pub(crate) fn environment(app: &AppHandle, bot_id: &str) -> Result<VaultEnvironment, String> {
    Ok(allowed(app, bot_id)?
        .into_iter()
        .map(|secret| (secret.handle(), secret.value))
        .collect())
}

#[derive(Default, Clone)]
pub(crate) struct VaultRedactions {
    patterns: Vec<(Vec<u8>, Vec<u8>)>,
}

impl VaultRedactions {
    pub(crate) fn new<'a>(secrets: impl IntoIterator<Item = (String, &'a str)>) -> Self {
        let mut redactions = Self::default();
        for (name, value) in secrets {
            if value.chars().take(6).count() < 6 {
                continue;
            }
            let component =
                url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>();
            let percent = component
                .replace('+', "%20")
                .replace('*', "%2A")
                .replace("%7E", "~");
            let mut variants = vec![value.to_owned(), component, percent];
            for variant in variants[1..].to_vec() {
                let mut bytes = variant.into_bytes();
                let mut cursor = 0;
                while cursor + 2 < bytes.len() {
                    if bytes[cursor] == b'%' {
                        bytes[cursor + 1..cursor + 3].make_ascii_lowercase();
                        cursor += 3;
                    } else {
                        cursor += 1;
                    }
                }
                variants.push(String::from_utf8(bytes).expect("URL encoding is ASCII"));
            }
            for engine in [
                general_purpose::STANDARD,
                general_purpose::STANDARD_NO_PAD,
                general_purpose::URL_SAFE,
                general_purpose::URL_SAFE_NO_PAD,
            ] {
                variants.push(engine.encode(value));
            }
            let marker = format!("[REDACTED:{name}]").into_bytes();
            for variant in variants {
                redactions
                    .patterns
                    .push((variant.into_bytes(), marker.clone()));
            }
        }
        redactions
            .patterns
            .sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
        redactions.patterns.dedup_by(|(a, _), (b, _)| a == b);
        redactions
    }

    pub(crate) fn with_playwright_token(mut self, token: &str) -> Self {
        if !token.is_empty() {
            self.patterns
                .push((token.as_bytes().to_vec(), b"[redacted]".to_vec()));
            self.patterns
                .sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
        }
        self
    }

    pub(crate) fn max_len(&self) -> usize {
        self.patterns.first().map_or(0, |(value, _)| value.len())
    }

    pub(crate) fn has_partial_prefix(&self, bytes: &[u8]) -> bool {
        self.patterns
            .iter()
            .any(|(value, _)| value.len() > bytes.len() && value.starts_with(bytes))
    }

    pub(crate) fn match_at<'a>(&'a self, bytes: &[u8]) -> Option<(usize, &'a [u8])> {
        self.patterns
            .iter()
            .find(|(value, _)| bytes.starts_with(value))
            .map(|(value, marker)| (value.len(), marker.as_slice()))
    }

    pub(crate) fn redact(&self, text: &str) -> String {
        if self.patterns.is_empty() {
            return text.to_owned();
        }
        let mut output = Vec::with_capacity(text.len());
        let bytes = text.as_bytes();
        let mut offset = 0;
        while offset < bytes.len() {
            let rest = &bytes[offset..];
            if rest.starts_with(b"[REDACTED:KIVIO_SECRET_") {
                let marker = self
                    .patterns
                    .iter()
                    .find_map(|(_, marker)| rest.starts_with(marker).then_some(marker));
                if let Some(marker) = marker {
                    output.extend_from_slice(marker);
                    offset += marker.len();
                    continue;
                }
            }
            if let Some((len, marker)) = self.match_at(rest) {
                output.extend_from_slice(marker);
                offset += len;
            } else {
                output.push(bytes[offset]);
                offset += 1;
            }
        }
        String::from_utf8(output).expect("redaction preserves UTF-8")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_update_retains_value_and_returns_only_masked_metadata() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("vault");
        let mut secrets = load(&dir).unwrap();
        let input = |id, name: &str, value: Option<&str>, allowed| VaultSecretUpsertInput {
            id,
            name: name.into(),
            value: value.map(str::to_owned),
            description: Some("API credential".into()),
            allowed_bot_ids: allowed,
        };
        assert!(upsert(&mut secrets, input(None, "A", None, vec![]), 1).is_err());
        assert!(upsert(&mut secrets, input(None, "VALID", None, vec![]), 1).is_err());
        let meta = upsert(
            &mut secrets,
            input(
                None,
                "my_api",
                Some("sample/secret a1b2"),
                vec!["bot-a".into(), "bot-a".into()],
            ),
            11,
        )
        .unwrap();
        assert_eq!(meta.name, "MY_API");
        assert_eq!(meta.masked_preview, "••••a1b2");
        assert_eq!(meta.allowed_bot_ids, ["bot-a"]);
        assert!(upsert(
            &mut secrets,
            input(None, "MY_API", Some("different-value"), vec![]),
            12
        )
        .is_err());
        save(&dir, &secrets).unwrap();
        let mut reopened = load(&dir).unwrap();
        let changed = upsert(
            &mut reopened,
            input(Some(meta.id), "MY_API", Some(""), vec!["bot-b".into()]),
            15,
        )
        .unwrap();
        assert_eq!(changed.allowed_bot_ids, ["bot-b"]);
        assert_eq!(changed.created_at, 11);
        assert_eq!(changed.updated_at, 15);
        assert_eq!(changed.masked_preview, "••••a1b2");
        assert!(serde_json::to_value(changed)
            .unwrap()
            .get("value")
            .is_none());
        save(&dir, &reopened).unwrap();
        assert!(allowed_for_bot(load(&dir).unwrap(), "bot-a").is_empty());
        let authorized = allowed_for_bot(load(&dir).unwrap(), "bot-b");
        assert_eq!(authorized[0].handle(), "KIVIO_SECRET_MY_API");
        assert_eq!(authorized[0].value, "sample/secret a1b2");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(dir.join("secrets.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn vault_redacts_exact_and_encoded_values_without_rewriting_partial_matches() {
        let raw = "Ab/c +?123";
        let redactions = VaultRedactions::new([
            ("KIVIO_SECRET_DEMO".into(), raw),
            ("KIVIO_SECRET_SHORT".into(), "tiny"),
            ("KIVIO_SECRET_OVERLAP".into(), "Ab/c +?1234"),
        ]);
        let text = format!(
            "{raw} Ab%2Fc+%2B%3F123 Ab%2fc%20%2b%3f123 {} {} Ab/c tiny {raw}4",
            general_purpose::STANDARD.encode(raw),
            general_purpose::URL_SAFE_NO_PAD.encode(raw),
        );
        assert_eq!(
            redactions.redact(&text),
            "[REDACTED:KIVIO_SECRET_DEMO] [REDACTED:KIVIO_SECRET_DEMO] [REDACTED:KIVIO_SECRET_DEMO] [REDACTED:KIVIO_SECRET_DEMO] [REDACTED:KIVIO_SECRET_DEMO] Ab/c tiny [REDACTED:KIVIO_SECRET_OVERLAP]",
        );
    }
}
