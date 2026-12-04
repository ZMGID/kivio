use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

#[cfg(test)]
use std::sync::Mutex;

const WRITE_RETRY_ATTEMPTS: usize = 3;

#[cfg(test)]
thread_local! {
    static FAIL_ATOMIC_REPLACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn fail_atomic_replace_for_current_test(enabled: bool) {
    FAIL_ATOMIC_REPLACE.set(enabled);
}

fn temporary_write_path(path: &Path) -> PathBuf {
    path.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("conversation"),
            uuid::Uuid::new_v4()
        ))
}

#[cfg(test)]
static FAILED_WRITES: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn fail_write_under_for_test(root: &Path, label: &str) -> impl Drop {
    struct FailedWrite(PathBuf, String);

    impl Drop for FailedWrite {
        fn drop(&mut self) {
            let mut failures = FAILED_WRITES.lock().unwrap();
            if let Some(index) = failures
                .iter()
                .position(|entry| entry.0 == self.0 && entry.1 == self.1)
            {
                failures.swap_remove(index);
            }
        }
    }

    let failure = FailedWrite(root.to_owned(), label.to_owned());
    FAILED_WRITES
        .lock()
        .unwrap()
        .push((failure.0.clone(), failure.1.clone()));
    failure
}

pub(crate) fn atomic_write(path: &Path, content: &str, label: &str) -> Result<(), String> {
    atomic_write_bytes(path, content.as_bytes(), label)
}

pub(crate) fn atomic_write_bytes(path: &Path, content: &[u8], label: &str) -> Result<(), String> {
    #[cfg(test)]
    if FAILED_WRITES
        .lock()
        .unwrap()
        .iter()
        .any(|(root, failed_label)| path.starts_with(root) && label == failed_label)
    {
        return Err(format!("injected {label} write failure"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("{label} path has no parent"))?;
    fs::create_dir_all(parent).map_err(|e| format!("create {label} dir: {e}"))?;

    for attempt in 0..WRITE_RETRY_ATTEMPTS {
        let tmp_path = temporary_write_path(path);

        // 同目录替换保留旧文件直至写入成功。临时文件先同步内容再发布文件名，
        // 避免发布后只剩空文件或截断内容。遇到短暂占用时重试整个写入。
        let write_result = (|| {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&tmp_path)?;
            file.write_all(content)?;
            file.sync_all()?;
            drop(file);
            #[cfg(test)]
            if FAIL_ATOMIC_REPLACE.get() {
                return Err(std::io::Error::other("injected atomic replace failure"));
            }
            fs::rename(&tmp_path, path)
        })();

        match write_result {
            Ok(()) => return Ok(()),
            Err(e) if attempt + 1 < WRITE_RETRY_ATTEMPTS => {
                let _ = fs::remove_file(&tmp_path);
                thread::sleep(Duration::from_millis(20 * (attempt as u64 + 1)));
                if e.kind() == ErrorKind::NotFound {
                    fs::create_dir_all(parent).map_err(|e| format!("create {label} dir: {e}"))?;
                }
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("write {label} file: {e}"));
            }
        }
    }

    Err(format!("write {label} file failed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn temp_dir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("kivio-storage-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn atomic_write_overwrites_existing_file() {
        let dir = temp_dir();
        let path = dir.join("index.json");
        atomic_write(&path, "AAA", "test").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "AAA");
        // 覆盖已存在文件应成功(不再"先删后 rename");目标文件始终有内容。
        atomic_write(&path, "BBBB", "test").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "BBBB");
        assert!(path.exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn atomic_write_failure_keeps_the_previous_file_readable() {
        let dir = temp_dir();
        let path = dir.join("index.json");
        atomic_write(&path, "known-good", "test").unwrap();

        fail_atomic_replace_for_current_test(true);
        let result = atomic_write(&path, "replacement", "test");
        fail_atomic_replace_for_current_test(false);

        assert!(result.is_err(), "the injected replacement must fail");
        assert_eq!(fs::read_to_string(&path).unwrap(), "known-good");
        assert!(path.exists(), "the target must never be deleted first");
        assert!(
            fs::read_dir(&dir)
                .unwrap()
                .filter_map(Result::ok)
                .all(|entry| !entry.file_name().to_string_lossy().contains(".tmp.")),
            "a failed replacement must clean up its temporary file"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn concurrent_temporary_paths_are_unique() {
        let target = Arc::new(PathBuf::from("C:/tmp/conv_same.json"));
        let paths = Arc::new(Mutex::new(Vec::new()));
        let threads: Vec<_> = (0..64)
            .map(|_| {
                let target = Arc::clone(&target);
                let paths = Arc::clone(&paths);
                thread::spawn(move || {
                    paths
                        .lock()
                        .unwrap()
                        .push(temporary_write_path(target.as_ref()));
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let paths = paths.lock().unwrap();
        let unique: std::collections::HashSet<_> = paths.iter().collect();
        assert_eq!(paths.len(), 64);
        assert_eq!(unique.len(), paths.len());
        assert!(paths.iter().all(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".conv_same.json.tmp."))
        }));
    }

    #[test]
    fn atomic_write_syncs_full_content_and_leaves_no_temp_file() {
        let dir = temp_dir();
        let path = dir.join("conv_a.json");
        // 大内容:一次 write_all + sync_all 之后 rename,读回来必须一字不少
        // (少了就说明数据还在页缓存里、rename 却已经生效——断电后就是 0 字节/截断文件)。
        let big = "x".repeat(1024 * 1024);
        atomic_write(&path, &big, "test").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().len(), big.len());

        // 覆盖已有文件:整体替换,不留旧内容残尾。
        atomic_write(&path, "short", "test").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "short");

        let leftovers: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "残留临时文件：{leftovers:?}");
        fs::remove_dir_all(&dir).ok();
    }
}
