//! Private atomic filesystem storage under `<appDataDir>/kivio_link/`.
//!
//! Enforces Kivio's strict zero-OS-Keychain credential rule:
//! - Directory permissions: `0700` on Unix.
//! - File permissions: `0600` on Unix before atomic `rename`.
//! - Writes: temporary file in the target directory + `sync_all` (`fsync`) + `rename`.

use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};

use rand::{rngs::OsRng, RngCore};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use uuid::Uuid;

pub const KIVIO_LINK_DIR_NAME: &str = "kivio_link";
pub const ENVIRONMENT_ID_FILE: &str = "environment_id";
pub const ENVIRONMENT_ID_RECOVERY_FILE: &str = "environment_id.recovery";

pub fn kivio_link_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(KIVIO_LINK_DIR_NAME)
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
        .map_err(|e| format!("create private directory {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("set 0700 permissions on {}: {e}", dir.display()))?;
    }
    Ok(())
}

pub fn write_private_bytes(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("missing parent directory for {label}"))?;
    ensure_private_dir(parent)?;

    let mut nonce = [0u8; 8];
    OsRng.fill_bytes(&mut nonce);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("private");
    let temp_path = parent.join(format!(
        ".{file_name}.{}.{:016x}.tmp",
        std::process::id(),
        u64::from_le_bytes(nonce)
    ));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let write_res = (|| -> Result<(), String> {
        let mut file = options
            .open(&temp_path)
            .map_err(|e| format!("open temp file for {label}: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("set 0600 permissions for {label}: {e}"))?;
        }
        file.write_all(bytes)
            .map_err(|e| format!("write temp file for {label}: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("fsync temp file for {label}: {e}"))?;
        drop(file);
        fs::rename(&temp_path, path)
            .map_err(|e| format!("atomic rename for {label}: {e}"))?;
        sync_dir_best_effort(parent);
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_res
}

pub fn write_private_json<T: Serialize>(path: &Path, value: &T, label: &str) -> Result<(), String> {
    let serialized =
        serde_json::to_vec_pretty(value).map_err(|e| format!("serialize {label}: {e}"))?;
    write_private_bytes(path, &serialized, label)
}

pub fn read_private_bytes(path: &Path, label: &str) -> Result<Option<Vec<u8>>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read {label}: {e}")),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    use std::io::Read;
    let mut buf = Vec::new();
    BufReader::new(file)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read {label} bytes: {e}"))?;
    Ok(Some(buf))
}

pub fn read_private_json<T: DeserializeOwned>(path: &Path, label: &str) -> Result<Option<T>, String> {
    let Some(bytes) = read_private_bytes(path, label)? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| format!("parse {label} JSON: {e}"))
}

fn sync_dir_best_effort(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn read_trimmed_non_empty(path: &Path) -> Result<Option<String>, String> {
    let Some(bytes) = read_private_bytes(path, "environment_id")? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes)
        .map_err(|e| format!("invalid UTF-8 in {}: {e}", path.display()))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(trimmed.to_owned()))
}

fn create_temp_id_file(dir: &Path, value: &str) -> Result<PathBuf, String> {
    let mut nonce = [0u8; 8];
    OsRng.fill_bytes(&mut nonce);
    let temp_path = dir.join(format!(
        ".environment-id-{}-{:016x}.tmp",
        std::process::id(),
        u64::from_le_bytes(nonce)
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temp_path)
        .map_err(|e| format!("create environment_id temp file: {e}"))?;
    file.write_all(format!("{value}\n").as_bytes())
        .map_err(|e| format!("write environment_id temp file: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("fsync environment_id temp file: {e}"))?;
    Ok(temp_path)
}

fn publish_via_hard_link(dir: &Path, dest: &Path, value: &str, recover: bool) -> Result<(), String> {
    let temp_path = create_temp_id_file(dir, value)?;
    let link_result = fs::hard_link(&temp_path, dest);
    match link_result {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("hard_link environment_id to {}: {e}", dest.display()));
        }
    }
    let _ = fs::remove_file(&temp_path);

    if recover {
        let winner = read_trimmed_non_empty(dest)?
            .ok_or_else(|| format!("recovery environment_id empty at {}", dest.display()))?;
        let copy_tmp = create_temp_id_file(dir, &winner)?;
        if let Err(e) = fs::rename(&copy_tmp, dir.join(ENVIRONMENT_ID_FILE)) {
            let _ = fs::remove_file(&copy_tmp);
            return Err(format!("publish recovered environment_id: {e}"));
        }
    }
    sync_dir_best_effort(dir);
    Ok(())
}

/// Lock-free atomic initialization of persistent UUIDv4 `environmentId`
/// (`<appDataDir>/kivio_link/environment_id` + `.recovery`).
pub fn load_or_init_environment_id(app_data_dir: &Path) -> Result<String, String> {
    let dir = kivio_link_dir(app_data_dir);
    ensure_private_dir(&dir)?;
    let id_path = dir.join(ENVIRONMENT_ID_FILE);
    if let Some(existing) = read_trimmed_non_empty(&id_path)? {
        return Ok(existing);
    }

    let generated = Uuid::new_v4().to_string();
    let _ = publish_via_hard_link(&dir, &id_path, &generated, false);
    if let Some(winner) = read_trimmed_non_empty(&id_path)? {
        return Ok(winner);
    }

    let recovery_path = dir.join(ENVIRONMENT_ID_RECOVERY_FILE);
    publish_via_hard_link(&dir, &recovery_path, &generated, true)?;
    read_trimmed_non_empty(&id_path)?.ok_or_else(|| {
        format!(
            "environment_id file is missing or empty after initialization at {}",
            id_path.display()
        )
    })
}

fn validate_client_store_key(key: &str) -> Result<&str, String> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("Invalid client store key length".into());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(format!("Invalid client store key: {trimmed}"));
    }
    Ok(trimmed)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredClientValue {
    value: String,
    updated_at: i64,
}

pub fn client_store_path(app_data_dir: &Path, key: &str) -> Result<PathBuf, String> {
    let valid = validate_client_store_key(key)?;
    Ok(kivio_link_dir(app_data_dir).join(format!("client_{valid}.json")))
}

pub fn client_store_read(app_data_dir: &Path, key: &str) -> Result<Option<String>, String> {
    let path = client_store_path(app_data_dir, key)?;
    let Some(bytes) = read_private_bytes(&path, "client store")? else {
        return Ok(None);
    };
    if let Ok(wrapper) = serde_json::from_slice::<StoredClientValue>(&bytes) {
        return Ok(Some(wrapper.value));
    }
    // Also tolerate raw JSON or UTF-8 string if written directly.
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|e| format!("decode client store {key}: {e}"))
}

pub fn client_store_write(
    app_data_dir: &Path,
    key: &str,
    value: Option<&str>,
) -> Result<(), String> {
    let path = client_store_path(app_data_dir, key)?;
    match value {
        None => match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("remove client store {key}: {e}")),
        },
        Some(raw) => {
            let record = StoredClientValue {
                value: raw.to_owned(),
                updated_at: chrono::Utc::now().timestamp_millis(),
            };
            write_private_json(&path, &record, "client store")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_id_hard_link_init_is_atomic_and_converges_across_concurrent_threads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let root = root.clone();
                std::thread::spawn(move || load_or_init_environment_id(&root).unwrap())
            })
            .collect();
        let results: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let first = &results[0];
        assert!(Uuid::parse_str(first).is_ok());
        for item in &results {
            assert_eq!(item, first);
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(kivio_link_dir(&root))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(kivio_link_dir(&root).join(ENVIRONMENT_ID_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }
    }

    #[test]
    fn client_store_roundtrips_with_private_permissions_and_rejects_traversal() {
        let dir = tempfile::tempdir().unwrap();
        assert!(client_store_read(dir.path(), "../auth").is_err());
        assert!(client_store_read(dir.path(), "catalog").unwrap().is_none());

        client_store_write(dir.path(), "catalog", Some(r#"{"environments":[]}"#)).unwrap();
        assert_eq!(
            client_store_read(dir.path(), "catalog").unwrap().as_deref(),
            Some(r#"{"environments":[]}"#)
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = client_store_path(dir.path(), "catalog").unwrap();
            let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        client_store_write(dir.path(), "catalog", None).unwrap();
        assert!(client_store_read(dir.path(), "catalog").unwrap().is_none());
    }
}
