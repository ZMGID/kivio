use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use super::super::types::{AccountProbe, AccountProtocol, CapabilitySupport, RewindStrategy};
use super::super::types::{
    PromptInputFormat, RuntimeAgentDef, RuntimeBuildOptions, RuntimeContext, SlashStrategy,
    StreamFormat,
};

pub(crate) const MISSING_RESUME_TARGET: &str = "Antigravity native conversation not found";

const ERROR_STEP_TYPE: i64 = 17;
const MAX_ERROR_STEP_PAYLOAD_BYTES: i64 = 16_384;

/// Snapshot of an Antigravity conversation SQLite trajectory taken before a turn starts.
/// Used to diagnose turns that end cleanly on the ACP wire (`end_turn` / `refusal`) even though
/// the final trajectory step was an upstream `ERROR_MESSAGE` (e.g. `QUOTA_EXHAUSTED`,
/// `VALIDATION_REQUIRED`, stream idle timeout, or invalid thinking signature).
pub(crate) struct AntigravityOutcomeWatcher {
    candidates: Vec<PathBuf>,
    start_idx: i64,
}

impl AntigravityOutcomeWatcher {
    pub(crate) fn start(session_id: &str) -> Self {
        let mut roots = Vec::new();
        if let Some(gemini_home) = std::env::var_os("GEMINI_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
        {
            roots.push(gemini_home.join("antigravity-cli"));
            roots.push(gemini_home.join("antigravity-acp"));
            roots.push(gemini_home);
        } else if let Some(base) = directories::BaseDirs::new() {
            let gemini = base.home_dir().join(".gemini");
            roots.push(gemini.join("antigravity-cli"));
            roots.push(gemini.join("antigravity-acp"));
            roots.push(gemini);
        }
        Self::start_in_roots(roots, session_id)
    }

    #[cfg(test)]
    pub(crate) fn start_in(config_dir: PathBuf, session_id: &str) -> Self {
        let fallback = config_dir.join("antigravity-acp");
        Self::start_in_roots(vec![config_dir, fallback], session_id)
    }

    fn start_in_roots(roots: Vec<PathBuf>, session_id: &str) -> Self {
        if !is_safe_session_id(session_id) {
            return Self {
                candidates: Vec::new(),
                start_idx: -1,
            };
        }
        let file_name = format!("{session_id}.db");
        let candidates: Vec<PathBuf> = roots
            .into_iter()
            .map(|root| root.join("conversations").join(&file_name))
            .collect();
        let start_idx = candidates
            .iter()
            .find(|path| is_regular_non_symlink(path))
            .and_then(|path| read_max_step_idx(path))
            .unwrap_or(-1);
        Self {
            candidates,
            start_idx,
        }
    }

    /// Inspect the terminal step recorded after this turn started. Only flags an error when the
    /// highest-`idx` step itself is `ERROR_MESSAGE` (`step_type = 17`), so mid-turn transient
    /// retries that later recovered with a planner/tool step are never false-positived.
    pub(crate) fn diagnose_terminal_error(&self) -> Option<String> {
        let path = self
            .candidates
            .iter()
            .find(|path| is_regular_non_symlink(path))?;
        let payload = read_terminal_error_step_after(path, self.start_idx)?;
        extract_antigravity_trajectory_error(&payload)
    }
}

fn is_safe_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_regular_non_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_file())
        .unwrap_or(false)
}

fn open_readonly_trajectory(path: &Path) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(100));
    Some(conn)
}

fn read_max_step_idx(path: &Path) -> Option<i64> {
    if !is_regular_non_symlink(path) {
        return None;
    }
    let conn = open_readonly_trajectory(path)?;
    conn.query_row("SELECT COALESCE(MAX(idx), -1) FROM steps", [], |row| {
        row.get(0)
    })
    .ok()
}

fn read_terminal_error_step_after(path: &Path, after_idx: i64) -> Option<Vec<u8>> {
    let conn = open_readonly_trajectory(path)?;
    let (idx, step_type, payload): (i64, i64, Option<Vec<u8>>) = conn
        .query_row(
            "SELECT idx, step_type, \
             CASE WHEN step_type = ?1 AND length(step_payload) <= ?2 THEN step_payload ELSE NULL END \
             FROM steps ORDER BY idx DESC LIMIT 1",
            rusqlite::params![ERROR_STEP_TYPE, MAX_ERROR_STEP_PAYLOAD_BYTES],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok()?;
    if idx > after_idx && step_type == ERROR_STEP_TYPE {
        payload
    } else {
        None
    }
}

/// Extract an actionable diagnostic line from a raw Antigravity `ERROR_MESSAGE` protobuf payload.
pub(crate) fn extract_antigravity_trajectory_error(payload: &[u8]) -> Option<String> {
    let text: String = String::from_utf8_lossy(payload)
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch == '\t' || !ch.is_control() {
                ch
            } else {
                ' '
            }
        })
        .collect();
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return None;
    }
    for marker in [
        "VALIDATION_REQUIRED",
        "QUOTA_EXHAUSTED",
        "RESOURCE_EXHAUSTED",
        "Invalid `signature` in `thinking` block",
        "thinking.signature: Field required",
        "API error (",
        "request failed: stream idle timeout",
        "stream reading error:",
        "There was a network issue connecting to the server",
        "Authentication expired",
        "Your AI credits balance is too low",
        "Error 429,",
        "Error 403,",
        "Error 500,",
        "Error 502,",
        "Error 503,",
    ] {
        if let Some(pos) = normalized.find(marker) {
            // Pull a slightly wider window before structured reason markers so status/URL/reset hints stay attached.
            let start = if matches!(
                marker,
                "VALIDATION_REQUIRED" | "QUOTA_EXHAUSTED" | "RESOURCE_EXHAUSTED"
            ) {
                let back = pos.saturating_sub(120);
                normalized[..pos]
                    .rfind("API error (")
                    .or_else(|| normalized[..pos].rfind("Error "))
                    .or_else(|| {
                        let mut b = back;
                        while b < pos && !normalized.is_char_boundary(b) {
                            b += 1;
                        }
                        Some(b)
                    })
                    .unwrap_or(pos)
            } else {
                pos
            };
            let snippet: String = normalized[start..].chars().take(480).collect();
            return Some(snippet.trim().to_string());
        }
    }
    None
}

/// Parse Antigravity ACP server version (`1.5.25`, `v1.5.25`, `agy_acp_server_1.5.25`).
pub(crate) fn parse_antigravity_version(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw
        .trim()
        .trim_start_matches("agy_acp_server_")
        .trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch_digits: String = parts
        .next()
        .unwrap_or("0")
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    let patch = if patch_digits.is_empty() {
        0
    } else {
        patch_digits.parse::<u32>().ok()?
    };
    Some((major, minor, patch))
}

/// `agy acp` >= 1.5.0 accepts a new `session/prompt` mid-turn as native steering without cancelling subagents.
pub(crate) fn antigravity_supports_prompt_steer(init_result: &serde_json::Value) -> bool {
    init_result
        .pointer("/agentInfo/version")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_antigravity_version)
        .is_some_and(|version| version >= (1, 5, 0))
}

// agy can echo its background-task envelope as assistant text, with or without the role line.
const TASK_NOTICE_BODY_START: &str = concat!(
    "The following is a <SYSTEM_MESSAGE> not actually sent by the user. ",
    "It is provided by the system as important information to pay attention to.\n\n",
    "<SYSTEM_MESSAGE>\n[Message] timestamp=",
);
const TASK_NOTICE_WITH_ROLE_START: &str = concat!(
    "user\n",
    "The following is a <SYSTEM_MESSAGE> not actually sent by the user. ",
    "It is provided by the system as important information to pay attention to.\n\n",
    "<SYSTEM_MESSAGE>\n[Message] timestamp=",
);
const TASK_NOTICE_STARTS: [&str; 2] = [TASK_NOTICE_WITH_ROLE_START, TASK_NOTICE_BODY_START];
const TASK_NOTICE_END: &str = "\n</SYSTEM_MESSAGE>";

#[derive(Default)]
pub(crate) struct AntigravityReplyText {
    tail: String,
    in_notice: bool,
    line_continues: bool,
}

impl AntigravityReplyText {
    pub(crate) fn push(&mut self, delta: &str) -> String {
        self.tail.push_str(delta);
        if self.tail.contains('\r') {
            self.tail = self.tail.replace("\r\n", "\n");
        }
        let mut remaining = self.tail.as_str();
        let mut visible = String::new();
        loop {
            let can_start_at = |index: usize| {
                self.in_notice
                    || if index == 0 {
                        !self.line_continues
                    } else {
                        remaining.as_bytes()[index - 1] == b'\n'
                    }
            };
            let matched = if self.in_notice {
                remaining
                    .find(TASK_NOTICE_END)
                    .map(|index| (index, TASK_NOTICE_END.len()))
            } else {
                TASK_NOTICE_STARTS
                    .iter()
                    .filter_map(|marker| {
                        remaining
                            .match_indices(marker)
                            .find(|(index, _)| can_start_at(*index))
                            .map(|(index, _)| (index, marker.len()))
                    })
                    .min_by_key(|(index, _)| *index)
            };
            if let Some((index, len)) = matched {
                if !self.in_notice {
                    visible.push_str(&remaining[..index]);
                }
                remaining = &remaining[index + len..];
                self.in_notice = !self.in_notice;
                self.line_continues = true;
                continue;
            }

            // Hold only a possible marker prefix across chunks. Task output itself is discarded.
            let markers: &[&str] = if self.in_notice {
                &[TASK_NOTICE_END]
            } else {
                &TASK_NOTICE_STARTS
            };
            let keep = markers
                .iter()
                .map(|marker| {
                    (1..marker.len().min(remaining.len() + 1))
                        .rev()
                        .find(|&len| {
                            remaining.as_bytes().ends_with(&marker.as_bytes()[..len])
                                && can_start_at(remaining.len() - len)
                        })
                        .unwrap_or(0)
                })
                .max()
                .unwrap_or(0);
            let (ready, tail) = remaining.split_at(remaining.len() - keep);
            if !ready.is_empty() {
                self.line_continues = !ready.ends_with('\n');
                if !self.in_notice {
                    visible.push_str(ready);
                }
            }
            self.tail = tail.to_owned();
            return visible;
        }
    }

    pub(crate) fn finish(&mut self) -> String {
        let reply = std::mem::take(self);
        if reply.in_notice {
            String::new()
        } else {
            reply.tail
        }
    }
}

pub fn build_antigravity_args(
    ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
    _prompt: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["acp".into()];
    append_launch_settings(&mut args, ctx, options);
    args
}

pub(crate) fn antigravity_launch_sandbox(sandbox: Option<&str>) -> Option<&str> {
    match sandbox.map(str::trim) {
        None | Some("" | "always-proceed") => None,
        // `accept-edits` and `plan` share identical launch argv (no `--sandbox` or
        // `--dangerously-skip-permissions`) and switch in-session via ACP `mode_set_rpc`.
        Some("accept-edits" | "plan") => Some("acp-mode"),
        Some(other) => Some(other),
    }
}

fn append_launch_settings(
    args: &mut Vec<String>,
    ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
) {
    match antigravity_launch_sandbox(options.sandbox.as_deref()) {
        Some("sandbox") => args.push("--sandbox".into()),
        None => args.push("--dangerously-skip-permissions".into()),
        Some(_) => {}
    }
    for dir in &ctx.extra_allowed_dirs {
        args.extend(["--add-dir".into(), dir.clone()]);
    }
}

pub(crate) fn effective_reasoning<'a>(
    model: Option<&str>,
    reasoning: Option<&'a str>,
) -> Option<&'a str> {
    let model_has_effort = model.is_some_and(|model| {
        model.trim().rsplit_once('-').is_some_and(|(_, suffix)| {
            matches!(
                suffix.to_ascii_lowercase().as_str(),
                "low" | "medium" | "high" | "xhigh" | "max"
            )
        })
    });
    reasoning
        .map(str::trim)
        .filter(|value| !model_has_effort && !value.is_empty() && *value != "default")
}

pub(crate) fn antigravity_report_settings(
    ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
) -> Vec<String> {
    let mut args = Vec::new();
    let model = options
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "default");
    if let Some(model) = model {
        args.extend(["--model".into(), model.into()]);
    }
    if let Some(reasoning) = effective_reasoning(model, options.reasoning.as_deref()) {
        args.extend(["--effort".into(), reasoning.into()]);
    }
    if let Some(mode @ ("plan" | "accept-edits")) = options.sandbox.as_deref() {
        args.extend(["--mode".into(), mode.into()]);
    }
    append_launch_settings(&mut args, ctx, options);
    args
}

pub const ANTIGRAVITY_AGENT_DEF: RuntimeAgentDef = RuntimeAgentDef {
    id: "antigravity",
    name: "Antigravity CLI",
    bin: "agy",
    fallback_bins: &[],
    version_args: &["--version"],
    auth_probe_args: None,
    fallback_models: &[],
    reasoning_options: &[
        ("default", "Default"),
        ("low", "Low"),
        ("medium", "Medium"),
        ("high", "High"),
        ("xhigh", "Extra high"),
        ("max", "Max"),
    ],
    delegation: crate::external_agents::delegation::ANTIGRAVITY,
    sandbox_options: &[
        ("default", "遵循 CLI 配置"),
        ("plan", "计划"),
        ("accept-edits", "接受编辑"),
        ("sandbox", "沙箱"),
        ("always-proceed", "完全放行 (默认)"),
    ],
    list_models_args: Some(&["models"]),
    // Fetches the remote catalog; the desktop's first probe can exceed 30s.
    list_models_timeout_secs: Some(60),
    models_from_stderr: false,
    model_probe: Some(super::super::types::ModelProbeStrategy::AntigravityAcp),
    model_probe_args: Some(&["acp"]),
    current_config: super::super::types::CurrentConfigStrategy::None,
    provider_profile: super::super::types::ProviderProfileStrategy::Environment,
    native_providers: super::super::types::NativeProviderStrategy::None,
    context_window: super::super::types::ContextWindowStrategy::Generic,
    usage_fallback: super::super::types::UsageFallbackStrategy::None,
    error_policy: super::super::types::AgentErrorPolicy::login("agy"),
    launch: super::super::types::AgentLaunchPolicy::DEFAULT,
    instructions_via_launch_flag: false,
    compact_prompt: Some("/compact"),
    install: super::super::types::AgentInstallSpec {
        npm_package: None,
        npm_install_args: &[],
        pypi_package: None,
        script_unix: Some("curl -fsSL https://antigravity.google/cli/install.sh | bash"),
        script_windows: Some("irm https://antigravity.google/cli/install.ps1 | iex"),
        update: super::super::types::UpdateStrategy::Command(&["update"]),
        latest_version: super::super::types::LatestVersionStrategy::AntigravityRelease,
        docs: "https://antigravity.google/docs/cli/install/",
        config_dir: Some(".gemini/antigravity-cli"),
        config_dir_env: None,
        requires_pnpm: false,
        post_install: super::super::types::PostInstallStrategy::None,
    },
    import: super::super::types::AgentImportPolicy {
        discovery: super::super::types::ImportDiscoveryStrategy::Antigravity,
        ..super::super::types::AgentImportPolicy::NONE
    },
    run: super::super::types::AgentRunPolicy {
        additional_dirs: super::super::types::AdditionalDirsStrategy::Effective,
        retry: super::super::types::RetryStrategy::NeverReplay,
        ..super::super::types::AgentRunPolicy::STANDARD
    },
    slash_strategy: SlashStrategy::Antigravity,
    env: &[],
    max_prompt_arg_bytes: None,
    prompt_via_stdin: true,
    prompt_input_format: PromptInputFormat::Text,
    stream_format: StreamFormat::AntigravityAcp,
    resumes_session_via_cli: true,
    image_input: CapabilitySupport::Native,
    steering: CapabilitySupport::Native,
    follow_up: CapabilitySupport::Fallback,
    rewind: RewindStrategy::Replay,
    account: Some(AccountProbe {
        // Print-mode /usage can open browser sign-in when the CLI is signed out.
        args: &["usage", "--json"],
        protocol: AccountProtocol::AntigravityUsage,
    }),
    image_mime_whitelist: &["image/bmp", "image/jpeg", "image/png", "image/webp"],
    build_args: build_antigravity_args,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_flags_preserve_paths_and_never_invent_session_ids_or_permissions() {
        let ctx = RuntimeContext {
            extra_allowed_dirs: vec![r"C:\my project".into()],
            resume_session_id: Some("old".into()),
            new_session_id: Some("new".into()),
            include_partial_messages: true,
        };
        let mut options = RuntimeBuildOptions {
            model: Some("my-model".into()),
            reasoning: Some("high".into()),
            sandbox: None,
        };
        let args = build_antigravity_args(&ctx, &options, Some("must go to stdin"));
        assert_eq!(
            args,
            [
                "acp",
                "--dangerously-skip-permissions",
                "--add-dir",
                r"C:\my project"
            ]
        );
        let report = antigravity_report_settings(&ctx, &options);
        assert!(report.windows(2).any(|w| w == ["--model", "my-model"]));
        assert!(report.windows(2).any(|w| w == ["--effort", "high"]));
        options.sandbox = Some("default".into());
        assert!(!build_antigravity_args(&ctx, &options, None)
            .contains(&"--dangerously-skip-permissions".into()));
        options.sandbox = Some("always-proceed".into());
        assert!(build_antigravity_args(&ctx, &options, None)
            .contains(&"--dangerously-skip-permissions".into()));
    }

    #[test]
    fn catalog_effort_variants_ignore_stale_reasoning() {
        let ctx = RuntimeContext {
            extra_allowed_dirs: vec![],
            resume_session_id: None,
            new_session_id: None,
            include_partial_messages: false,
        };
        for model in [
            "gemini-3.8-flash-low",
            "gemini-3.8-flash-high",
            "gpt-oss-120b-medium",
            "custom-xhigh",
            "custom-max",
        ] {
            let options = RuntimeBuildOptions {
                model: Some(model.into()),
                reasoning: Some("high".into()),
                sandbox: None,
            };
            assert_eq!(
                effective_reasoning(Some(model), options.reasoning.as_deref()),
                None
            );
            let args = antigravity_report_settings(&ctx, &options);
            assert!(args.windows(2).any(|w| w == ["--model", model]));
            assert!(!args.iter().any(|v| v == "--effort"));
        }
    }

    #[test]
    fn antigravity_def_uses_native_acp_images_and_normalizes_default_sandbox() {
        assert_eq!(ANTIGRAVITY_AGENT_DEF.image_input, CapabilitySupport::Native);
        assert_eq!(
            ANTIGRAVITY_AGENT_DEF.image_mime_whitelist,
            &["image/bmp", "image/jpeg", "image/png", "image/webp"]
        );
        assert_eq!(antigravity_launch_sandbox(None), None);
        assert_eq!(antigravity_launch_sandbox(Some("")), None);
        assert_eq!(antigravity_launch_sandbox(Some("always-proceed")), None);
        assert_eq!(antigravity_launch_sandbox(Some("sandbox")), Some("sandbox"));
        assert_eq!(antigravity_launch_sandbox(Some("plan")), Some("acp-mode"));
        assert_eq!(
            antigravity_launch_sandbox(Some("accept-edits")),
            Some("acp-mode")
        );
    }

    #[test]
    fn antigravity_version_gates_native_prompt_steering() {
        assert_eq!(parse_antigravity_version("1.5.25"), Some((1, 5, 25)));
        assert_eq!(
            parse_antigravity_version("agy_acp_server_1.5.0-beta.1"),
            Some((1, 5, 0))
        );
        assert!(!antigravity_supports_prompt_steer(
            &serde_json::json!({ "agentInfo": { "version": "1.4.9" } })
        ));
        assert!(antigravity_supports_prompt_steer(
            &serde_json::json!({ "agentInfo": { "version": "1.5.0" } })
        ));
        assert!(antigravity_supports_prompt_steer(
            &serde_json::json!({ "agentInfo": { "version": "agy_acp_server_1.5.25" } })
        ));
    }

    #[test]
    fn antigravity_outcome_watcher_diagnoses_silent_trajectory_errors() {
        let dir = tempfile::tempdir().unwrap();
        let conv_dir = dir.path().join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();
        let sid = "session-outcome-1";
        let db_path = conv_dir.join(format!("{sid}.db"));
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, step_payload BLOB)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (1, 17, 3, ?1)",
            [b"old API error (attempt 1): stream reading error: unexpected EOF".as_slice()],
        )
        .unwrap();

        let watcher = AntigravityOutcomeWatcher::start_in(dir.path().to_path_buf(), sid);
        assert_eq!(watcher.diagnose_terminal_error(), None);

        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (2, 17, 3, ?1)",
            [b"\x08\x11Error 429, Message: Quota exhausted. Resets in 4m42s., Status: RESOURCE_EXHAUSTED reason:QUOTA_EXHAUSTED".as_slice()],
        )
        .unwrap();
        let diag = watcher.diagnose_terminal_error().expect("quota error");
        assert!(diag.contains("QUOTA_EXHAUSTED"));
        let classified = crate::external_agents::errors::classify(&diag, None, "", "antigravity");
        assert_eq!(
            classified.kind,
            crate::external_agents::errors::ExternalAgentErrorKind::Quota
        );
        assert!(classified.user_message.contains("4m42s 后"));

        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (3, 17, 3, ?1)",
            [b"Error 403, Message: Verification required VALIDATION_REQUIRED validation_url: https://accounts.google.com/verify/123".as_slice()],
        )
        .unwrap();
        let val = watcher.diagnose_terminal_error().expect("validation error");
        let val_classified =
            crate::external_agents::errors::classify(&val, None, "", "antigravity");
        assert_eq!(
            val_classified.kind,
            crate::external_agents::errors::ExternalAgentErrorKind::Auth
        );
        assert!(val_classified
            .user_message
            .contains("https://accounts.google.com/verify/123"));

        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (4, 17, 3, ?1)",
            [b"messages.2.content.0: Invalid `signature` in `thinking` block".as_slice()],
        )
        .unwrap();
        let sig = watcher.diagnose_terminal_error().expect("signature error");
        let sig_classified =
            crate::external_agents::errors::classify(&sig, None, "", "antigravity");
        assert!(sig_classified.user_message.contains("思考块签名已失效"));

        // A later non-error step (e.g. PLANNER_RESPONSE = 15) means the retry recovered; must not false-positive.
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (5, 15, 2, ?1)",
            [b"Recovered answer".as_slice()],
        )
        .unwrap();
        assert_eq!(watcher.diagnose_terminal_error(), None);

        // Reject path traversal IDs.
        let bad = AntigravityOutcomeWatcher::start_in(dir.path().to_path_buf(), "../escape");
        assert_eq!(bad.diagnose_terminal_error(), None);
    }
}
