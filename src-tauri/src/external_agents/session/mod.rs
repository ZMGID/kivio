use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use tauri::AppHandle;
use uuid::Uuid;

use tauri::Manager;

use crate::external_agents::types::ExternalAgentSession;

pub mod acp;
mod acp_terminal;
pub mod claude_init;
/// 常驻 `claude` 会话（B1）：一个会话一个进程。
pub mod claude_stream;
pub mod codex_app_server;
mod codex_goal;
pub mod dsh_jsonrpc;
pub(crate) mod handoff;
pub mod live;
pub mod pi_rpc;

/// Some clients send a tool confirmation on the MCP form channel.
pub(super) const MCP_TOOL_APPROVAL: &str = "MCP tool approval";

fn is_mcp_tool_approval_form(id: &serde_json::Value, params: &serde_json::Value) -> bool {
    use serde_json::Value;

    let tagged = params
        .pointer("/_meta/codex_approval_kind")
        .and_then(Value::as_str)
        == Some("mcp_tool_call")
        || id
            .as_str()
            .is_some_and(|id| id.starts_with("mcp_tool_call_approval_"));
    let Some(schema) = params.get("requestedSchema").and_then(Value::as_object) else {
        return false;
    };
    tagged
        && params["mode"] == "form"
        && params.get("url").is_none()
        && schema.get("type").is_some_and(|value| value == "object")
        && schema
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|fields| {
                fields.iter().all(|(name, field)| {
                    matches!(name.as_str(), "persist" | "remember") && field["type"] == "boolean"
                })
            })
        && schema.get("required").is_none_or(|value| {
            value.as_array().is_some_and(|fields| {
                fields.iter().all(|field| {
                    field.as_str().is_some_and(|name| {
                        matches!(name, "persist" | "remember")
                            && schema
                                .get("properties")
                                .and_then(|properties| properties.get(name))
                                .is_some()
                    })
                })
            })
        })
        && schema.keys().all(|key| {
            matches!(
                key.as_str(),
                "type"
                    | "properties"
                    | "required"
                    | "description"
                    | "title"
                    | "additionalProperties"
                    | "$schema"
            )
        })
}

fn fill_mcp_tool_approval_result(
    payload: &mut serde_json::Value,
    params: &serde_json::Value,
    always: bool,
) {
    use serde_json::Value;

    for field in ["persist", "remember"] {
        if params["requestedSchema"]["properties"].get(field).is_some() {
            payload["content"][field] = always.into();
        }
    }
    if always {
        let persistence = match params.pointer("/_meta/persist").and_then(Value::as_str) {
            Some("always") => "always",
            _ => "session",
        };
        payload["_meta"]["persist"] = persistence.into();
    }
}

fn sessions_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("app_data_dir unavailable: {e}"))?;
    let dir = base.join("external-agent-sessions");
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("create sessions dir: {e}"))?;
    }
    Ok(dir)
}

fn session_path(app: &AppHandle, conversation_id: &str) -> Result<PathBuf, String> {
    Ok(sessions_dir(app)?.join(format!("{conversation_id}.json")))
}

pub fn load_session(app: &AppHandle, conversation_id: &str) -> Option<ExternalAgentSession> {
    let path = session_path(app, conversation_id).ok()?;
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_session(app: &AppHandle, session: &ExternalAgentSession) -> Result<(), String> {
    let path = session_path(app, &session.conversation_id)?;
    let raw = serde_json::to_string_pretty(session).map_err(|e| e.to_string())?;
    crate::chat::storage::atomic_write(&path, &raw, "external agent session")
}

pub fn stable_prompt_hash(instructions: &str) -> String {
    let mut hasher = DefaultHasher::new();
    instructions.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

pub struct AgentResumeContext {
    pub resume_session_id: Option<String>,
    pub new_session_id: Option<String>,
    pub is_resuming: bool,
    pub stored_stable_prompt_hash: Option<String>,
    pub skip_instructions: bool,
    /// Resuming a native session whose recorded system prompt differs from the current
    /// instructions (see `ExternalAgentSession::recorded_prompt_hash`).
    pub recorded_prompt_stale: bool,
    /// Effective model at delivery time, normalized (empty / "default" → `None`). Persisted
    /// alongside the session so the stored record reflects what the CLI was last asked to use.
    pub delivered_model: Option<String>,
}

/// Normalize a model selection to what actually gets passed to the CLI: blank or the sentinel
/// `"default"` mean "no explicit `--model`", i.e. `None`.
fn normalize_model(model: Option<&str>) -> Option<String> {
    model
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "default")
        .map(str::to_string)
}

pub fn resolve_agent_resume_context(
    app: &AppHandle,
    conversation_id: &str,
    agent_id: &str,
    resumes_via_cli: bool,
    instructions: &str,
    current_model: Option<&str>,
) -> AgentResumeContext {
    let delivered_model = normalize_model(current_model);
    if !resumes_via_cli {
        return AgentResumeContext {
            resume_session_id: None,
            new_session_id: None,
            is_resuming: false,
            stored_stable_prompt_hash: None,
            skip_instructions: false,
            recorded_prompt_stale: false,
            delivered_model,
        };
    }

    let hash = stable_prompt_hash(instructions);
    if let Some(stored) = load_session(app, conversation_id).filter(|s| s.agent_id == agent_id) {
        // 换模型**照常 resume**，不开新会话。
        //
        // 这里曾经有一段「模型变了就丢弃会话、生成新 session id」的逻辑，依据是一句没有实测
        // 支撑的注释（「CLI 在 `--resume` 上会忽略 `--model`，会话钉死在旧模型」）。
        // 2026-07-29 本机实测（claude 2.1.220）推翻了它：`--session-id X --model sonnet` 记住
        // 一个数字后，`--resume X --model opus` 起来的会话**既报自己是 Opus、又记得那个数字**
        // ——切换生效，上下文也没丢。丢弃会话是纯粹的损失（用户换个模型就丢掉整段对话）。
        //
        // 进程侧由 `claude_stream` 的启动参数指纹接管：模型变了 ⇒ 指纹不匹配 ⇒ 换进程重连，
        // 但带 `--resume <同一个 id>`，上下文照样续上。
        let skip = stored
            .stable_prompt_hash
            .as_ref()
            .is_some_and(|h| h == &hash);
        return AgentResumeContext {
            resume_session_id: Some(stored.session_id.clone()),
            new_session_id: None,
            is_resuming: true,
            stored_stable_prompt_hash: stored.stable_prompt_hash.clone(),
            skip_instructions: skip,
            recorded_prompt_stale: stored.recorded_prompt_hash.as_deref() != Some(hash.as_str()),
            delivered_model,
        };
    }

    // Claude's first turn can record its native binding before the reply commits.
    // Build --resume from that binding even if no completed-turn metadata exists yet.
    let live_id = (agent_id == "claude")
        .then(|| load_live_handle(app, conversation_id))
        .flatten()
        .filter(|handle| handle.can_resume(agent_id, "claude_stream_json"))
        .map(|handle| handle.native_id);
    let is_resuming = live_id.is_some();
    AgentResumeContext {
        resume_session_id: live_id,
        new_session_id: (!is_resuming).then(|| Uuid::new_v4().to_string()),
        is_resuming,
        stored_stable_prompt_hash: None,
        skip_instructions: false,
        recorded_prompt_stale: is_resuming,
        delivered_model,
    }
}

/// 把落盘的原生会话 id 换成一个新的（其余字段原样保留）。
///
/// **为什么必须做这一步**：claude 的 `--resume <id>` 是从这条落盘记录读出来的
/// （`resolve_agent_resume_context` → `build_claude_args`），**不是**从 live handle 读的。
/// 会话记录在 claude 那边被清掉之后（`No conversation found with session ID`），只改本轮的
/// argv 是不够的 —— 下一轮又会拿那个死 id 去 `--resume`，于是**每一轮**都要降级一次、
/// 每一轮都丢一次上下文并弹一次「上下文已重置」。
///
/// 记录不存在（或属于别的 agent）就什么也不做：那种情况下 argv 里本来也不会有 `--resume`。
pub fn replace_stored_session_id(
    app: &AppHandle,
    conversation_id: &str,
    agent_id: &str,
    session_id: &str,
) {
    let Some(mut stored) = load_session(app, conversation_id).filter(|s| s.agent_id == agent_id)
    else {
        return;
    };
    stored.session_id = session_id.to_string();
    let _ = save_session(app, &stored);
}

// Legacy markers are adopted into the conversation before their next ordinary turn.
fn rewound_marker_path(app: &AppHandle, conversation_id: &str) -> Result<PathBuf, String> {
    Ok(sessions_dir(app)?.join(format!("rewound-{conversation_id}.marker")))
}

pub fn runtime_locked(app: &AppHandle, conversation: &crate::chat::Conversation) -> bool {
    crate::external_agents::import::has_import_record(app, &conversation.id)
}

pub(crate) fn has_native_context(
    app: &AppHandle,
    conversation: &crate::chat::Conversation,
) -> bool {
    conversation.runtime_locked
        || conversation.external_history.is_some()
        || conversation.external_cwd.is_some()
        || load_session(app, &conversation.id).is_some()
        || load_live_handle(app, &conversation.id).is_some()
}

pub fn has_legacy_rewind(app: &AppHandle, conversation_id: &str) -> bool {
    rewound_marker_path(app, conversation_id).is_ok_and(|path| path.is_file())
}

pub fn clear_history_rewound(app: &AppHandle, conversation_id: &str) {
    if let Ok(path) = rewound_marker_path(app, conversation_id) {
        let _ = fs::remove_file(path);
    }
}

pub fn forget_native_session(app: &AppHandle, conversation_id: &str) -> Result<(), String> {
    for path in [
        session_path(app, conversation_id)?,
        live_handle_path(app, conversation_id)?,
    ] {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Cannot retire native binding {}: {error}",
                    path.display()
                ))
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct HistoryAttempt {
    pub transition_id: String,
    pub native_id: String,
    pub attempt_id: String,
    pub generation: u64,
}

pub async fn begin_history_delivery(
    app: &AppHandle,
    conversation_id: &str,
    transition_id: &str,
    generation: u64,
    native_id: &str,
) -> Result<HistoryAttempt, String> {
    use crate::chat::types::ExternalHistoryDelivery;
    if native_id.trim().is_empty() {
        return Err("Native session identity is unavailable".into());
    }
    let attempt = HistoryAttempt {
        transition_id: transition_id.into(),
        native_id: native_id.into(),
        attempt_id: Uuid::new_v4().to_string(),
        generation,
    };
    crate::chat::repository::repository(app).mutate(app, conversation_id, |latest| {
        if !app.state::<crate::state::AppState>().chat_runtime().is_generation_active(conversation_id, generation) {
            return Err("cancelled".into());
        }
        let history = latest.external_history.as_ref().filter(|history| history.id == transition_id)
            .ok_or_else(|| "External history transition changed".to_string())?;
        history.prefix(latest)?;
        if matches!(&history.delivery, ExternalHistoryDelivery::MayHaveSent { native_id: previous, .. } if previous == native_id) {
            return Err("History delivery is uncertain; a fresh native session is required".into());
        }
        latest.external_history.as_mut().unwrap().delivery = ExternalHistoryDelivery::MayHaveSent {
            native_id: attempt.native_id.clone(), attempt_id: attempt.attempt_id.clone(), generation,
        };
        Ok(())
    }).await.map_err(crate::chat::repository::repository_error)?;
    Ok(attempt)
}

pub fn settle_history_delivery(
    conversation: &mut crate::chat::Conversation,
    attempt: &HistoryAttempt,
) {
    use crate::chat::types::ExternalHistoryDelivery;
    if conversation.external_history.as_ref().is_some_and(|history| history.id == attempt.transition_id
        && matches!(&history.delivery, ExternalHistoryDelivery::MayHaveSent { native_id, attempt_id, generation }
            if native_id == &attempt.native_id && attempt_id == &attempt.attempt_id && generation == &attempt.generation)) {
        conversation.external_history = None;
    }
}

pub fn persist_delivered_session(
    app: &AppHandle,
    conversation_id: &str,
    agent_id: &str,
    resume_ctx: &AgentResumeContext,
    actual_session_id: Option<&str>,
    instructions: &str,
    is_slash: bool,
) -> Result<(), String> {
    // Slash turns pass the raw slash text as `instructions` (no daemon prompt, no memory), so
    // rewriting the stored hash from them would poison the next non-slash turn's diff check.
    // Same reasoning for `delivered_model`: on a resume-under-slash we intentionally kept it as
    // the stored model, so there's nothing to write.
    if is_slash {
        return Ok(());
    }
    let stored = load_session(app, conversation_id).filter(|stored| stored.agent_id == agent_id);
    if !resume_ctx.is_resuming || stored.is_none() {
        if let Some(session_id) = actual_session_id
            .or(resume_ctx.new_session_id.as_deref())
            .or(resume_ctx.resume_session_id.as_deref())
        {
            save_session(
                app,
                &ExternalAgentSession {
                    conversation_id: conversation_id.to_string(),
                    agent_id: agent_id.to_string(),
                    session_id: session_id.to_string(),
                    stable_prompt_hash: Some(stable_prompt_hash(instructions)),
                    recorded_prompt_hash: (!resume_ctx.is_resuming)
                        .then(|| stable_prompt_hash(instructions)),
                    model: resume_ctx.delivered_model.clone(),
                },
            )?;
        }
    } else if let Some(mut stored) = stored {
        // 记录随系统提示、模型或 live actor 实际使用的原生会话 id 变化而更新。
        let next_hash = stable_prompt_hash(instructions);
        let hash_changed = stored.stable_prompt_hash.as_deref() != Some(next_hash.as_str());
        let model_changed = stored.model != resume_ctx.delivered_model;
        let session_changed = actual_session_id.is_some_and(|id| stored.session_id != id);
        if hash_changed || model_changed || session_changed {
            stored.stable_prompt_hash = Some(next_hash);
            stored.model = resume_ctx.delivered_model.clone();
            if let Some(session_id) = actual_session_id {
                stored.session_id = session_id.to_string();
            }
            save_session(app, &stored)?;
        }
    }
    Ok(())
}

/// Whether a user prompt recorded by a CLI is the visible Kivio prompt. Kivio may have wrapped it
/// in `<kivio_instructions> … <user_request>` (or legacy `# Instructions … # User request`) and
/// appended attachment notes, so compare the user section and accept a trailing note. A blank
/// visible prompt (image-only) never matches by text.
pub(crate) fn native_prompt_matches(native_text: &str, visible_text: &str) -> bool {
    fn normalize_space(value: &str) -> String {
        value.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    fn extract_user_section(native_text: &str) -> std::borrow::Cow<'_, str> {
        if let Some((_, rest)) = native_text.rsplit_once("<user_request>") {
            let rest = rest.trim_start_matches(['\r', '\n', ' ', '\t']);
            if let Some((inside, after)) = rest.rsplit_once("</user_request>") {
                let inside = inside.trim_end_matches(['\r', '\n', ' ', '\t']);
                let after = after.trim();
                if after.is_empty() {
                    return std::borrow::Cow::Borrowed(inside);
                }
                return std::borrow::Cow::Owned(format!("{inside} {after}"));
            }
            return std::borrow::Cow::Borrowed(rest);
        }
        if let Some((_, rest)) = native_text.rsplit_once("# User request") {
            return std::borrow::Cow::Borrowed(rest.trim_start_matches(['\r', '\n', ' ', '\t']));
        }
        std::borrow::Cow::Borrowed(native_text)
    }
    let expected = normalize_space(visible_text);
    if expected.is_empty() {
        return false;
    }
    let user = extract_user_section(native_text);
    let actual = normalize_space(&user);
    actual == expected
        || actual
            .strip_prefix(&expected)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
}

/// Where a CLI's native history stands relative to the visible Kivio history after a rewind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeRewindPoint {
    /// The native history already ends where the visible history does: nothing to drop.
    Aligned,
    /// Drop the native user turn at this index and every turn after it.
    DropFrom(usize),
    /// The histories cannot be matched safely; the native session must not be trimmed.
    Unmatched,
}

/// `native` holds the CLI's user prompts on its active history, oldest first. `visible` holds
/// Kivio's user prompts, oldest first, ending with the prompt about to be sent. A blank visible
/// prompt (image-only) is matched by position only.
pub fn native_rewind_point(native: &[String], visible: &[String]) -> NativeRewindPoint {
    let Some((_, kept)) = visible.split_last() else {
        return NativeRewindPoint::Unmatched;
    };
    let prefix_matches = native.len() >= kept.len()
        && native.iter().zip(kept).all(|(native, visible)| {
            visible.trim().is_empty() || native_prompt_matches(native, visible)
        });
    if !prefix_matches {
        NativeRewindPoint::Unmatched
    } else if native.len() == kept.len() {
        NativeRewindPoint::Aligned
    } else {
        NativeRewindPoint::DropFrom(kept.len())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        native_prompt_matches, native_rewind_point, normalize_model, stable_prompt_hash,
        NativeRewindPoint,
    };

    fn prompts(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn mcp_tool_approval_form_requires_a_protocol_marker_and_an_empty_answer() {
        use serde_json::json;
        let id = json!(5);
        let tagged_id = json!("mcp_tool_call_approval_abc");
        let mut params = json!({"mode":"form","requestedSchema":{"type":"object","properties":{}}});
        assert!(!super::is_mcp_tool_approval_form(&id, &params));
        assert!(super::is_mcp_tool_approval_form(&tagged_id, &params));
        params["_meta"] = json!({"codex_approval_kind":"mcp_tool_call"});
        assert!(super::is_mcp_tool_approval_form(&id, &params));
        for schema in [
            json!({"type":"object","properties":{"choice":{"type":"boolean"}}}),
            json!({"type":"object","properties":{},"required":["answer"]}),
            json!({"type":"object","properties":{},"minProperties":1}),
            json!({"type":"array"}),
        ] {
            let mut form = params.clone();
            form["requestedSchema"] = schema;
            assert!(!super::is_mcp_tool_approval_form(&tagged_id, &form));
        }
        params["url"] = json!("https://example.com/login");
        assert!(!super::is_mcp_tool_approval_form(&id, &params));
        params["mode"] = json!("url");
        assert!(!super::is_mcp_tool_approval_form(&id, &params));
    }

    #[test]
    fn native_rewind_point_drops_from_the_first_removed_turn() {
        let native = prompts(&["1", "2", "3", "4", "5"]);
        assert_eq!(
            native_rewind_point(&native, &prompts(&["1", "2", "again 3"])),
            NativeRewindPoint::DropFrom(2)
        );
        // Rewinding the first prompt drops the whole native history.
        assert_eq!(
            native_rewind_point(&native, &prompts(&["new"])),
            NativeRewindPoint::DropFrom(0)
        );
    }

    #[test]
    fn native_rewind_point_leaves_aligned_or_unknown_histories_alone() {
        let native = prompts(&["1", "2"]);
        // The removed prompt never reached the CLI.
        assert_eq!(
            native_rewind_point(&native, &prompts(&["1", "2", "3"])),
            NativeRewindPoint::Aligned
        );
        // A kept prompt differs, or the CLI compacted its early turns away.
        assert_eq!(
            native_rewind_point(&native, &prompts(&["1", "other", "3"])),
            NativeRewindPoint::Unmatched
        );
        assert_eq!(
            native_rewind_point(&prompts(&["2"]), &prompts(&["1", "2", "3"])),
            NativeRewindPoint::Unmatched
        );
        assert_eq!(
            native_rewind_point(&native, &[]),
            NativeRewindPoint::Unmatched
        );
    }

    #[test]
    fn native_prompt_matching_ignores_kivio_wrappers_and_notes() {
        let xml_wrapped = "<kivio_instructions>\nBe brief\n</kivio_instructions>\n\n<user_request>\nfix  the bug\n\n[attached: a.png]\n</user_request>";
        assert!(native_prompt_matches(xml_wrapped, "fix the bug"));
        let xml_trailing = "<kivio_instructions>\nBe brief\n</kivio_instructions>\n\n<user_request>\nfix  the bug\n</user_request>\n\n[attached: a.png]";
        assert!(native_prompt_matches(xml_trailing, "fix the bug"));
        let legacy_wrapped = "# Instructions (read first)\n\nBe brief\n\n---\n\n# User request\n\nfix  the bug\n\n[attached: a.png]";
        assert!(native_prompt_matches(legacy_wrapped, "fix the bug"));
        assert!(native_prompt_matches(
            "fix  the bug\n\n[attached: a.png]",
            "fix the bug"
        ));
        // A trailing note may follow the prompt, but not the rest of a word.
        assert!(!native_prompt_matches(xml_wrapped, "fix the bu"));
        assert!(!native_prompt_matches(xml_wrapped, "fix a bug"));
        assert!(!native_prompt_matches("anything", "  "));
    }

    #[test]
    fn stable_prompt_hash_is_deterministic() {
        assert_eq!(stable_prompt_hash("a"), stable_prompt_hash("a"));
        assert_ne!(stable_prompt_hash("a"), stable_prompt_hash("b"));
    }

    #[test]
    fn normalize_model_treats_blank_and_default_as_none() {
        assert_eq!(normalize_model(None), None);
        assert_eq!(normalize_model(Some("")), None);
        assert_eq!(normalize_model(Some("   ")), None);
        assert_eq!(normalize_model(Some("default")), None);
        assert_eq!(normalize_model(Some("  opus  ")), Some("opus".to_string()));
        assert_eq!(
            normalize_model(Some("provider/model-x")),
            Some("provider/model-x".to_string())
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Phase 2: persisted handle for a live rich-protocol session, so a conversation can RESUME its
// native thread/session after an app restart. Stored separately from ExternalAgentSession (which
// drives claude's CLI `--resume`) to avoid clobbering it.
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LiveSessionHandle {
    #[serde(default)]
    pub supports_load: bool,
    pub agent_id: String,
    /// `"codex_app_server"` | `"acp_json_rpc"` | `"claude_stream_json"`.
    pub protocol: String,
    /// Native thread id (codex) / session id (ACP / claude)。
    pub native_id: String,
    /// Pi RPC reports the active JSONL file path; older handles and other protocols leave it blank.
    #[serde(default)]
    pub native_path: Option<String>,
    pub cwd: String,
}

impl LiveSessionHandle {
    /// Same Kivio conversation + same CLI protocol ⇒ resume this native id.
    ///
    /// Cwd is **not** part of the match. The file is already keyed by conversation_id;
    /// requiring a byte-identical cwd string (Windows `E:\` vs `E:/`, WSL `/mnt/e/...`)
    /// dropped the id, started a blank thread, and overwrote the binding — so reopening
    /// the conversation could not continue the original native session.
    ///
    /// ACP (`acp_json_rpc`) handles additionally require `supports_load`: for agents that never
    /// advertised `loadSession`, `connect_with_instructions` rejects the resume and the run
    /// downgrades to a fresh session. Resuming such a handle again on every turn would spawn an
    /// extra CLI process, replay the whole visible history and re-print the "cannot resume"
    /// notice forever. Antigravity is exempt: it negotiates resume through
    /// `sessionCapabilities.resume` instead of `loadSession`.
    pub fn can_resume(&self, agent_id: &str, protocol: &str) -> bool {
        self.matches_agent(agent_id, protocol) && (protocol != "acp_json_rpc" || self.supports_load)
    }

    pub(super) fn matches_agent(&self, agent_id: &str, protocol: &str) -> bool {
        let protocol_matches = self.protocol == protocol
            || (agent_id == "antigravity"
                && self.protocol == "antigravity_stream_json"
                && protocol == "antigravity_acp");
        self.agent_id == agent_id && !self.native_id.trim().is_empty() && protocol_matches
    }
}

fn live_handle_path(app: &AppHandle, conversation_id: &str) -> Result<PathBuf, String> {
    Ok(sessions_dir(app)?.join(format!("live-{conversation_id}.json")))
}

pub fn load_live_handle(app: &AppHandle, conversation_id: &str) -> Option<LiveSessionHandle> {
    let raw = fs::read_to_string(live_handle_path(app, conversation_id).ok()?).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Prefer the live handle (current binding); Claude's older `{conversation_id}.json` is fallback.
pub fn bound_native_session_id(app: &AppHandle, conversation_id: &str) -> Option<String> {
    pick_bound_native_session_id(
        load_live_handle(app, conversation_id)
            .as_ref()
            .map(|handle| handle.native_id.as_str()),
        load_session(app, conversation_id)
            .as_ref()
            .map(|session| session.session_id.as_str()),
    )
}

pub(crate) fn pick_bound_native_session_id(
    live_native_id: Option<&str>,
    stored_session_id: Option<&str>,
) -> Option<String> {
    live_native_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .or_else(|| {
            stored_session_id
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
        })
}

pub fn find_live_binding_by_native_path(
    app: &AppHandle,
    native_path: &std::path::Path,
) -> Option<(String, LiveSessionHandle)> {
    let target = std::fs::canonicalize(native_path).unwrap_or_else(|_| native_path.to_path_buf());
    let entries = std::fs::read_dir(sessions_dir(app).ok()?).ok()?;
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().to_string();
        let Some(conversation_id) = file_name
            .strip_prefix("live-")
            .and_then(|value| value.strip_suffix(".json"))
        else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(handle) = serde_json::from_str::<LiveSessionHandle>(&raw) else {
            continue;
        };
        let Some(path) = handle.native_path.as_deref() else {
            continue;
        };
        let candidate = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        let matches = if cfg!(target_os = "windows") {
            candidate
                .to_string_lossy()
                .eq_ignore_ascii_case(&target.to_string_lossy())
        } else {
            candidate == target
        };
        if matches {
            return Some((conversation_id.to_string(), handle));
        }
    }
    None
}
pub fn save_live_handle(
    app: &AppHandle,
    conversation_id: &str,
    handle: &LiveSessionHandle,
) -> Result<(), String> {
    let path = live_handle_path(app, conversation_id)?;
    let raw = serde_json::to_string_pretty(handle).map_err(|e| e.to_string())?;
    crate::chat::storage::atomic_write(&path, &raw, "external live session handle")
}

/// Called with the conversation storage lease held, before registering the actor.
pub(super) fn save_live_binding(
    app: &AppHandle,
    conversation_id: &str,
    handle: &LiveSessionHandle,
) -> Result<(), String> {
    let live_path = live_handle_path(app, conversation_id)?;
    let live = serde_json::to_string_pretty(handle).map_err(|error| error.to_string())?;
    let Some(mut stored) = load_session(app, conversation_id).filter(|stored| {
        stored.agent_id == handle.agent_id && stored.session_id != handle.native_id
    }) else {
        return crate::chat::storage::atomic_write(
            &live_path,
            &live,
            "external live session handle",
        );
    };

    stored.session_id.clone_from(&handle.native_id);
    let stored_path = session_path(app, conversation_id)?;
    let stored = serde_json::to_string_pretty(&stored).map_err(|error| error.to_string())?;
    commit_live_binding(&live_path, &live, &stored_path, &stored)
}

fn commit_live_binding(
    live_path: &std::path::Path,
    live: &str,
    stored_path: &std::path::Path,
    stored: &str,
) -> Result<(), String> {
    use crate::chat::storage::{atomic_write, atomic_write_bytes};

    let previous = match fs::read(live_path) {
        Ok(previous) => Some(previous),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!(
                "read previous external live session handle: {error}"
            ))
        }
    };
    atomic_write(live_path, live, "external live session handle")?;
    if let Err(error) = atomic_write(stored_path, stored, "external agent session") {
        let rollback = match previous {
            Some(previous) => {
                atomic_write_bytes(live_path, &previous, "external live session handle")
            }
            None => fs::remove_file(live_path).map_err(|error| error.to_string()),
        };
        return match rollback {
            Ok(()) => Err(error),
            Err(rollback) => Err(format!("{error}; restore previous CLI binding: {rollback}")),
        };
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn live_binding_restores_original_state_if_legacy_record_commit_fails() {
    let directory = tempfile::tempdir().unwrap();
    let live = directory.path().join("live-session.json");
    let stored = directory.path().join("session.json");
    // Keep the destination occupied by a directory so the second atomic
    // write fails at rename, after the new live handle was written.
    fs::create_dir(&stored).unwrap();

    for previous in [
        None,
        Some(&b"previous live binding"[..]),
        Some(&b"invalid \xff JSON"[..]),
    ] {
        if let Some(previous) = previous {
            fs::write(&live, previous).unwrap();
        }
        let result = commit_live_binding(&live, "replacement", &stored, "new native id");
        assert!(result
            .unwrap_err()
            .starts_with("write external agent session file:"));
        assert_eq!(fs::read(&live).ok().as_deref(), previous);
        assert!(stored.is_dir());
    }
}

pub fn clear_live_handle(app: &AppHandle, conversation_id: &str) {
    if let Ok(path) = live_handle_path(app, conversation_id) {
        let _ = fs::remove_file(path);
    }
}

/// 删除一条对话时，清掉它的所有会话绑定记录（`conv_*.json` / `live-*.json` / `imported-*.json`）。
///
/// **不清会留下幽灵绑定**：那条原生会话会在导入列表里永远显示"已导入"、永远不能再导，
/// 点进去还跳到一条已经不存在的对话。
///
/// **不碰 CLI 自己的 transcript**——`~/.claude/projects/` 之类是 CLI 的数据，Kivio 从不写它，
/// 删 Kivio 对话不该连带毁掉用户在终端里还能 resume 的会话。
///
/// 尽力而为：单个文件删不掉只记警告，不让删除对话整体失败。
pub fn remove_all_bindings(app: &AppHandle, conversation_id: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut targets = Vec::new();
    if let Ok(path) = session_path(app, conversation_id) {
        targets.push(path);
    }
    if let Ok(path) = live_handle_path(app, conversation_id) {
        targets.push(path);
    }
    if let Ok(base) = sessions_dir(app) {
        targets.push(base.join(format!("imported-{conversation_id}.json")));
        for agent in crate::external_agents::registry::AGENT_DEFS {
            targets.push(handoff::checkpoint_path(&base, conversation_id, agent.id));
        }
    }
    if let Ok(path) = rewound_marker_path(app, conversation_id) {
        targets.push(path);
    }
    for path in targets {
        if !path.exists() {
            continue;
        }
        if let Err(e) = fs::remove_file(&path) {
            warnings.push(format!("会话绑定未能清理（{}）：{e}", path.display()));
        }
    }
    warnings
}

#[cfg(test)]
mod live_handle_tests {
    use super::LiveSessionHandle;

    fn handle(cwd: &str) -> LiveSessionHandle {
        LiveSessionHandle {
            supports_load: true,
            agent_id: "codex".to_string(),
            protocol: "codex_app_server".to_string(),
            native_id: "thr_keep".to_string(),
            native_path: None,
            cwd: cwd.to_string(),
        }
    }

    #[test]
    fn resume_ignores_cwd_string_differences() {
        let stored = handle(r"E:\proj");
        assert!(stored.can_resume("codex", "codex_app_server"));
        let slash = handle("E:/proj");
        assert!(slash.can_resume("codex", "codex_app_server"));
    }

    #[test]
    fn antigravity_acp_resumes_ids_saved_by_stream_json() {
        let mut legacy = handle("project");
        legacy.agent_id = "antigravity".into();
        legacy.protocol = "antigravity_stream_json".into();
        assert!(legacy.can_resume("antigravity", "antigravity_acp"));
        assert!(!legacy.can_resume("grok", "antigravity_acp"));
        assert!(!legacy.can_resume("antigravity", "acp_json_rpc"));
        legacy.native_id.clear();
        assert!(!legacy.can_resume("antigravity", "antigravity_acp"));
    }

    #[test]
    fn resume_rejects_other_agent_or_blank_id() {
        let mut stored = handle(r"E:\proj");
        assert!(!stored.can_resume("claude", "codex_app_server"));
        assert!(!stored.can_resume("codex", "acp_json_rpc"));
        stored.native_id.clear();
        assert!(!stored.can_resume("codex", "codex_app_server"));
    }

    #[test]
    fn resume_rejects_acp_handle_that_never_advertised_load_session() {
        let mut stored = handle("project");
        stored.agent_id = "grok".into();
        stored.protocol = "acp_json_rpc".into();
        stored.supports_load = false;
        assert!(!stored.can_resume("grok", "acp_json_rpc"));
        stored.supports_load = true;
        assert!(stored.can_resume("grok", "acp_json_rpc"));

        // Non-ACP protocols ignore the flag (codex resumes by thread id).
        let mut codex = handle("project");
        codex.supports_load = false;
        assert!(codex.can_resume("codex", "codex_app_server"));
    }

    #[test]
    fn bound_id_prefers_live_handle_over_stored_session() {
        assert_eq!(
            super::pick_bound_native_session_id(Some(" thr_live "), Some("old")),
            Some("thr_live".into())
        );
        assert_eq!(
            super::pick_bound_native_session_id(Some("  "), Some("ses_claude")),
            Some("ses_claude".into())
        );
        assert!(super::pick_bound_native_session_id(None, None).is_none());
    }
}
