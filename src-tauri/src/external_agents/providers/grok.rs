//! Grok CLI (xAI "Grok Build") external agent definition.
//!
//! Grok speaks the Agent Client Protocol over `grok agent stdio` (ACP handshake verified
//! against v0.2.103–0.2.114; launch flags, MCP elicitation, and models re-checked on grok 1.0.92):
//! `initialize` → `session/new` (result carries `models.availableModels`) → `session/set_model`
//! → `session/prompt`, with `agent_thought_chunk` / `agent_message_chunk` / `tool_call` /
//! `tool_call_update` session updates and an async `available_commands_update` push — all
//! shapes the shared ACP driver already handles. It differs from the acp_def family in two
//! ways, which is why it gets its own def instead of another data row there:
//! - reasoning effort is a launch flag (`grok agent --reasoning-effort <level> stdio`), so it
//!   has non-empty `reasoning_options` and a dynamic `build_args`;
//! - the model can also be pinned at launch via `-m` (session/set_model still works and is
//!   harmless duplication for the fresh-session path).
//!
//! 1.0.x 起 `grok agent` 会按 `[cli] use_leader` 挂到共享 leader。Kivio 每条对话要自己的
//! 进程（取消杀树、会话隔离），所以 argv 里永远带 `--no-leader`；受管进程还带
//! `--no-auto-update`，避免运行中替换二进制。

use super::super::types::{AccountProbe, AccountProtocol, CapabilitySupport, RewindStrategy};
use super::super::types::{
    ModelProbeStrategy, PromptInputFormat, RuntimeAgentDef, RuntimeBuildOptions, RuntimeContext,
    SlashStrategy, StreamFormat,
};

const FALLBACK_MODELS: &[(&str, &str)] = &[
    ("default", "Default"),
    ("grok-4.7", "Grok 4.7"),
    ("grok-4.7-build-fast", "Grok 4.7 Fast"),
    ("grok-4.6", "Grok 4.6"),
    ("grok-4.5", "Grok 4.5"),
];

/// Grok reasoning-effort levels (`grok agent --reasoning-effort`). Grok 4.6/4.7 advertise
/// low/medium/high/xhigh (Grok 4.5 advertises low/medium/high; live ACP probe reports
/// per-model levels).
const REASONING: &[(&str, &str)] = &[
    ("default", "Default"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
];

pub fn build_grok_args(
    _ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
    _prompt: Option<&str>,
) -> Vec<String> {
    // Managed ACP processes must never replace their executable while Kivio is using it.
    // This is a hidden global flag in Grok 1.0.34, so it must precede `agent`.
    let mut args = vec!["--no-auto-update".to_string()];
    if options.sandbox.as_deref() == Some("strict") {
        args.extend(["--sandbox".to_string(), "strict".to_string()]);
    }
    args.push("agent".to_string());
    if let Some(model) = options
        .model
        .as_ref()
        .filter(|m| *m != "default" && !m.is_empty())
    {
        args.push("-m".to_string());
        args.push(model.clone());
    }
    if let Some(effort) = options
        .reasoning
        .as_ref()
        .filter(|r| *r != "default" && !r.is_empty())
    {
        args.push("--reasoning-effort".to_string());
        args.push(effort.clone());
    }
    // Approval and OS isolation are separate. Ask mode delegates every request to Kivio;
    // strict mode auto-approves inside Grok's strict filesystem/network sandbox; full keeps
    // the previous unrestricted default for existing conversations.
    if options.sandbox.as_deref() != Some("ask") {
        args.push("--always-approve".to_string());
    }
    // 必须在 `stdio` 之前：这是 `grok agent` 的 option，不是 stdio 子命令的。
    // 官方 agent-mode 文档：`--no-leader` = 即使 config 开了 leader 也起本地进程。
    args.push("--no-leader".to_string());
    args.push("stdio".to_string());
    args
}

pub const GROK_AGENT_DEF: RuntimeAgentDef = RuntimeAgentDef {
    id: "grok",
    name: "Grok CLI",
    bin: "grok",
    fallback_bins: &[],
    version_args: &["--version"],
    // `grok models` exits 0 when logged in (served from local cache), 1 when unauthenticated.
    auth_probe_args: Some(&["models"]),
    fallback_models: FALLBACK_MODELS,
    reasoning_options: REASONING,
    delegation: crate::external_agents::delegation::GROK,
    sandbox_options: &[
        ("ask", "工具请求时确认"),
        ("strict", "严格沙箱"),
        ("full", "完全放行 (默认)"),
    ],
    list_models_args: None,
    list_models_timeout_secs: Some(15),
    models_from_stderr: false,
    model_probe: Some(ModelProbeStrategy::Acp),
    // 与 `build_grok_args` 的默认 argv 对齐：探测若漏掉 `--no-leader`，会挂上用户
    // 正在跑的 TUI leader，在别人的会话里 `session/new`。
    model_probe_args: Some(&[
        "--no-auto-update",
        "agent",
        "--always-approve",
        "--no-leader",
        "stdio",
    ]),
    current_config: super::super::types::CurrentConfigStrategy::None,
    provider_profile: super::super::types::ProviderProfileStrategy::Grok,
    native_providers: super::super::types::NativeProviderStrategy::None,
    context_window: super::super::types::ContextWindowStrategy::Generic,
    usage_fallback: super::super::types::UsageFallbackStrategy::None,
    error_policy: super::super::types::AgentErrorPolicy::login("grok"),
    launch: super::super::types::AgentLaunchPolicy::DEFAULT,
    instructions_via_launch_flag: false,
    compact_prompt: Some("/compact"),
    install: super::super::types::AgentInstallSpec {
        npm_package: Some("@xai-official/grok"),
        npm_install_args: &[],
        pypi_package: None,
        script_unix: Some("curl -fsSL https://x.ai/cli/install.sh | bash"),
        script_windows: Some("irm https://x.ai/cli/install.ps1 | iex"),
        update: super::super::types::UpdateStrategy::Command(&["update"]),
        latest_version: super::super::types::LatestVersionStrategy::Registry,
        docs: "https://docs.x.ai/build/cli",
        config_dir: Some(".grok"),
        config_dir_env: None,
        requires_pnpm: false,
        post_install: super::super::types::PostInstallStrategy::None,
    },
    import: super::super::types::AgentImportPolicy {
        discovery: super::super::types::ImportDiscoveryStrategy::FileHistory,
        history_source: super::super::types::HistorySourceStrategy::GrokDirectory,
        history_title: super::super::types::HistoryTitleStrategy::Grok,
    },
    run: super::super::types::AgentRunPolicy {
        approval: super::super::types::ApprovalStrategy::GrokAlwaysApprove,
        ..super::super::types::AgentRunPolicy::STANDARD
    },
    slash_strategy: SlashStrategy::Acp,
    env: &[],
    max_prompt_arg_bytes: None,
    prompt_via_stdin: false,
    prompt_input_format: PromptInputFormat::Text,
    stream_format: StreamFormat::AcpJsonRpc,
    // Cross-turn resume goes through the ACP live-session registry (session/load;
    // grok advertises loadSession: true), same as the other ACP agents.
    resumes_session_via_cli: false,
    image_input: CapabilitySupport::Native,
    steering: CapabilitySupport::Unavailable,
    follow_up: CapabilitySupport::Fallback,
    rewind: RewindStrategy::Replay,
    account: Some(AccountProbe {
        args: &["--no-auto-update", "agent", "--no-leader", "stdio"],
        protocol: AccountProtocol::GrokBilling,
    }),
    image_mime_whitelist: &[],
    build_args: build_grok_args,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ask_mode_leaves_permissions_to_the_host() {
        let args = build_grok_args(
            &ctx(),
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: Some("ask".to_string()),
            },
            None,
        );
        assert_eq!(args, ["--no-auto-update", "agent", "--no-leader", "stdio"]);
    }

    fn ctx() -> RuntimeContext {
        RuntimeContext {
            extra_allowed_dirs: vec![],
            resume_session_id: None,
            new_session_id: None,
            include_partial_messages: false,
        }
    }

    #[test]
    fn grok_build_args_pins_model_and_effort_before_stdio() {
        let args = build_grok_args(
            &ctx(),
            &RuntimeBuildOptions {
                model: Some("grok-4.5".to_string()),
                reasoning: Some("high".to_string()),
                sandbox: None,
            },
            None,
        );
        assert_eq!(args.first().map(String::as_str), Some("--no-auto-update"));
        assert_eq!(args.get(1).map(String::as_str), Some("agent"));
        assert_eq!(args.last().map(String::as_str), Some("stdio"));
        assert!(args.windows(2).any(|w| w == ["-m", "grok-4.5"]));
        assert!(args.windows(2).any(|w| w == ["--reasoning-effort", "high"]));
        assert!(args.contains(&"--always-approve".to_string()));
        assert!(args.contains(&"--no-leader".to_string()));
        let stdio = args.iter().position(|a| a == "stdio").expect("stdio");
        let no_leader = args
            .iter()
            .position(|a| a == "--no-leader")
            .expect("no-leader");
        assert!(
            no_leader < stdio,
            "--no-leader 必须是 agent 的 option，不能落在 stdio 后面：{args:?}"
        );
    }

    #[test]
    fn grok_fallback_defaults_to_grok_4_7_and_supports_xhigh() {
        assert_eq!(FALLBACK_MODELS[0].0, "default");
        assert_eq!(FALLBACK_MODELS[1], ("grok-4.7", "Grok 4.7"));
        assert!(FALLBACK_MODELS
            .iter()
            .any(|(id, label)| *id == "grok-4.7-build-fast" && *label == "Grok 4.7 Fast"));
        assert!(REASONING.iter().any(|(id, _)| *id == "xhigh"));
        let args = build_grok_args(
            &ctx(),
            &RuntimeBuildOptions {
                model: Some("grok-4.7".to_string()),
                reasoning: Some("xhigh".to_string()),
                sandbox: None,
            },
            None,
        );
        assert!(args.windows(2).any(|w| w == ["-m", "grok-4.7"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--reasoning-effort", "xhigh"]));
    }

    #[test]
    fn grok_build_args_defaults_omit_model_and_effort() {
        let args = build_grok_args(
            &ctx(),
            &RuntimeBuildOptions {
                model: Some("default".to_string()),
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        assert_eq!(
            args,
            vec![
                "--no-auto-update",
                "agent",
                "--always-approve",
                "--no-leader",
                "stdio"
            ]
        );
    }

    #[test]
    fn grok_strict_mode_adds_global_sandbox_before_agent() {
        let args = build_grok_args(
            &ctx(),
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: Some("strict".to_string()),
            },
            None,
        );
        assert_eq!(
            args,
            [
                "--no-auto-update",
                "--sandbox",
                "strict",
                "agent",
                "--always-approve",
                "--no-leader",
                "stdio"
            ]
        );
    }

    #[test]
    fn grok_def_uses_acp_protocol() {
        assert!(matches!(
            GROK_AGENT_DEF.stream_format,
            StreamFormat::AcpJsonRpc
        ));
        assert!(matches!(
            GROK_AGENT_DEF.model_probe,
            Some(ModelProbeStrategy::Acp)
        ));
        assert_eq!(
            GROK_AGENT_DEF.model_probe_args,
            Some(
                &[
                    "--no-auto-update",
                    "agent",
                    "--always-approve",
                    "--no-leader",
                    "stdio"
                ][..]
            )
        );
        assert!(matches!(GROK_AGENT_DEF.slash_strategy, SlashStrategy::Acp));
    }

    /// Real CLI protocol check that stops after `initialize` + `session/new`, so it
    /// validates the managed launch flags and ACP schema without spending a model turn.
    #[tokio::test]
    #[ignore = "requires an installed grok CLI"]
    async fn grok_acp_handshake_without_model_turn() {
        use crate::external_agents::session::acp::AcpSession;
        use crate::external_agents::spawn::resolve_binary;

        let bin = resolve_binary(&GROK_AGENT_DEF).await.expect("resolve grok");
        let args = build_grok_args(
            &ctx(),
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: Some("strict".to_string()),
            },
            None,
        );
        let session = AcpSession::connect(
            "grok",
            &bin,
            &args,
            &std::env::temp_dir(),
            None,
            None,
            None,
            None,
            None,
            &[],
        )
        .await
        .expect("connect grok ACP without a prompt");
        session.close().await;
    }

    /// Live end-to-end over the real grok CLI: detection (binary + auth + ACP model probe)
    /// then one ACP prompt turn through the shared driver. Requires a logged-in `grok` on
    /// PATH + network. Run: `cargo test grok_live_smoke -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "requires live grok login + network"]
    async fn grok_live_smoke() {
        use crate::external_agents::detection::detect_single_agent;
        use crate::external_agents::session::acp::{spawn_acp_session_actor, AcpSession};
        use crate::external_agents::session::live::SessionCommand;
        use crate::external_agents::spawn::resolve_binary;
        use crate::external_agents::types::UnifiedAgentEvent;
        use tokio::sync::{mpsc, oneshot};

        let cwd = std::env::temp_dir();
        let detected = detect_single_agent(&GROK_AGENT_DEF, &cwd).await;
        eprintln!(
            "grok detected: available={} version={:?} auth={:?} models={:?}",
            detected.available,
            detected.version,
            detected.auth_status,
            detected.models.iter().map(|m| &m.id).collect::<Vec<_>>()
        );
        assert!(detected.available, "grok binary not found on PATH");
        assert_eq!(detected.auth_status.as_deref(), Some("ok"));
        assert!(
            detected.models.len() > 1,
            "ACP model probe returned nothing"
        );

        let bin = resolve_binary(&GROK_AGENT_DEF).await.expect("resolve grok");
        let args = build_grok_args(
            &ctx(),
            &RuntimeBuildOptions {
                model: None,
                reasoning: Some("low".to_string()),
                sandbox: None,
            },
            None,
        );
        // 走生产用的常驻 actor（此前这里驱动的是只被真机测试吊着命的一次性 `run_acp_session`）。
        let session = AcpSession::connect(
            "grok",
            &bin,
            &args,
            &cwd,
            None,
            Some("low"),
            None,
            None,
            None,
            &[],
        )
        .await
        .expect("connect grok acp session");
        let control = spawn_acp_session_actor(session);
        let (events_tx, mut events_rx) = mpsc::channel::<UnifiedAgentEvent>(256);
        let (done_tx, done_rx) = oneshot::channel();
        control
            .send(SessionCommand::RunTurn {
                delivery: Default::default(),
                cancelled: None,
                prompt: "Reply with exactly the token GROK_SMOKE_OK and nothing else.".to_string(),
                model: None,
                // 必须与 connect 时的 reasoning 一致：grok 的 reasoning 是启动参数，
                // 不一致会走 ReasoningAction::Reconnect 直接返回 NEEDS_RECONNECT，一轮都跑不到。
                reasoning: Some("low".to_string()),
                sandbox: None,
                images: Vec::new(),
                extra_writable_roots: Vec::new(),
                events: events_tx,
                done: done_tx,
                approvals: None,
            })
            .await
            .expect("actor alive");
        let collector = tokio::spawn(async move {
            let mut out = Vec::new();
            while let Some(event) = events_rx.recv().await {
                out.push(event);
            }
            out
        });
        let result = tokio::time::timeout(std::time::Duration::from_secs(120), done_rx).await;
        let captured = collector.await.expect("collector task");
        eprintln!("grok smoke: {} events, result={result:?}", captured.len());
        let text: String = captured
            .iter()
            .filter_map(|e| match e {
                UnifiedAgentEvent::TextDelta { delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        eprintln!("grok smoke text: {text:?}");
        assert!(
            matches!(result, Ok(Ok(Ok(())))),
            "ACP turn failed: {result:?}"
        );
        assert!(text.contains("GROK_SMOKE_OK"), "got: {text:?}");
        // 分子必须真的到手：grok 既不发 `usage_update` 也不填 `result.usage`，用量只在
        // `result._meta` 里（见 `acp::usage_from_prompt_result`）。少了那条路这里恒为空，
        // 上下文条会掉到字符估算兜底 —— 空会话第一轮实测 14.8K，估算差一个数量级。
        let usage = captured
            .iter()
            .rev()
            .find_map(|e| match e {
                UnifiedAgentEvent::Usage { usage } => Some(usage),
                _ => None,
            })
            .expect("grok 未上报用量：_meta 读取路径断了");
        eprintln!("grok smoke usage: {usage:?}");
        assert!(
            usage.total_tokens.unwrap_or(0) > 0,
            "用量事件到了但分子是 0: {usage:?}"
        );
    }
}
