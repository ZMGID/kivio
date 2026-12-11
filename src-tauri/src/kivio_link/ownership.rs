//! Crash-safe single-directory ownership lock (`<appDataDir>/server-owner.sqlite`)
//! and persisted runtime descriptor (`<appDataDir>/server-runtime.json`).
//!
//! Holds `PRAGMA busy_timeout = 250; BEGIN EXCLUSIVE;` on an open SQLite handle for
//! the entire server lifetime. Because OS kernel file locks close immediately when
//! a process exits (even on `SIGKILL`), crashed instances never block restarts.
//!
//! POSIX `fcntl` invariant: closing ANY file descriptor for an inode releases ALL
//! `fcntl` locks held by the current process on that inode. Therefore:
//! 1. The 5-second background watcher uses `tokio::fs::metadata` (`stat` by path)
//!    and NEVER opens or closes another FD on `server-owner.sqlite`.
//! 2. `is_server_ownership_held` checks an in-process registry first so the owning
//!    process never opens/closes a second probe FD on its own locked inode.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use parking_lot::Mutex;
use rand::{rngs::OsRng, RngCore};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use ts_rs::TS;
use uuid::Uuid;

use super::environment::ExecutionEnvironmentDescriptor;
use super::storage::{
    ensure_private_dir, kivio_link_dir, load_or_init_environment_id, read_private_json,
    write_private_bytes, write_private_json,
};

pub const SERVER_OWNER_SQLITE_FILE: &str = "server-owner.sqlite";
pub const SERVER_RUNTIME_JSON_FILE: &str = "server-runtime.json";
pub const LOCAL_ADMIN_TOKEN_JSON_FILE: &str = "local_admin_token.json";
const WATCH_INTERVAL: Duration = Duration::from_secs(5);

static IN_PROCESS_OWNED_LOCKS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    len: u64,
}

fn stat_identity(path: &Path) -> std::io::Result<FileIdentity> {
    let meta = fs::metadata(path)?;
    Ok(identity_from_metadata(&meta))
}

fn identity_from_metadata(meta: &fs::Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
    #[cfg(not(unix))]
    {
        FileIdentity { len: meta.len() }
    }
}

fn canonical_lock_key(lock_path: &Path) -> PathBuf {
    lock_path
        .canonicalize()
        .unwrap_or_else(|_| lock_path.to_path_buf())
}

#[derive(Debug)]
pub enum OwnershipError {
    AlreadyOwned { state_dir: PathBuf },
    Io(String),
}

impl std::fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyOwned { state_dir } => write!(
                f,
                "A Kivio server already owns {}. Stop that server or connect to it directly; server-owner.sqlite is the active ownership lock.",
                state_dir.display()
            ),
            Self::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for OwnershipError {}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct PersistedServerRuntime {
    pub owner_id: String,
    pub pid: u32,
    pub host: String,
    pub port: u16,
    pub http_base_url: String,
    pub ws_base_url: String,
    pub version: String,
    pub environment_id: String,
    pub started_at: String,
    pub mode: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredLocalAdminToken {
    token: String,
    created_at: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct PrimaryLocalBootstrap {
    pub environment_id: String,
    pub label: String,
    pub http_base_url: String,
    pub ws_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub bearer_token: Option<String>,
    pub reused_daemon: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub descriptor: Option<ExecutionEnvironmentDescriptor>,
}

pub struct ServerOwnershipGuard {
    state_dir: PathBuf,
    lock_key: PathBuf,
    owner_id: String,
    lock_lost: Arc<AtomicBool>,
    watcher_cancel: CancellationToken,
    watcher_task: Option<tokio::task::JoinHandle<()>>,
    // Held open with active `BEGIN EXCLUSIVE` transaction until Drop!
    _conn: Mutex<Option<Connection>>,
}

impl ServerOwnershipGuard {
    pub fn acquire(state_dir: &Path) -> Result<Self, OwnershipError> {
        Self::acquire_with_watch_interval(state_dir, WATCH_INTERVAL)
    }

    pub fn acquire_with_watch_interval(
        state_dir: &Path,
        watch_interval: Duration,
    ) -> Result<Self, OwnershipError> {
        fs::create_dir_all(state_dir).map_err(|e| {
            OwnershipError::Io(format!("create state dir {}: {e}", state_dir.display()))
        })?;
        let lock_path = state_dir.join(SERVER_OWNER_SQLITE_FILE);
        if !lock_path.exists() {
            let _ = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&lock_path)
                .map_err(|e| {
                    OwnershipError::Io(format!("touch {}: {e}", lock_path.display()))
                })?;
        }
        let before = stat_identity(&lock_path)
            .map_err(|e| OwnershipError::Io(format!("stat {}: {e}", lock_path.display())))?;
        let lock_key = canonical_lock_key(&lock_path);

        {
            let held = IN_PROCESS_OWNED_LOCKS.lock();
            if held.contains(&lock_key) {
                return Err(OwnershipError::AlreadyOwned {
                    state_dir: state_dir.to_path_buf(),
                });
            }
        }

        let conn = Connection::open_with_flags(
            &lock_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .map_err(|e| map_sqlite_error(e, state_dir))?;

        if let Err(err) = conn.execute_batch("PRAGMA busy_timeout = 250; BEGIN EXCLUSIVE;") {
            // Do not touch IN_PROCESS_OWNED_LOCKS; we don't own it.
            return Err(map_sqlite_error(err, state_dir));
        }

        let after = stat_identity(&lock_path)
            .map_err(|e| OwnershipError::Io(format!("stat after lock {}: {e}", lock_path.display())))?;
        let replaced_during_acquire = before != after;

        IN_PROCESS_OWNED_LOCKS.lock().insert(lock_key.clone());

        let owner_id = Uuid::new_v4().to_string();
        let lock_lost = Arc::new(AtomicBool::new(replaced_during_acquire));
        let watcher_cancel = CancellationToken::new();
        let watcher_task = tokio::runtime::Handle::try_current().ok().map(|handle| {
            let cancel = watcher_cancel.clone();
            let lost_flag = Arc::clone(&lock_lost);
            let watch_path = lock_path.clone();
            handle.spawn(async move {
                let mut stat_warning_logged = false;
                while !lost_flag.load(Ordering::Acquire) {
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = tokio::time::sleep(watch_interval) => {}
                    }
                    match tokio::fs::metadata(&watch_path).await {
                        Ok(meta) => {
                            stat_warning_logged = false;
                            if identity_from_metadata(&meta) != after {
                                lost_flag.store(true, Ordering::Release);
                            }
                        }
                        Err(err)
                            if matches!(
                                err.kind(),
                                std::io::ErrorKind::NotFound
                            ) =>
                        {
                            lost_flag.store(true, Ordering::Release);
                        }
                        Err(err) => {
                            if !stat_warning_logged {
                                eprintln!(
                                    "Warning: cannot stat server ownership lock at {}: {err}",
                                    watch_path.display()
                                );
                                stat_warning_logged = true;
                            }
                        }
                    }
                }
                eprintln!(
                    "Error: server ownership lock at {} was deleted or replaced while running. Do not remove server-owner.sqlite while Kivio is active.",
                    watch_path.display()
                );
            })
        });

        Ok(Self {
            state_dir: state_dir.to_path_buf(),
            lock_key,
            owner_id,
            lock_lost,
            watcher_cancel,
            watcher_task,
            _conn: Mutex::new(Some(conn)),
        })
    }

    pub fn owner_id(&self) -> &str {
        &self.owner_id
    }

    pub fn is_lock_lost(&self) -> bool {
        self.lock_lost.load(Ordering::Acquire)
    }

    pub fn publish_runtime(
        &self,
        host: &str,
        port: u16,
        environment_id: &str,
        mode: &str,
    ) -> Result<PersistedServerRuntime, String> {
        let runtime = PersistedServerRuntime {
            owner_id: self.owner_id.clone(),
            pid: std::process::id(),
            host: host.to_owned(),
            port,
            http_base_url: format!("http://127.0.0.1:{port}"),
            ws_base_url: format!("ws://127.0.0.1:{port}"),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            environment_id: environment_id.to_owned(),
            started_at: chrono::Utc::now().to_rfc3339(),
            mode: mode.to_owned(),
        };
        persist_server_runtime(&self.state_dir, &runtime)?;
        Ok(runtime)
    }
}

impl Drop for ServerOwnershipGuard {
    fn drop(&mut self) {
        self.watcher_cancel.cancel();
        if let Some(task) = self.watcher_task.take() {
            task.abort();
        }
        if let Ok(Some(current)) = read_persisted_server_runtime(&self.state_dir) {
            if current.owner_id == self.owner_id {
                let _ = clear_persisted_server_runtime(&self.state_dir);
            }
        }
        let conn = self._conn.lock().take();
        drop(conn);
        IN_PROCESS_OWNED_LOCKS.lock().remove(&self.lock_key);
    }
}

fn map_sqlite_error(err: rusqlite::Error, state_dir: &Path) -> OwnershipError {
    if is_sqlite_busy(&err) {
        OwnershipError::AlreadyOwned {
            state_dir: state_dir.to_path_buf(),
        }
    } else {
        OwnershipError::Io(format!(
            "acquire server-owner.sqlite in {}: {err}",
            state_dir.display()
        ))
    }
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Checks whether a running server holds `server-owner.sqlite` without creating the file
/// and without ever opening a second FD if this process already owns the lock.
pub fn is_server_ownership_held(state_dir: &Path) -> bool {
    let lock_path = state_dir.join(SERVER_OWNER_SQLITE_FILE);
    if !lock_path.exists() {
        return false;
    }
    let lock_key = canonical_lock_key(&lock_path);
    if IN_PROCESS_OWNED_LOCKS.lock().contains(&lock_key) {
        return true;
    }
    let Ok(conn) = Connection::open_with_flags(&lock_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::ZERO);
    match conn.query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(_) => false,
        Err(err) => is_sqlite_busy(&err),
    }
}

pub fn persist_server_runtime(
    state_dir: &Path,
    runtime: &PersistedServerRuntime,
) -> Result<(), String> {
    let path = state_dir.join(SERVER_RUNTIME_JSON_FILE);
    let bytes =
        serde_json::to_vec_pretty(runtime).map_err(|e| format!("serialize server-runtime: {e}"))?;
    write_private_bytes(&path, &bytes, "server-runtime.json")
}

pub fn read_persisted_server_runtime(
    state_dir: &Path,
) -> Result<Option<PersistedServerRuntime>, String> {
    read_private_json(
        &state_dir.join(SERVER_RUNTIME_JSON_FILE),
        "server-runtime.json",
    )
}

pub fn clear_persisted_server_runtime(state_dir: &Path) -> Result<(), String> {
    match fs::remove_file(state_dir.join(SERVER_RUNTIME_JSON_FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove server-runtime.json: {e}")),
    }
}

pub fn load_or_init_local_admin_token(app_data_dir: &Path) -> Result<String, String> {
    let dir = kivio_link_dir(app_data_dir);
    ensure_private_dir(&dir)?;
    let path = dir.join(LOCAL_ADMIN_TOKEN_JSON_FILE);
    if let Some(stored) = read_private_json::<StoredLocalAdminToken>(&path, "local_admin_token")? {
        if stored.token.len() >= 32 {
            return Ok(stored.token);
        }
    }
    let mut raw = [0u8; 32];
    OsRng.fill_bytes(&mut raw);
    let token = format!("kva_{}", URL_SAFE_NO_PAD.encode(raw));
    write_private_json(
        &path,
        &StoredLocalAdminToken {
            token: token.clone(),
            created_at: chrono::Utc::now().timestamp_millis(),
        },
        "local_admin_token",
    )?;
    Ok(token)
}

pub fn read_local_admin_token(app_data_dir: &Path) -> Option<String> {
    let path = kivio_link_dir(app_data_dir).join(LOCAL_ADMIN_TOKEN_JSON_FILE);
    read_private_json::<StoredLocalAdminToken>(&path, "local_admin_token")
        .ok()
        .flatten()
        .map(|s| s.token)
}

/// Probes an already-running same-version local `kivio up` daemon owning `app_data_dir`
/// so Desktop Kivio can seamlessly reuse it as `PrimaryLocal` instead of crashing or killing jobs.
pub async fn probe_reusable_local_daemon(app_data_dir: &Path) -> Option<PrimaryLocalBootstrap> {
    let runtime = read_persisted_server_runtime(app_data_dir).ok().flatten()?;
    if runtime.version != env!("CARGO_PKG_VERSION") || runtime.port == 0 {
        return None;
    }
    let expected_env_id = load_or_init_environment_id(app_data_dir).ok()?;
    if runtime.environment_id != expected_env_id {
        return None;
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(1500))
        .build()
        .ok()?;
    let url = format!("http://127.0.0.1:{}/api/v1/descriptor", runtime.port);
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let descriptor: ExecutionEnvironmentDescriptor = resp.json().await.ok()?;
    if descriptor.environment_id != expected_env_id
        || descriptor.server_version != env!("CARGO_PKG_VERSION")
    {
        return None;
    }
    let bearer_token = read_local_admin_token(app_data_dir);
    Some(PrimaryLocalBootstrap {
        environment_id: descriptor.environment_id.clone(),
        label: descriptor.label.clone(),
        http_base_url: format!("http://127.0.0.1:{}", runtime.port),
        ws_base_url: format!("ws://127.0.0.1:{}", runtime.port),
        bearer_token,
        reused_daemon: true,
        descriptor: Some(descriptor),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn exclusive_ownership_blocks_second_owner_and_detects_unlinked_inode() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_server_ownership_held(dir.path()));

        let guard =
            ServerOwnershipGuard::acquire_with_watch_interval(dir.path(), Duration::from_millis(40))
                .unwrap();
        assert!(is_server_ownership_held(dir.path()));

        // Re-entrant acquire in the same process fails cleanly without dropping the existing lock.
        let second = ServerOwnershipGuard::acquire(dir.path());
        assert!(matches!(second, Err(OwnershipError::AlreadyOwned { .. })));
        assert!(is_server_ownership_held(dir.path()));

        let runtime = guard
            .publish_runtime("127.0.0.1", 3773, "env-123", "daemon")
            .unwrap();
        assert_eq!(
            read_persisted_server_runtime(dir.path())
                .unwrap()
                .unwrap()
                .owner_id,
            runtime.owner_id
        );

        // Removing the lock file triggers the 5s (40ms in test) stat watcher without touching FDs.
        fs::remove_file(dir.path().join(SERVER_OWNER_SQLITE_FILE)).unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(guard.is_lock_lost());

        drop(guard);
        assert!(read_persisted_server_runtime(dir.path()).unwrap().is_none());
    }

    #[test]
    fn subprocess_sigkill_releases_sqlite_ownership_lock_immediately() {
        const CHILD_ENV: &str = "KIVIO_TEST_OWNERSHIP_CHILD_DIR";
        if let Some(target_dir) = std::env::var_os(CHILD_ENV) {
            let _guard = ServerOwnershipGuard::acquire(Path::new(&target_dir)).unwrap();
            println!("LOCKED");
            std::io::Write::flush(&mut std::io::stdout()).unwrap();
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "kivio_link::ownership::tests::subprocess_sigkill_releases_sqlite_ownership_lock_immediately",
                "--nocapture",
            ])
            .env(CHILD_ENV, dir.path())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();

        let stdout = child.stdout.take().unwrap();
        use std::io::BufRead;
        let mut lines = std::io::BufReader::new(stdout).lines();
        let saw_locked = lines.any(|line| line.map(|s| s.trim() == "LOCKED").unwrap_or(false));
        assert!(saw_locked, "child process should print LOCKED after acquiring ownership");

        // While child is alive, parent sees SQLITE_BUSY -> AlreadyOwned!
        assert!(is_server_ownership_held(dir.path()));
        assert!(matches!(
            ServerOwnershipGuard::acquire(dir.path()),
            Err(OwnershipError::AlreadyOwned { .. })
        ));

        // SIGKILL the child process and wait for OS reap.
        let _ = child.kill();
        let _ = child.wait();

        // Kernel released the fcntl lock immediately; parent now acquires cleanly!
        assert!(!is_server_ownership_held(dir.path()));
        let recovered = ServerOwnershipGuard::acquire(dir.path()).unwrap();
        assert!(is_server_ownership_held(dir.path()));
        drop(recovered);
    }
}
