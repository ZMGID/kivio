//! Per-turn workspace file change summary and unified patch capture.
//!
//! Design invariants:
//! 1. **Zero `.git` mutation**: All temporary index files and newly hashed blobs live in an OS
//!    temp directory (`TempTurnDiffDir`) wired to `<git_common_dir>/objects` via
//!    `objects/info/alternates`. The user's `.git/index`, `.git/objects`, and `.git/refs` are
//!    never modified.
//! 2. **Non-blocking baseline**: Pre-turn baseline capture runs on `spawn_blocking` concurrently
//!    with model/CLI startup so message sending never waits on Git.
//! 3. **Bounded work**: Clean repositories resolve `HEAD^{tree}` in one read-only `git status`
//!    without copying the index; dirty repositories skip untracked files larger than 2 MiB and
//!    truncate stored unified patches at 512 KiB.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::AppHandle;
use wait_timeout::ChildExt;

const TURN_DIFF_PREFIX: &str = "turndiff-";
const GIT_TIMEOUT_SECS: u64 = 5;
const MAX_UNTRACKED_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PATCH_BYTES: usize = 512 * 1024;
const MAX_LISTED_FILES: usize = 200;
const ADD_BATCH_SIZE: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct TurnDiffFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub old_path: Option<String>,
    /// `"A"` | `"M"` | `"D"` | `"R"`
    pub status: String,
    pub additions: usize,
    pub deletions: usize,
    #[serde(default)]
    pub binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct TurnDiffSummary {
    pub total_files: usize,
    pub additions: usize,
    pub deletions: usize,
    #[serde(default)]
    pub files: Vec<TurnDiffFile>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub diff_id: Option<String>,
}

pub fn is_valid_turn_diff_id(id: &str) -> bool {
    let Some(uuid) = id.strip_prefix(TURN_DIFF_PREFIX) else {
        return false;
    };
    uuid::Uuid::parse_str(uuid).is_ok_and(|parsed| parsed.hyphenated().to_string() == uuid)
}

pub(crate) fn has_file_mutation_tool_calls(calls: &[crate::chat::ToolCallRecord]) -> bool {
    calls.iter().any(|call| {
        if matches!(call.status, crate::chat::ToolCallStatus::Error) {
            return false;
        }
        let folded: String = call
            .name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if matches!(
            folded.as_str(),
            "write"
                | "writefile"
                | "edit"
                | "editfile"
                | "multiedit"
                | "notebookedit"
                | "strreplaceeditor"
                | "filechange"
                | "delete"
                | "move"
                | "copy"
        ) {
            return true;
        }
        call.structured_content
            .as_ref()
            .and_then(|v| v.as_object())
            .is_some_and(|obj| obj.contains_key("files") || obj.contains_key("additions"))
    })
}

pub(crate) struct TurnDiffCapture {
    pub summary: TurnDiffSummary,
    pub patch: Option<String>,
}

struct TempTurnDiffDir {
    path: PathBuf,
}

impl TempTurnDiffDir {
    fn create() -> Option<Self> {
        let path = std::env::temp_dir().join(format!("kivio-turndiff-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).ok()?;
        Some(Self { path })
    }

    fn objects_dir(&self) -> PathBuf {
        self.path.join("objects")
    }
}

impl Drop for TempTurnDiffDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(crate) struct TurnDiffBaseline {
    repo_root: PathBuf,
    git_dir: PathBuf,
    common_objects_dir: PathBuf,
    scratch: TempTurnDiffDir,
    pre_tree: String,
}

pub(crate) fn spawn_baseline(
    workdir: Option<PathBuf>,
) -> Option<tauri::async_runtime::JoinHandle<Option<TurnDiffBaseline>>> {
    let dir = workdir.filter(|p| !p.as_os_str().is_empty())?;
    Some(tauri::async_runtime::spawn_blocking(move || {
        capture_baseline_sync(&dir)
    }))
}

pub(crate) async fn finish_turn_diff(
    app: &AppHandle,
    conversation_id: &str,
    baseline_task: Option<tauri::async_runtime::JoinHandle<Option<TurnDiffBaseline>>>,
    had_file_tool_calls: bool,
) -> Option<TurnDiffSummary> {
    let baseline = baseline_task?.await.ok()??;
    let capture = tauri::async_runtime::spawn_blocking(move || {
        finish_capture_sync(baseline, had_file_tool_calls)
    })
    .await
    .ok()??;

    let mut summary = capture.summary;
    if let Some(patch) = capture.patch.filter(|p| !p.trim().is_empty()) {
        let diff_id = format!("{TURN_DIFF_PREFIX}{}", uuid::Uuid::new_v4());
        let saved_id = diff_id.clone();
        if crate::chat::repository::repository(app)
            .with_existing_conversation_storage(app, conversation_id, move |app, id| {
                write_turn_diff_patch(app, id, &saved_id, &patch)
            })
            .await
            .is_ok()
        {
            summary.diff_id = Some(diff_id);
        }
    }
    Some(summary)
}

fn write_turn_diff_patch(
    app: &AppHandle,
    conversation_id: &str,
    diff_id: &str,
    patch: &str,
) -> Result<(), String> {
    if !is_valid_turn_diff_id(diff_id) {
        return Err("无效的差异附件标识".to_string());
    }
    let attachments_dir =
        crate::chat::storage::conversation_attachments_path(app, conversation_id)?;
    fs::create_dir_all(&attachments_dir)
        .map_err(|e| format!("无法创建附件目录 {}: {e}", attachments_dir.display()))?;
    let final_path = attachments_dir.join(format!("{diff_id}.patch"));
    let temp_path = attachments_dir.join(format!(".{diff_id}.patch.tmp.{}", uuid::Uuid::new_v4()));
    let write_res = (|| -> Result<(), String> {
        let mut file =
            fs::File::create(&temp_path).map_err(|e| format!("无法写入差异临时文件: {e}"))?;
        file.write_all(patch.as_bytes())
            .map_err(|e| format!("无法写入差异内容: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("无法同步差异文件: {e}"))?;
        drop(file);
        fs::rename(&temp_path, &final_path).map_err(|e| format!("无法落盘差异文件: {e}"))?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_res
}

#[tauri::command]
pub(crate) async fn chat_get_turn_diff(
    app: AppHandle,
    conversation_id: String,
    diff_id: String,
) -> Result<String, String> {
    if !is_valid_turn_diff_id(&diff_id) {
        return Err("无效的差异附件标识".to_string());
    }
    crate::chat::repository::repository(&app)
        .with_existing_conversation_storage(&app, &conversation_id, move |app, id| {
            let attachments_dir = crate::chat::storage::conversation_attachments_path(app, id)?;
            let path = attachments_dir.join(format!("{diff_id}.patch"));
            fs::read_to_string(&path).map_err(|e| format!("读取本轮差异失败: {e}"))
        })
        .await
}

fn configure_git_command(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
}

fn kill_git_process_tree(pid: u32, child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run_git_raw(
    workdir: &Path,
    args: &[&str],
    extra_env: &[(&str, &Path)],
    stdin_bytes: Option<&[u8]>,
) -> Option<Output> {
    let mut command = Command::new("git");
    configure_git_command(&mut command);
    command
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .current_dir(workdir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command.spawn().ok()?;
    if let Some(bytes) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(bytes);
        }
    }
    const MAX_CAPTURE_BYTES: u64 = 4 * 1024 * 1024;
    let mut stdout_pipe = child.stdout.take()?;
    let mut stderr_pipe = child.stderr.take()?;
    let stdout_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout_pipe)
            .take(MAX_CAPTURE_BYTES)
            .read_to_end(&mut buf);
        let _ = std::io::copy(&mut stdout_pipe, &mut std::io::sink());
        buf
    });
    let stderr_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stderr_pipe)
            .take(MAX_CAPTURE_BYTES)
            .read_to_end(&mut buf);
        let _ = std::io::copy(&mut stderr_pipe, &mut std::io::sink());
        buf
    });
    let pid = child.id();
    let status = match child.wait_timeout(Duration::from_secs(GIT_TIMEOUT_SECS)) {
        Ok(Some(status)) => status,
        _ => {
            kill_git_process_tree(pid, &mut child);
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return None;
        }
    };
    let stdout = stdout_reader.join().ok()?;
    let stderr = stderr_reader.join().ok()?;
    Some(Output {
        status,
        stdout,
        stderr,
    })
}

fn resolve_git_path(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw.trim());
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

fn ensure_scratch_object_store(
    scratch: &TempTurnDiffDir,
    common_objects_dir: &Path,
) -> Option<PathBuf> {
    let objects = scratch.objects_dir();
    let info_dir = objects.join("info");
    let pack_dir = objects.join("pack");
    fs::create_dir_all(&info_dir).ok()?;
    fs::create_dir_all(&pack_dir).ok()?;
    let alternates = info_dir.join("alternates");
    if !alternates.exists() {
        let normalized = common_objects_dir.to_string_lossy().replace('\\', "/");
        fs::write(&alternates, format!("{normalized}\n")).ok()?;
    }
    Some(objects)
}

fn capture_tree_oid(
    repo_root: &Path,
    git_dir: &Path,
    common_objects_dir: &Path,
    scratch: &TempTurnDiffDir,
    index_name: &str,
) -> Option<String> {
    let status_out = run_git_raw(
        repo_root,
        &["status", "--porcelain=v1", "-z", "-uall"],
        &[],
        None,
    )?;
    if !status_out.status.success() {
        return None;
    }

    // Fast path: clean working tree & index -> HEAD^{tree} (or empty tree on unborn HEAD).
    if status_out.stdout.is_empty() {
        if let Some(head_out) = run_git_raw(
            repo_root,
            &["rev-parse", "--verify", "--quiet", "HEAD^{tree}"],
            &[],
            None,
        ) {
            if head_out.status.success() {
                let oid = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
                if !oid.is_empty() {
                    return Some(oid);
                }
            }
        }
        let objects = ensure_scratch_object_store(scratch, common_objects_dir)?;
        let empty = run_git_raw(
            repo_root,
            &["hash-object", "-t", "tree", "-w", "--stdin"],
            &[("GIT_OBJECT_DIRECTORY", &objects)],
            Some(b""),
        )?;
        if !empty.status.success() {
            return None;
        }
        let oid = String::from_utf8_lossy(&empty.stdout).trim().to_string();
        return (!oid.is_empty()).then_some(oid);
    }

    let objects = ensure_scratch_object_store(scratch, common_objects_dir)?;
    let temp_index = scratch.path.join(index_name);
    let real_index = git_dir.join("index");
    let _ = fs::remove_file(&temp_index);
    if real_index.is_file() {
        fs::copy(&real_index, &temp_index).ok()?;
    }

    let env = [
        ("GIT_INDEX_FILE", temp_index.as_path()),
        ("GIT_OBJECT_DIRECTORY", objects.as_path()),
    ];

    // Stage tracked modifications and deletions against the temp index.
    if real_index.is_file() {
        let update = run_git_raw(repo_root, &["add", "-u", "--", "."], &env, None)?;
        if !update.status.success() {
            return None;
        }
    }

    // Stage untracked files (excluding nested git directories and oversized blobs).
    let untracked = parse_untracked_from_porcelain_z(&status_out.stdout, repo_root);
    for chunk in untracked.chunks(ADD_BATCH_SIZE) {
        let mut args = Vec::with_capacity(chunk.len() + 2);
        args.push("add");
        args.push("--");
        for path in chunk {
            args.push(path.as_str());
        }
        let added = run_git_raw(repo_root, &args, &env, None)?;
        if !added.status.success() {
            return None;
        }
    }

    let tree_out = run_git_raw(repo_root, &["write-tree"], &env, None)?;
    let _ = fs::remove_file(&temp_index);
    if !tree_out.status.success() {
        return None;
    }
    let oid = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
    (!oid.is_empty()).then_some(oid)
}

fn parse_untracked_from_porcelain_z(raw: &[u8], repo_root: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    let mut iter = raw.split(|&b| b == 0);
    while let Some(entry) = iter.next() {
        if entry.len() < 4 {
            continue;
        }
        let status = &entry[..2];
        // Rename/copy entries in porcelain v1 -z consume an extra NUL-terminated old path.
        if matches!(status[0], b'R' | b'C') || matches!(status[1], b'R' | b'C') {
            let _ = iter.next();
            continue;
        }
        if status != b"??" {
            continue;
        }
        let Ok(rel) = std::str::from_utf8(&entry[3..]) else {
            continue;
        };
        if rel.is_empty() || rel.ends_with('/') {
            continue;
        }
        let full = repo_root.join(rel);
        if let Ok(meta) = fs::symlink_metadata(&full) {
            if meta.is_dir() || (meta.is_file() && meta.len() > MAX_UNTRACKED_FILE_BYTES) {
                continue;
            }
        }
        paths.push(rel.to_string());
    }
    paths
}

fn capture_baseline_sync(workdir: &Path) -> Option<TurnDiffBaseline> {
    if !workdir.is_dir() {
        return None;
    }
    let rev = run_git_raw(
        workdir,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
        ],
        &[],
        None,
    )?;
    if !rev.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&rev.stdout);
    let mut lines = text.lines();
    let repo_root = resolve_git_path(workdir, lines.next()?);
    let git_dir = resolve_git_path(workdir, lines.next()?);
    let common_dir = resolve_git_path(workdir, lines.next()?);
    let common_objects_dir = common_dir.join("objects");
    if !repo_root.is_dir() || !common_objects_dir.is_dir() {
        return None;
    }

    let scratch = TempTurnDiffDir::create()?;
    let pre_tree = capture_tree_oid(
        &repo_root,
        &git_dir,
        &common_objects_dir,
        &scratch,
        "index-pre",
    )?;
    Some(TurnDiffBaseline {
        repo_root,
        git_dir,
        common_objects_dir,
        scratch,
        pre_tree,
    })
}

fn finish_capture_sync(
    baseline: TurnDiffBaseline,
    had_file_tool_calls: bool,
) -> Option<TurnDiffCapture> {
    let post_tree = capture_tree_oid(
        &baseline.repo_root,
        &baseline.git_dir,
        &baseline.common_objects_dir,
        &baseline.scratch,
        "index-post",
    )?;
    if post_tree == baseline.pre_tree {
        return had_file_tool_calls.then_some(TurnDiffCapture {
            summary: TurnDiffSummary {
                total_files: 0,
                additions: 0,
                deletions: 0,
                files: Vec::new(),
                truncated: false,
                diff_id: None,
            },
            patch: None,
        });
    }

    let objects = ensure_scratch_object_store(&baseline.scratch, &baseline.common_objects_dir)?;
    let env = [("GIT_OBJECT_DIRECTORY", objects.as_path())];

    let raw_out = run_git_raw(
        &baseline.repo_root,
        &[
            "diff-tree",
            "-r",
            "-M",
            "--raw",
            "-z",
            "--no-commit-id",
            &baseline.pre_tree,
            &post_tree,
        ],
        &env,
        None,
    )?;
    let numstat_out = run_git_raw(
        &baseline.repo_root,
        &[
            "diff-tree",
            "-r",
            "-M",
            "--numstat",
            "-z",
            "--no-commit-id",
            &baseline.pre_tree,
            &post_tree,
        ],
        &env,
        None,
    )?;
    if !raw_out.status.success() || !numstat_out.status.success() {
        return None;
    }

    let status_map = parse_raw_status_z(&raw_out.stdout);
    let all_files = parse_numstat_z(&numstat_out.stdout, &status_map);
    if all_files.is_empty() {
        return had_file_tool_calls.then_some(TurnDiffCapture {
            summary: TurnDiffSummary {
                total_files: 0,
                additions: 0,
                deletions: 0,
                files: Vec::new(),
                truncated: false,
                diff_id: None,
            },
            patch: None,
        });
    }

    let total_files = all_files.len();
    let additions: usize = all_files.iter().map(|f| f.additions).sum();
    let deletions: usize = all_files.iter().map(|f| f.deletions).sum();
    let mut files = all_files;
    let files_truncated = files.len() > MAX_LISTED_FILES;
    if files_truncated {
        files.truncate(MAX_LISTED_FILES);
    }

    let patch_out = run_git_raw(
        &baseline.repo_root,
        &[
            "-c",
            "core.quotePath=false",
            "diff-tree",
            "-p",
            "-M",
            "--unified=3",
            "--no-commit-id",
            &baseline.pre_tree,
            &post_tree,
        ],
        &env,
        None,
    )?;
    let (patch, patch_truncated) = if patch_out.status.success() {
        let raw_patch = String::from_utf8_lossy(&patch_out.stdout).into_owned();
        let (clipped, clipped_flag) = truncate_utf8_lines(raw_patch, MAX_PATCH_BYTES);
        (Some(clipped), clipped_flag)
    } else {
        (None, false)
    };

    Some(TurnDiffCapture {
        summary: TurnDiffSummary {
            total_files,
            additions,
            deletions,
            files,
            truncated: files_truncated || patch_truncated,
            diff_id: None,
        },
        patch,
    })
}

fn parse_raw_status_z(stdout: &[u8]) -> HashMap<String, (String, Option<String>)> {
    let mut map = HashMap::new();
    let mut parts = stdout.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(meta_bytes) = parts.next() {
        let Ok(meta) = std::str::from_utf8(meta_bytes) else {
            continue;
        };
        if !meta.starts_with(':') {
            continue;
        }
        let status_token = meta.split_whitespace().last().unwrap_or("M");
        let letter = status_token
            .chars()
            .next()
            .map(|ch| match ch {
                'A' | 'D' | 'R' | 'C' => ch.to_string(),
                _ => "M".to_string(),
            })
            .unwrap_or_else(|| "M".to_string());
        let Some(first_bytes) = parts.next() else {
            break;
        };
        let Ok(first_path) = std::str::from_utf8(first_bytes) else {
            continue;
        };
        if matches!(letter.as_str(), "R" | "C") {
            let Some(second_bytes) = parts.next() else {
                break;
            };
            if let Ok(second_path) = std::str::from_utf8(second_bytes) {
                map.insert(
                    second_path.to_string(),
                    (letter, Some(first_path.to_string())),
                );
            }
        } else {
            map.insert(first_path.to_string(), (letter, None));
        }
    }
    map
}

fn parse_numstat_z(
    stdout: &[u8],
    status_map: &HashMap<String, (String, Option<String>)>,
) -> Vec<TurnDiffFile> {
    let mut files = Vec::new();
    let mut parts = stdout.split(|&b| b == 0);
    while let Some(entry_bytes) = parts.next() {
        if entry_bytes.is_empty() {
            continue;
        }
        let Ok(entry) = std::str::from_utf8(entry_bytes) else {
            continue;
        };
        let mut tabs = entry.splitn(3, '\t');
        let Some(add_raw) = tabs.next() else {
            continue;
        };
        let Some(del_raw) = tabs.next() else {
            continue;
        };
        let Some(inline_path) = tabs.next() else {
            continue;
        };
        let binary = add_raw == "-" || del_raw == "-";
        let additions = add_raw.parse::<usize>().unwrap_or(0);
        let deletions = del_raw.parse::<usize>().unwrap_or(0);

        let (path, numstat_old) = if inline_path.is_empty() {
            let Some(old_bytes) = parts.next() else {
                break;
            };
            let Some(new_bytes) = parts.next() else {
                break;
            };
            let Ok(old_p) = std::str::from_utf8(old_bytes) else {
                continue;
            };
            let Ok(new_p) = std::str::from_utf8(new_bytes) else {
                continue;
            };
            (new_p.to_string(), Some(old_p.to_string()))
        } else {
            (inline_path.to_string(), None)
        };

        let (status, old_path) = match status_map.get(&path) {
            Some((st, old)) => (st.clone(), old.clone().or(numstat_old)),
            None => (
                if numstat_old.is_some() {
                    "R".to_string()
                } else {
                    "M".to_string()
                },
                numstat_old,
            ),
        };
        files.push(TurnDiffFile {
            path,
            old_path,
            status,
            additions,
            deletions,
            binary,
        });
    }
    files
}

fn truncate_utf8_lines(text: String, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(newline) = text[..end].rfind('\n') {
        end = newline + 1;
    }
    (text[..end].to_string(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git must run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "user.name", "Test"]);
        git(dir.path(), &["config", "gc.auto", "0"]);
        git(dir.path(), &["config", "maintenance.auto", "false"]);
        dir
    }

    fn list_git_objects(git_dir: &Path) -> Vec<PathBuf> {
        let mut items = Vec::new();
        let objects = git_dir.join("objects");
        if let Ok(entries) = fs::read_dir(&objects) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    if let Ok(sub) = fs::read_dir(&p) {
                        for item in sub.flatten() {
                            items.push(item.path());
                        }
                    }
                } else {
                    items.push(p);
                }
            }
        }
        items.sort();
        items
    }

    #[test]
    fn turn_diff_id_validation_rejects_traversal_and_uppercase() {
        let valid = format!("turndiff-{}", uuid::Uuid::new_v4());
        assert!(is_valid_turn_diff_id(&valid));
        assert!(!is_valid_turn_diff_id("turndiff-../../etc/passwd"));
        assert!(!is_valid_turn_diff_id("turndiff-not-a-uuid"));
        assert!(!is_valid_turn_diff_id(&valid.to_uppercase()));
        assert!(!is_valid_turn_diff_id(
            "htmlrender-12345678-1234-4234-8234-123456789abc"
        ));
    }

    #[test]
    fn captures_net_changes_without_mutating_repo_git_dir() {
        let repo = init_repo();
        fs::write(repo.path().join("keep.txt"), "line1\nline2\n").unwrap();
        fs::write(repo.path().join("remove.txt"), "bye\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "initial"]);

        let git_dir = repo.path().join(".git");
        let index_before = fs::read(git_dir.join("index")).unwrap();
        let objects_before = list_git_objects(&git_dir);

        let baseline = capture_baseline_sync(repo.path()).expect("baseline");
        let scratch_path = baseline.scratch.path.clone();
        assert!(scratch_path.exists());

        // Modify keep.txt twice (net +2 -1), delete remove.txt, add new.txt
        fs::write(repo.path().join("keep.txt"), "line1\ntemp\n").unwrap();
        fs::write(repo.path().join("keep.txt"), "line1\nupdated\nextra\n").unwrap();
        fs::remove_file(repo.path().join("remove.txt")).unwrap();
        fs::write(repo.path().join("new.txt"), "hello\n").unwrap();

        let capture = finish_capture_sync(baseline, true).expect("capture");
        assert!(!scratch_path.exists(), "scratch dir must clean up on drop");

        // Verify .git/index and .git/objects are completely untouched
        assert_eq!(fs::read(git_dir.join("index")).unwrap(), index_before);
        assert_eq!(list_git_objects(&git_dir), objects_before);

        assert_eq!(capture.summary.total_files, 3);
        assert_eq!(capture.summary.additions, 3); // +2 in keep.txt, +1 in new.txt
        assert_eq!(capture.summary.deletions, 2); // -1 in keep.txt, -1 in remove.txt

        let by_path: HashMap<_, _> = capture
            .summary
            .files
            .iter()
            .map(|f| (f.path.as_str(), f))
            .collect();
        assert_eq!(by_path["keep.txt"].status, "M");
        assert_eq!(
            (by_path["keep.txt"].additions, by_path["keep.txt"].deletions),
            (2, 1)
        );
        assert_eq!(by_path["remove.txt"].status, "D");
        assert_eq!(by_path["new.txt"].status, "A");
        assert!(capture
            .patch
            .as_deref()
            .unwrap_or("")
            .contains("diff --git"));
    }

    #[test]
    fn excludes_pre_existing_dirty_files_and_handles_reverted_turn_edits() {
        let repo = init_repo();
        fs::write(repo.path().join("dirty.txt"), "v1\n").unwrap();
        fs::write(repo.path().join("target.txt"), "original\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-m", "initial"]);

        // Pre-existing dirty modification + untracked file before turn starts
        fs::write(repo.path().join("dirty.txt"), "v2_before_turn\n").unwrap();
        fs::write(repo.path().join("pre_untracked.txt"), "already_here\n").unwrap();

        let baseline = capture_baseline_sync(repo.path()).expect("baseline");
        // Agent edits target.txt and reverts it within the same turn
        fs::write(repo.path().join("target.txt"), "changed\n").unwrap();
        fs::write(repo.path().join("target.txt"), "original\n").unwrap();

        let capture = finish_capture_sync(baseline, true).expect("zero summary when tools ran");
        assert_eq!(capture.summary.total_files, 0);
        assert!(capture.patch.is_none());
    }

    #[test]
    fn captures_changes_even_when_agent_commits_during_turn_or_on_unborn_head() {
        let repo = init_repo();
        // Unborn HEAD (no commits yet!)
        let baseline = capture_baseline_sync(repo.path()).expect("unborn baseline");
        fs::write(repo.path().join("first.rs"), "fn main() {}\n").unwrap();
        git(repo.path(), &["add", "first.rs"]);
        git(repo.path(), &["commit", "-m", "agent committed"]);

        let capture = finish_capture_sync(baseline, false).expect("captured committed turn");
        assert_eq!(capture.summary.total_files, 1);
        assert_eq!(capture.summary.files[0].path, "first.rs");
        assert_eq!(capture.summary.files[0].status, "A");
        assert_eq!(capture.summary.additions, 1);
    }

    #[test]
    fn non_git_directory_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(capture_baseline_sync(dir.path()).is_none());
    }

    #[test]
    fn preserves_utf8_unicode_paths_in_summary_and_patch() {
        let repo = init_repo();
        let baseline = capture_baseline_sync(repo.path()).expect("baseline");
        fs::write(repo.path().join("中文说明.md"), "# 标题\n").unwrap();

        let capture = finish_capture_sync(baseline, true).expect("capture");
        assert_eq!(capture.summary.files.len(), 1);
        assert_eq!(capture.summary.files[0].path, "中文说明.md");
        let patch = capture.patch.expect("patch");
        assert!(
            patch.contains("中文说明.md"),
            "patch must not octal-escape UTF-8 path: {patch}"
        );
    }
}
