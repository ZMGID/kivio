use super::super::types::{CapabilitySupport, RewindStrategy};
use super::super::types::{
    PromptInputFormat, RuntimeAgentDef, RuntimeBuildOptions, RuntimeContext, StreamFormat,
};

const FALLBACK_MODELS: &[(&str, &str)] = &[
    // Pi's real models are user-configured and discovered via `pi --list-models`; if that fails
    // we only offer Default rather than inventing provider models the user never set up.
    ("default", "Default"),
];

const REASONING: &[(&str, &str)] = &[
    ("default", "Default"),
    ("off", "Off"),
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "XHigh"),
    ("max", "Max"),
];

pub(crate) fn chat_mcp_extension() -> Result<tempfile::NamedTempFile, String> {
    use std::io::Write;
    let mut file = tempfile::Builder::new()
        .prefix("kivio-pi-mcp-")
        .suffix(".mjs")
        .tempfile()
        .map_err(|error| format!("Create Pi MCP extension: {error}"))?;
    file.write_all(include_bytes!("../../../resources/pi/kivio-pi-mcp.mjs"))
        .and_then(|_| file.flush())
        .map_err(|error| format!("Write Pi MCP extension: {error}"))?;
    Ok(file)
}

pub fn build_pi_args(
    ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
    _prompt: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["--mode".to_string(), "rpc".to_string()];
    // Pi --session-id creates or resumes the same native session on a process launch.
    if let Some(session_id) = ctx
        .resume_session_id
        .as_ref()
        .or(ctx.new_session_id.as_ref())
        .filter(|s| !s.is_empty())
    {
        args.push("--session-id".to_string());
        args.push(session_id.clone());
    }
    if let Some(model) = options
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| *m != "default" && !m.is_empty())
    {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    if let Some(reasoning) = options
        .reasoning
        .as_deref()
        .map(str::trim)
        .filter(|r| *r != "default" && !r.is_empty())
    {
        args.push("--thinking".to_string());
        args.push(reasoning.to_string());
    }
    // 注意：pi 无「授权目录」flag（`--help` 无 --add-dir/allowed-dir 等价项，只有 --approve 信任
    // 项目本地文件）。extra_allowed_dirs 不能塞进 `--append-system-prompt`，否则会把目录路径当提示词
    // 写进去污染上下文；Kivio 的会话系统指令文件在 `run.rs` 中通过 `append_pi_system_prompt_file_args`
    // 单独挂载。
    args
}

pub fn append_pi_system_prompt_file_args(path: &std::path::Path) -> Vec<String> {
    vec![
        "--append-system-prompt".to_string(),
        path.to_string_lossy().into_owned(),
    ]
}

pub const PI_AGENT_DEF: RuntimeAgentDef = RuntimeAgentDef {
    id: "pi",
    name: "Pi",
    bin: "pi",
    fallback_bins: &[],
    version_args: &["--version"],
    auth_probe_args: None,
    fallback_models: FALLBACK_MODELS,
    reasoning_options: REASONING,
    delegation: crate::external_agents::delegation::NATIVE,
    sandbox_options: &[],
    list_models_args: Some(&["--offline", "--list-models"]),
    list_models_timeout_secs: Some(20),
    models_from_stderr: true,
    model_probe: Some(super::super::types::ModelProbeStrategy::PiRpc),
    model_probe_args: None,
    current_config: super::super::types::CurrentConfigStrategy::Pi,
    provider_profile: super::super::types::ProviderProfileStrategy::Pi,
    native_providers: super::super::types::NativeProviderStrategy::None,
    context_window: super::super::types::ContextWindowStrategy::Generic,
    usage_fallback: super::super::types::UsageFallbackStrategy::None,
    error_policy: super::super::types::AgentErrorPolicy::login("pi"),
    launch: super::super::types::AgentLaunchPolicy::DEFAULT,
    instructions_via_launch_flag: true,
    compact_prompt: Some("/compact"),
    install: super::super::types::AgentInstallSpec {
        npm_package: Some("@earendil-works/pi-coding-agent"),
        // npm must enforce the published engines.node range before writing a broken CLI.
        npm_install_args: &["--ignore-scripts", "--engine-strict"],
        pypi_package: None,
        script_unix: None,
        script_windows: None,
        update: super::super::types::UpdateStrategy::Command(&["update", "--self"]),
        latest_version: super::super::types::LatestVersionStrategy::Registry,
        docs: "https://github.com/badlogic/pi-mono",
        config_dir: Some(".pi"),
        config_dir_env: None,
        requires_pnpm: false,
        post_install: super::super::types::PostInstallStrategy::VerifyVersion,
    },
    import: super::super::types::AgentImportPolicy {
        discovery: super::super::types::ImportDiscoveryStrategy::FileHistory,
        history_source: super::super::types::HistorySourceStrategy::PiJsonl,
        history_title: super::super::types::HistoryTitleStrategy::None,
    },
    run: super::super::types::AgentRunPolicy {
        regenerate: super::super::types::RegenerateStrategy::PiRpc,
        ..super::super::types::AgentRunPolicy::STANDARD
    },
    slash_strategy: super::super::types::SlashStrategy::PiRpc,
    env: &[],
    max_prompt_arg_bytes: None,
    prompt_via_stdin: true,
    prompt_input_format: PromptInputFormat::Text,
    stream_format: StreamFormat::PiRpc,
    resumes_session_via_cli: true,
    image_input: CapabilitySupport::Native,
    steering: CapabilitySupport::Native,
    follow_up: CapabilitySupport::Native,
    rewind: RewindStrategy::PiFork,
    account: None,
    image_mime_whitelist: &["image/jpeg", "image/png", "image/gif", "image/webp"],
    build_args: build_pi_args,
};

pub fn pi_args_fresh_session(args: &[String], session_id: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + 2);
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--session-id" {
            skip_next = true;
            continue;
        }
        out.push(arg.clone());
    }
    out.push("--session-id".to_string());
    out.push(session_id.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_extension_is_temporary_and_contains_no_session_credentials() {
        let file = chat_mcp_extension().unwrap();
        let path = file.path().to_path_buf();
        let source = std::fs::read_to_string(&path).unwrap();
        assert!(source.contains("pi.registerTool"));
        assert!(source.contains("process.env.KIVIO_MCP_AUTHORIZATION"));
        assert!(!source.contains("Bearer "));
        drop(file);
        assert!(!path.exists());
    }

    #[test]
    fn pi_build_args_rpc_mode_and_thinking() {
        let args = build_pi_args(
            &RuntimeContext {
                extra_allowed_dirs: vec!["/skills".to_string()],
                resume_session_id: None,
                new_session_id: None,
                include_partial_messages: false,
            },
            &RuntimeBuildOptions {
                model: Some("  anthropic/claude-sonnet-4-5 ".to_string()),
                reasoning: Some(" high ".to_string()),
                sandbox: None,
            },
            None,
        );
        assert!(args.contains(&"rpc".to_string()));
        assert!(args.contains(&"--thinking".to_string()));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--model", "anthropic/claude-sonnet-4-5"]));
        assert!(args.windows(2).any(|pair| pair == ["--thinking", "high"]));
        // extra_allowed_dirs 不再被塞进 --append-system-prompt（pi 无授权目录 flag）。
        assert!(!args.contains(&"--append-system-prompt".to_string()));
        assert!(!args.contains(&"/skills".to_string()));
        // 无 session id 时不带 --session-id。
        assert!(!args.contains(&"--session-id".to_string()));
    }

    #[test]
    fn pi_build_args_passes_new_session_id_on_first_turn() {
        let args = build_pi_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                resume_session_id: None,
                new_session_id: Some("sess-new".to_string()),
                include_partial_messages: false,
            },
            &RuntimeBuildOptions {
                model: Some(" default ".to_string()),
                reasoning: Some(" ".to_string()),
                sandbox: None,
            },
            None,
        );
        assert!(args.windows(2).any(|w| w == ["--session-id", "sess-new"]));
        assert!(!args
            .iter()
            .any(|arg| arg == "--model" || arg == "--thinking"));
    }

    #[test]
    fn pi_build_args_resumes_via_session_id_on_later_turn() {
        let args = build_pi_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                // A resume takes precedence over any new id, and both map to the same flag.
                resume_session_id: Some("sess-existing".to_string()),
                new_session_id: None,
                include_partial_messages: false,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        assert!(args
            .windows(2)
            .any(|w| w == ["--session-id", "sess-existing"]));
    }

    #[test]
    fn pi_advertises_rpc_steering_and_native_images() {
        assert_eq!(PI_AGENT_DEF.steering, CapabilitySupport::Native);
        assert_eq!(PI_AGENT_DEF.follow_up, CapabilitySupport::Native);
        assert_eq!(PI_AGENT_DEF.image_input, CapabilitySupport::Native);
        assert_eq!(
            PI_AGENT_DEF.image_mime_whitelist,
            &["image/jpeg", "image/png", "image/gif", "image/webp"]
        );
    }

    #[test]
    fn pi_args_fresh_session_replaces_the_session_id_flag() {
        let mut args = vec![
            "--mode".to_string(),
            "rpc".to_string(),
            "--session-id".to_string(),
            "dead".to_string(),
        ];
        args.extend(append_pi_system_prompt_file_args(std::path::Path::new(
            "/tmp/kivio-extsys-c1.md",
        )));
        assert_eq!(
            pi_args_fresh_session(&args, "fresh"),
            vec![
                "--mode".to_string(),
                "rpc".to_string(),
                "--append-system-prompt".to_string(),
                "/tmp/kivio-extsys-c1.md".to_string(),
                "--session-id".to_string(),
                "fresh".to_string(),
            ]
        );
    }
}
