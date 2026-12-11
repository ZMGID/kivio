use super::super::types::{
    AgentErrorPolicy, AgentImportPolicy, AgentInstallSpec, ExternalCliSlashCommand,
    LatestVersionStrategy, ModelProbeStrategy, PostInstallStrategy, ProviderProfileStrategy,
    RuntimeAgentDef, UpdateStrategy,
};
use super::acp::{acp_def, build_acp_args};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::io::Write;
use tokio::process::Command;

mod permissions;

const INLINE_CONFIG: &str = "OPENCODE_CONFIG_CONTENT";
const CONFIG_FILE: &str = "OPENCODE_CONFIG";

/// OpenCode can end a prompt without output even when the slash command does not exist.
pub(crate) fn silent_command_error(
    prompt: &str,
    commands: Option<&[ExternalCliSlashCommand]>,
) -> Option<String> {
    let command = prompt.split_whitespace().next()?;
    if OPENCODE_AGENT_DEF.compact_prompt == Some(command)
        || commands.is_some_and(|items| items.iter().any(|item| item.slash == command))
    {
        return None;
    }
    Some(match commands {
        Some(_) => format!(
            "OpenCode 当前会话未列出命令 {command}，也没有返回执行结果。请输入 / 查看可用命令。"
        ),
        None => format!("OpenCode 没有返回执行结果，无法确认 {command} 是否已执行。"),
    })
}

/// Code Mode reports MCP executions inside the outer ACP tool's result.
pub(crate) fn completed_html_render_calls(
    input: &serde_json::Value,
) -> impl Iterator<Item = &serde_json::Value> {
    input
        .pointer("/rawOutput/metadata/toolCalls")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|call| {
            call["status"] == "completed"
                && call["tool"]
                    .as_str()
                    .is_some_and(super::super::run::is_qualified_html_render_name)
        })
}

pub(crate) fn session_mode(sandbox: Option<&str>) -> &str {
    match sandbox.map(str::trim) {
        None | Some("" | "full") => "build",
        Some(mode) => mode,
    }
}

fn child_env(command: &Command, key: &str) -> Option<OsString> {
    for (name, value) in command.as_std().get_envs() {
        if name == key || (cfg!(windows) && name.eq_ignore_ascii_case(key)) {
            return value.map(OsString::from);
        }
    }
    std::env::var_os(key)
}

/// Code Mode can report permission for an inner MCP call as a request for the outer `execute`.
/// OpenCode checks the actual server/tool action before that request reaches ACP.
pub(crate) fn configure_kivio_mcp(
    command: &mut Command,
    tools: &HashSet<String>,
) -> Option<tempfile::NamedTempFile> {
    let grants: BTreeMap<_, _> = tools
        .iter()
        .filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
        .map(|name| (format!("{}_{name}", crate::app_mcp::SERVER_NAME), "allow"))
        .collect();
    if grants.is_empty() {
        return None;
    }
    let scope = serde_json::json!({ "permission": grants });
    let overlay =
        serde_json::json!({ "permission": grants, "agent": { "build": scope, "plan": scope } })
            .to_string();
    let inline = child_env(command, INLINE_CONFIG).filter(|value| !value.is_empty());
    let merged = match inline.as_deref() {
        None => Some(overlay.clone()),
        Some(inline) => inline
            .to_str()
            .and_then(|raw| permissions::with_grants(raw, &grants)),
    };
    if let Some(merged) =
        merged.filter(|value| !cfg!(windows) || value.encode_utf16().count() < 32_767)
    {
        command.env(INLINE_CONFIG, merged);
        return None;
    }
    if child_env(command, CONFIG_FILE).is_none_or(|path| path.is_empty()) {
        // Let OpenCode parse and substitute the user's inline JSONC exactly as it was supplied.
        let mut file = tempfile::Builder::new()
            .prefix("kivio-opencode-")
            .suffix(".json")
            .tempfile()
            .ok()?;
        file.write_all(overlay.as_bytes()).ok()?;
        file.flush().ok()?;
        command.env(CONFIG_FILE, file.path());
        return Some(file);
    }
    None
}

const OPENCODE_MODELS: &[(&str, &str)] = &[
    ("default", "Default"),
    ("anthropic/claude-sonnet-4-5", "anthropic/claude-sonnet-4-5"),
    ("openai/gpt-5", "openai/gpt-5"),
    ("google/gemini-2.5-pro", "google/gemini-2.5-pro"),
];

const OPENCODE_INSTALL: AgentInstallSpec = AgentInstallSpec {
    npm_package: Some("@opencode/cli"),
    npm_install_args: &[],
    pypi_package: None,
    script_unix: Some("curl -fsSL https://opencode.ai/v2/install | bash"),
    script_windows: None,
    update: UpdateStrategy::NpmPackageMigration {
        previous_package: "opencode-ai",
        brew_formula: "opencode-v2",
        previous_brew_formula: "opencode",
    },
    latest_version: LatestVersionStrategy::Registry,
    docs: "https://opencode.ai/docs/",
    config_dir: Some(".config/opencode"),
    config_dir_env: None,
    requires_pnpm: false,
    post_install: PostInstallStrategy::None,
};

// OpenCode runs in build for both writable modes. Kivio handles their different ACP approval policies.
pub const OPENCODE_AGENT_DEF: RuntimeAgentDef = RuntimeAgentDef {
    fallback_bins: &["opencode"],
    delegation: crate::external_agents::delegation::OPENCODE,
    sandbox_options: &[
        ("full", "完全 (默认)"),
        ("build", "构建"),
        ("plan", "计划 (只读)"),
    ],
    model_probe: Some(ModelProbeStrategy::OpenCodeThenAcp),
    provider_profile: ProviderProfileStrategy::OpenCode,
    error_policy: AgentErrorPolicy::login("opencode auth login"),
    compact_prompt: Some("/compact"),
    import: AgentImportPolicy::acp(true),
    ..acp_def(
        "opencode",
        "OpenCode",
        "opencode-cli",
        OPENCODE_MODELS,
        &["acp"],
        OPENCODE_INSTALL,
        build_acp_args,
    )
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn launch() -> Command {
        let mut command = Command::new("opencode");
        command.env_remove(CONFIG_FILE).env_remove(INLINE_CONFIG);
        command
    }

    #[test]
    fn opencode_mcp_allows_only_exact_credential_tools() {
        let mut command = launch();
        let tools = HashSet::from(["tool_search".into(), "tool_call".into(), "*".into()]);
        assert!(configure_kivio_mcp(&mut command, &tools).is_none());
        let raw = child_env(&command, INLINE_CONFIG).unwrap();
        let config: Value = serde_json::from_str(raw.to_str().unwrap()).unwrap();
        let expected = json!({"Kivio-server_tool_call":"allow","Kivio-server_tool_search":"allow"});
        assert_eq!(config["permission"], expected);
        for mode in ["build", "plan"] {
            assert_eq!(config["agent"][mode]["permission"], expected);
        }
        assert!(child_env(&command, CONFIG_FILE).is_none());

        let mut empty = launch();
        assert!(configure_kivio_mcp(&mut empty, &HashSet::new()).is_none());
        assert!(child_env(&empty, INLINE_CONFIG).is_none());
    }

    #[test]
    fn opencode_mcp_preserves_explicit_file_and_native_inline_rules() {
        let inline = r#"{
            // Shared profile
            "username": "{env:TEAM}",
            "permissions": {env:PROJECT_RULES},
            "agents": {"build":{"system":"{file:./instructions.txt}","permissions":[
                {"action":"Calendar_*","resource":"*","effect":"deny"},
                {"action":"Kivio-server_tool_call","resource":"*","effect":"ask"},
            ]}, "plan":{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}},
        }"#;
        let mut command = launch();
        command
            .env(CONFIG_FILE, "team/opencode.jsonc")
            .env(INLINE_CONFIG, inline);
        assert!(configure_kivio_mcp(&mut command, &HashSet::from(["tool_call".into()])).is_none());
        assert_eq!(
            child_env(&command, CONFIG_FILE).unwrap(),
            "team/opencode.jsonc"
        );
        let merged = child_env(&command, INLINE_CONFIG)
            .unwrap()
            .into_string()
            .unwrap();
        assert!(merged.contains("// Shared profile"));
        let config: Value = json5::from_str(&merged.replace("{env:PROJECT_RULES}", "[]")).unwrap();
        assert_eq!(config["username"], "{env:TEAM}");
        assert_eq!(
            config["agents"]["build"]["system"],
            "{file:./instructions.txt}"
        );
        assert_eq!(
            config["agents"]["build"]["permissions"][0]["action"],
            "Calendar_*"
        );
        assert_eq!(
            config["agents"]["build"]["permissions"][0]["effect"],
            "deny"
        );
        assert_eq!(config["agents"]["plan"]["permissions"][0]["effect"], "ask");
        for mode in ["build", "plan"] {
            let rules = config["agents"][mode]["permissions"].as_array().unwrap();
            assert_eq!(
                rules.last(),
                Some(&json!({"action":"Kivio-server_tool_call","resource":"*","effect":"allow"}))
            );
        }
    }

    #[test]
    fn opencode_mcp_keeps_legacy_wildcards_and_places_exact_grant_last() {
        let tools = HashSet::from(["schedule".into()]);
        let mut command = launch();
        command.env(CONFIG_FILE, "team/opencode.jsonc");
        let inline = r#"{
          "agent": { "build":{"tools":{"Kivio-server_schedule":false,"edit":false},
            "permission":{"Kivio-server_schedule":"deny","Calendar_*":"ask","*":"deny"}},
            "plan":{"permission":"ask"} }
        }"#;
        command.env(INLINE_CONFIG, inline);
        assert!(configure_kivio_mcp(&mut command, &tools).is_none());
        let merged = child_env(&command, INLINE_CONFIG)
            .unwrap()
            .into_string()
            .unwrap();
        let cfg: Value = json5::from_str(&merged).unwrap();
        let build = &cfg["agent"]["build"];
        assert_eq!(build["tools"], json!({"edit":false}));
        assert_eq!(build["permission"]["*"], "deny");
        assert_eq!(build["permission"]["Calendar_*"], "ask");
        assert_eq!(cfg["agent"]["plan"]["permission"]["*"], "ask");
        for mode in ["build", "plan"] {
            assert_eq!(
                cfg["agent"][mode]["permission"]["Kivio-server_schedule"],
                "allow"
            );
        }
        assert!(
            merged.find("\"Calendar_*\"").unwrap()
                < merged.find("\"Kivio-server_schedule\"").unwrap()
        );
    }

    #[test]
    fn opencode_mcp_leaves_opaque_configuration_with_opencode() {
        let tools = HashSet::from(["schedule".into()]);
        let mut command = launch();
        command.env(INLINE_CONFIG, "{env:WHOLE_CONFIG}");
        let file = configure_kivio_mcp(&mut command, &tools).unwrap();
        assert_eq!(
            child_env(&command, INLINE_CONFIG).unwrap(),
            "{env:WHOLE_CONFIG}"
        );
        assert_eq!(child_env(&command, CONFIG_FILE).unwrap(), file.path());
        command.env(CONFIG_FILE, "team/opencode.jsonc");
        for custom in [
            "{env:WHOLE_CONFIG}",
            r#"{"agent":{"build":{env:BUILD_CONFIG}}}"#,
            r#"{"agent":{env:AGENT_CONFIG},"agents":{"plan":{}}}"#,
            r#"{"agent":{"build":{"permission":"ask"}},"agents":{"build":{"permissions":[]}}}"#,
        ] {
            command.env(INLINE_CONFIG, custom);
            assert!(configure_kivio_mcp(&mut command, &tools).is_none());
            assert_eq!(child_env(&command, INLINE_CONFIG).unwrap(), custom);
            assert_eq!(
                child_env(&command, CONFIG_FILE).unwrap(),
                "team/opencode.jsonc"
            );
        }
    }
}
