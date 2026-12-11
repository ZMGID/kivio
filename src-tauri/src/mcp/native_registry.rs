//! Static registry for Kivio's builtin (native-source) tools.
//!
//! This table is the single source of truth that replaces the previously
//! drifting hardcoded lists:
//! - exposure if-chain in `types.rs::list_native_builtin_tool_defs`
//! - dispatch match in `registry.rs::call_native_tool`
//! - `BUILTIN_NAMES` in `chat/agent/prepare.rs::disabled_builtin_tool_feedback`
//! - approval bypass list in `chat/agent/prepare.rs::builtin_tool_bypasses_approval`
//! - parallel whitelist in `chat/agent/rounds.rs::tool_call_parallel_eligible`
//! - native read-only arm in `types.rs::ChatToolDefinition::is_read_only_tool`
//!
//! Contract notes:
//! - `parallel_safe` is intentionally narrow and still requires approval-free
//!   execution. `task` submissions can run concurrently; `wait` is serial.
//!   memory_read is read-only and approval-free but deliberately not parallel-safe.
//! - Table order is the model-facing tool list order; keep it stable.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::chat::tools::{call_typed, ArgumentPolicy, ToolTimeout};
use crate::native_tools::{
    build_delivery_artifact_for_path, resolve_tool_read_path, FileMutationResult,
    NativeToolWorkspace, ShellToolOutcome,
};
use crate::settings::{ChatNativeToolsConfig, Settings};
use crate::state::AppState;

use super::registry::NativeToolContext;
use super::types::{
    native_advisor_tool, native_automation_tool, native_bash_output_tool, native_edit_file_tool,
    native_glob_files_tool, native_html_preview_tool, native_html_render_tool,
    native_kill_background_tool, native_knowledge_search_tool, native_list_dir_tool,
    native_memory_modify_tool, native_memory_read_tool, native_memory_search_tool,
    native_present_artifacts_tool, native_read_file_tool, native_run_command_tool,
    native_save_assistant_tool, native_search_files_tool, native_web_fetch_tool,
    native_web_search_tool, native_write_file_tool, ChatToolArtifact, ChatToolDefinition,
    McpToolCallResult, PRESENT_ARTIFACTS_ARGUMENTS_MAX_CHARS,
};

/// Gate signature mirrors `list_native_builtin_tool_defs(native,
/// web_search_configured, memory_enabled)` so exposure stays bit-identical.
pub type NativeToolEnabledFn = fn(&ChatNativeToolsConfig, bool, bool) -> bool;

pub type NativeToolFuture<'a> =
    Pin<Box<dyn Future<Output = Result<McpToolCallResult, String>> + Send + 'a>>;

/// Full-context async call. `workspace` is already resolved by
/// `call_native_tool` before dispatch, matching the legacy behavior where
/// every native tool resolved the workspace at entry.
pub struct NativeCallCtx<'a> {
    pub app: &'a AppHandle,
    pub state: &'a AppState,
    pub settings: &'a Settings,
    pub workspace: &'a NativeToolWorkspace,
    pub arguments: &'a Value,
    pub native_ctx: Option<&'a NativeToolContext<'a>>,
}

/// How `call_native_tool` dispatches a registry entry. The blocking-vs-sync
/// split is kept explicit here so "which tools run on the blocking thread
/// pool" stays auditable in one place (see `run_blocking_file_mutation`).
pub enum NativeToolCall {
    /// Synchronous, workspace-scoped, plain-text result.
    SyncText(fn(&NativeToolWorkspace, &Value) -> Result<String, String>),
    /// Synchronous, workspace-scoped, custom tool result.
    SyncResult(fn(&NativeToolWorkspace, &Value) -> Result<McpToolCallResult, String>),
    /// spawn_blocking, plain-text result (path mutations with lock waits).
    BlockingText(fn(&NativeToolWorkspace, &Value) -> Result<String, String>),
    /// spawn_blocking, structured `FileMutationResult` (edit_file).
    BlockingMutation(fn(&NativeToolWorkspace, &Value) -> Result<FileMutationResult, String>),
    /// Full-context async call (web/memory/shell).
    Async(for<'a> fn(NativeCallCtx<'a>) -> NativeToolFuture<'a>),
    /// Conversation-scoped call (todo tools): runs before workspace
    /// resolution because it only needs the conversation id, matching the
    /// legacy `RegistryToolExecutor` special case which never resolved a
    /// workspace for todo tools.
    Conversation(
        for<'a> fn(
            &'a AppHandle,
            &'a NativeToolContext<'a>,
            &'a str,
            Value,
        ) -> NativeToolFuture<'a>,
    ),
    /// Host-mediated tool (ask_user): intercepted in
    /// `chat/agent/execute.rs::execute_ask_user_call` and must never reach
    /// the registry dispatcher.
    HostMediated,
    /// Sub-agent tools (`task` and `wait`) dispatch before workspace resolution
    /// with the parent run context from `NativeToolContext`.
    SubAgent(for<'a> fn(crate::chat::sub_agent::SubAgentCallCtx<'a>) -> NativeToolFuture<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolLoadMode {
    Essential,
    #[default]
    OnDemand,
}

pub struct NativeToolEntry {
    pub load_mode: ToolLoadMode,
    pub name: &'static str,
    pub def: fn() -> ChatToolDefinition,
    /// Whether the tool is exposed in the model tool list for the given
    /// settings. todo/ask_user return false here because they are appended
    /// separately in `chat/commands.rs` (`append_agent_todo_tools` /
    /// `append_agent_ask_user_tools`), not via
    /// `list_native_builtin_tool_defs`.
    pub enabled: NativeToolEnabledFn,
    pub parallel_safe: bool,
    pub timeout: ToolTimeout,
    pub arguments: ArgumentPolicy,
    pub bypasses_approval: bool,
    pub read_only: bool,
    /// Read-only actions of a mixed tool; empty for tools with uniform metadata.
    pub read_only_actions: &'static [&'static str],
    /// File/shell tools (read/write/edit/bash/grep/find/ls) gated by one-time
    /// per-conversation session consent. The flag lives on the entry so a rename
    /// or a newly-added tool can't silently bypass the consent gate.
    pub requires_session_consent: bool,
    pub call: NativeToolCall,
}

/// Declaration order is the model-facing exposure order (the legacy push
/// order of `list_native_builtin_tool_defs`), followed by the
/// conversation-level tools that are appended elsewhere.
pub static NATIVE_TOOLS: &[NativeToolEntry] = &[
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "web_search",
        def: native_web_search_tool,
        enabled: |native, web_search_configured, _| native.web_search && web_search_configured,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(call_web_search),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "web_fetch",
        def: native_web_fetch_tool,
        enabled: |native, _, _| native.web_fetch,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(call_web_fetch),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "knowledge_search",
        def: native_knowledge_search_tool,
        enabled: |native, _, _| native.knowledge_search,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(call_knowledge_search),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "automation",
        def: native_automation_tool,
        enabled: |native, _, _| native.automation,
        parallel_safe: false,
        timeout: ToolTimeout::Arguments(automation_run_timeout_ms),
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &["list", "get", "runs"],
        requires_session_consent: false,
        call: NativeToolCall::Async(call_automation),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "advisor",
        def: native_advisor_tool,
        // Never auto-listed: exposure depends on `default_models.advisor` being
        // configured, which this gate can't see. Appended separately in
        // `list_enabled_tool_catalog` when configured (mirrors mixer_generate_image).
        // find_entry still resolves it here for dispatch.
        enabled: |_, _, _| false,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(call_advisor),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "read",
        def: native_read_file_tool,
        enabled: |native, _, _| native.read_file,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Async(call_read_file),
    },
    // `ls` (list_dir) is folded into `read` in the GUI, so it is NOT advertised
    // there (enabled=false, kept out of the GUI's built-in tool set). kivio-code,
    // however, exposes a standalone `ls` tool via its own `core_tool_definitions`.
    // This entry exists purely so metadata lookups by the name "ls"
    // (is_read_only_tool / session-consent / bypass) resolve — without it, plan
    // mode drops `ls` and the session-consent gate skips it. `call` is unused
    // (the GUI never dispatches it; kivio-code dispatches `ls` in its own executor).
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "ls",
        def: native_list_dir_tool,
        enabled: |_, _, _| false,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::SyncText(crate::native_tools::list_dir),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "grep",
        def: native_search_files_tool,
        enabled: |native, _, _| native.read_file,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::SyncText(crate::native_tools::search_files),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "glob",
        def: native_glob_files_tool,
        enabled: |native, _, _| native.read_file,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::SyncText(crate::native_tools::glob_files),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "write",
        def: native_write_file_tool,
        enabled: |native, _, _| native.write_file,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Async(call_write),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "edit",
        def: native_edit_file_tool,
        enabled: |native, _, _| native.edit_file,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::BlockingMutation(crate::native_tools::edit_file),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "bash",
        def: native_run_command_tool,
        enabled: |native, _, _| native.run_command,
        parallel_safe: false,
        timeout: ToolTimeout::Managed,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Async(call_run_command),
    },
    // Background-command observability tools. Gated by the same `run_command`
    // toggle + session consent as `bash` (they expose host-shell job
    // state/control). bash_output is read-only and parallel-safe (pure
    // registry/log reads) and, with no job_id, lists all tracked jobs (folds in
    // the former list_background tool); kill_background is a control action and
    // is neither. Neither bypasses approval — they ride bash's consent.
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "bash_output",
        def: native_bash_output_tool,
        enabled: |native, _, _| native.run_command,
        parallel_safe: true,
        timeout: ToolTimeout::Arguments(bash_output_timeout_ms),
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Async(call_bash_output),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "kill_background",
        def: native_kill_background_tool,
        enabled: |native, _, _| native.run_command,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Async(call_kill_background),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        // 仅在「对话搭建专家」会话里手动 append(见 commands.rs);全局列表永不暴露。
        // call_native_tool 按名分发、调用期不复查 enabled,故手动 append 仍可执行。
        name: "save_assistant",
        def: native_save_assistant_tool,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(call_save_assistant),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::app_mcp::TOOL_SEARCH,
        def: || crate::app_mcp::native_voice_gateway(crate::app_mcp::TOOL_SEARCH),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(|ctx| call_voice_gateway(ctx, crate::app_mcp::TOOL_SEARCH)),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::app_mcp::TOOL_CALL,
        def: || crate::app_mcp::native_voice_gateway(crate::app_mcp::TOOL_CALL),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(|ctx| call_voice_gateway(ctx, crate::app_mcp::TOOL_CALL)),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "present_artifacts",
        def: native_present_artifacts_tool,
        enabled: |_, _, _| true,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::SyncResult(call_present_artifacts),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::html_render::HTML_RENDER_TOOL,
        def: native_html_render_tool,
        enabled: |_, _, _| true,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(call_html_tool),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::html_render::HTML_PREVIEW_TOOL,
        def: native_html_preview_tool,
        enabled: |_, _, _| true,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(call_html_tool),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "kivio_inspect",
        def: crate::self_config::inspect_definition,
        enabled: |native, _, _| native.read_file,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Async(crate::self_config::inspect),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "kivio_configure",
        def: crate::self_config::configure_definition,
        enabled: |native, _, _| native.run_command,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Async(crate::self_config::configure),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "memory_read",
        def: native_memory_read_tool,
        enabled: |_, _, memory_enabled| memory_enabled,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(call_memory_read),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "memory_modify",
        def: native_memory_modify_tool,
        enabled: |_, _, memory_enabled| memory_enabled,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(call_memory_modify),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "memory_search",
        def: native_memory_search_tool,
        enabled: |_, _, memory_enabled| memory_enabled,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Async(call_memory_search),
    },
    // Conversation-level tools below are appended in chat/commands.rs and
    // never exposed via list_native_builtin_tool_defs (enabled = false).
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: "save_plan",
        def: crate::chat::plan_document::tool,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::plan_document::handle),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::todo::TODO_WRITE_TOOL_NAME,
        def: crate::chat::todo::todo_write_tool,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::todo::handle_conversation_tool_call),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::goal::GET_GOAL_TOOL,
        def: || crate::chat::goal::tool_definitions().remove(0),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::goal::handle_conversation_tool_call),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::goal::INIT_GOAL_CRITERIA_TOOL,
        def: || crate::chat::goal::tool_definitions().remove(1),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::goal::handle_conversation_tool_call),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::goal::REPORT_GOAL_PROGRESS_TOOL,
        def: || crate::chat::goal::tool_definitions().remove(2),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::goal::handle_conversation_tool_call),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::goal::COMPLETE_GOAL_TOOL,
        def: || crate::chat::goal::tool_definitions().remove(3),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::goal::handle_conversation_tool_call),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::goal::BLOCK_GOAL_TOOL,
        def: || crate::chat::goal::tool_definitions().remove(4),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::goal::handle_conversation_tool_call),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::goal::WAIT_GOAL_TOOL,
        def: || crate::chat::goal::tool_definitions().remove(5),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::goal::handle_conversation_tool_call),
    },
    // Scheduled-task tools are conversation-bound; appended in chat reply
    // preparation (`scheduled_tasks::tools::append_tools`) when enabled.
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::scheduled_tasks::tools::TOOL_NAME,
        def: crate::scheduled_tasks::tools::tool_definition,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &["list"],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(
            crate::scheduled_tasks::tools::handle_conversation_tool_call,
        ),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::ask_user::ASK_USER_TOOL_NAME,
        def: crate::chat::ask_user::ask_user_tool,
        enabled: |_, _, _| false,
        parallel_safe: false, // spec: ask_user is forced serial with batch flush
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::HostMediated,
    },
    // Sub-agent tools are appended per request by chat/commands/reply.rs.
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::sub_agent::TASK_TOOL_NAME,
        // The request-specific schema uses the loaded roles and actual settings.
        def: || crate::chat::sub_agent::task::tool_definition(&[], &Settings::default()),
        enabled: |_, _, _| false,
        parallel_safe: true,
        timeout: ToolTimeout::Managed,
        arguments: ArgumentPolicy::ToolAfterApproval,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::SubAgent(crate::chat::sub_agent::task::dispatch),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: "eval",
        def: crate::chat::sub_agent::eval::definition,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::SubAgent(crate::chat::sub_agent::eval::dispatch),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::Essential,
        name: crate::chat::sub_agent::WAIT_TOOL_NAME,
        def: crate::chat::sub_agent::wait::definition,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Managed,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::SubAgent(crate::chat::sub_agent::wait::dispatch),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::Capabilities.name(),
        def: || crate::chat::orchestration::Tool::Capabilities.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::Delegate.name(),
        def: || crate::chat::orchestration::Tool::Delegate.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: true,
        timeout: ToolTimeout::Managed,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::CreateThreads.name(),
        def: || crate::chat::orchestration::Tool::CreateThreads.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Managed,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::TaskStatus.name(),
        def: || crate::chat::orchestration::Tool::TaskStatus.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::TaskCancel.name(),
        def: || crate::chat::orchestration::Tool::TaskCancel.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::List.name(),
        def: || crate::chat::orchestration::Tool::List.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::Read.name(),
        def: || crate::chat::orchestration::Tool::Read.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: true,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::Send.name(),
        def: || crate::chat::orchestration::Tool::Send.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::Wait.name(),
        def: || crate::chat::orchestration::Tool::Wait.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Managed,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: true,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::Tool::Interrupt.name(),
        def: || crate::chat::orchestration::Tool::Interrupt.native_definition(),
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: false,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: true,
        call: NativeToolCall::Conversation(crate::chat::orchestration::Tool::call_native),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::PENDING_REQUEST_TOOL_NAME,
        def: crate::chat::orchestration::native_pending_request_definition,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &["list", "read"],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::orchestration::call_native_pending_request),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::chat::orchestration::SUBMIT_OUTPUT_TOOL_NAME,
        def: crate::chat::orchestration::native_submit_output_definition,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::chat::orchestration::call_native_submit_output),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::bots::tools::BOT_ITEMS_TOOL,
        def: crate::bots::tools::bot_items_definition,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &["list", "get"],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::bots::tools::call_native_bot_items),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::bots::tools::BOT_MEMORY_FORGET_TOOL,
        def: crate::bots::tools::bot_memory_forget_definition,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Default,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &[],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::bots::tools::call_native_bot_memory_forget),
    },
    NativeToolEntry {
        load_mode: ToolLoadMode::OnDemand,
        name: crate::bots::tools::BOT_SEND_TOOL,
        def: crate::bots::tools::bot_send_definition,
        enabled: |_, _, _| false,
        parallel_safe: false,
        timeout: ToolTimeout::Managed,
        arguments: ArgumentPolicy::Schema,
        bypasses_approval: true,
        read_only: false,
        read_only_actions: &["list", "templates", "items", "chats"],
        requires_session_consent: false,
        call: NativeToolCall::Conversation(crate::bots::tools::call_native_bot_send),
    },
];

fn bash_output_timeout_ms(default_ms: u64, arguments: &Value) -> u64 {
    default_ms.max(
        arguments
            .get("wait_ms")
            .and_then(Value::as_u64)
            .unwrap_or(crate::native_tools::DEFAULT_BASH_OUTPUT_WAIT_MS)
            .min(crate::settings::CHAT_TOOL_MAX_TIMEOUT_MS),
    )
}

fn automation_run_timeout_ms(default_ms: u64, arguments: &Value) -> u64 {
    if arguments.get("action").and_then(Value::as_str) == Some("run") {
        default_ms.max(crate::automation::tools::run_timeout_ms(arguments))
    } else {
        default_ms
    }
}

pub fn find_entry(name: &str) -> Option<&'static NativeToolEntry> {
    NATIVE_TOOLS.iter().find(|entry| entry.name == name)
}

/// The native file/shell tools (Pi's 7) are gated by a single one-time
/// per-conversation **session consent** prompt — granting one authorizes
/// full-disk read/write and arbitrary command execution for the rest of that
/// conversation. Everything else (web/python/memory/todo/sub-agent/...) keeps
/// its own gating and is NOT behind this consent. Driven by the per-entry
/// `requires_session_consent` flag so a rename or new tool can't drift.
pub fn native_tool_requires_session_consent(name: &str) -> bool {
    find_entry(name).is_some_and(|entry| entry.requires_session_consent)
}

pub fn text_tool_result(content: String) -> McpToolCallResult {
    McpToolCallResult {
        content,
        is_error: false,
        raw: Value::Null,
        artifacts: Vec::new(),
        structured_content: None,
        follow_up_user_messages: Vec::new(),
    }
}

fn shell_tool_result(
    content: String,
    outcome: ShellToolOutcome,
) -> Result<McpToolCallResult, String> {
    let mut result = text_tool_result(content);
    result.structured_content =
        Some(serde_json::to_value(outcome).map_err(|error| error.to_string())?);
    Ok(result)
}

fn call_html_tool<'a>(
    app: &'a AppHandle,
    ctx: &'a NativeToolContext<'a>,
    name: &'a str,
    arguments: Value,
) -> NativeToolFuture<'a> {
    Box::pin(async move {
        let result =
            crate::html_render::call_tool(app, &ctx.conversation_id, name, &arguments).await?;
        Ok(html_tool_result(result))
    })
}

fn html_tool_result(result: crate::html_render::HtmlToolResult) -> McpToolCallResult {
    let mut content = vec![serde_json::json!({"type": "text", "text": result.text})];
    if let Some(data) = result.image_png_base64 {
        content.push(serde_json::json!({"type": "image", "data": data, "mimeType": "image/png"}));
    }
    let mut wire = serde_json::json!({"content": content});
    if let Some(structured) = result.structured {
        wire["structuredContent"] = structured;
    }
    super::result::parse_tool_result(wire)
}

fn call_write(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let output = call_typed(
            &crate::native_tools::WriteFile {
                workspace: ctx.workspace.clone(),
            },
            ctx.arguments.clone(),
        )
        .await
        .map_err(|error| error.to_string())?;
        if let Some(structured) = &output.structured_content {
            let mutation: FileMutationResult = serde_json::from_value(structured.clone())
                .map_err(|error| format!("Decode write result failed: {error}"))?;
            notify_lsp_for_mutation(&ctx, &mutation).await;
        }
        Ok(McpToolCallResult {
            content: output.content,
            is_error: output.is_error,
            raw: output.structured_content.clone().unwrap_or(Value::Null),
            artifacts: output.host_data,
            structured_content: output.structured_content,
            follow_up_user_messages: Vec::new(),
        })
    })
}

pub(super) async fn notify_lsp_for_mutation(
    ctx: &NativeCallCtx<'_>,
    mutation: &FileMutationResult,
) {
    if !mutation.ok || !mutation.target_touched {
        return;
    }
    let Some(native) = ctx.native_ctx else {
        return;
    };
    let Some(root) = ctx
        .workspace
        .project
        .as_ref()
        .and_then(|project| project.root_path.as_deref())
        .or_else(|| ctx.workspace.conversation_directory())
    else {
        return;
    };
    let owner = crate::chat::sub_agent::services::owner_for_run(
        &ctx.state.sub_agents,
        &native.conversation_id,
        &native.run_id,
    );
    ctx.state
        .lsp
        .retain_configurations(&owner, &ctx.settings.chat_tools.lsp_servers);
    let app = ctx.app.clone();
    let emit: crate::native_tools::lsp::DiagnosticsCallback = std::sync::Arc::new(move |event| {
        app.state::<AppState>()
            .runtime_injections
            .diagnostics(event);
    });
    for file in &mutation.files {
        if file.operation == "noop" {
            continue;
        }
        let path = match crate::native_tools::resolve_tool_write_path(ctx.workspace, &file.path) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("LSP mutation path unavailable: {error}");
                continue;
            }
        };
        if file.operation == "delete" {
            if let Err(error) = ctx.state.lsp.file_removed(&owner, root, &path).await {
                eprintln!("LSP removal unavailable: {error}");
            }
            continue;
        }
        for config in &ctx.settings.chat_tools.lsp_servers {
            if let Err(error) = ctx
                .state
                .lsp
                .file_changed(&owner, root, &path, config, emit.clone())
                .await
            {
                eprintln!("LSP diagnostics unavailable: {error}");
            }
        }
    }
}

fn call_read_file(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let resolved_arguments = resolve_read_arguments(ctx.arguments, |id| {
            let nc = ctx
                .native_ctx
                .ok_or("artifact_ids require an active conversation")?;
            let artifact = crate::chat::artifacts::resolve(ctx.app, &nc.conversation_id, id)?;
            crate::chat::artifacts::file_path(ctx.app, &nc.conversation_id, &artifact)
                .map(|p| p.to_string_lossy().into_owned())
        })?;
        let ctx = NativeCallCtx {
            arguments: &resolved_arguments,
            ..ctx
        };
        let extra_paths = string_list_argument(ctx.arguments, "paths")?;
        let single_path = nonempty_path_arg(ctx.arguments);

        let mut requested = extra_paths;
        if let Some(path) = single_path.clone() {
            if !requested.iter().any(|existing| existing == &path) {
                requested.insert(0, path);
            }
        }

        let (image_paths, non_image, skipped) =
            resolve_requested_read_paths(ctx.workspace, &requested);
        if !image_paths.is_empty() && (requested.len() > 1 || !non_image) {
            if non_image {
                return Ok(text_tool_result(
                    "一次调用不能混读图片和文本，请分开 read。".to_string(),
                ));
            }
            if let Some(nc) = ctx.native_ctx {
                let overview = ctx
                    .arguments
                    .get("overview")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let mut result = crate::chat::commands::read_images_as_tool_result(
                    ctx.app,
                    ctx.settings,
                    &nc.conversation_id,
                    &nc.message_id,
                    &image_paths,
                    overview,
                )
                .await?;
                append_skipped_read_notes(&mut result.content, &skipped);
                return Ok(result);
            }
        }
        if image_paths.is_empty() && requested.len() > 1 {
            return Ok(text_tool_result(read_non_image_paths(
                ctx.workspace,
                &requested,
            )?));
        }

        let raw_path = single_path
            .or_else(|| requested.first().cloned())
            .unwrap_or_default();
        if let Ok(path) =
            crate::native_tools::resolve_tool_read_path(ctx.workspace, raw_path.as_str())
        {
            // 目录 → 列目录（并入原 ls 工具）。offset/limit 对目录忽略，走 list_dir 默认。
            if path.is_dir() {
                let list_args = if nonempty_path_arg(ctx.arguments).is_some() {
                    ctx.arguments.clone()
                } else {
                    serde_json::json!({ "path": raw_path })
                };
                let listing = crate::native_tools::list_dir(ctx.workspace, &list_args)?;
                return Ok(text_tool_result(listing));
            }
            // 图片 → 三级视觉/OCR 策略（需要会话上下文取主模型能力）。
            if crate::chat::knowledge_base::process::is_image_ext(&path) {
                if let Some(nc) = ctx.native_ctx {
                    return crate::chat::commands::read_image_as_tool_result(
                        ctx.app,
                        ctx.settings,
                        &nc.conversation_id,
                        &nc.message_id,
                        &path,
                    )
                    .await;
                }
            } else if let Some(hint) = binary_document_read_hint(&path) {
                // PDF / Word / Excel 等二进制文档：read 不解析，引导用主机工具提取。
                return Ok(text_tool_result(hint));
            }
        }
        if raw_path.is_empty() {
            return Err("read requires path, paths or artifact_ids".to_string());
        }
        // 文本文件（及无法预解析为图片/文档的路径）→ 原同步文本读取。
        // artifact_ids / paths 归一化后可能只有 raw_path，原 arguments 里没有 path。
        let read_args = if nonempty_path_arg(ctx.arguments).is_some() {
            ctx.arguments.clone()
        } else {
            serde_json::json!({ "path": raw_path })
        };
        let summarize = ctx.native_ctx.and_then(|native| {
            crate::chat::sub_agent::lifecycle::read_summarize_for_run(
                &ctx.state.sub_agents,
                &native.run_id,
            )
        });
        if summarize == Some(true) {
            let workspace = ctx.workspace.clone();
            let arguments = read_args.clone();
            if let Ok(Some(summary)) = tokio::task::spawn_blocking(move || {
                crate::native_tools::read_file_summary(&workspace, &arguments)
            })
            .await
            {
                return Ok(text_tool_result(summary));
            }
        }
        let result = crate::native_tools::read_file(ctx.workspace, &read_args)?;
        super::registry::read_file_tool_result(result)
    })
}

// Keep source selection separate from conversation/filesystem resolution so the
// exact model arguments can be replayed without starting a desktop app.
fn resolve_read_arguments(
    arguments: &Value,
    mut resolve_id: impl FnMut(&str) -> Result<String, String>,
) -> Result<Value, String> {
    let artifact_ids = crate::chat::artifacts::input_artifact_ids(arguments)?;
    let mut resolved = arguments.clone();
    if !artifact_ids.is_empty() {
        if artifact_ids.len() > 12 {
            return Err("read accepts at most 12 artifact IDs".into());
        }
        // A known ID is the explicit selection. Do not let unused placeholder
        // paths add files or block it; failed ID resolution never falls back.
        let paths = artifact_ids.iter().map(|id| resolve_id(id).map_err(|error| format!(
            "Could not read artifact {id}: {error}. Use exact IDs returned by tools. To read a disk file instead, pass artifact_ids: [], path: the actual file path, paths: []. Do not invent placeholder IDs or repeat the same failed selection."
        ))).collect::<Result<Vec<_>, _>>()?;
        resolved["path"] = serde_json::json!("");
        resolved["paths"] = serde_json::json!([]);
        if paths.len() == 1 {
            resolved["path"] = serde_json::json!(paths[0]);
        } else {
            resolved["paths"] = serde_json::json!(paths);
        }
    }
    Ok(resolved)
}

fn nonempty_path_arg(arguments: &Value) -> Option<String> {
    arguments
        .get("path")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn read_non_image_paths(
    workspace: &NativeToolWorkspace,
    requested: &[String],
) -> Result<String, String> {
    let mut parts = Vec::with_capacity(requested.len());
    let mut succeeded = 0;
    for raw in requested {
        let args = serde_json::json!({ "path": raw });
        let result: Result<String, String> = (|| {
            if let Ok(path) = crate::native_tools::resolve_tool_read_path(workspace, raw) {
                if path.is_dir() {
                    return crate::native_tools::list_dir(workspace, &args);
                }
                if let Some(hint) = binary_document_read_hint(&path) {
                    return Ok(hint);
                }
            }
            let result = crate::native_tools::read_file(workspace, &args)?;
            Ok(super::registry::read_file_tool_result(result)?.content)
        })();
        match result {
            Ok(content) => {
                succeeded += 1;
                parts.push(content);
            }
            Err(err) => parts.push(format!("{raw}: {err}")),
        }
    }
    let content = parts.join("\n\n");
    if succeeded == 0 {
        return Err(content);
    }
    if succeeded < requested.len() {
        return Ok(format!(
            "Read {succeeded} of {} requested entries; the remaining entries failed.\n\n{content}",
            requested.len()
        ));
    }
    Ok(content)
}

/// PDF/Word/Excel 是二进制文档；read 工具不解析它们，命中时返回引导提示而非 UTF-8 报错。
fn binary_document_read_hint(path: &std::path::Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let kind = match ext.as_str() {
        "pdf" => "PDF",
        "doc" | "docx" => "Word 文档",
        "xls" | "xlsx" | "xlsm" => "Excel 表格",
        _ => return None,
    };
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    Some(format!(
        "{name} 是{kind}，read 工具不解析此类文件。需要读取正文时用 bash 或本机可用的解析工具处理该路径；没有可用工具时如实告诉用户，不要仅凭文件名臆测内容。"
    ))
}

fn call_web_search(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let query = ctx
            .arguments
            .get("query")
            .and_then(|query| query.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if query.is_empty() {
            return Err("web_search query is empty".to_string());
        }
        let retry_attempts = if ctx.settings.retry_enabled {
            ctx.settings.retry_attempts as usize
        } else {
            1
        };
        let image = match ctx
            .arguments
            .get("image_attachment")
            .filter(|value| !value.is_null())
        {
            None => None,
            Some(value) => {
                let name = value.as_str().ok_or("Expected an image attachment name")?;
                let native = ctx
                    .native_ctx
                    .ok_or("Image search requires a conversation")?;
                let allowed = native
                    .run_tools
                    .iter()
                    .find(|tool| tool.id == "native__web_search")
                    .and_then(|tool| {
                        tool.input_schema["properties"]["image_attachment"]["enum"].as_array()
                    })
                    .is_some_and(|images| images.contains(value));
                if !allowed
                    || std::path::Path::new(name)
                        .file_name()
                        .and_then(|n| n.to_str())
                        != Some(name)
                {
                    return Err("Select an image attached to the current message".into());
                }
                Some(crate::chat::attachments::resolve_attachment_file_path(
                    ctx.app,
                    Some(&native.conversation_id),
                    name,
                )?)
            }
        };
        let results = crate::web_search::search_web(
            ctx.state,
            &ctx.settings.lens.web_search,
            &query,
            image.as_deref(),
            retry_attempts,
            Some(ctx.app),
        )
        .await?;
        let raw = serde_json::to_value(&results).unwrap_or(Value::Null);
        // 带上实际使用的搜索服务名，供前端工具卡片显示「Web search · <provider>」。
        let provider = crate::web_search::provider_label(ctx.settings.lens.web_search.provider);
        // 与内置搜索卡同构的富引用列表（title/url 必有；snippet/published_date 尽力而为），
        // 前端据此渲染可点来源目录，并把答案里的 [n] 锚到对应来源。
        let citations: Vec<serde_json::Value> = results
            .iter()
            .map(|result| {
                let snippet = (!result.content.is_empty())
                    .then(|| result.content.chars().take(400).collect::<String>());
                serde_json::json!({
                    "title": result.title,
                    "url": result.url,
                    "snippet": snippet,
                    "published_date": result.published_date,
                })
            })
            .collect();
        Ok(McpToolCallResult {
            content: crate::web_search::format_web_context(&results),
            is_error: false,
            raw,
            artifacts: Vec::new(),
            structured_content: Some(serde_json::json!({
                "type": "third_party_web_search",
                "provider": provider,
                "queries": [query],
                "citations": citations,
            })),
            follow_up_user_messages: Vec::new(),
        })
    })
}

fn call_web_fetch(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let url = ctx
            .arguments
            .get("url")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .unwrap_or_default();
        if url.starts_with("https://") && crate::mcp::registry::web_fetch_configured(ctx.settings) {
            let retry_attempts = if ctx.settings.retry_enabled {
                ctx.settings.retry_attempts as usize
            } else {
                1
            };
            if let Ok(page) = crate::web_search::fetch_web(
                ctx.state,
                &ctx.settings.lens.web_search,
                url,
                retry_attempts,
                Some(ctx.app),
            )
            .await
            {
                if !page.text.trim().is_empty() {
                    return Ok(text_tool_result(crate::web_search::format_web_fetch(&page)));
                }
            }
        }
        let content = crate::native_tools::web_fetch(&ctx.state.http(), ctx.arguments).await?;
        Ok(text_tool_result(content))
    })
}

/// Knowledge-base retrieval (RAG). Embeds the query with each target library's
/// own embedding model, runs a cosine search, merges the hits, and returns
/// passages tagged with `[n]` citation markers plus structured hits for the UI.
fn call_knowledge_search(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    search_knowledge(
        ctx.app,
        ctx.state,
        ctx.settings,
        ctx.native_ctx
            .map(|context| context.conversation_id.as_str()),
        ctx.arguments,
    )
}

pub(crate) fn search_knowledge<'a>(
    app: &'a AppHandle,
    state: &'a AppState,
    settings: &'a Settings,
    conversation_id: Option<&'a str>,
    arguments: &'a Value,
) -> NativeToolFuture<'a> {
    Box::pin(async move {
        use crate::chat::knowledge_base as kb;

        let query = arguments
            .get("query")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if query.is_empty() {
            return Err("knowledge_search query is empty".to_string());
        }
        let default_top_k = (settings.knowledge_base.top_k as usize).clamp(1, 20);
        let top_k = arguments
            .get("top_k")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .filter(|n| *n > 0)
            .unwrap_or(default_top_k)
            .min(20);

        let Some(conversation_id) = conversation_id else {
            return Err("Knowledge search requires a conversation.".to_string());
        };
        let kb_ids = crate::bots::effective_knowledge_base_ids_for_id(app, conversation_id)?;
        if kb_ids.is_empty() {
            return Ok(text_tool_result(
                "No knowledge base is attached to this conversation. Ask the user to attach one before searching.".to_string(),
            ));
        }
        let requested = arguments.get("kb_ids").and_then(Value::as_array);
        let kb_ids = if let Some(requested) = requested.filter(|ids| !ids.is_empty()) {
            if requested.iter().any(|id| {
                id.as_str()
                    .is_none_or(|id| !kb_ids.iter().any(|attached| attached == id))
            }) {
                return Err(
                    "Knowledge search can only use libraries attached to this conversation."
                        .to_string(),
                );
            }
            kb_ids
                .into_iter()
                .filter(|id| {
                    requested
                        .iter()
                        .any(|value| value.as_str() == Some(id.as_str()))
                })
                .collect()
        } else {
            kb_ids
        };

        // Build the retrieval request from settings; the orchestrator owns
        // embed → recall → fuse → rerank → threshold → context select so the
        // Retrieval Test command runs the exact same core.
        let kbcfg = &settings.knowledge_base;
        let (w_vec, w_kw) = if kbcfg.hybrid_enabled {
            (kbcfg.weight_vector, kbcfg.weight_keyword)
        } else {
            (1.0, 0.0)
        };
        let rerank = (!kbcfg.rerank_provider_id.trim().is_empty()
            && !kbcfg.rerank_model.trim().is_empty())
        .then(|| kb::retrieval::RerankConfig {
            provider_id: kbcfg.rerank_provider_id.clone(),
            model: kbcfg.rerank_model.clone(),
        });
        // Over-fetch the candidate pool (independently configurable, D4) so
        // fusion/rerank see beyond the final context size.
        let candidate_k = kbcfg.candidate_k_clamped();
        let req = kb::retrieval::RetrievalRequest {
            query: query.clone(),
            kb_ids,
            candidate_k,
            rerank_top_k: kbcfg.rerank_top_k_clamped(),
            context_top_k: top_k,
            weight_vector: w_vec,
            weight_keyword: w_kw,
            rerank,
            min_score: kbcfg.min_score.clamp(0.0, 1.0),
        };

        let resp = kb::retrieval::retrieve(app, state, settings, &req).await?;
        let warning = resp.warning();
        let all_hits = resp.hits;

        if all_hits.is_empty() {
            if let Some(warning) = warning {
                return Err(warning);
            }
            return Ok(text_tool_result(
                "No relevant passages found in the knowledge base.".to_string(),
            ));
        }

        let mut content = warning.map_or_else(String::new, |message| format!("{message}\n\n"));
        content.push_str(&format!(
            "Found {} relevant passage(s). Cite each using its exact [kb:…] marker.\n\n",
            all_hits.len()
        ));
        let search_id = uuid::Uuid::new_v4().simple().to_string();
        let mut struct_hits = Vec::with_capacity(all_hits.len());
        for (i, h) in all_hits.iter().enumerate() {
            let n = i + 1;
            let src = match &h.chunk.heading_path {
                Some(hp) => format!("{} — {}", h.chunk.doc_name, hp),
                None => h.chunk.doc_name.clone(),
            };
            let citation = format!("kb:{search_id}-{n}");
            content.push_str(&format!("[{citation}] {src}\n{}\n\n", h.chunk.text.trim()));
            struct_hits.push(serde_json::json!({
                "n": n,
                "citation": citation,
                "page": h.chunk.page,
                "kbId": h.kb_id,
                "docId": h.chunk.doc_id,
                "docName": h.chunk.doc_name,
                "headingPath": h.chunk.heading_path,
                "score": h.score,
                "text": h.chunk.text,
            }));
        }
        let payload = serde_json::json!({ "hits": struct_hits });
        Ok(McpToolCallResult {
            content,
            is_error: false,
            raw: payload.clone(),
            artifacts: Vec::new(),
            structured_content: Some(payload),
            follow_up_user_messages: Vec::new(),
        })
    })
}

fn call_automation(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let generation = ctx
            .native_ctx
            .map(|n| (n.conversation_id.as_str(), n.generation));
        crate::automation::tools::dispatch(ctx.app, ctx.arguments, generation).await
    })
}

/// Advisor consultation (executor-advisor pattern). Runs a single-shot chat
/// completion against the model configured in `default_models.advisor` and
/// returns its guidance text. No tools, no recursion. If the advisor model is
/// missing/unusable, returns a tool error (the main loop continues).
fn call_advisor(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let question = ctx
            .arguments
            .get("question")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        if question.is_empty() {
            return Err("advisor requires a non-empty question".to_string());
        }
        let extra_context = ctx
            .arguments
            .get("context")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim();

        // Resolve the advisor model (runtime second gate: the tool list is
        // cached, so the config may have been cleared since listing).
        let Some((provider_id, model)) = ctx.settings.advisor_model() else {
            return Err("No advisor model is configured under Mixer settings.".to_string());
        };
        let Some(provider) = ctx.settings.get_provider(&provider_id).cloned() else {
            return Err("Advisor provider is missing or disabled.".to_string());
        };
        provider.require_authentication(|| "Please log in to the advisor provider.".to_string())?;

        let language = crate::settings::resolve_chat_language(ctx.settings);
        let system = if language.starts_with("zh") {
            "你是一位资深技术顾问，被一个正在执行任务的 AI 助手请来咨询。请针对它的问题给出清晰的诊断、根因分析和可执行的方向性建议；聚焦决策与思路，不要代写完整实现。若信息不足，指出还需要哪些关键信息。"
        } else {
            "You are a senior technical advisor consulted by an AI assistant that is executing a task. Give a clear diagnosis, root-cause analysis, and actionable direction for its question; focus on decisions and approach, do not write the full implementation for it. If information is insufficient, say what key details are missing."
        };
        let user_content = if extra_context.is_empty() {
            question.clone()
        } else {
            format!("{question}\n\n---\nContext:\n{extra_context}")
        };
        let messages = vec![
            serde_json::json!({ "role": "system", "content": system }),
            serde_json::json!({ "role": "user", "content": user_content }),
        ];
        let retry_attempts = if ctx.settings.retry_enabled {
            ctx.settings.retry_attempts as usize
        } else {
            1
        };
        // Model-aware output cap (matching top-level chat). Unlisted models use
        // the Pi-style 16k fallback, including OpenAI-compatible endpoints.
        let max_output_tokens = crate::chat::model_metadata::chat_max_output_tokens_on_wire(
            Some(&provider),
            &model,
            ctx.settings.chat.max_output_tokens,
        );
        let conversation_id = ctx
            .native_ctx
            .map(|nc| nc.conversation_id.clone())
            .unwrap_or_default();
        let message_id = ctx
            .native_ctx
            .and_then(|nc| nc.tool_call_id.clone())
            .unwrap_or_default();

        let output = crate::chat::model::generate_via_stream_collect(
            ctx.state,
            &provider,
            retry_attempts,
            crate::chat::model::generate_request_from_openai_messages(
                &model,
                messages,
                None,
                crate::chat::model::GenerateOptions {
                    thinking_enabled: false,
                    max_tokens: max_output_tokens,
                    ..Default::default()
                },
                "Advisor consultation",
                crate::chat::model::GenerateRequestContext::new(
                    Some(&conversation_id),
                    Some(&message_id),
                ),
            ),
        )
        .await
        .map_err(|err| err.to_string())?;
        let advice = output.text;
        let advice = advice.trim();
        if advice.is_empty() {
            return Err("Advisor returned an empty response.".to_string());
        }
        // Structured content drives the dedicated AdvisorCard in the chat UI
        // (model + question + advice); the text form is the model-facing result.
        let structured = serde_json::json!({
            "type": "advisor",
            "model": model,
            "question": question,
            "advice": advice,
        });
        Ok(McpToolCallResult {
            content: format!("[Advisor · {model}]\n\n{advice}"),
            is_error: false,
            raw: structured.clone(),
            artifacts: Vec::new(),
            structured_content: Some(structured),
            follow_up_user_messages: Vec::new(),
        })
    })
}

fn call_memory_read(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        // Runtime second gate kept on purpose: the tool list is cached, so a
        // user can disable memory between listing and calling.
        if !ctx.settings.chat_memory.enabled {
            return Err("Chat memory is disabled in Settings".to_string());
        }
        crate::chat::memory::tool_read(ctx.app, ctx.arguments)
    })
}

fn call_memory_modify(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        if !ctx.settings.chat_memory.enabled {
            return Err("Chat memory is disabled in Settings".to_string());
        }
        crate::chat::memory::tool_modify(ctx.app, ctx.arguments)
    })
}

fn call_memory_search(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        if !ctx.settings.chat_memory.enabled {
            return Err("Chat memory is disabled in Settings".to_string());
        }
        crate::chat::memory::tool_search(ctx.app, ctx.arguments)
    })
}

fn call_run_command(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let owner = ctx.native_ctx.map(|context| {
            crate::chat::sub_agent::services::owner_for_run(
                &ctx.state.sub_agents,
                &context.conversation_id,
                &context.run_id,
            )
        });
        let workspace_busy_at_start = ctx
            .native_ctx
            .filter(|context| context.depth == 0)
            .map(|context| crate::chat::goal::workspace_busy(ctx.state, &context.conversation_id));
        let (content, mut outcome) = crate::native_tools::run_command_with_outcome(
            ctx.workspace,
            ctx.arguments,
            Some(ctx.state),
            owner.as_deref(),
            ctx.native_ctx
                .map_or(&[], |context| context.vault_environment),
        )
        .await?;
        outcome.workspace_busy_at_start = workspace_busy_at_start;
        shell_tool_result(content, outcome)
    })
}

fn call_bash_output(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        // 无 job_id → 列出本会话所有后台作业（并入原 list_background 工具）。
        let has_job = ctx
            .arguments
            .get("job_id")
            .and_then(|value| value.as_str())
            .map(|id| !id.trim().is_empty())
            .unwrap_or(false);
        let owner = ctx.native_ctx.map(|context| {
            crate::chat::sub_agent::services::owner_for_run(
                &ctx.state.sub_agents,
                &context.conversation_id,
                &context.run_id,
            )
        });
        let conversation_id = owner.as_deref();
        if has_job {
            let (content, outcome) = crate::native_tools::bash_output_with_outcome(
                ctx.state,
                ctx.arguments,
                conversation_id,
            )
            .await?;
            shell_tool_result(content, outcome)
        } else {
            let content =
                crate::native_tools::list_background(ctx.state, ctx.arguments, conversation_id)?;
            Ok(text_tool_result(content))
        }
    })
}

fn call_kill_background(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let owner = ctx.native_ctx.map(|context| {
            crate::chat::sub_agent::services::owner_for_run(
                &ctx.state.sub_agents,
                &context.conversation_id,
                &context.run_id,
            )
        });
        let content =
            crate::native_tools::kill_background(ctx.state, ctx.arguments, owner.as_deref())?;
        Ok(text_tool_result(content))
    })
}

fn call_save_assistant(ctx: NativeCallCtx<'_>) -> NativeToolFuture<'_> {
    Box::pin(async move {
        let content = crate::chat::commands::create_assistant_via_builder(ctx.app, ctx.arguments)?;
        Ok(text_tool_result(content))
    })
}

fn call_voice_gateway<'a>(ctx: NativeCallCtx<'a>, name: &'static str) -> NativeToolFuture<'a> {
    Box::pin(async move {
        let native = ctx
            .native_ctx
            .filter(|context| context.depth == 0)
            .ok_or("Voice orchestration requires a top-level voice conversation")?;
        crate::app_mcp::call_native_voice_gateway(
            ctx.app,
            &native.conversation_id,
            name,
            ctx.arguments,
        )
        .await
        .map(text_tool_result)
    })
}

fn append_skipped_read_notes(content: &mut String, skipped: &[String]) {
    if skipped.is_empty() {
        return;
    }
    if !content.is_empty() {
        content.push_str("\n\n");
    }
    content.push_str(&skipped.join("\n"));
}

fn resolve_requested_read_paths(
    workspace: &NativeToolWorkspace,
    requested: &[String],
) -> (Vec<PathBuf>, bool, Vec<String>) {
    let mut image_paths = Vec::new();
    let mut non_image = false;
    let mut skipped = Vec::new();
    for raw in requested {
        match crate::native_tools::resolve_tool_read_path(workspace, raw) {
            Ok(path) => {
                if !path.is_file() {
                    skipped.push(format!("{raw}: not a readable file"));
                } else if crate::chat::knowledge_base::process::is_image_ext(&path) {
                    image_paths.push(path);
                } else {
                    non_image = true;
                }
            }
            Err(err) => skipped.push(format!("{raw}: {err}")),
        }
    }
    (image_paths, non_image, skipped)
}

fn string_list_argument(arguments: &Value, name: &str) -> Result<Vec<String>, String> {
    let Some(values) = arguments.get(name) else {
        return Ok(Vec::new());
    };
    let values = values
        .as_array()
        .ok_or_else(|| format!("{name} must be an array"))?;
    let mut items = Vec::new();
    for value in values {
        let Some(item) = value
            .as_str()
            .map(str::trim)
            .filter(|item| !item.is_empty())
        else {
            continue;
        };
        if !items.iter().any(|existing| existing == item) {
            items.push(item.to_string());
        }
    }
    Ok(items)
}

fn local_file_artifact(
    workspace: &NativeToolWorkspace,
    path: &str,
) -> Result<ChatToolArtifact, String> {
    let resolved = resolve_tool_read_path(workspace, path)?;
    if !resolved.is_file() {
        return Err(format!("Not a readable file: {path}"));
    }
    build_delivery_artifact_for_path(&resolved)
}

fn call_present_artifacts(
    workspace: &NativeToolWorkspace,
    arguments: &Value,
) -> Result<McpToolCallResult, String> {
    let mode = match arguments.get("mode") {
        None => "prepare",
        Some(Value::String(value)) if value == "prepare" => "prepare",
        Some(Value::String(value)) if value == "preview" => "preview",
        Some(_) => return Err("present_artifacts mode must be prepare or preview".to_string()),
    };
    let encoded = serde_json::to_string(arguments).unwrap_or_default();
    if encoded.chars().count() > PRESENT_ARTIFACTS_ARGUMENTS_MAX_CHARS {
        return Err(
            "present_artifacts arguments are too large. Pass only artifact_ids or paths; never file contents, base64, or data URLs."
                .to_string(),
        );
    }
    let artifact_ids = crate::chat::artifacts::input_artifact_ids(arguments)?;
    let paths = string_list_argument(arguments, "paths")?;
    if artifact_ids.is_empty() && paths.is_empty() {
        return Err("present_artifacts requires artifact_ids or paths".to_string());
    }
    if artifact_ids.len() + paths.len() > 16 {
        return Err("present_artifacts accepts at most 16 files".to_string());
    }
    let (artifact_ids, invalid_ids): (Vec<_>, Vec<_>) = artifact_ids
        .into_iter()
        .partition(|id| crate::chat::artifacts::is_valid_artifact_id(id));
    let invalid_id_notice = if invalid_ids.is_empty() {
        None
    } else {
        Some(format!(
            "Invalid artifact ID(s): {}. Use exact art_ IDs returned by tools. For local files, pass paths and omit artifact_ids or use artifact_ids: []; never invent placeholder IDs.",
            invalid_ids.join(", "),
        ))
    };

    // 模型常把生成图的 artifact 名（generated-image-1.png）当成 path 一起传进来。
    // 单个 path 读不到不能废掉整次调用，否则同一调用里的 artifact_ids 也一起丢，图就不显示了。
    let mut artifacts = Vec::new();
    let mut skipped = Vec::new();
    for path in &paths {
        match local_file_artifact(workspace, path) {
            Ok(artifact) => artifacts.push(artifact),
            Err(err) => skipped.push(err),
        }
    }
    if artifacts.is_empty() && artifact_ids.is_empty() {
        if let Some(notice) = invalid_id_notice {
            skipped.push(notice);
        }
        return Err(skipped.join("; "));
    }
    let caption = arguments
        .get("caption")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let mut structured = serde_json::json!({
        "type": "artifact_presentation",
        "artifactIds": artifact_ids,
        "mode": mode,
    });
    if let Some(caption) = caption {
        structured["caption"] = Value::String(caption);
    }
    // 结果必须如实说清「展示了几个」。此前无条件写 "Selected files will be displayed"
    // 再追加一句 "Skipped ..."，模型收到的是自相矛盾的两句话（说要展示、又说跳过了），
    // 无法判断成没成，于是回空响应把整轮卡死（实测 out=4 tokens，稳定复现）。
    let shown = artifact_ids.len() + artifacts.len();
    let mut content = if mode == "prepare" {
        format!("Prepared {shown} file(s) for final-answer references. No expanded preview was displayed. Place only necessary file references beside their explanation in your final answer.")
    } else if shown == 1 {
        "Displayed 1 file in the response.".to_string()
    } else {
        format!("Displayed {shown} files in the response.")
    };
    if !skipped.is_empty() {
        // 措辞对准模型的真实错误：它把生成文件当本地路径传了。明说下次别再传 paths，
        // 且明确「本次展示未受影响」，避免它以为整体失败而不敢往下说话。
        content.push_str(&format!(
            "\n\nIgnored {} unreadable path(s): {}. \
             Generated files are addressed by artifact_ids only — do not pass them in paths. \
             This did not affect the files listed above.",
            skipped.len(),
            skipped.join("; "),
        ));
    }
    if let Some(notice) = invalid_id_notice {
        content.push_str(&format!(
            "\n\n{notice} These IDs were ignored; the valid files listed above are unaffected."
        ));
    }
    Ok(McpToolCallResult {
        content,
        is_error: false,
        raw: structured.clone(),
        artifacts,
        structured_content: Some(structured),
        follow_up_user_messages: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn native_shell_results_distinguish_launch_from_process_exit() {
        use super::super::registry::call_tool;
        use serde_json::json;

        let directory = tempfile::tempdir().unwrap();
        let mut context = tauri::generate_context!();
        context.config_mut().identifier = directory.path().to_string_lossy().into_owned();
        context.config_mut().app.windows.clear();
        let application = tauri::Builder::default()
            .any_thread()
            .manage(crate::state::test_app_state())
            .build(context)
            .unwrap();
        let app = application.handle();
        tauri::async_runtime::block_on(async {
            let state = app.state::<AppState>();
            let bash = native_run_command_tool();
            let output = native_bash_output_tool();
            let direct = call_tool(
                app,
                &state,
                &bash,
                json!({"command":"echo KIVIO_FG_STATUS", "cwd":directory.path()}),
                None,
                None,
            )
            .await
            .unwrap();
            assert!(direct.content.contains("KIVIO_FG_STATUS"));
            assert_eq!(
                direct.structured_content,
                Some(json!({"status":"exited","code":0})),
            );
            let projected = crate::chat::tool_output::from_mcp(&bash, direct).unwrap();
            assert!(projected.content.contains("exit_code: 0"));
            assert_eq!(
                projected.structured_content,
                Some(json!({"status":"exited","code":0})),
            );

            for code in [0, 7] {
                let started = call_tool(
                    app,
                    &state,
                    &bash,
                    json!({
                        "command":format!("exit {code}"), "cwd":directory.path(), "background":true
                    }),
                    None,
                    None,
                )
                .await
                .unwrap();
                let started = started.structured_content.unwrap();
                let job_id = started["job_id"].as_str().unwrap();
                assert_eq!(started, json!({"status":"running","job_id":job_id}));
                let finished = call_tool(
                    app,
                    &state,
                    &output,
                    json!({"job_id":job_id,"wait_ms":5000}),
                    None,
                    None,
                )
                .await
                .unwrap();
                assert!(finished.content.contains(&format!("exit_code: {code}")));
                assert_eq!(
                    finished.structured_content,
                    Some(json!({"status":"exited","code":code,"job_id":job_id})),
                );
            }
            let jobs = call_tool(app, &state, &output, json!({}), None, None)
                .await
                .unwrap();
            assert!(jobs.structured_content.is_none());
            state.background_commands_handle().kill_all();
        });
    }

    #[test]
    fn adr_0008_load_modes_are_explicit() {
        let essential = [
            "web_search",
            "web_fetch",
            "read",
            "grep",
            "glob",
            "write",
            "edit",
            "bash",
            "save_assistant",
            "tool_search",
            "tool_call",
            "present_artifacts",
            "save_plan",
            "todo_write",
            "get_goal",
            "initialize_goal_criteria",
            "report_goal_progress",
            "goal_complete",
            "goal_blocked",
            "goal_wait",
            "ask_user",
            "task",
            "wait",
        ];
        let on_demand = [
            "knowledge_search",
            "automation",
            "advisor",
            "ls",
            "bash_output",
            "kill_background",
            "html_render",
            "html_preview",
            "kivio_inspect",
            "kivio_configure",
            "memory_read",
            "memory_modify",
            "memory_search",
            "schedule",
            "eval",
            "orchestrator_capabilities",
            "delegate_task",
            "create_threads",
            "task_status",
            "task_cancel",
            "kivio_thread_list",
            "kivio_thread_read",
            "kivio_thread_send",
            "kivio_thread_wait",
            "kivio_thread_interrupt",
            "kivio_pending_request",
            "kivio_submit_output",
            "bot_items",
            "bot_memory_forget",
            "bot_send",
        ];
        assert_eq!(NATIVE_TOOLS.len(), essential.len() + on_demand.len());
        for (mode, names) in [
            (ToolLoadMode::Essential, essential.as_slice()),
            (ToolLoadMode::OnDemand, on_demand.as_slice()),
        ] {
            for name in names {
                assert_eq!(find_entry(name).unwrap().load_mode, mode, "{name}");
            }
        }
        assert_eq!(ToolLoadMode::default(), ToolLoadMode::OnDemand);
    }

    #[test]
    fn tool_policies_preserve_native_lifetimes_and_task_validation() {
        for name in [
            "bash",
            "task",
            "wait",
            "delegate_task",
            "create_threads",
            "kivio_thread_wait",
        ] {
            let tool = (find_entry(name).unwrap().def)();
            assert_eq!(
                tool.timeout_policy()
                    .milliseconds(1, &serde_json::json!({})),
                None,
                "{name}"
            );
        }
        let bash_output = native_bash_output_tool();
        assert_eq!(
            bash_output
                .timeout_policy()
                .milliseconds(1, &serde_json::json!({})),
            Some(crate::native_tools::DEFAULT_BASH_OUTPUT_WAIT_MS)
        );
        assert_eq!(
            bash_output
                .timeout_policy()
                .milliseconds(1, &serde_json::json!({"wait_ms": u64::MAX})),
            Some(crate::settings::CHAT_TOOL_MAX_TIMEOUT_MS)
        );
        let automation = native_automation_tool();
        assert_eq!(
            automation.timeout_policy().milliseconds(
                60_000,
                &serde_json::json!({"action":"run", "timeout_seconds": 120})
            ),
            Some(125_000)
        );
        for entry in NATIVE_TOOLS {
            let tool = (entry.def)();
            assert_eq!(
                tool.argument_policy() == ArgumentPolicy::ToolAfterApproval,
                entry.name == "task",
                "{}",
                entry.name
            );
            assert_eq!(tool.parallel_safe(), entry.parallel_safe, "{}", entry.name);
        }
    }

    #[test]
    fn native_html_tools_share_mcp_schemas_and_guides() {
        let mcp = crate::html_render::tool_definitions();
        for native in [native_html_render_tool(), native_html_preview_tool()] {
            let shared = mcp.iter().find(|item| item["name"] == native.name).unwrap();
            assert_eq!(native.input_schema, shared["inputSchema"]);
            assert_eq!(native.description, shared["description"].as_str().unwrap());
            assert!(find_entry(&native.name).unwrap().bypasses_approval);
        }
    }

    #[test]
    fn html_results_preserve_reference_and_use_mcp_image_artifacts() {
        let reference = serde_json::json!({
            "type": "html_render", "attachmentId": "htmlrender-a", "title": "Chart", "height": 480
        });
        let render = html_tool_result(crate::html_render::HtmlToolResult {
            text: "Rendered".into(),
            structured: Some(reference.clone()),
            image_png_base64: None,
        });
        assert_eq!(render.structured_content, Some(reference));
        assert!(render.artifacts.is_empty());
        let preview = html_tool_result(crate::html_render::HtmlToolResult {
            text: "Preview".into(),
            structured: None,
            image_png_base64: Some("aGVsbG8=".into()),
        });
        assert_eq!(preview.artifacts.len(), 1);
        assert_eq!(
            preview.artifacts[0].data_url,
            "data:image/png;base64,aGVsbG8="
        );
        assert_eq!(preview.artifacts[0].mime_type, "image/png");
        assert!(preview.structured_content.is_none());
    }

    #[test]
    fn binary_document_read_hint_routes_by_extension() {
        use std::path::Path;
        assert!(binary_document_read_hint(Path::new("/a/report.pdf"))
            .unwrap()
            .contains("PDF"));
        assert!(binary_document_read_hint(Path::new("/a/notes.docx"))
            .unwrap()
            .contains("Word 文档"));
        // Case-insensitive on extension.
        assert!(binary_document_read_hint(Path::new("/a/sheet.XLSX"))
            .unwrap()
            .contains("Excel 表格"));
        // Text and image files are NOT routed to the document-skill hint.
        assert!(binary_document_read_hint(Path::new("/a/readme.txt")).is_none());
        assert!(binary_document_read_hint(Path::new("/a/shot.png")).is_none());
    }

    #[test]
    fn read_artifact_selection_ignores_placeholder_paths() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("actual.png");
        image::RgbaImage::new(2, 2).save(&image).unwrap();
        let args = serde_json::json!({
            "artifact_ids": ["art_existing"], "path": "", "paths": ["dummy"],
            "offset": 0, "limit": 0, "overview": false
        });
        let resolved = resolve_read_arguments(&args, |id| {
            assert_eq!(id, "art_existing");
            Ok(image.to_string_lossy().into_owned())
        })
        .expect("known artifact must be readable even when an unused path is filled");
        let (images, non_image, skipped) = resolve_requested_read_paths(
            &NativeToolWorkspace::standalone(),
            &[nonempty_path_arg(&resolved).unwrap()],
        );
        assert_eq!(images.len(), 1);
        assert!(!non_image);
        assert!(skipped.is_empty());
        assert_eq!(resolved["paths"], serde_json::json!([]));
        assert_eq!(image::open(&images[0]).unwrap().width(), 2);
    }

    #[test]
    fn read_source_selection_keeps_disk_reads_and_rejects_unknown_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.txt");
        std::fs::write(&path, "selected local file").unwrap();
        let args = serde_json::json!({"artifact_ids": ["", " "], "path": path, "paths": []});
        let resolved =
            resolve_read_arguments(&args, |_| panic!("blank IDs must not resolve")).unwrap();
        assert!(
            crate::native_tools::read_file(&NativeToolWorkspace::standalone(), &resolved)
                .unwrap()
                .content
                .contains("selected local file")
        );
        let error = resolve_read_arguments(
            &serde_json::json!({
                "artifact_ids": ["art_missing"], "path": path, "paths": []
            }),
            |_| Err("Unknown artifact".into()),
        )
        .unwrap_err();
        assert!(error.contains("Unknown artifact"));
        assert!(error.contains("artifact_ids: []"));
    }

    #[test]
    fn read_multiple_ids_clear_both_path_fields_and_preserve_order() {
        let mut calls = Vec::new();
        let result = resolve_read_arguments(
            &serde_json::json!({
                "artifact_ids": [" art_a ", "", "art_b", "art_a"],
                "path": "unused.png", "paths": ["dummy"], "overview": true
            }),
            |id| {
                calls.push(id.to_string());
                Ok(format!("{id}.png"))
            },
        )
        .unwrap();
        assert_eq!(calls, vec!["art_a", "art_b"]);
        assert_eq!(result["path"], "");
        assert_eq!(
            result["paths"],
            serde_json::json!(["art_a.png", "art_b.png"])
        );
        assert_eq!(result["overview"], true);
    }

    #[test]
    fn empty_path_fields_do_not_count_as_explicit_paths() {
        assert!(nonempty_path_arg(&serde_json::json!({})).is_none());
        assert!(nonempty_path_arg(&serde_json::json!({ "path": "" })).is_none());
        assert!(nonempty_path_arg(&serde_json::json!({ "path": "   " })).is_none());
        assert_eq!(
            nonempty_path_arg(&serde_json::json!({ "path": "a.txt" })).as_deref(),
            Some("a.txt")
        );
    }

    #[test]
    fn tool_contract_batch_read_reports_total_failure() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = NativeToolWorkspace::conversation(dir.path().to_path_buf());
        let error = read_non_image_paths(
            &workspace,
            &["missing-a.png".into(), "missing-b.png".into()],
        )
        .expect_err("zero readable files must not become a successful read");
        assert!(error.contains("missing-a.png"));
        assert!(error.contains("missing-b.png"));
    }

    #[test]
    fn read_non_image_paths_joins_each_file() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, "alpha").unwrap();
        std::fs::write(&b, "beta").unwrap();
        let workspace = NativeToolWorkspace::conversation(dir.path().to_path_buf());
        let body = read_non_image_paths(
            &workspace,
            &[
                a.to_string_lossy().into_owned(),
                b.to_string_lossy().into_owned(),
            ],
        )
        .unwrap();
        assert!(body.contains("alpha"), "{body}");
        assert!(body.contains("beta"), "{body}");
        let missing = dir.path().join("missing.txt");
        let with_gap = read_non_image_paths(
            &workspace,
            &[
                a.to_string_lossy().into_owned(),
                missing.to_string_lossy().into_owned(),
            ],
        )
        .unwrap();
        assert!(with_gap.contains("alpha"), "{with_gap}");
        assert!(with_gap.contains("missing.txt"), "{with_gap}");
        assert!(
            with_gap.contains("Read 1 of 2 requested entries"),
            "{with_gap}"
        );
    }

    #[test]
    fn resolve_requested_read_paths_reports_unreadable_entries() {
        let workspace = NativeToolWorkspace::standalone();
        let (images, non_image, skipped) = resolve_requested_read_paths(
            &workspace,
            &[
                "kivio-missing-read-test-7e2c9a1b.png".to_string(),
                "kivio-missing-read-test-7e2c9a1b.jpg".to_string(),
            ],
        );
        assert!(images.is_empty());
        assert!(!non_image);
        assert_eq!(skipped.len(), 2);
        assert!(
            skipped[0].contains("kivio-missing-read-test-7e2c9a1b.png"),
            "{skipped:?}"
        );
        assert!(
            skipped[1].contains("kivio-missing-read-test-7e2c9a1b.jpg"),
            "{skipped:?}"
        );

        let mut content = "已读取 1 张图片".to_string();
        append_skipped_read_notes(&mut content, &skipped);
        assert!(content.contains("kivio-missing-read-test-7e2c9a1b.png"));
        assert!(content.contains("已读取 1 张图片"));
    }

    const EXPECTED_ORDER: &[&str] = &[
        "web_search",
        "web_fetch",
        "knowledge_search",
        "automation",
        "advisor",
        "read",
        "ls",
        "grep",
        "glob",
        "write",
        "edit",
        "bash",
        "bash_output",
        "kill_background",
        "save_assistant",
        "tool_search",
        "tool_call",
        "present_artifacts",
        "html_render",
        "html_preview",
        "kivio_inspect",
        "kivio_configure",
        "memory_read",
        "memory_modify",
        "memory_search",
        "save_plan",
        "todo_write",
        "get_goal",
        "initialize_goal_criteria",
        "report_goal_progress",
        "goal_complete",
        "goal_blocked",
        "goal_wait",
        "schedule",
        "ask_user",
        "task",
        "eval",
        "wait",
        "orchestrator_capabilities",
        "delegate_task",
        "create_threads",
        "task_status",
        "task_cancel",
        "kivio_thread_list",
        "kivio_thread_read",
        "kivio_thread_send",
        "kivio_thread_wait",
        "kivio_thread_interrupt",
        "kivio_pending_request",
        "kivio_submit_output",
        "bot_items",
        "bot_memory_forget",
        "bot_send",
    ];

    #[test]
    fn registry_order_and_names_match_exposure_order() {
        let names: Vec<&str> = NATIVE_TOOLS.iter().map(|entry| entry.name).collect();
        assert_eq!(names, EXPECTED_ORDER);
    }

    #[test]
    fn registry_defs_match_entry_names() {
        for entry in NATIVE_TOOLS {
            let def = (entry.def)();
            assert_eq!(def.name, entry.name, "def() name must equal entry name");
            assert_eq!(def.source, "native");
        }
    }

    #[test]
    fn parallel_safe_set_matches_registry_contract() {
        let parallel: Vec<&str> = NATIVE_TOOLS
            .iter()
            .filter(|entry| entry.parallel_safe)
            .map(|entry| entry.name)
            .collect();
        assert_eq!(
            parallel,
            [
                "web_search",
                "web_fetch",
                "knowledge_search",
                "advisor",
                "read",
                "ls",
                "grep",
                "glob",
                "bash_output",
                "task",
                "orchestrator_capabilities",
                "delegate_task",
                "task_status",
                "kivio_thread_list",
                "kivio_thread_read",
            ],
            "parallel-safe set is intentionally narrow; task submissions are independent"
        );
    }

    #[test]
    fn approval_bypass_set_matches_registry_contract() {
        let bypass: Vec<&str> = NATIVE_TOOLS
            .iter()
            .filter(|entry| entry.bypasses_approval)
            .map(|entry| entry.name)
            .collect();
        assert_eq!(
            bypass,
            [
                "advisor",
                "tool_search",
                "tool_call",
                "present_artifacts",
                "html_render",
                "html_preview",
                "memory_read",
                "memory_modify",
                "memory_search",
                "save_plan",
                "todo_write",
                "get_goal",
                "initialize_goal_criteria",
                "report_goal_progress",
                "goal_complete",
                "goal_blocked",
                "goal_wait",
                "schedule",
                "ask_user",
                "wait",
                "task_status",
                "kivio_thread_wait",
                "kivio_pending_request",
                "kivio_submit_output",
                "bot_items",
                "bot_memory_forget",
                "bot_send",
            ]
        );
    }

    #[test]
    fn read_only_set_matches_registry_contract() {
        let read_only: Vec<&str> = NATIVE_TOOLS
            .iter()
            .filter(|entry| entry.read_only)
            .map(|entry| entry.name)
            .collect();
        assert_eq!(
            read_only,
            [
                "web_search",
                "web_fetch",
                "knowledge_search",
                "advisor",
                "read",
                "ls",
                "grep",
                "glob",
                "bash_output",
                "tool_search",
                "present_artifacts",
                "html_render",
                "html_preview",
                "kivio_inspect",
                "memory_read",
                "memory_search",
                "get_goal",
                "wait",
                "orchestrator_capabilities",
                "task_status",
                "kivio_thread_list",
                "kivio_thread_read",
                "kivio_thread_wait",
            ],
            "memory_read/memory_search are read-only but deliberately not parallel-safe"
        );
    }

    #[test]
    fn conversation_tools_are_never_listed_via_builtin_exposure() {
        let native = crate::settings::ChatNativeToolsConfig {
            web_search: true,
            web_fetch: true,
            skill_runtime: true,
            read_file: true,
            write_file: true,
            edit_file: true,
            run_command: true,
            knowledge_search: true,
            automation: true,
            scheduled_tasks: true,
            working_directory: String::new(),
            workspace_roots: Vec::new(),
        };
        for entry in NATIVE_TOOLS {
            if !matches!(entry.name, "html_render" | "html_preview")
                && matches!(
                    entry.call,
                    NativeToolCall::Conversation(_)
                        | NativeToolCall::HostMediated
                        | NativeToolCall::SubAgent(_)
                )
            {
                assert!(
                    !(entry.enabled)(&native, true, true),
                    "{} must be appended via chat/commands.rs, not listed here",
                    entry.name
                );
            }
        }
    }

    #[test]
    fn voice_orchestration_tools_are_brain_only_and_bypass_approval() {
        let native = ChatNativeToolsConfig::default();
        for name in ["tool_search", "tool_call"] {
            let entry = find_entry(name).unwrap();
            assert!(!(entry.enabled)(&native, true, true), "{name}");
            assert!(!(entry.enabled)(&native, false, false), "{name}");
            assert!(entry.bypasses_approval, "{name}");
            assert!(!entry.requires_session_consent, "{name}");
            assert!(matches!(entry.call, NativeToolCall::Async(_)), "{name}");
        }
    }

    /// Exposure-surface snapshot: for fixed settings combinations, the exact
    /// ordered tool-name list returned by `list_native_builtin_tool_defs`
    /// must stay frozen. This is the primary regression guard for the
    /// registry refactor.
    #[test]
    fn builtin_exposure_snapshot_per_settings_combination() {
        use crate::mcp::types::list_native_builtin_tool_defs;
        use crate::settings::ChatNativeToolsConfig;

        fn names(
            native: &ChatNativeToolsConfig,
            web_search_configured: bool,
            memory_enabled: bool,
        ) -> Vec<String> {
            list_native_builtin_tool_defs(native, web_search_configured, memory_enabled)
                .into_iter()
                .map(|tool| tool.name)
                .collect()
        }

        let off = ChatNativeToolsConfig {
            web_search: false,
            web_fetch: false,
            skill_runtime: false,
            read_file: false,
            write_file: false,
            edit_file: false,
            run_command: false,
            knowledge_search: false,
            automation: false,
            scheduled_tasks: false,
            working_directory: String::new(),
            workspace_roots: Vec::new(),
        };
        assert_eq!(
            names(&off, true, false),
            ["present_artifacts", "html_render", "html_preview"]
        );

        // web_search requires both the toggle and a configured provider key.
        let mut search_only = off.clone();
        search_only.web_search = true;
        assert_eq!(
            names(&search_only, false, false),
            ["present_artifacts", "html_render", "html_preview"]
        );
        assert_eq!(
            names(&search_only, true, false),
            [
                "web_search",
                "present_artifacts",
                "html_render",
                "html_preview"
            ]
        );

        // read_file gate exposes the whole read-side group, in order.
        let mut read_only = off.clone();
        read_only.read_file = true;
        assert_eq!(
            names(&read_only, false, false),
            [
                "read",
                "grep",
                "glob",
                "present_artifacts",
                "html_render",
                "html_preview",
                "kivio_inspect"
            ]
        );

        // The write gate exposes the whole-file write tool only. File cards are
        // a path-driven workbench behavior, not a separate delivery tool.
        let mut write_only = off.clone();
        write_only.write_file = true;
        assert_eq!(
            names(&write_only, false, false),
            ["write", "present_artifacts", "html_render", "html_preview"]
        );

        let mut automation_only = off.clone();
        automation_only.automation = true;
        assert_eq!(
            names(&automation_only, false, false),
            [
                "automation",
                "present_artifacts",
                "html_render",
                "html_preview",
            ]
        );

        // memory gate is independent of native toggles.
        assert_eq!(
            names(&off, false, true),
            [
                "present_artifacts",
                "html_render",
                "html_preview",
                "memory_read",
                "memory_modify",
                "memory_search",
            ]
        );

        // Everything on: full ordered surface.
        let all = ChatNativeToolsConfig {
            web_search: true,
            web_fetch: true,
            skill_runtime: true,
            read_file: true,
            write_file: true,
            edit_file: true,
            run_command: true,
            knowledge_search: true,
            automation: true,
            scheduled_tasks: true,
            working_directory: String::new(),
            workspace_roots: Vec::new(),
        };
        assert_eq!(
            names(&all, true, true),
            [
                "web_search",
                "web_fetch",
                "knowledge_search",
                "automation",
                "read",
                "grep",
                "glob",
                "write",
                "edit",
                "bash",
                "bash_output",
                "kill_background",
                "present_artifacts",
                "html_render",
                "html_preview",
                "kivio_inspect",
                "kivio_configure",
                "memory_read",
                "memory_modify",
                "memory_search",
            ]
        );
    }
    #[test]
    fn present_artifacts_keeps_local_image_when_model_adds_dummy_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.png");
        image::RgbaImage::new(2, 2).save(&path).unwrap();
        let result = call_present_artifacts(
            &NativeToolWorkspace::standalone(),
            &serde_json::json!({
                "artifact_ids": ["dummy"], "paths": [path], "mode": "prepare", "caption": ""
            }),
        )
        .expect("valid local image must remain usable");
        assert_eq!(result.artifacts.len(), 1);
        assert_eq!(
            result.structured_content.as_ref().unwrap()["artifactIds"],
            serde_json::json!([])
        );
        assert!(
            result.content.contains("Prepared 1 file"),
            "{}",
            result.content
        );
        assert!(result.content.contains("dummy"));
    }

    #[test]
    fn present_artifacts_reports_invalid_ids_and_retains_valid_selection() {
        let workspace = NativeToolWorkspace::standalone();
        for mode in ["prepare", "preview"] {
            let result = call_present_artifacts(
                &workspace,
                &serde_json::json!({
                    "artifact_ids": ["dummy", "art_existing"], "paths": [], "mode": mode
                }),
            )
            .unwrap();
            assert_eq!(
                result.structured_content.unwrap()["artifactIds"],
                serde_json::json!(["art_existing"])
            );
            assert!(result.content.contains("1 file"));
            assert!(result.content.contains("dummy"));
        }
        let error = call_present_artifacts(
            &workspace,
            &serde_json::json!({
                "artifact_ids": ["dummy"], "paths": []
            }),
        )
        .unwrap_err();
        assert!(error.contains("artifact_ids: []"), "{error}");
        assert!(!error.contains("Prepared"));
        assert!(call_present_artifacts(
            &workspace,
            &serde_json::json!({
                "artifact_ids": [], "paths": []
            })
        )
        .is_err());
    }

    #[test]
    fn present_artifacts_returns_deduplicated_structured_ids() {
        let workspace = NativeToolWorkspace::standalone();
        let result = call_present_artifacts(
            &workspace,
            &serde_json::json!({
                "artifact_ids": ["art_a", "art_a", "art_b"],
                "caption": "Preview"
            }),
        )
        .expect("presentation result");
        assert_eq!(
            result.structured_content,
            Some(serde_json::json!({
                "type": "artifact_presentation",
                "artifactIds": ["art_a", "art_b"],
                "mode": "prepare",
                "caption": "Preview"
            }))
        );
        assert!(result.artifacts.is_empty());
    }

    #[test]
    fn present_artifacts_keeps_ids_when_a_path_is_unreadable() {
        // 模型把生成图的 artifact 名当 path 传进来时，artifact_ids 仍须生效。
        let workspace = NativeToolWorkspace::standalone();
        let result = call_present_artifacts(
            &workspace,
            &serde_json::json!({
                "artifact_ids": ["art_a"],
                "paths": ["generated-image-1.png"]
            }),
        )
        .expect("presentation survives an unreadable path");
        assert!(result.artifacts.is_empty());
        assert_eq!(
            result.structured_content.as_ref().unwrap()["artifactIds"],
            serde_json::json!(["art_a"])
        );
        assert!(result.content.contains("generated-image-1.png"));

        // 回给模型的文本必须自洽：明说展示了 1 个，且声明本次展示未受影响。
        // 此前是无条件的 "Selected files will be displayed" + "Skipped ..."，两句矛盾，
        // 模型判断不出成没成而回空响应，整轮卡死（实测 out=4 tokens，稳定复现）。
        assert!(
            result.content.contains("Prepared 1 file"),
            "must state how many were shown, got: {}",
            result.content
        );
        assert!(
            result.content.contains("did not affect"),
            "must tell the model the presentation still succeeded, got: {}",
            result.content
        );
        assert!(
            !result.content.contains("will be displayed"),
            "must not promise a future display alongside a skip notice"
        );
        // 顺带引导模型别再拿生成文件当 path 传。
        assert!(result.content.contains("artifact_ids"));

        // 全部无效时仍报错。
        assert!(call_present_artifacts(
            &workspace,
            &serde_json::json!({ "paths": ["generated-image-1.png"] })
        )
        .is_err());
    }

    #[test]
    fn present_artifacts_reports_plural_and_stays_clean_without_skips() {
        let workspace = NativeToolWorkspace::standalone();
        let result = call_present_artifacts(
            &workspace,
            &serde_json::json!({ "artifact_ids": ["art_a", "art_b"], "mode": "preview" }),
        )
        .expect("presentation result");
        assert!(
            result.content.contains("Displayed 2 files"),
            "got: {}",
            result.content
        );
        // 没有跳过项时不该出现任何「忽略/未受影响」的噪音。
        assert!(!result.content.contains("Ignored"));
        assert!(!result.content.contains("did not affect"));
    }

    #[test]
    fn present_artifacts_loads_existing_local_file() {
        let path = std::env::temp_dir().join(format!(
            "kivio-present-artifact-{}.txt",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::write(&path, b"hello").expect("write test file");
        let workspace = NativeToolWorkspace::standalone();
        let result = call_present_artifacts(
            &workspace,
            &serde_json::json!({ "paths": [path.to_string_lossy()] }),
        )
        .expect("presentation result");
        std::fs::remove_file(&path).ok();

        assert_eq!(result.artifacts.len(), 1);
        assert_eq!(
            result.artifacts[0].name,
            path.file_name().unwrap().to_string_lossy()
        );
        assert_eq!(result.artifacts[0].mime_type, "text/plain");
        assert!(result.artifacts[0].path.as_deref().is_some_and(
            |value| value.ends_with(path.file_name().unwrap().to_string_lossy().as_ref())
        ));
        assert_eq!(
            result.structured_content,
            Some(serde_json::json!({
                "type": "artifact_presentation",
                "artifactIds": [],
                "mode": "prepare"
            }))
        );
    }

    #[test]
    fn present_artifacts_rejects_oversized_payload() {
        let workspace = NativeToolWorkspace::standalone();
        let err = call_present_artifacts(
            &workspace,
            &serde_json::json!({
                "artifact_ids": ["art_a"],
                "caption": "x".repeat(PRESENT_ARTIFACTS_ARGUMENTS_MAX_CHARS),
            }),
        )
        .expect_err("oversized payload");
        assert!(err.contains("too large"), "{err}");
    }

    #[test]
    fn present_artifacts_rejects_unknown_display_modes() {
        let workspace = NativeToolWorkspace::standalone();
        for mode in [serde_json::json!("unknown"), serde_json::json!(42)] {
            assert!(call_present_artifacts(
                &workspace,
                &serde_json::json!({
                    "artifact_ids": ["art_a"], "mode": mode
                })
            )
            .unwrap_err()
            .contains("mode"));
        }
    }
}
