use chrono::Utc;
use kivio_link_proto::Ed25519KeyPair;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSigningKeyFile {
    version: u8,
    private_key_pem: String,
    public_key_pem: String,
    created_at: String,
}

/// Server Ed25519 signing identity (`CloudMintSigner`).
/// Stored strictly in a private JSON file (`0700` parent directory, `0600` file, `temp + fsync + rename`).
/// NEVER uses OS Keychain or `keyring`.
#[derive(Debug, Clone)]
pub struct CloudMintSigner {
    keypair: Ed25519KeyPair,
}

impl CloudMintSigner {
    pub fn load_or_generate(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create signer parent dir {}: {e}", parent.display()))?;
                set_dir_0700(parent)?;
            }
        }

        if path.exists() {
            set_file_0600(path)?;
            let raw = fs::read_to_string(path)
                .map_err(|e| format!("read signing key {}: {e}", path.display()))?;
            let parsed: StoredSigningKeyFile = serde_json::from_str(&raw)
                .map_err(|e| format!("parse signing key JSON {}: {e}", path.display()))?;
            let keypair = Ed25519KeyPair::from_pkcs8_pem(&parsed.private_key_pem)
                .map_err(|e| format!("load Ed25519 signing key: {e}"))?;
            return Ok(Self { keypair });
        }

        let keypair =
            Ed25519KeyPair::generate().map_err(|e| format!("generate Ed25519 key: {e}"))?;
        let private_key_pem = keypair
            .to_pkcs8_pem()
            .map_err(|e| format!("encode PKCS#8 PEM: {e}"))?;
        let payload = StoredSigningKeyFile {
            version: 1,
            private_key_pem,
            public_key_pem: keypair.public_key_pem().to_string(),
            created_at: Utc::now().to_rfc3339(),
        };
        let encoded = serde_json::to_vec_pretty(&payload)
            .map_err(|e| format!("serialize signing key JSON: {e}"))?;

        write_private_atomic(path, &encoded)?;
        Ok(Self { keypair })
    }

    pub fn keypair(&self) -> &Ed25519KeyPair {
        &self.keypair
    }

    pub fn public_key_pem(&self) -> &str {
        self.keypair.public_key_pem()
    }
}

pub fn ensure_parent_dir_0700(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
            set_dir_0700(parent)?;
        }
    }
    Ok(())
}

pub fn write_private_atomic(path: &Path, contents: &[u8]) -> Result<(), String> {
    ensure_parent_dir_0700(path)?;
    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("secret"),
        Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);

    let write_res = (|| -> Result<(), String> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("open temp secret {}: {e}", tmp_path.display()))?;
        file.write_all(contents)
            .map_err(|e| format!("write temp secret {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("fsync temp secret {}: {e}", tmp_path.display()))?;
        drop(file);

        set_file_0600(&tmp_path)?;
        fs::rename(&tmp_path, path).map_err(|e| {
            format!(
                "atomic rename {} -> {}: {e}",
                tmp_path.display(),
                path.display()
            )
        })?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Ok(dir) = fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
        }
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn set_dir_0700(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod 0700 {}: {e}", dir.display()))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn set_file_0600(file: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(file, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod 0600 {}: {e}", file.display()))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}
