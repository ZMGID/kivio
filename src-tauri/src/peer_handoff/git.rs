//! Non-interactive Git workspace packaging (`HandoffGit::pack`) and isolated worktree
//! restoration with atomic LIFO rollback (`HandoffGit::apply`).
//!
//! Captures:
//! 1. Unpushed commits on the conversation's branch (`tip`),
//! 2. Staged index state when distinct from `tip` (`staged`),
//! 3. Working-tree edits, deletions, force-added ignored files, and untracked non-ignored files (`snapshot`),
//! 4. Subagent checkouts (`kivio/moved/<handoffId>/...`),
//! into a single `<= 50 MiB` Git bundle without touching the user's live `.git/index`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use url::Url;

/// Maximum Git bundle upload size carried by a live conversation handoff (50 MiB).
pub const MAX_HANDOFF_BUNDLE_BYTES: u64 = 50 * 1024 * 1024;
pub const MAX_HANDOFF_SUBAGENT_BRANCHES: usize = 500;
pub const MOVED_BRANCH_PREFIX: &str = "kivio/moved/";

const GIT_STEP_TIMEOUT: Duration = Duration::from_secs(120);
const LFS_POINTER_MAX_BYTES: u64 = 1024;
const MAX_SUBMODULE_DEPTH: usize = 16;

const NO_HOOKS_ARGS: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "submodule.recurse=false",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "hook.post-checkout.enabled=false",
    "-c",
    "hook.reference-transaction.enabled=false",
    "-c",
    "hook.post-merge.enabled=false",
    "-c",
    "hook.post-rewrite.enabled=false",
    "-c",
    "hook.post-index-change.enabled=false",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HandoffExtra {
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub commit: Option<String>,
    pub uncommitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_commit: Option<String>,
    #[serde(default)]
    pub separate_index: bool,
    #[serde(default)]
    pub lfs: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HandoffExtraInput {
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HandoffSubagentBranch {
    pub branch: String,
    pub commit: String,
}

#[derive(Debug, Clone)]
pub struct HandoffPackage {
    pub bundle_path: PathBuf,
    pub bundle_bytes: u64,
    pub branch: Option<String>,
    pub tip: String,
    pub staged: Option<String>,
    pub snapshot: String,
    pub base_remote_url: Option<String>,
    pub lfs: bool,
    pub extras: Vec<HandoffExtra>,
}

#[derive(Debug, Clone)]
pub struct HandoffPackInput {
    pub cwd: PathBuf,
    pub handoff_id: String,
    pub out_dir: PathBuf,
    pub tracked_folders: Vec<(PathBuf, String)>,
    pub extras: Vec<HandoffExtraInput>,
}

#[derive(Debug, Clone)]
pub struct HandoffApplyInput {
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
    pub handoff_id: String,
    pub bundle_path: PathBuf,
    pub branch: Option<String>,
    pub tip: String,
    pub snapshot: String,
    pub fenced: bool,
    pub extras: Vec<HandoffSubagentBranch>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffGitError {
    NotARepository { cwd: String },
    TooLarge { bundle_bytes: u64 },
    MissingBase,
    BranchCheckedOut { branch: String },
    BranchDiverged { branch: String },
    Step { step: String, detail: String },
}

impl HandoffGitError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotARepository { .. } => "not_a_repository",
            Self::TooLarge { .. } => "bundle_too_large",
            Self::MissingBase => "missing_base_commits",
            Self::BranchCheckedOut { .. } => "branch_checked_out",
            Self::BranchDiverged { .. } => "branch_diverged",
            Self::Step { .. } => "git_step_failed",
        }
    }
}

impl fmt::Display for HandoffGitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotARepository { cwd } => {
                write!(f, "{cwd} is not a Git repository with at least one commit.")
            }
            Self::TooLarge { bundle_bytes } => {
                let mib = (*bundle_bytes).div_ceil(1024 * 1024);
                let max_mib = MAX_HANDOFF_BUNDLE_BYTES / (1024 * 1024);
                write!(
                    f,
                    "Unpushed workspace data is {mib} MiB, exceeding the {max_mib} MiB handoff limit. Push your branch first, then move again."
                )
            }
            Self::MissingBase => f.write_str(
                "Destination repository lacks base commits required by the bundle, even after fetching remotes. Push the base branch first.",
            ),
            Self::BranchCheckedOut { branch } => write!(
                f,
                "Branch {branch} is currently checked out in another worktree at a different commit."
            ),
            Self::BranchDiverged { branch } => write!(
                f,
                "Branch {branch} on the destination has diverged commits not present in the handed-off work."
            ),
            Self::Step { detail, .. } => f.write_str(detail),
        }
    }
}

impl std::error::Error for HandoffGitError {}

type UndoStep = Box<dyn FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

/// Idempotent LIFO rollback closure returned by `HandoffGit::apply`.
/// Running `rollback().await` undoes the worktree, reverts fast-forwarded/created branch refs,
/// and cleans up temporary refs so a subsequent import failure leaves zero Git residue.
#[derive(Clone)]
pub struct HandoffUndo {
    rolled_back: Arc<AtomicBool>,
    repo_lock: Arc<tokio::sync::Mutex<()>>,
    steps: Arc<Mutex<Vec<UndoStep>>>,
}

impl HandoffUndo {
    fn new(repo_lock: Arc<tokio::sync::Mutex<()>>) -> Self {
        Self {
            rolled_back: Arc::new(AtomicBool::new(false)),
            repo_lock,
            steps: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn push<F, Fut>(&self, step: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        self.steps
            .lock()
            .push(Box::new(move || Box::pin(step())));
    }

    pub async fn rollback(&self) {
        if self.rolled_back.swap(true, Ordering::AcqRel) {
            return;
        }
        let _guard = self.repo_lock.lock().await;
        let mut steps = std::mem::take(&mut *self.steps.lock());
        steps.reverse();
        for step in steps {
            step().await;
        }
    }
}

pub struct AppliedHandoffWorkspace {
    pub worktree_path: PathBuf,
    pub branch: Option<String>,
    pub undo: HandoffUndo,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CanonicalRepoIdentity {
    pub canonical_key: String,
    pub remote_url: Option<String>,
    pub top_level: String,
    pub relative_subpath: Option<String>,
}

fn handoff_ref(handoff_id: &str, suffix: &str) -> String {
    format!("refs/kivio/handoff/{handoff_id}/{suffix}")
}

pub fn moved_subagent_branch(handoff_id: &str, index: usize, original_branch: Option<&str>) -> String {
    let raw = original_branch.unwrap_or("");
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() {
        "subagent"
    } else if slug.len() > 80 {
        &slug[..80]
    } else {
        slug
    };
    let prefix: String = handoff_id.chars().take(8).collect();
    format!("{MOVED_BRANCH_PREFIX}{prefix}/{}-{slug}", index + 1)
}

#[derive(Debug)]
#[allow(dead_code)]
struct GitOutput {
    exit_code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

impl GitOutput {
    fn stdout_trimmed(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_owned()
    }

    fn stdout_line(&self) -> String {
        String::from_utf8_lossy(&self.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_owned()
    }
}

async fn run_git(
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    allow_non_zero: bool,
) -> Result<GitOutput, HandoffGitError> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.current_dir(cwd)
        .args(NO_HOOKS_ARGS)
        .args(args)
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_ASKPASS", "")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("SSH_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GIT_AUTHOR_NAME", "Kivio")
        .env("GIT_AUTHOR_EMAIL", "handoff@kivio.local")
        .env("GIT_COMMITTER_NAME", "Kivio")
        .env("GIT_COMMITTER_EMAIL", "handoff@kivio.local")
        .kill_on_drop(true);
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use crate::proc::NoConsoleWindow;
        cmd.no_console_window();
    }

    let step_name = args.first().copied().unwrap_or("git").to_owned();
    let out = tokio::time::timeout(GIT_STEP_TIMEOUT, cmd.output())
        .await
        .map_err(|_| HandoffGitError::Step {
            step: step_name.clone(),
            detail: format!("git {step_name} timed out after {}s.", GIT_STEP_TIMEOUT.as_secs()),
        })?
        .map_err(|err| HandoffGitError::Step {
            step: step_name.clone(),
            detail: format!("Failed to execute git {step_name}: {err}"),
        })?;

    let exit_code = out.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if exit_code != 0 && !allow_non_zero {
        return Err(HandoffGitError::Step {
            step: step_name.clone(),
            detail: if stderr.is_empty() {
                format!("git {step_name} exited with status {exit_code}.")
            } else {
                format!("git {step_name} failed: {stderr}")
            },
        });
    }
    Ok(GitOutput {
        exit_code,
        stdout: out.stdout,
        stderr,
    })
}

fn is_git_metadata_segment(segment: &str) -> bool {
    segment
        .trim_end_matches(['.', ' '])
        .eq_ignore_ascii_case(".git")
}

/// Validates and normalizes a submodule relative path, rejecting absolute paths,
/// backslashes, control characters, `..` traversal, and `.git` metadata tricks.
pub fn normalize_submodule_path(raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control())
    {
        return None;
    }
    let mut segments = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || is_git_metadata_segment(seg) {
            return None;
        }
        segments.push(seg);
    }
    (!segments.is_empty()).then(|| segments.join("/"))
}

pub fn is_safe_submodule_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|c| c.is_control())
        && !name.contains('\\')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.split('/').any(|seg| {
            seg.is_empty() || seg == "." || seg == ".." || is_git_metadata_segment(seg)
        })
}

pub fn is_safe_submodule_url(url: &str) -> bool {
    !url.is_empty() && !url.starts_with('-') && !url.chars().any(|c| c.is_control())
}

fn paths_overlap_case_insensitive(a: &str, b: &str) -> bool {
    let la = a.to_ascii_lowercase();
    let lb = b.to_ascii_lowercase();
    la == lb
        || la.starts_with(&format!("{lb}/"))
        || lb.starts_with(&format!("{la}/"))
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
struct SubmoduleDecl {
    name: String,
    path: String,
    url: Option<String>,
    invalid_reason: Option<String>,
}

async fn read_gitmodules_at_rev(
    repo_root: &Path,
    rev: &str,
) -> Result<HashMap<String, SubmoduleDecl>, HandoffGitError> {
    let ls = run_git(
        repo_root,
        &["ls-tree", "-z", "--full-tree", rev, "--", ".gitmodules"],
        &[],
        false,
    )
    .await?;
    if ls.stdout.is_empty() {
        return Ok(HashMap::new());
    }
    let entry_str = String::from_utf8_lossy(&ls.stdout);
    // Reject symlinked (`120000`) or directory `.gitmodules`.
    if !entry_str.starts_with("100644 blob ") && !entry_str.starts_with("100755 blob ") {
        return Err(HandoffGitError::Step {
            step: "config".into(),
            detail: ".gitmodules must be a regular file, not a symlink or directory.".into(),
        });
    }

    let blob_spec = format!("{rev}:.gitmodules");
    let listed = run_git(
        repo_root,
        &[
            "config",
            "--null",
            "--blob",
            &blob_spec,
            "--get-regexp",
            r"^submodule\..*\.(path|url)$",
        ],
        &[],
        true,
    )
    .await?;
    if listed.exit_code == 1 && listed.stdout.is_empty() {
        return Ok(HashMap::new());
    }
    if listed.exit_code != 0 {
        return Err(HandoffGitError::Step {
            step: "config".into(),
            detail: "Could not parse .gitmodules.".into(),
        });
    }

    let mut by_name: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for record in listed.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(record);
        let Some((key, val)) = text.split_once('\n') else {
            continue;
        };
        let Some(rest) = key.strip_prefix("submodule.") else {
            continue;
        };
        if let Some(name) = rest.strip_suffix(".path") {
            by_name.entry(name.to_owned()).or_default().0 = Some(val.to_owned());
        } else if let Some(name) = rest.strip_suffix(".url") {
            by_name.entry(name.to_owned()).or_default().1 = Some(val.to_owned());
        }
    }

    let mut by_path: HashMap<String, SubmoduleDecl> = HashMap::new();
    let mut seen_names: Vec<(String, String)> = Vec::new();
    for (name, (raw_path, raw_url)) in by_name {
        let Some(raw_path) = raw_path else {
            continue;
        };
        let Some(normalized) = normalize_submodule_path(&raw_path) else {
            return Err(HandoffGitError::Step {
                step: "submodule".into(),
                detail: format!("Submodule {name} has an unsafe path in .gitmodules."),
            });
        };
        if by_path.contains_key(&normalized)
            || by_path
                .keys()
                .any(|existing| paths_overlap_case_insensitive(existing, &normalized))
        {
            return Err(HandoffGitError::Step {
                step: "submodule".into(),
                detail: format!("Submodule path {normalized} overlaps another entry in .gitmodules."),
            });
        }
        if seen_names
            .iter()
            .any(|(existing_name, _)| paths_overlap_case_insensitive(existing_name, &name))
        {
            return Err(HandoffGitError::Step {
                step: "submodule".into(),
                detail: format!("Submodule metadata name {name} overlaps another submodule."),
            });
        }
        seen_names.push((name.clone(), normalized.clone()));

        if !is_safe_submodule_name(&name) {
            by_path.insert(
                normalized.clone(),
                SubmoduleDecl {
                    name,
                    path: normalized.clone(),
                    url: None,
                    invalid_reason: Some(format!(
                        "Submodule {normalized} has an unsafe name in .gitmodules."
                    )),
                },
            );
            continue;
        }
        match raw_url {
            Some(url) if is_safe_submodule_url(&url) => {
                by_path.insert(
                    normalized.clone(),
                    SubmoduleDecl {
                        name,
                        path: normalized,
                        url: Some(url),
                        invalid_reason: None,
                    },
                );
            }
            _ => {
                by_path.insert(
                    normalized.clone(),
                    SubmoduleDecl {
                        name,
                        path: normalized.clone(),
                        url: None,
                        invalid_reason: Some(format!(
                            "Submodule {normalized} is missing a valid URL in .gitmodules."
                        )),
                    },
                );
            }
        }
    }
    Ok(by_path)
}

async fn list_tree_gitlinks(
    repo_root: &Path,
    tree_or_commit: &str,
) -> Result<HashMap<String, String>, HandoffGitError> {
    let out = run_git(
        repo_root,
        &["ls-tree", "-r", "-z", "--full-tree", tree_or_commit],
        &[],
        false,
    )
    .await?;
    let mut gitlinks = HashMap::new();
    for entry in out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(entry);
        if !s.starts_with("160000 ") {
            continue;
        }
        let Some((header, sub_path)) = s.split_once('\t') else {
            continue;
        };
        let parts: Vec<&str> = header.split_whitespace().collect();
        if parts.len() >= 3 && !sub_path.is_empty() {
            gitlinks.insert(sub_path.to_owned(), parts[2].to_owned());
        }
    }
    Ok(gitlinks)
}

struct IndexInspection {
    staged_gitlinks: HashMap<String, String>,
    unmerged_paths: Vec<String>,
}

async fn inspect_index(repo_root: &Path, index_path: &Path) -> Result<IndexInspection, HandoffGitError> {
    let idx_str = index_path.to_string_lossy().into_owned();
    let out = run_git(
        repo_root,
        &["ls-files", "--stage", "-z", "--full-name"],
        &[("GIT_INDEX_FILE", &idx_str)],
        false,
    )
    .await?;
    let mut staged_gitlinks = HashMap::new();
    let mut unmerged = HashSet::new();
    for entry in out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(entry);
        let Some((header, file_path)) = s.split_once('\t') else {
            continue;
        };
        let parts: Vec<&str> = header.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let (mode, sha, stage) = (parts[0], parts[1], parts[2]);
        if stage != "0" {
            unmerged.insert(file_path.to_owned());
        } else if mode == "160000" {
            staged_gitlinks.insert(file_path.to_owned(), sha.to_owned());
        }
    }
    let mut unmerged_paths: Vec<String> = unmerged.into_iter().collect();
    unmerged_paths.sort();
    Ok(IndexInspection {
        staged_gitlinks,
        unmerged_paths,
    })
}

fn is_lfs_pointer_content(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut has_version = false;
    let mut has_oid = false;
    let mut has_size = false;
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line == "version https://git-lfs.github.com/spec/v1"
            || line == "version https://hawser.github.com/spec/v1"
        {
            has_version = true;
        } else if let Some(hex) = line.strip_prefix("oid sha256:") {
            if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                has_oid = true;
            }
        } else if let Some(digits) = line.strip_prefix("size ") {
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                has_size = true;
            }
        }
    }
    has_version && has_oid && has_size
}

async fn find_lfs_pointer_blobs(
    repo_root: &Path,
    tree: &str,
) -> Result<HashSet<String>, HandoffGitError> {
    let out = run_git(
        repo_root,
        &["ls-tree", "-r", "-l", "-z", "--full-tree", tree],
        &[],
        false,
    )
    .await?;
    let mut candidates = HashSet::new();
    for entry in out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(entry);
        let Some((header, _path)) = s.split_once('\t') else {
            continue;
        };
        let parts: Vec<&str> = header.split_whitespace().collect();
        if parts.len() >= 4 && parts[1] == "blob" {
            if let Ok(size) = parts[3].parse::<u64>() {
                if size > 0 && size < LFS_POINTER_MAX_BYTES {
                    candidates.insert(parts[2].to_owned());
                }
            }
        }
    }
    let mut pointers = HashSet::new();
    for oid in candidates {
        let cat = run_git(repo_root, &["cat-file", "blob", &oid], &[], true).await?;
        if cat.exit_code == 0 && is_lfs_pointer_content(&cat.stdout) {
            pointers.insert(oid);
        }
    }
    Ok(pointers)
}

fn verify_clean_submodule_box<'a>(
    sub_dir: &'a Path,
    display_path: &'a str,
    expected_sha: Option<&'a str>,
    depth: usize,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), HandoffGitError>> + Send + 'a>> {
    Box::pin(async move {
        if depth > MAX_SUBMODULE_DEPTH {
            return Err(HandoffGitError::Step {
                step: "submodule".into(),
                detail: format!("Submodule nesting at {display_path} exceeds maximum depth."),
            });
        }
        if let Some(sha) = expected_sha {
            let head = run_git(sub_dir, &["rev-parse", "--verify", "HEAD"], &[], true).await?;
            if head.exit_code != 0 || head.stdout_trimmed() != sha {
                return Err(HandoffGitError::Step {
                    step: "submodule".into(),
                    detail: format!(
                        "Submodule {display_path} HEAD differs from the superproject gitlink. Commit or update it first."
                    ),
                });
            }
        }
        let lfs = find_lfs_pointer_blobs(sub_dir, "HEAD").await?;
        if !lfs.is_empty() {
            return Err(HandoffGitError::Step {
                step: "lfs".into(),
                detail: "Handoff does not support Git LFS pointers inside submodules.".into(),
            });
        }
        let status = run_git(
            sub_dir,
            &[
                "--no-optional-locks",
                "-c",
                "status.showStash=false",
                "status",
                "--porcelain=v2",
                "-z",
                "--ignore-submodules=none",
                "--untracked-files=normal",
            ],
            &[("GIT_OPTIONAL_LOCKS", "0")],
            false,
        )
        .await?;
        if !status.stdout.is_empty() {
            return Err(HandoffGitError::Step {
                step: "submodule".into(),
                detail: format!(
                    "Submodule {display_path} has uncommitted changes. Commit and push them in the submodule first."
                ),
            });
        }
        let nested_gitlinks = list_tree_gitlinks(sub_dir, "HEAD").await?;
        if !nested_gitlinks.is_empty() {
            let decls = read_gitmodules_at_rev(sub_dir, "HEAD").await?;
            verify_tree_gitlinks(sub_dir, &nested_gitlinks, &decls, None, display_path, depth + 1)
                .await?;
        }
        Ok(())
    })
}

async fn verify_tree_gitlinks(
    dir: &Path,
    gitlinks: &HashMap<String, String>,
    declared_by_path: &HashMap<String, SubmoduleDecl>,
    tip_gitlinks: Option<&HashMap<String, String>>,
    parent_prefix: &str,
    depth: usize,
) -> Result<(), HandoffGitError> {
    for (sub_path, sha) in gitlinks {
        let Some(norm) = normalize_submodule_path(sub_path) else {
            return Err(HandoffGitError::Step {
                step: "submodule".into(),
                detail: format!("Unsafe submodule gitlink path: {sub_path}"),
            });
        };
        let mut sub_dir = dir.to_path_buf();
        for seg in norm.split('/') {
            sub_dir.push(seg);
        }
        let display_path = if parent_prefix.is_empty() {
            norm.clone()
        } else {
            format!("{parent_prefix}/{norm}")
        };
        let has_git = sub_dir.join(".git").exists();
        match declared_by_path.get(&norm) {
            None => {
                if has_git || tip_gitlinks.is_some_and(|t| t.get(&norm) != Some(sha)) {
                    return Err(HandoffGitError::Step {
                        step: "submodule".into(),
                        detail: format!(
                            "{display_path} is an embedded Git repository without a .gitmodules entry."
                        ),
                    });
                }
            }
            Some(decl) => {
                if let Some(reason) = &decl.invalid_reason {
                    return Err(HandoffGitError::Step {
                        step: "submodule".into(),
                        detail: reason.clone(),
                    });
                }
                if has_git {
                    verify_clean_submodule_box(
                        &sub_dir,
                        &display_path,
                        if parent_prefix.is_empty() {
                            Some(sha.as_str())
                        } else {
                            None
                        },
                        depth,
                    )
                    .await?;
                    continue;
                }
            }
        }
        if fs::read_dir(&sub_dir).is_ok_and(|mut entries| entries.next().is_some()) {
            return Err(HandoffGitError::Step {
                step: "submodule".into(),
                detail: format!(
                    "Submodule {display_path} is uninitialized but contains files that would be left behind."
                ),
            });
        }
    }
    Ok(())
}

struct TempFilesGuard(Vec<PathBuf>);

impl Drop for TempFilesGuard {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

struct SnapshotCommits {
    snapshot: String,
    staged: Option<String>,
    uncommitted: bool,
    tip_tree: String,
    index_tree: String,
    working_tree: String,
}

async fn snapshot_working_tree(
    top_level: &Path,
    tip: &str,
    private_index_path: &Path,
    message: &str,
    is_extra_branch: bool,
) -> Result<SnapshotCommits, HandoffGitError> {
    let force_added_file = PathBuf::from(format!("{}-force-added", private_index_path.display()));
    let lock_file = PathBuf::from(format!("{}.lock", private_index_path.display()));
    let _cleanup = TempFilesGuard(vec![
        private_index_path.to_path_buf(),
        lock_file,
        force_added_file.clone(),
    ]);

    let idx_env_val = private_index_path.to_string_lossy().into_owned();
    let tip_tree = run_git(top_level, &["rev-parse", &format!("{tip}^{{tree}}")], &[], false)
        .await?
        .stdout_trimmed();

    let user_index_str = run_git(
        top_level,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        &[],
        false,
    )
    .await?
    .stdout_line();
    let user_index = PathBuf::from(user_index_str);

    let mut index_tree = tip_tree.clone();
    let has_user_index = user_index.is_file();
    if has_user_index {
        fs::copy(&user_index, private_index_path).map_err(|e| HandoffGitError::Step {
            step: "index".into(),
            detail: format!("Failed to snapshot Git index: {e}"),
        })?;
    } else {
        let _ = fs::remove_file(private_index_path);
    }

    let inspection = inspect_index(top_level, private_index_path).await?;
    if !inspection.unmerged_paths.is_empty() {
        return Err(HandoffGitError::Step {
            step: "status".into(),
            detail: format!(
                "Resolve merge conflicts in {} before moving.",
                inspection.unmerged_paths.join(", ")
            ),
        });
    }

    let ignored_cached = run_git(
        top_level,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--ignored",
            "--exclude-standard",
            "--full-name",
        ],
        &[("GIT_INDEX_FILE", &idx_env_val)],
        false,
    )
    .await?;
    let force_added: Vec<String> = ignored_cached
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();

    if has_user_index {
        let written = run_git(
            top_level,
            &["write-tree"],
            &[("GIT_INDEX_FILE", &idx_env_val)],
            true,
        )
        .await?;
        if written.exit_code == 0 {
            index_tree = written.stdout_trimmed();
        } else if is_extra_branch {
            return Err(HandoffGitError::Step {
                step: "write-tree".into(),
                detail: "Could not read staged changes in subagent checkout.".into(),
            });
        }
    }

    // Reset private index to `tip` and stage the entire working tree (modified, deleted, and untracked non-ignored files).
    run_git(
        top_level,
        &["read-tree", "--reset", tip],
        &[("GIT_INDEX_FILE", &idx_env_val)],
        false,
    )
    .await?;
    run_git(
        top_level,
        &["add", "--all", "--", ":/"],
        &[("GIT_INDEX_FILE", &idx_env_val)],
        false,
    )
    .await?;

    // Preserve force-added ignored files that still exist as regular files on disk.
    let existing_force_added: Vec<String> = force_added
        .into_iter()
        .filter(|rel| {
            let full = top_level.join(rel);
            fs::symlink_metadata(&full).is_ok_and(|m| !m.is_dir())
        })
        .collect();
    if !existing_force_added.is_empty() {
        let mut payload = Vec::new();
        for rel in &existing_force_added {
            payload.extend_from_slice(rel.as_bytes());
            payload.push(0);
        }
        fs::write(&force_added_file, payload).map_err(|e| HandoffGitError::Step {
            step: "add".into(),
            detail: format!("Failed to write force-added path list: {e}"),
        })?;
        let spec_arg = format!("--pathspec-from-file={}", force_added_file.display());
        run_git(
            top_level,
            &["add", "--force", &spec_arg, "--pathspec-file-nul"],
            &[
                ("GIT_INDEX_FILE", &idx_env_val),
                ("GIT_LITERAL_PATHSPECS", "1"),
            ],
            false,
        )
        .await?;
    }

    let working_tree = run_git(
        top_level,
        &["write-tree"],
        &[("GIT_INDEX_FILE", &idx_env_val)],
        false,
    )
    .await?
    .stdout_trimmed();

    let snapshot_gitlinks = list_tree_gitlinks(top_level, &working_tree).await?;
    let tip_gitlinks = if !snapshot_gitlinks.is_empty() || !inspection.staged_gitlinks.is_empty() {
        list_tree_gitlinks(top_level, tip).await?
    } else {
        HashMap::new()
    };

    let mut all_gitlink_paths: HashSet<String> = HashSet::new();
    all_gitlink_paths.extend(tip_gitlinks.keys().cloned());
    all_gitlink_paths.extend(inspection.staged_gitlinks.keys().cloned());
    all_gitlink_paths.extend(snapshot_gitlinks.keys().cloned());
    for sub_path in &all_gitlink_paths {
        let tip_sha = tip_gitlinks.get(sub_path);
        let staged_sha = inspection.staged_gitlinks.get(sub_path);
        let snap_sha = snapshot_gitlinks.get(sub_path);
        if staged_sha != tip_sha && staged_sha != snap_sha {
            return Err(HandoffGitError::Step {
                step: "submodule".into(),
                detail: format!(
                    "Submodule {sub_path} has a staged commit change that differs from its working tree. Commit or sync it first."
                ),
            });
        }
    }

    let declared = read_gitmodules_at_rev(top_level, &working_tree).await?;
    for decl in declared.values() {
        if let Some(reason) = &decl.invalid_reason {
            return Err(HandoffGitError::Step {
                step: "submodule".into(),
                detail: reason.clone(),
            });
        }
    }
    if !snapshot_gitlinks.is_empty() {
        verify_tree_gitlinks(
            top_level,
            &snapshot_gitlinks,
            &declared,
            Some(&tip_gitlinks),
            "",
            0,
        )
        .await?;
    }

    let staged = if index_tree == tip_tree || (is_extra_branch && index_tree == working_tree) {
        None
    } else {
        Some(
            run_git(
                top_level,
                &[
                    "commit-tree",
                    &index_tree,
                    "-p",
                    tip,
                    "-m",
                    "Kivio handoff index",
                ],
                &[("GIT_INDEX_FILE", &idx_env_val)],
                false,
            )
            .await?
            .stdout_trimmed(),
        )
    };

    let uncommitted = working_tree != tip_tree || staged.is_some();
    let snapshot = if is_extra_branch && !uncommitted {
        tip.to_owned()
    } else {
        let parent = if is_extra_branch {
            staged.as_deref().unwrap_or(tip)
        } else {
            tip
        };
        run_git(
            top_level,
            &["commit-tree", &working_tree, "-p", parent, "-m", message],
            &[("GIT_INDEX_FILE", &idx_env_val)],
            false,
        )
        .await?
        .stdout_trimmed()
    };

    Ok(SnapshotCommits {
        snapshot,
        staged,
        uncommitted,
        tip_tree,
        index_tree,
        working_tree,
    })
}

async fn read_remote_url(repo_root: &Path, name: &str) -> Result<Option<String>, HandoffGitError> {
    let out = run_git(repo_root, &["remote", "get-url", name], &[], true).await?;
    let trimmed = out.stdout_trimmed();
    Ok((out.exit_code == 0 && !trimmed.is_empty()).then_some(trimmed))
}

async fn read_configured_branch_remote(
    repo_root: &Path,
    branch: Option<&str>,
) -> Result<Option<String>, HandoffGitError> {
    let Some(b) = branch else {
        return Ok(None);
    };
    let key = format!("branch.{b}.remote");
    let out = run_git(repo_root, &["config", "--get", &key], &[], true).await?;
    let trimmed = out.stdout_trimmed();
    Ok((out.exit_code == 0 && !trimmed.is_empty()).then_some(trimmed))
}

async fn choose_base_remote(
    repo_root: &Path,
    branch: Option<&str>,
) -> Result<Option<(String, String)>, HandoffGitError> {
    let branch_remote = read_configured_branch_remote(repo_root, branch).await?;
    for candidate in ["origin".to_owned()].into_iter().chain(branch_remote) {
        if let Some(url) = read_remote_url(repo_root, &candidate).await? {
            return Ok(Some((candidate, url)));
        }
    }
    Ok(None)
}

async fn verify_lfs_on_remote(
    top_level: &Path,
    _tip: &str,
    remote: Option<&str>,
    trees: &[&str],
    index_vs_working: Option<(&str, &str)>,
) -> Result<bool, HandoffGitError> {
    let mut pointers = HashSet::new();
    let mut unique_trees = HashSet::new();
    for &t in trees {
        if unique_trees.insert(t) {
            pointers.extend(find_lfs_pointer_blobs(top_level, t).await?);
        }
    }
    if pointers.is_empty() {
        return Ok(false);
    }

    if let Some((idx_tree, work_tree)) = index_vs_working {
        if idx_tree != work_tree {
            let diff = run_git(
                top_level,
                &[
                    "diff-tree",
                    "-r",
                    "--raw",
                    "--no-abbrev",
                    "--no-renames",
                    "-z",
                    idx_tree,
                    work_tree,
                ],
                &[],
                false,
            )
            .await?;
            let mut is_header = true;
            for rec in diff.stdout.split(|&b| b == 0) {
                if rec.is_empty() {
                    continue;
                }
                if is_header {
                    let s = String::from_utf8_lossy(rec);
                    let cols: Vec<&str> = s.split(' ').collect();
                    if cols.len() >= 4 {
                        let (before, after) = (cols[2], cols[3]);
                        if before != after && (pointers.contains(before) || pointers.contains(after))
                        {
                            return Err(HandoffGitError::Step {
                                step: "lfs".into(),
                                detail: "Stage changes to Git LFS files before moving so Git LFS objects stay consistent.".into(),
                            });
                        }
                    }
                }
                is_header = !is_header;
            }
        }
    }

    let mut remaining = pointers;
    if let Some(rem) = remote {
        let objs = run_git(
            top_level,
            &[
                "rev-list",
                "--objects",
                "--no-object-names",
                &format!("--remotes={rem}"),
            ],
            &[],
            true,
        )
        .await?;
        if objs.exit_code == 0 {
            for line in String::from_utf8_lossy(&objs.stdout).lines() {
                remaining.remove(line.trim());
            }
        }
    }
    if !remaining.is_empty() {
        return Err(HandoffGitError::Step {
            step: "lfs".into(),
            detail: "Modified Git LFS files are not pushed to the remote yet. Commit and push them before moving.".into(),
        });
    }
    Ok(true)
}

/// Normalizes a Git remote URL into a canonical host/owner/repo identifier so identical
/// repositories across machines match regardless of HTTPS vs SSH clone syntax.
pub fn normalize_canonical_git_url(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = Url::parse(trimmed) {
        match parsed.scheme() {
            "http" | "https" | "ssh" | "git" => {
                let host = parsed.host_str()?.to_ascii_lowercase();
                let path = parsed
                    .path()
                    .trim_matches('/')
                    .strip_suffix(".git")
                    .unwrap_or_else(|| parsed.path().trim_matches('/'))
                    .trim_matches('/');
                if path.is_empty() {
                    return None;
                }
                return Some(format!("{host}/{}", path.to_ascii_lowercase()));
            }
            "file" => {
                let p = parsed
                    .path()
                    .trim_end_matches('/')
                    .strip_suffix(".git")
                    .unwrap_or_else(|| parsed.path().trim_end_matches('/'));
                return Some(format!("local:{p}"));
            }
            _ => {}
        }
    }
    // SCP-like SSH syntax `git@github.com:owner/repo.git`
    if !trimmed.contains("://") {
        if let Some((user_host, repo_path)) = trimmed.split_once(':') {
            let host = user_host
                .rsplit_once('@')
                .map(|(_, h)| h)
                .unwrap_or(user_host)
                .trim();
            if !host.is_empty() && !host.contains('/') && !host.contains('\\') {
                let clean_path = repo_path
                    .trim_matches('/')
                    .strip_suffix(".git")
                    .unwrap_or_else(|| repo_path.trim_matches('/'))
                    .trim_matches('/');
                if !clean_path.is_empty() {
                    return Some(format!(
                        "{}/{}",
                        host.to_ascii_lowercase(),
                        clean_path.to_ascii_lowercase()
                    ));
                }
            }
        }
    }
    // Local filesystem remote path (e.g. bare repo in local multi-machine tests)
    let p = Path::new(trimmed);
    if p.is_absolute() || p.exists() {
        let canon = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let s = canon.to_string_lossy();
        let clean = s
            .trim_end_matches(['/', '\\'])
            .strip_suffix(".git")
            .unwrap_or_else(|| s.trim_end_matches(['/', '\\']));
        return Some(format!("local:{clean}"));
    }
    None
}

/// Resolves the canonical repository identity (`upstream` preferred over `origin`, with
/// `::<relativeSubpath>` suffix when `cwd` is a monorepo subdirectory).
pub async fn resolve_canonical_repo_identity(cwd: &Path) -> Option<CanonicalRepoIdentity> {
    if !cwd.exists() {
        return None;
    }
    let top_out = run_git(cwd, &["rev-parse", "--show-toplevel"], &[], true)
        .await
        .ok()?;
    if top_out.exit_code != 0 {
        return None;
    }
    let top_level = PathBuf::from(top_out.stdout_line());
    let top_canon = top_level.canonicalize().unwrap_or_else(|_| top_level.clone());
    let cwd_canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let relative_subpath = cwd_canon
        .strip_prefix(&top_canon)
        .ok()
        .filter(|rel| !rel.as_os_str().is_empty())
        .map(|rel| {
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        });

    let mut chosen_url = None;
    for remote_name in ["upstream", "origin"] {
        if let Ok(Some(url)) = read_remote_url(&top_level, remote_name).await {
            chosen_url = Some(url);
            break;
        }
    }
    if chosen_url.is_none() {
        if let Ok(remotes_out) = run_git(&top_level, &["remote"], &[], true).await {
            if let Some(first_remote) = remotes_out
                .stdout_trimmed()
                .lines()
                .map(str::trim)
                .find(|s| !s.is_empty())
            {
                chosen_url = read_remote_url(&top_level, first_remote).await.ok().flatten();
            }
        }
    }

    let base_key = chosen_url
        .as_deref()
        .and_then(normalize_canonical_git_url)?;
    let canonical_key = match &relative_subpath {
        Some(sub) => format!("{base_key}::{sub}"),
        None => base_key,
    };

    Some(CanonicalRepoIdentity {
        canonical_key,
        remote_url: chosen_url,
        top_level: top_level.to_string_lossy().into_owned(),
        relative_subpath,
    })
}

#[derive(Clone, Default)]
pub struct HandoffGit {
    repo_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl HandoffGit {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_for_repo(&self, common_dir: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.repo_locks
            .lock()
            .entry(common_dir.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub async fn can_pack(&self, cwd: &Path) -> bool {
        cwd.exists()
            && run_git(cwd, &["rev-parse", "--verify", "HEAD"], &[], true)
                .await
                .is_ok_and(|o| o.exit_code == 0)
    }

    /// Packages `input.cwd`'s branch commits, distinct staged index, dirty working tree &
    /// untracked non-ignored files, and optional subagent checkouts into a single Git bundle.
    pub async fn pack(&self, input: HandoffPackInput) -> Result<HandoffPackage, HandoffGitError> {
        if !self.can_pack(&input.cwd).await {
            return Err(HandoffGitError::NotARepository {
                cwd: input.cwd.to_string_lossy().into_owned(),
            });
        }
        fs::create_dir_all(&input.out_dir).map_err(|e| HandoffGitError::Step {
            step: "out_dir".into(),
            detail: format!("Failed to prepare handoff output directory: {e}"),
        })?;

        let top_level_str = run_git(&input.cwd, &["rev-parse", "--show-toplevel"], &[], false)
            .await?
            .stdout_line();
        let top_level = PathBuf::from(&top_level_str);
        let tip = run_git(&top_level, &["rev-parse", "HEAD"], &[], false)
            .await?
            .stdout_trimmed();

        // Refuse if any separate tracked repository in additional_directories has dirty changes.
        for (folder_path, folder_name) in &input.tracked_folders {
            if !folder_path.exists() {
                continue;
            }
            let other_top = run_git(folder_path, &["rev-parse", "--show-toplevel"], &[], true).await?;
            if other_top.exit_code != 0 || other_top.stdout_line() == top_level_str {
                continue;
            }
            let status = run_git(
                folder_path,
                &[
                    "--no-optional-locks",
                    "-c",
                    "status.showStash=false",
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--ignore-submodules=none",
                    "--untracked-files=normal",
                ],
                &[("GIT_OPTIONAL_LOCKS", "0")],
                false,
            )
            .await?;
            if !status.stdout.is_empty() {
                return Err(HandoffGitError::Step {
                    step: "status".into(),
                    detail: format!(
                        "Additional repository {folder_name} has uncommitted changes that a move would leave behind. Commit and push them first."
                    ),
                });
            }
        }

        let sym = run_git(&top_level, &["symbolic-ref", "--quiet", "HEAD"], &[], true).await?;
        let branch = (sym.exit_code == 0)
            .then(|| sym.stdout_trimmed())
            .and_then(|r| r.strip_prefix("refs/heads/").map(str::to_owned))
            .filter(|b| !b.is_empty());

        let private_index = input
            .out_dir
            .join(format!(".kivio-handoff-index-{}", input.handoff_id));
        let main_snap = snapshot_working_tree(
            &top_level,
            &tip,
            &private_index,
            &format!("Kivio handoff {}", input.handoff_id),
            false,
        )
        .await?;

        let base_remote = choose_base_remote(&top_level, branch.as_deref()).await?;
        let remote_name = base_remote.as_ref().map(|(name, _)| name.as_str());
        let lfs = verify_lfs_on_remote(
            &top_level,
            &tip,
            remote_name,
            &[
                &main_snap.tip_tree,
                &main_snap.index_tree,
                &main_snap.working_tree,
            ],
            Some((&main_snap.index_tree, &main_snap.working_tree)),
        )
        .await?;

        let common_dir = run_git(
            &top_level,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            &[],
            false,
        )
        .await?
        .stdout_line();

        let mut packed_extras = Vec::new();
        let mut carried = 0usize;
        for (idx, extra_in) in input.extras.iter().enumerate() {
            if carried >= MAX_HANDOFF_SUBAGENT_BRANCHES {
                packed_extras.push(HandoffExtra {
                    branch: extra_in.branch.clone(),
                    cwd: extra_in.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    commit: None,
                    uncommitted: false,
                    pushed_commit: None,
                    separate_index: false,
                    lfs: false,
                    left: Some(format!(
                        "A handoff carries at most {MAX_HANDOFF_SUBAGENT_BRANCHES} subagent branches."
                    )),
                });
                continue;
            }
            let packed = self
                .pack_extra_checkout(
                    &top_level,
                    &common_dir,
                    &main_snap.snapshot,
                    remote_name,
                    extra_in,
                    &input.out_dir,
                    &format!("{}-{idx}", input.handoff_id),
                )
                .await
                .unwrap_or_else(|err| HandoffExtra {
                    branch: extra_in.branch.clone(),
                    cwd: extra_in.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    commit: None,
                    uncommitted: false,
                    pushed_commit: None,
                    separate_index: false,
                    lfs: false,
                    left: Some(err.to_string()),
                });
            if packed.commit.is_some() {
                carried += 1;
            }
            packed_extras.push(packed);
        }

        let bundle_path = input.out_dir.join(format!("{}.bundle", input.handoff_id));
        let mut bundle_bytes = write_handoff_bundle(
            &top_level,
            &input.handoff_id,
            &bundle_path,
            &main_snap,
            remote_name,
            &packed_extras,
        )
        .await?;

        if bundle_bytes > MAX_HANDOFF_BUNDLE_BYTES
            && packed_extras.iter().any(|e| e.commit.is_some())
        {
            for extra in &mut packed_extras {
                if extra.commit.is_some() {
                    extra.commit = None;
                    extra.uncommitted = false;
                    extra.lfs = false;
                    extra.left =
                        Some("Omitted because subagent branches exceeded the 50 MiB bundle cap.".into());
                }
            }
            bundle_bytes = write_handoff_bundle(
                &top_level,
                &input.handoff_id,
                &bundle_path,
                &main_snap,
                remote_name,
                &packed_extras,
            )
            .await?;
        }

        if bundle_bytes > MAX_HANDOFF_BUNDLE_BYTES {
            let _ = fs::remove_file(&bundle_path);
            return Err(HandoffGitError::TooLarge { bundle_bytes });
        }

        Ok(HandoffPackage {
            bundle_path,
            bundle_bytes,
            branch,
            tip,
            staged: main_snap.staged,
            snapshot: main_snap.snapshot,
            base_remote_url: base_remote.map(|(_, url)| url),
            lfs,
            extras: packed_extras,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn pack_extra_checkout(
        &self,
        main_top_level: &Path,
        main_common_dir: &str,
        main_snapshot: &str,
        remote_name: Option<&str>,
        extra: &HandoffExtraInput,
        out_dir: &Path,
        index_suffix: &str,
    ) -> Result<HandoffExtra, HandoffGitError> {
        let cwd_display = extra
            .cwd
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let empty = HandoffExtra {
            branch: extra.branch.clone(),
            cwd: cwd_display.clone(),
            commit: None,
            uncommitted: false,
            pushed_commit: None,
            separate_index: false,
            lfs: false,
            left: None,
        };

        let Some(extra_cwd) = &extra.cwd else {
            let ref_name = format!("refs/heads/{}", extra.branch);
            let found = run_git(
                main_top_level,
                &["rev-parse", "--verify", "--quiet", &ref_name],
                &[],
                true,
            )
            .await?;
            if found.exit_code != 0 {
                return Ok(HandoffExtra {
                    left: Some("The branch no longer exists on the source machine.".into()),
                    ..empty
                });
            }
            let commit = found.stdout_trimmed();
            let lfs =
                verify_lfs_on_remote(main_top_level, &commit, remote_name, &[&commit], None).await?;
            return Ok(HandoffExtra {
                commit: Some(commit),
                lfs,
                ..empty
            });
        };

        if !self.can_pack(extra_cwd).await {
            return Ok(HandoffExtra {
                left: Some("Subagent checkout is no longer available.".into()),
                ..empty
            });
        }
        let extra_top_str = run_git(extra_cwd, &["rev-parse", "--show-toplevel"], &[], false)
            .await?
            .stdout_line();
        let extra_top = PathBuf::from(&extra_top_str);
        if extra_top == main_top_level {
            return Ok(empty);
        }
        let extra_common = run_git(
            &extra_top,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            &[],
            false,
        )
        .await?
        .stdout_line();
        if extra_common != main_common_dir {
            return Ok(HandoffExtra {
                left: Some("Checkout belongs to a different Git repository.".into()),
                ..empty
            });
        }

        let tip = run_git(&extra_top, &["rev-parse", "HEAD"], &[], false)
            .await?
            .stdout_trimmed();
        let idx_path = out_dir.join(format!(".kivio-handoff-extra-index-{index_suffix}"));
        let taken = snapshot_working_tree(
            &extra_top,
            &tip,
            &idx_path,
            "Kivio handoff subagent uncommitted work",
            true,
        )
        .await?;

        if !taken.uncommitted {
            let ancestor = run_git(
                main_top_level,
                &["merge-base", "--is-ancestor", &taken.snapshot, main_snapshot],
                &[],
                true,
            )
            .await?;
            if ancestor.exit_code == 0 {
                return Ok(empty);
            }
            if let Some(rem) = remote_name {
                let unpushed = run_git(
                    main_top_level,
                    &[
                        "rev-list",
                        "-n",
                        "1",
                        &taken.snapshot,
                        "--not",
                        &format!("--remotes={rem}"),
                    ],
                    &[],
                    false,
                )
                .await?;
                if unpushed.stdout_trimmed().is_empty() {
                    return Ok(HandoffExtra {
                        pushed_commit: Some(taken.snapshot),
                        ..empty
                    });
                }
            }
        }

        let lfs = verify_lfs_on_remote(
            &extra_top,
            &tip,
            remote_name,
            &[&taken.tip_tree, &taken.index_tree, &taken.working_tree],
            None,
        )
        .await?;

        Ok(HandoffExtra {
            branch: extra.branch.clone(),
            cwd: cwd_display,
            commit: Some(taken.snapshot),
            uncommitted: taken.uncommitted,
            pushed_commit: None,
            separate_index: taken.staged.is_some(),
            lfs,
            left: None,
        })
    }

    /// Applies a packaged Git bundle into a fresh isolated worktree at `input.worktree_path`,
    /// restoring the branch tip, staged index, dirty working tree, untracked files, and subagent
    /// branches, and returning an idempotent `HandoffUndo` rollback handle.
    pub async fn apply(
        &self,
        input: HandoffApplyInput,
    ) -> Result<AppliedHandoffWorkspace, HandoffGitError> {
        if !self.can_pack(&input.repo_root).await {
            return Err(HandoffGitError::NotARepository {
                cwd: input.repo_root.to_string_lossy().into_owned(),
            });
        }
        let repo_root_str = run_git(&input.repo_root, &["rev-parse", "--show-toplevel"], &[], false)
            .await?
            .stdout_line();
        let repo_root = PathBuf::from(&repo_root_str);
        let common_dir = run_git(
            &repo_root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            &[],
            false,
        )
        .await?
        .stdout_line();

        let repo_lock = self.lock_for_repo(&common_dir);
        let undo = HandoffUndo::new(Arc::clone(&repo_lock));

        let result = self.apply_inner(&repo_root, &repo_lock, &undo, &input).await;
        if let Err(err) = result {
            undo.rollback().await;
            return Err(err);
        }
        result
    }

    async fn apply_inner(
        &self,
        repo_root: &Path,
        repo_lock: &Arc<tokio::sync::Mutex<()>>,
        undo: &HandoffUndo,
        input: &HandoffApplyInput,
    ) -> Result<AppliedHandoffWorkspace, HandoffGitError> {
        let bundle_str = input.bundle_path.to_string_lossy().into_owned();

        // 1. Verify bundle prerequisite commits; fetch configured remotes if missing.
        let mut verified = run_git(repo_root, &["bundle", "verify", &bundle_str], &[], true)
            .await?
            .exit_code
            == 0;
        if !verified {
            let remotes_out = run_git(repo_root, &["remote"], &[], false).await?;
            let remotes: Vec<String> = remotes_out
                .stdout_trimmed()
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            let preferred = read_configured_branch_remote(repo_root, input.branch.as_deref()).await?;
            let mut ordered = Vec::new();
            if let Some(pref) = preferred {
                if remotes.contains(&pref) {
                    ordered.push(pref);
                }
            }
            if remotes.iter().any(|r| r == "origin") && !ordered.iter().any(|r| r == "origin") {
                ordered.push("origin".into());
            }
            for r in remotes {
                if !ordered.contains(&r) {
                    ordered.push(r);
                }
            }
            for remote_name in ordered {
                let _ = run_git(
                    repo_root,
                    &["fetch", "--quiet", "--no-recurse-submodules", &remote_name],
                    &[],
                    true,
                )
                .await;
                if run_git(repo_root, &["bundle", "verify", &bundle_str], &[], true)
                    .await?
                    .exit_code
                    == 0
                {
                    verified = true;
                    break;
                }
            }
            if !verified {
                return Err(HandoffGitError::MissingBase);
            }
        }

        let ref_snapshot = handoff_ref(&input.handoff_id, "snapshot");
        let ref_index = handoff_ref(&input.handoff_id, "index");
        let ref_branches = handoff_ref(&input.handoff_id, "branches");

        let has_staged = !run_git(
            repo_root,
            &["bundle", "list-heads", &bundle_str, &ref_index],
            &[],
            true,
        )
        .await?
        .stdout_trimmed()
        .is_empty();

        let temp_refs = vec![
            ref_snapshot.clone(),
            ref_index.clone(),
            ref_branches.clone(),
        ];
        {
            let repo_clone = repo_root.to_path_buf();
            let refs_clone = temp_refs.clone();
            undo.push(move || async move {
                for r in refs_clone {
                    let _ = run_git(&repo_clone, &["update-ref", "-d", &r], &[], true).await;
                }
            });
        }

        let mut fetch_args = vec![
            "fetch".to_owned(),
            "--quiet".to_owned(),
            "--no-tags".to_owned(),
            "--no-recurse-submodules".to_owned(),
            bundle_str,
            format!("+{ref_snapshot}:{ref_snapshot}"),
        ];
        if has_staged {
            fetch_args.push(format!("+{ref_index}:{ref_index}"));
        }
        if !input.extras.is_empty() {
            fetch_args.push(format!("+{ref_branches}:{ref_branches}"));
        }
        let fetch_arg_refs: Vec<&str> = fetch_args.iter().map(String::as_str).collect();
        run_git(repo_root, &fetch_arg_refs, &[], false).await?;

        // 2. Validate snapshot, staged index lineage, and subagent branches in bundle.
        let fetched_snap = run_git(repo_root, &["rev-parse", &ref_snapshot], &[], false)
            .await?
            .stdout_trimmed();
        if fetched_snap != input.snapshot {
            return Err(HandoffGitError::Step {
                step: "fetch".into(),
                detail: "Bundle snapshot SHA does not match handoff metadata.".into(),
            });
        }
        let snap_lineage = run_git(
            repo_root,
            &["rev-list", "--parents", "-n", "1", &ref_snapshot],
            &[],
            false,
        )
        .await?
        .stdout_trimmed();
        if snap_lineage != format!("{} {}", input.snapshot, input.tip) {
            return Err(HandoffGitError::Step {
                step: "fetch".into(),
                detail: "Bundle snapshot commit parent does not match branch tip.".into(),
            });
        }

        let staged_commit = if has_staged {
            let sc = run_git(repo_root, &["rev-parse", &ref_index], &[], false)
                .await?
                .stdout_trimmed();
            let sc_lineage = run_git(
                repo_root,
                &["rev-list", "--parents", "-n", "1", &sc],
                &[],
                false,
            )
            .await?
            .stdout_trimmed();
            if sc_lineage != format!("{sc} {}", input.tip) {
                return Err(HandoffGitError::Step {
                    step: "fetch".into(),
                    detail: "Bundle staged index commit parent does not match branch tip.".into(),
                });
            }
            Some(sc)
        } else {
            None
        };

        if !input.extras.is_empty() {
            let br_lineage = run_git(
                repo_root,
                &["rev-list", "--parents", "-n", "1", &ref_branches],
                &[],
                false,
            )
            .await?
            .stdout_trimmed();
            let parents: HashSet<&str> = br_lineage.split(' ').skip(1).collect();
            for extra in &input.extras {
                let full_ref = format!("refs/heads/{}", extra.branch);
                let valid_ref = run_git(repo_root, &["check-ref-format", &full_ref], &[], true)
                    .await?
                    .exit_code
                    == 0;
                if !parents.contains(extra.commit.as_str())
                    || !extra.branch.starts_with(MOVED_BRANCH_PREFIX)
                    || !valid_ref
                {
                    return Err(HandoffGitError::Step {
                        step: "fetch".into(),
                        detail: format!(
                            "Bundle subagent branch {} failed verification.",
                            extra.branch
                        ),
                    });
                }
            }
        }

        // 3. Validate any submodule declarations in snapshot before touching branches/worktrees.
        let snap_gitlinks = list_tree_gitlinks(repo_root, &input.snapshot).await?;
        if !snap_gitlinks.is_empty() {
            let tip_gitlinks = list_tree_gitlinks(repo_root, &input.tip).await?;
            let declared = read_gitmodules_at_rev(repo_root, &input.snapshot).await?;
            let trusted_head_decls = read_gitmodules_at_rev(repo_root, "HEAD")
                .await
                .unwrap_or_default();
            for (sub_path, snap_sha) in &snap_gitlinks {
                let Some(norm) = normalize_submodule_path(sub_path) else {
                    return Err(HandoffGitError::Step {
                        step: "submodule".into(),
                        detail: format!("Submodule {sub_path} has an unsafe path."),
                    });
                };
                match declared.get(&norm) {
                    None => {
                        if tip_gitlinks.get(&norm) != Some(snap_sha) {
                            return Err(HandoffGitError::Step {
                                step: "submodule".into(),
                                detail: format!(
                                    "{norm} is an embedded Git repository without a .gitmodules entry."
                                ),
                            });
                        }
                    }
                    Some(decl) => {
                        if let Some(reason) = &decl.invalid_reason {
                            return Err(HandoffGitError::Step {
                                step: "submodule".into(),
                                detail: reason.clone(),
                            });
                        }
                        if input.fenced {
                            let matches_trusted = trusted_head_decls
                                .get(&norm)
                                .is_some_and(|head_d| head_d.name == decl.name && head_d.url == decl.url);
                            if !matches_trusted {
                                return Err(HandoffGitError::Step {
                                    step: "submodule".into(),
                                    detail: format!(
                                        "Submodule {norm} was added or changed URL, which is refused over a fenced peer link."
                                    ),
                                });
                            }
                        }
                    }
                }
            }
        }

        // 4. Serialized branch fast-forward / creation & isolated worktree creation.
        let applied_branch = {
            let _guard = repo_lock.lock().await;
            let checked_out_refs = list_checked_out_branch_refs(repo_root).await?;

            // Validate & update subagent branches first.
            for extra in &input.extras {
                self.advance_branch_ref(
                    repo_root,
                    undo,
                    &extra.branch,
                    &extra.commit,
                    &checked_out_refs,
                    false,
                )
                .await?;
            }

            // Validate & update main conversation branch.
            let mut target_branch = None;
            if let Some(main_branch) = &input.branch {
                let claimed = self
                    .advance_branch_ref(
                        repo_root,
                        undo,
                        main_branch,
                        &input.tip,
                        &checked_out_refs,
                        true,
                    )
                    .await?;
                if claimed {
                    target_branch = Some(main_branch.clone());
                }
            }

            if input.worktree_path.exists() {
                return Err(HandoffGitError::Step {
                    step: "worktree".into(),
                    detail: format!(
                        "Destination worktree path {} already exists.",
                        input.worktree_path.display()
                    ),
                });
            }
            if let Some(parent) = input.worktree_path.parent() {
                fs::create_dir_all(parent).map_err(|e| HandoffGitError::Step {
                    step: "worktree".into(),
                    detail: format!("Could not create worktrees container directory: {e}"),
                })?;
            }

            let wt_str = input.worktree_path.to_string_lossy().into_owned();
            {
                let repo_clone = repo_root.to_path_buf();
                let wt_path_clone = input.worktree_path.clone();
                let wt_str_clone = wt_str.clone();
                undo.push(move || async move {
                    let _ = run_git(
                        &repo_clone,
                        &["worktree", "remove", "--force", &wt_str_clone],
                        &[],
                        true,
                    )
                    .await;
                    let _ = fs::remove_dir_all(&wt_path_clone);
                });
            }

            match &target_branch {
                Some(bname) => {
                    run_git(
                        repo_root,
                        &["worktree", "add", "--no-checkout", &wt_str, bname],
                        &[],
                        false,
                    )
                    .await?;
                }
                None => {
                    run_git(
                        repo_root,
                        &[
                            "worktree",
                            "add",
                            "--no-checkout",
                            "--detach",
                            &wt_str,
                            &input.tip,
                        ],
                        &[],
                        false,
                    )
                    .await?;
                }
            }

            let head_in_wt = run_git(&input.worktree_path, &["rev-parse", "HEAD"], &[], false)
                .await?
                .stdout_trimmed();
            if head_in_wt != input.tip {
                return Err(HandoffGitError::Step {
                    step: "worktree".into(),
                    detail: "Worktree HEAD changed unexpectedly during creation.".into(),
                });
            }
            target_branch
        };

        // 5. Restore working tree files (including untracked files) from `snapshot`,
        //    then reset the index to `staged_commit` (or `tip`) so `git status` / `git diff`
        //    and `git diff --cached` reproduce the exact staged & unstaged workspace!
        let snapshot_has_files = !run_git(
            &input.worktree_path,
            &["ls-tree", "-z", "--name-only", &input.snapshot],
            &[],
            false,
        )
        .await?
        .stdout
        .is_empty();

        if snapshot_has_files {
            run_git(
                &input.worktree_path,
                &[
                    "-c",
                    "filter.lfs.smudge=",
                    "-c",
                    "filter.lfs.process=",
                    "-c",
                    "filter.lfs.required=false",
                    "checkout",
                    "--no-overlay",
                    "--ignore-skip-worktree-bits",
                    &input.snapshot,
                    "--",
                    ".",
                ],
                &[],
                false,
            )
            .await?;
        }

        let index_target = staged_commit.as_deref().unwrap_or(&input.tip);
        if snapshot_has_files {
            run_git(
                &input.worktree_path,
                &[
                    "-c",
                    "filter.lfs.smudge=",
                    "-c",
                    "filter.lfs.process=",
                    "-c",
                    "filter.lfs.required=false",
                    "reset",
                    "--quiet",
                    index_target,
                    "--",
                    ".",
                ],
                &[],
                false,
            )
            .await?;
        } else {
            run_git(
                &input.worktree_path,
                &[
                    "-c",
                    "core.sparseCheckout=false",
                    "reset",
                    "--quiet",
                    index_target,
                    "--",
                    ".",
                ],
                &[],
                false,
            )
            .await?;
        }

        // Clean up temporary bundle fetch refs now that apply succeeded.
        for r in &temp_refs {
            let _ = run_git(repo_root, &["update-ref", "-d", r], &[], true).await;
        }

        Ok(AppliedHandoffWorkspace {
            worktree_path: input.worktree_path.clone(),
            branch: applied_branch,
            undo: undo.clone(),
        })
    }

    /// Checks divergence and checked-out worktrees, advancing `refs/heads/<name>` to `commit`
    /// with a CAS `update-ref` and registering a CAS rollback step on `undo`.
    /// Returns `Ok(true)` if the branch is available for the new worktree to check out directly,
    /// or `Ok(false)` when `allow_detach_if_checked_out` is true and the non-diverged branch is
    /// currently checked out in another worktree (such as `repo_root`).
    async fn advance_branch_ref(
        &self,
        repo_root: &Path,
        undo: &HandoffUndo,
        branch_name: &str,
        commit: &str,
        checked_out_refs: &HashSet<String>,
        allow_detach_if_checked_out: bool,
    ) -> Result<bool, HandoffGitError> {
        let full_ref = format!("refs/heads/{branch_name}");
        let existing_out = run_git(
            repo_root,
            &["rev-parse", "--verify", "--quiet", &full_ref],
            &[],
            true,
        )
        .await?;
        let previous = (existing_out.exit_code == 0).then(|| existing_out.stdout_trimmed());

        // ALWAYS check divergence first, even if `branch_name` is checked out in `repo_root`!
        if let Some(prev) = &previous {
            if prev != commit {
                let is_ancestor = run_git(
                    repo_root,
                    &["merge-base", "--is-ancestor", prev, commit],
                    &[],
                    true,
                )
                .await?
                .exit_code
                    == 0;
                if !is_ancestor {
                    return Err(HandoffGitError::BranchDiverged {
                        branch: branch_name.to_owned(),
                    });
                }
            }
        }

        if checked_out_refs.contains(&full_ref) {
            if allow_detach_if_checked_out {
                return Ok(false);
            }
            if previous.as_deref() == Some(commit) {
                return Ok(false);
            }
            return Err(HandoffGitError::BranchCheckedOut {
                branch: branch_name.to_owned(),
            });
        }

        if previous.as_deref() == Some(commit) {
            return Ok(true);
        }

        let old_arg = previous.as_deref().unwrap_or("");
        run_git(
            repo_root,
            &["update-ref", &full_ref, commit, old_arg],
            &[],
            false,
        )
        .await?;

        let repo_clone = repo_root.to_path_buf();
        let ref_clone = full_ref.clone();
        let commit_clone = commit.to_owned();
        let prev_clone = previous.clone();
        undo.push(move || async move {
            if let Ok(active_refs) = list_checked_out_branch_refs(&repo_clone).await {
                if active_refs.contains(&ref_clone) {
                    return;
                }
            }
            match prev_clone {
                Some(prev) => {
                    let _ = run_git(
                        &repo_clone,
                        &["update-ref", &ref_clone, &prev, &commit_clone],
                        &[],
                        true,
                    )
                    .await;
                }
                None => {
                    let _ = run_git(
                        &repo_clone,
                        &["update-ref", "-d", &ref_clone, &commit_clone],
                        &[],
                        true,
                    )
                    .await;
                }
            }
        });

        Ok(true)
    }
}

async fn list_checked_out_branch_refs(repo_root: &Path) -> Result<HashSet<String>, HandoffGitError> {
    let out = run_git(
        repo_root,
        &["worktree", "list", "--porcelain", "-z"],
        &[],
        false,
    )
    .await?;
    let mut branches = HashSet::new();
    for field in out.stdout.split(|&b| b == 0) {
        if let Some(rest) = String::from_utf8_lossy(field).strip_prefix("branch ") {
            branches.insert(rest.trim().to_owned());
        }
    }
    Ok(branches)
}

async fn write_handoff_bundle(
    top_level: &Path,
    handoff_id: &str,
    bundle_path: &Path,
    main_snap: &SnapshotCommits,
    remote_name: Option<&str>,
    extras: &[HandoffExtra],
) -> Result<u64, HandoffGitError> {
    let mut refs_to_bundle: Vec<(String, String)> = vec![(
        handoff_ref(handoff_id, "snapshot"),
        main_snap.snapshot.clone(),
    )];
    if let Some(staged) = &main_snap.staged {
        refs_to_bundle.push((handoff_ref(handoff_id, "index"), staged.clone()));
    }

    let extra_commits: Vec<&str> = extras
        .iter()
        .filter_map(|e| e.commit.as_deref())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !extra_commits.is_empty() {
        let mut commit_args = vec!["commit-tree", &main_snap.working_tree];
        for c in &extra_commits {
            commit_args.push("-p");
            commit_args.push(c);
        }
        let msg = format!("Kivio handoff branches {handoff_id}");
        commit_args.push("-m");
        commit_args.push(&msg);
        let held = run_git(top_level, &commit_args, &[], false)
            .await?
            .stdout_trimmed();
        refs_to_bundle.push((handoff_ref(handoff_id, "branches"), held));
    }

    for (r, sha) in &refs_to_bundle {
        run_git(top_level, &["update-ref", r, sha], &[], false).await?;
    }

    let bundle_res = async {
        let bundle_str = bundle_path.to_string_lossy().into_owned();
        let mut args: Vec<String> = vec!["bundle".into(), "create".into(), bundle_str];
        for (r, _) in &refs_to_bundle {
            args.push(r.clone());
        }
        if let Some(rem) = remote_name {
            // Exclude remote commits only when this repo actually has remote-tracking refs for `rem`.
            let has_remote_refs = !run_git(
                top_level,
                &["for-each-ref", "--count=1", &format!("refs/remotes/{rem}/")],
                &[],
                true,
            )
            .await?
            .stdout_trimmed()
            .is_empty();
            if has_remote_refs {
                args.push("--not".into());
                args.push(format!("--remotes={rem}"));
            }
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run_git(top_level, &arg_refs, &[], false).await
    }
    .await;

    for (r, _) in &refs_to_bundle {
        let _ = run_git(top_level, &["update-ref", "-d", r], &[], true).await;
    }

    bundle_res?;
    let meta = fs::metadata(bundle_path).map_err(|e| HandoffGitError::Step {
        step: "bundle".into(),
        detail: format!("Bundle file was not created: {e}"),
    })?;
    Ok(meta.len())
}
