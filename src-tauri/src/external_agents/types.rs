use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::model::ModelUsage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamFormat {
    ClaudeStreamJson,
    #[serde(alias = "antigravity_stream_json")]
    AntigravityAcp,
    PiRpc,
    AcpJsonRpc,
    CodexAppServer,
    /// DeepSeek Harness (`dsh`) SDK JSON-RPC over stdio —— `@deepseek-ai/dsh-sdk-jsonrpc-server`。
    ///
    /// 与 ACP 那条（`dsh-acp`）刻意不同源：dsh 的 ACP 桥是 automation-only，只发
    /// committed 的 `agent_message_chunk`（本机实测：无 token 级 delta、无 reasoning、
    /// 无 tool call，`session/load` 直接 `-32601`），接进来工具卡和思考块全是空的。
    /// 这条 SDK 线反过来把**整条会话事件流**（`assistant/chunk` 的 text-delta /
    /// reasoning-delta / usage、`tool/call`、`tool/result`、`turn/end`）原样推过来。
    DshJsonRpc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptInputFormat {
    Text,
    StreamJson,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelProbeStrategy {
    Acp,
    AntigravityAcp,
    OpenCodeThenAcp,
    ClaudeInit,
    CodexAppServer,
    DshSettings,
    PiRpc,
}

/// Agent-owned policy for augmenting a model probe with the CLI's persisted current selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentConfigStrategy {
    None,
    Claude,
    Codex,
    Kimi,
    Pi,
}

/// Agent-owned adapter selection for provider environment/config materialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderProfileStrategy {
    Environment,
    Claude,
    Codex,
    OpenCode,
    Pi,
    Grok,
    Kimi,
    Dsh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStrategy {
    None,
    Command(&'static [&'static str]),
    ManagedPackage {
        package: &'static str,
        brew_formula: &'static str,
    },
    KimiManaged {
        package: &'static str,
        brew_formula: &'static str,
    },
    NpmPackageMigration {
        previous_package: &'static str,
        brew_formula: &'static str,
        previous_brew_formula: &'static str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatestVersionStrategy {
    Registry,
    AntigravityRelease,
    HermesRelease,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostInstallStrategy {
    None,
    VerifyVersion,
    DshProfile,
}

/// Installation metadata belongs to the agent definition, not to the installer dispatcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentInstallSpec {
    pub npm_package: Option<&'static str>,
    pub npm_install_args: &'static [&'static str],
    pub pypi_package: Option<&'static str>,
    pub script_unix: Option<&'static str>,
    pub script_windows: Option<&'static str>,
    pub update: UpdateStrategy,
    pub latest_version: LatestVersionStrategy,
    pub docs: &'static str,
    pub config_dir: Option<&'static str>,
    pub config_dir_env: Option<&'static str>,
    pub requires_pnpm: bool,
    pub post_install: PostInstallStrategy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistorySourceStrategy {
    None,
    ClaudeJsonl,
    CodexRollout,
    GrokDirectory,
    PiJsonl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryTitleStrategy {
    None,
    Claude,
    Grok,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportDiscoveryStrategy {
    None,
    FileHistory,
    Acp { replays_history: bool },
    Antigravity,
    Dsh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentImportPolicy {
    pub discovery: ImportDiscoveryStrategy,
    pub history_source: HistorySourceStrategy,
    pub history_title: HistoryTitleStrategy,
}

impl AgentImportPolicy {
    pub const NONE: Self = Self {
        discovery: ImportDiscoveryStrategy::None,
        history_source: HistorySourceStrategy::None,
        history_title: HistoryTitleStrategy::None,
    };

    pub const fn acp(replays_history: bool) -> Self {
        Self {
            discovery: ImportDiscoveryStrategy::Acp { replays_history },
            ..Self::NONE
        }
    }

    pub fn history_support(self) -> CapabilitySupport {
        match self.discovery {
            ImportDiscoveryStrategy::None => CapabilitySupport::Unavailable,
            ImportDiscoveryStrategy::Acp {
                replays_history: false,
            } => CapabilitySupport::Fallback,
            ImportDiscoveryStrategy::FileHistory
            | ImportDiscoveryStrategy::Antigravity
            | ImportDiscoveryStrategy::Dsh
            | ImportDiscoveryStrategy::Acp {
                replays_history: true,
            } => CapabilitySupport::Native,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewindStrategy {
    Replay,
    ClaudeTranscript,
    CodexRevert,
    PiFork,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountProtocol {
    ClaudeControl,
    CodexAppServer,
    GrokBilling,
    KimiWeb,
    AntigravityUsage,
}

#[derive(Debug, Clone, Copy)]
pub struct AccountProbe {
    pub args: &'static [&'static str],
    pub protocol: AccountProtocol,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdditionalDirsStrategy {
    ConversationOnly,
    Effective,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelSelectionStrategy {
    Direct,
    ClaudeWire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegenerateStrategy {
    None,
    PiRpc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalStrategy {
    Default,
    GrokAlwaysApprove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryStrategy {
    RetryFresh,
    NeverReplay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentRunPolicy {
    pub chat_mcp_questions: bool,
    pub additional_dirs: AdditionalDirsStrategy,
    pub model_selection: ModelSelectionStrategy,
    pub regenerate: RegenerateStrategy,
    pub approval: ApprovalStrategy,
    pub retry: RetryStrategy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeProviderStrategy {
    None,
    DshSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextWindowStrategy {
    Generic,
    Claude,
    Kimi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageFallbackStrategy {
    None,
    KimiWireLog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentAuthRecovery {
    Generic,
    LoginCommand(&'static str),
    SettingsApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentErrorDetailStrategy {
    Generic,
    CodexAppServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentErrorPolicy {
    pub auth_recovery: AgentAuthRecovery,
    pub detail: AgentErrorDetailStrategy,
}

impl AgentErrorPolicy {
    pub const GENERIC: Self = Self {
        auth_recovery: AgentAuthRecovery::Generic,
        detail: AgentErrorDetailStrategy::Generic,
    };

    pub const SETTINGS_API_KEY: Self = Self {
        auth_recovery: AgentAuthRecovery::SettingsApiKey,
        detail: AgentErrorDetailStrategy::Generic,
    };

    pub const fn login(command: &'static str) -> Self {
        Self {
            auth_recovery: AgentAuthRecovery::LoginCommand(command),
            detail: AgentErrorDetailStrategy::Generic,
        }
    }

    pub const fn login_with_detail(
        command: &'static str,
        detail: AgentErrorDetailStrategy,
    ) -> Self {
        Self {
            auth_recovery: AgentAuthRecovery::LoginCommand(command),
            detail,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentHomeStrategy {
    None,
    /// When the CLI is reached through WSL, point it at the Windows user's
    /// existing Codex home so native sessions remain visible on both sides.
    WslSharedCodexHome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentLaunchPolicy {
    pub home: AgentHomeStrategy,
}

impl AgentLaunchPolicy {
    pub const DEFAULT: Self = Self {
        home: AgentHomeStrategy::None,
    };

    pub const WSL_SHARED_CODEX_HOME: Self = Self {
        home: AgentHomeStrategy::WslSharedCodexHome,
    };
}

impl AgentRunPolicy {
    pub const STANDARD: Self = Self {
        chat_mcp_questions: false,
        additional_dirs: AdditionalDirsStrategy::ConversationOnly,
        model_selection: ModelSelectionStrategy::Direct,
        regenerate: RegenerateStrategy::None,
        approval: ApprovalStrategy::Default,
        retry: RetryStrategy::RetryFresh,
    };
}

/// How a CLI's `/commands` are discovered for the slash popover. We only advertise commands
/// that the CLI genuinely honors in our (headless) invocation, so most one-shot CLIs are
/// `None` rather than carrying a fabricated list the CLI would ignore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashStrategy {
    /// Probe the Claude `system/init` event — yields built-ins + the user's custom commands
    /// and skills, exactly as the `claude` CLI resolves them for this cwd.
    ClaudeInit,
    /// Discover commands natively over ACP: run `initialize` → `session/new`, then read
    /// `session/update` notifications for the `available_commands_update` payload the agent
    /// pushes. Works for any ACP-speaking CLI (cursor / gemini / opencode).
    Acp,
    /// Discover via codex `app-server` `skills/list` merged with a curated built-in command set.
    CodexAppServer,
    /// Discover via the Pi RPC `get_commands` request.
    PiRpc,
    /// Discover via `session/commands` (`ctx.commands.list`) after the kivio
    /// profile mounts. Builtins are only the pre-connect fallback.
    Dsh,
    /// Workspace ACP commands and skills, supplemented by local reports and terminal actions.
    Antigravity,
    /// No discoverable slash commands for this CLI in headless mode.
    None,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_modalities: Option<Vec<String>>,
    #[serde(default)]
    pub service_tiers: Vec<ModelServiceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_service_tier: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelServiceTier {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl ModelCapabilities {
    pub fn accepts_images(&self) -> bool {
        self.input_modalities
            .as_ref()
            .is_none_or(|types| types.iter().any(|kind| kind == "image"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeModelOption {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ModelCapabilities>,
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u32>,
}

/// 模型下拉列表的来源：真实探测得到，还是探测失败后降级到静态表（fallback）。
/// 前端据此显示"默认列表"角标 + 重试。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    Probed,
    Fallback,
}

impl ModelSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ModelSource::Probed => "probed",
            ModelSource::Fallback => "fallback",
        }
    }
}

/// 模型探测缓存条目：带来源，供 state 层按来源应用不同 TTL（probed 长、fallback 短负缓存）。
/// 同时缓存 CLI 当前配置的模型/推理等级（current_*）与**推理档位列表**，使缓存命中也能回填胶囊。
///
/// `reasoning_options` 必须一起缓存：kimi 等 ACP CLI 的档位来自探测（`configOptions`），
/// `acp_def` 静态表是空的。若缓存只存 models 而命中时回落 def 表，effort 胶囊会在第二次
/// 打开时消失（bac8f53 修了探测路径，但漏了这一步）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedAgentModels {
    pub models: Vec<RuntimeModelOption>,
    pub source: ModelSource,
    /// 探测得到的推理档位列表（kimi ACP thinking: low/high/max 等）。空 = 无档位或回落 def。
    pub reasoning_options: Vec<RuntimeModelOption>,
    /// 按模型的 effort 列表（kimi support_efforts）。缓存命中时前端按所选模型切换档位。
    pub reasoning_by_model: std::collections::HashMap<String, Vec<RuntimeModelOption>>,
    /// CLI 自己当前配置的模型 id（codex config.toml / ACP currentModelId / claude resolved model）。
    /// None = 该 CLI 无「当前模型」概念，前端显示「自动」。
    pub current_model: Option<String>,
    /// CLI 当前配置的推理等级 id（codex model_reasoning_effort / ACP default reasoning effort）。
    pub current_reasoning: Option<String>,
    #[serde(default)]
    pub probe_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NativeProviderSummary {
    pub id: String,
    pub name: String,
    pub base_url: Option<String>,
    pub api: Option<String>,
    pub model_count: usize,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedAgent {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub models: Vec<RuntimeModelOption>,
    pub reasoning_options: Vec<RuntimeModelOption>,
    #[serde(default)]
    pub sandbox_options: Vec<RuntimeModelOption>,
    pub auth_status: Option<String>,
    /// CLI 原生配置中的供应商摘要。只含展示所需的非敏感字段，绝不回传 API Key。
    #[serde(default)]
    pub native_providers: Vec<NativeProviderSummary>,
    /// 用户在设置页停用了它。**不进可用性缓存**——出缓存时才盖章（`commands.rs`），
    /// 否则改一次开关要等 `AVAILABILITY_CACHE_TTL`（600s）才生效。
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub capabilities: ProviderCapabilities,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub enum CapabilitySupport {
    Native,
    Fallback,
    #[default]
    Unavailable,
}

/// Kivio's integration policy. A running CLI still negotiates and acknowledges its own operations.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCapabilities {
    pub steering: CapabilitySupport,
    /// Fallback sends a normal next turn from Kivio's queue.
    pub follow_up: CapabilitySupport,
    /// Fallback adds the attachment path to the prompt.
    pub image_input: CapabilitySupport,
    /// A native attempt may fall back to a fresh session with visible history replayed.
    pub rewind: CapabilitySupport,
    /// Fallback copies the visible Kivio snapshot and opens an independent CLI context.
    pub conversation_branch: CapabilitySupport,
    /// Fallback binds the native session without replaying its history.
    pub import_history: CapabilitySupport,
    pub account: CapabilitySupport,
}

#[derive(Debug, Clone)]
pub struct RuntimeBuildOptions {
    pub model: Option<String>,
    pub reasoning: Option<String>,
    /// Sandbox/permission level id (native flag value, e.g. claude "bypassPermissions" / codex "workspace-write").
    pub sandbox: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RuntimeContext {
    pub extra_allowed_dirs: Vec<String>,
    pub resume_session_id: Option<String>,
    pub new_session_id: Option<String>,
    pub include_partial_messages: bool,
}

#[derive(Debug, Clone)]
pub struct RuntimeAgentDef {
    pub id: &'static str,
    pub name: &'static str,
    pub bin: &'static str,
    pub fallback_bins: &'static [&'static str],
    pub version_args: &'static [&'static str],
    pub auth_probe_args: Option<&'static [&'static str]>,
    pub fallback_models: &'static [(&'static str, &'static str)],
    pub reasoning_options: &'static [(&'static str, &'static str)],
    /// Native sandbox / permission levels this agent can accept. Ids are passed through
    /// unchanged by its argument or protocol builder. Empty means there is no meaningful
    /// user-selectable sandbox capability.
    pub sandbox_options: &'static [(&'static str, &'static str)],
    pub(crate) delegation: super::delegation::DelegationPolicy,
    pub list_models_args: Option<&'static [&'static str]>,
    pub list_models_timeout_secs: Option<u64>,
    pub models_from_stderr: bool,
    pub model_probe: Option<ModelProbeStrategy>,
    pub model_probe_args: Option<&'static [&'static str]>,
    pub current_config: CurrentConfigStrategy,
    pub provider_profile: ProviderProfileStrategy,
    pub native_providers: NativeProviderStrategy,
    pub context_window: ContextWindowStrategy,
    pub usage_fallback: UsageFallbackStrategy,
    pub error_policy: AgentErrorPolicy,
    pub launch: AgentLaunchPolicy,
    pub instructions_via_launch_flag: bool,
    pub compact_prompt: Option<&'static str>,
    pub install: AgentInstallSpec,
    pub import: AgentImportPolicy,
    pub run: AgentRunPolicy,
    pub slash_strategy: SlashStrategy,
    pub env: &'static [(&'static str, &'static str)],
    pub max_prompt_arg_bytes: Option<usize>,
    pub prompt_via_stdin: bool,
    pub prompt_input_format: PromptInputFormat,
    pub stream_format: StreamFormat,
    pub resumes_session_via_cli: bool,
    pub steering: CapabilitySupport,
    pub follow_up: CapabilitySupport,
    pub image_input: CapabilitySupport,
    pub rewind: RewindStrategy,
    pub account: Option<AccountProbe>,
    /// 允许原生注入的图片 MIME 白名单；空 = 不限。Claude stream-json 仅认 jpeg/png/gif/webp，
    /// 超出的图片降级为路径文本（不静默丢弃）。
    pub image_mime_whitelist: &'static [&'static str],
    pub build_args: fn(&RuntimeContext, &RuntimeBuildOptions, Option<&str>) -> Vec<String>,
}

impl RuntimeAgentDef {
    pub fn capabilities(&self) -> ProviderCapabilities {
        use CapabilitySupport::{Fallback, Native, Unavailable};

        ProviderCapabilities {
            steering: self.steering,
            follow_up: self.follow_up,
            image_input: self.image_input,
            rewind: match self.rewind {
                RewindStrategy::Replay => Fallback,
                _ => Native,
            },
            conversation_branch: Fallback,
            import_history: self.import.history_support(),
            account: if self.account.is_some() {
                Native
            } else {
                Unavailable
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCliSlashCommand {
    #[serde(default)]
    pub is_skill: bool,
    pub name: String,
    pub slash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UnifiedAgentEvent {
    StreamAttemptStarted,
    StreamAttemptDiscarded {
        text_chars: u32,
        reasoning_chars: u32,
    },
    TextDelta {
        delta: String,
    },
    /// Native message identity keeps final text corrections scoped to their timeline item.
    TextItemDelta {
        id: String,
        delta: String,
        phase: Option<crate::chat::types::ChatMessageSegmentPhase>,
    },
    TextItemCompleted {
        id: String,
        text: String,
        phase: Option<crate::chat::types::ChatMessageSegmentPhase>,
    },
    /// The CLI has cleared this request; withdraw its existing host card and waiter.
    InteractionResolved {
        interaction_id: String,
    },
    /// A host-rendered question has a public answer card, even when the CLI emits no tool events.
    QuestionResolved {
        id: String,
        name: String,
        card: Value,
    },
    ThinkingDelta {
        delta: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    /// Authoritative inputs reported by the CLI before the tool's result.
    ToolInputUpdated {
        tool_use_id: String,
        input: Value,
    },
    /// Latest cumulative partial output of a still-running tool (snapshot, replaces previous).
    ToolPartialOutput {
        tool_use_id: String,
        output: String,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        structured_content: Option<Value>,
        is_error: bool,
    },
    Usage {
        usage: ModelUsage,
    },
    Error {
        message: String,
    },
    /// A stdout line the stream handler could not parse as a known protocol event. Kept so an
    /// otherwise-silent run (a CLI that printed a plain-text error/usage message instead of JSON)
    /// surfaces its output instead of looking like it produced nothing.
    Raw {
        line: String,
    },
    SlashCommands {
        commands: Vec<ExternalCliSlashCommand>,
    },
    /// 用户在这一轮跑着的时候插了一句话（「立刻引导」），且 CLI 的协议**已受理**注入。
    ///
    /// 只在受理成功后发 —— 这条事件会被 `run.rs` 变成时间线上那张 `user_steer` 卡，
    /// 而卡片的语义是「这句话确实进了模型的输入」。受理失败时不发，前端那条排队消息
    /// 就留在队列里等轮末自动发送。
    UserSteer {
        /// 前端生成的 id，回到卡片的 `structured_content.steer_id` 供前端对账出队。
        id: String,
        text: String,
    },
    /// Pi 已接受一条原生 `follow_up`。该事件会生成独立的用户追加卡，既留下可见历史，
    /// 也让前端确认这条本地排队消息已由 Pi 接管，不再在轮末重复发送。
    UserFollowUp {
        /// 前端排队消息 id，回到 `structured_content.follow_up_id` 供前端对账。
        id: String,
        text: String,
    },
    /// Pi `clear_queue` 在取消时退回的立刻引导 / follow-up 原文。
    ///
    /// 交互式 Esc 会把这些字写回编辑器；Kivio 同样写回输入框，而不是留在 Pi 队列里
    /// 等下一轮 prompt 被悄悄注入。
    QueuedTextsRestored {
        texts: Vec<String>,
    },
    /// CLI 在**自己内部**完成了一次上下文压缩（claude 的
    /// `{"type":"system","subtype":"compact_boundary"}`）。
    ///
    /// 与 Kivio 主动发 `/compact`（`external_agents/compact.rs`）不同：那是用户点的、
    /// Kivio 知情；这条是 CLI 自动触发的，Kivio 只能被动收到通知。不接的话
    /// 用户会看到「对话突然变短了但没有任何提示」。
    ///
    /// 字段取自 `compact_metadata`，claude 2.1.220 反查二进制核实的构造处为
    /// `{ trigger, pre_tokens, post_tokens?, cumulative_dropped_tokens?, duration_ms?,
    ///    user_context?, messages_summarized? }`。
    ///
    /// **历史注记**：此处曾写「**没有** post_tokens，压缩后的占用由下一条
    /// `message_start.message.usage` 上报，不需要也不该猜」——那是错的，`post_tokens`
    /// 确实存在。照那条注释走的结果是 `run.rs::emit_cli_compaction` 把
    /// `token_estimate_after` 硬编码 0，前端分隔线上的「→ N」永远不显示。
    CliCompacted {
        /// `manual`（CLI 内用户敲的 /compact）| `auto`（CLI 自动触发）
        trigger: String,
        /// 压缩**前**的上下文占用；CLI 未提供时为 `None`。
        pre_tokens: Option<u64>,
        /// 压缩**后**的上下文占用；CLI 未提供时为 `None`（此时前端不显示「→ N」）。
        post_tokens: Option<u64>,
        /// 本会话累计被丢弃的 token（`cumulative_dropped_tokens`），仅用于诊断日志。
        dropped_tokens: Option<u64>,
        /// 压缩耗时，仅用于诊断日志。
        duration_ms: Option<u64>,
    },
    /// 生成过程的瞬态状态一行字（claude `api_retry`、codex `Reconnecting... N/M`、
    /// grok `retry_state`、dsh `llm/retry-started`）。挂到前端的流状态行，不进消息正文。
    StatusNote {
        text: String,
    },
    /// Upstream owns the retry; Kivio only projects its attempt and deadline.
    RetryStatus {
        retry: crate::chat::protocol::ChatRetryStatusPayload,
    },
    /// CLI 侧后台任务（后台 Bash / 后台子代理）的生命周期更新，喂给 `AppState` 的
    /// 后台任务注册表（Background tasks 面板的数据源）。
    ///
    /// claude 的来源是 `system/task_started`（→ status `running`）与
    /// `system/task_notification`（→ 终态 `completed`/`failed`/`stopped`），见
    /// `stream/claude.rs`。dsh 走 `tool/result` 的 job id、`user/message`
    /// （`source.plugin=tool-jobs`）终态通知，以及 `subagent.started` /
    /// `subagent.finished` JSON-RPC 边沿。
    BackgroundTask {
        /// CLI 侧的任务 id（claude 的短 id，如 `b2foykvcu`）。注册表按它 upsert。
        task_id: String,
        /// `running` | `completed` | `failed` | `stopped`。
        status: String,
        /// 任务类别（claude 的 `task_type`：`local_bash` / `local_agent` / …）。
        /// 只有 started 帧带；终态帧为 `None`（注册表保留已知值）。
        kind: Option<String>,
        /// 任务描述（started 帧的 `description`）。
        description: Option<String>,
        /// 终态摘要（notification 帧的 `summary`：命令退出码文案 / 子代理最终回复）。
        summary: Option<String>,
        /// 派出该任务的那次工具调用（claude 任务帧的 `tool_use_id`）。有值时子代理卡只按它
        /// 精确对应，不按「唯一一张运行中的卡」猜；dsh / codex 没有这层关系，为 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
    },
    /// dsh `todo_write` 校验通过后写入会话日志的整表快照（`todo/write`）。
    ///
    /// 官方 UI 认这条事件，不认 `tool/call` 入参（入参可能随后被 execute 拒掉）。
    /// 条目只有 `content` + `status`，没有 id。
    TodoWrite {
        todos: Value,
    },
    /// 子代理嵌套进度。
    ///
    /// 不能走 `TextDelta` / `ToolUse`：那些会进父气泡。前端已有
    /// `subagent_updated` → `structuredContent.subagentProgress`。
    ///
    /// `task_id` 的含义因 CLI 而异：dsh 是子会话 id（派出回执 /
    /// `subagent.started` 的 `childSessionId`）；claude 是派出它的那次
    /// Task/Agent `tool_use` id（`parent_tool_use_id`）。
    SubagentProgress {
        task_id: String,
        status: String,
        preview: String,
        steps: Vec<String>,
    },
    /// 外部 CLI 在运行期间或轮间实时推送的会话标题（如 ACP `session_info_update.title`、
    /// Codex `thread/name/updated`）。
    SessionTitle {
        title: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentSession {
    pub conversation_id: String,
    pub agent_id: String,
    pub session_id: String,
    #[serde(default)]
    pub stable_prompt_hash: Option<String>,
    /// Hash of the instructions the native session was **created** with — never updated.
    /// Claude 2.1.267+ records the first request's system prompt and replays it on every
    /// resume, so whenever the current instructions differ from this one the launch needs
    /// `--system-prompt-snapshot off`. `None` (imported / older records) = unknown ⇒ treat
    /// as different.
    #[serde(default)]
    pub recorded_prompt_hash: Option<String>,
    /// Model this native session was created with. When the user's currently-selected model
    /// differs, we start a fresh session instead of resuming (some CLIs — notably Claude — bake
    /// the model into the session at create time and ignore `--model` on `--resume`). `None`
    /// means "let the CLI use its default" (i.e. `--model` was not passed).
    #[serde(default)]
    pub model: Option<String>,
}

pub fn default_model_option() -> RuntimeModelOption {
    RuntimeModelOption {
        capabilities: None,
        id: "default".to_string(),
        label: "Default".to_string(),
        context_window_tokens: None,
    }
}

pub fn fallback_models_from_pairs(pairs: &[(&str, &str)]) -> Vec<RuntimeModelOption> {
    let mut out = vec![default_model_option()];
    for (id, label) in pairs {
        if *id == "default" {
            continue;
        }
        out.push(RuntimeModelOption {
            capabilities: None,
            id: (*id).to_string(),
            label: (*label).to_string(),
            context_window_tokens: None,
        });
    }
    out
}

pub fn reasoning_options_from_pairs(pairs: &[(&str, &str)]) -> Vec<RuntimeModelOption> {
    pairs
        .iter()
        .map(|(id, label)| RuntimeModelOption {
            capabilities: None,
            id: (*id).to_string(),
            label: (*label).to_string(),
            context_window_tokens: None,
        })
        .collect()
}
