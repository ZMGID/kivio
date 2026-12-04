use super::spawn::CliProcessOutput;
use std::path::Path;
use std::time::Duration;

use crate::external_agents::spawn::fold_stderr;
use crate::external_agents::types::ExternalCliSlashCommand;
use crate::external_agents::types::{RuntimeBuildOptions, RuntimeContext};
use crate::proc::NoConsoleWindow;

pub(crate) fn structured_error(stderr: &str) -> Option<String> {
    let payload = stderr
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("AGY_ERROR:"))?
        .trim();
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| value.get(*key).and_then(serde_json::Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let mut parts = Vec::new();
    if let Some(message) = text(&["message", "error", "detail"]) {
        parts.push(message.to_string());
    }
    if let Some(status) = text(&["canonical_status", "canonicalStatus", "status"]) {
        parts.push(format!("状态：{status}"));
    }
    if let Some(code) = text(&["http_code", "httpCode", "grpc_code", "grpcCode", "code"]) {
        parts.push(format!("代码：{code}"));
    } else if let Some(code) = value
        .get("http_code")
        .or_else(|| value.get("httpCode"))
        .or_else(|| value.get("code"))
        .and_then(serde_json::Value::as_i64)
    {
        parts.push(format!("代码：{code}"));
    }
    if let Some(retryable) = value.get("retryable").and_then(serde_json::Value::as_bool) {
        parts.push(if retryable {
            "可重试".to_string()
        } else {
            "不可重试".to_string()
        });
    }
    if let Some(error_id) = text(&["error_id", "errorId"]) {
        parts.push(format!("错误 ID：{error_id}"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub(crate) fn fold_error(base: String, stderr: &str) -> String {
    match structured_error(stderr) {
        Some(detail) => format!("{base}\n{detail}"),
        None => fold_stderr(base, stderr),
    }
}

const REPORTS: &[(&str, &str)] = &[
    ("help", "查看当前 Antigravity 命令"),
    ("agents", "列出自定义代理；在任务面板查看当前对话的子代理"),
    ("changelog", "查看 Antigravity CLI 更新记录"),
    ("config", "查看 CLI 配置（只读）"),
    ("settings", "查看 CLI 配置（/config 别名）"),
    ("credits", "查看剩余 AI credits"),
    ("effort", "查看当前推理强度；切换请使用顶部强度菜单"),
    ("hooks", "查看 CLI hooks 配置（只读）"),
    ("model", "查看当前模型；切换请使用顶部模型菜单"),
    ("permissions", "查看 CLI 权限配置（只读）"),
    ("plugin", "列出已安装插件；管理操作在 agy 终端中执行"),
    ("plugins", "列出已安装插件（/plugin 别名）"),
    ("skills", "列出原生技能"),
    ("usage", "查看模型配额"),
    ("quota", "查看模型配额（/usage 别名）"),
];

const TERMINAL_COMMANDS: &[&str] = &[
    "add-dir",
    "artifact",
    "btw",
    "clear",
    "new",
    "context",
    "copy",
    "diff",
    "exit",
    "quit",
    "fast",
    "feedback",
    "fork",
    "branch",
    "keybindings",
    "logout",
    "mcp",
    "open",
    "planning",
    "rename",
    "resume",
    "switch",
    "conversation",
    "rewind",
    "undo",
    "statusline",
    "tasks",
    "title",
    "voice",
    "record",
    "remote-control",
    "codesearch",
    "cs",
    "search",
];

fn terminal_report(bin: &Path, ctx: &RuntimeContext, name: &str, prompt: &str) -> String {
    #[cfg(windows)]
    let mut launch = {
        let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
        match super::wsl::parse_wsl_target(bin) {
            Some(target) => format!(
                "wsl.exe -d {} --exec {}",
                quote(&target.distro),
                quote(&target.linux_path)
            ),
            None => format!("& {}", quote(&bin.to_string_lossy())),
        }
    };
    #[cfg(not(windows))]
    let mut launch = format!("'{}'", bin.to_string_lossy().replace('\'', "'\\''"));
    if let Some(id) = ctx
        .resume_session_id
        .as_deref()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
    {
        launch.push_str(&format!(" --conversation {id}"));
    }
    let payload = serde_json::json!({
        "version": 1, "agent": "antigravity", "command": name,
        "output": format!("{}\n{}", launch, prompt.trim()), "terminal": true,
    });
    report_fence(payload)
}

pub fn command_name(prompt: &str) -> Option<&str> {
    prompt
        .trim_start()
        .strip_prefix('/')?
        .split_whitespace()
        .next()
}

pub(super) enum LocalCommand<'a> {
    Help,
    Report(&'a str),
    Terminal,
}

/// Native task commands keep their prompt and attachments in the ACP conversation.
pub(super) fn local_command<'a>(
    prompt: &'a str,
    commands: &[ExternalCliSlashCommand],
) -> Option<LocalCommand<'a>> {
    let name = command_name(prompt)?;
    let mut args = prompt.split_whitespace().skip(1);
    let first = args.next();
    let only_arg = args.next().is_none();
    if TERMINAL_COMMANDS.contains(&name)
        || (name == "swarm" && first == Some("board") && only_arg)
        || (name == "compact" && !commands.iter().any(|command| command.name == "compact"))
    {
        return Some(LocalCommand::Terminal);
    }
    if !REPORTS.iter().any(|(report, _)| *report == name) {
        return None;
    }
    Some(match (name, first) {
        ("plugin" | "plugins", None | Some("list")) if only_arg => {
            LocalCommand::Report("/plugin list")
        }
        (_, Some(_)) => LocalCommand::Terminal,
        ("help", None) => LocalCommand::Help,
        _ => LocalCommand::Report(prompt.trim()),
    })
}

pub(super) async fn local_reply(
    bin: &Path,
    cwd: &Path,
    ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
    prompt: &str,
    commands: &[ExternalCliSlashCommand],
) -> Option<String> {
    let name = command_name(prompt)?;
    let query = match local_command(prompt, commands)? {
        LocalCommand::Help => return Some(render_report(name, &help_text(commands))),
        LocalCommand::Terminal => return Some(terminal_report(bin, ctx, name, prompt)),
        LocalCommand::Report(query) => query,
    };
    let settings = super::providers::antigravity::antigravity_report_settings(ctx, options);
    Some(match report(bin, cwd, &settings, query).await {
        Ok(text) if text.is_empty() => render_report(name, "命令已完成，没有返回内容。"),
        Ok(text) => render_report(name, &text),
        Err(error) => format!("命令执行失败：{error}"),
    })
}

async fn report(
    bin: &Path,
    cwd: &Path,
    settings: &[String],
    prompt: &str,
) -> Result<String, String> {
    let output = tokio::time::timeout(
        Duration::from_secs(60),
        crate::external_agents::spawn::agent_cli_command(
            &super::providers::antigravity::ANTIGRAVITY_AGENT_DEF,
            bin,
        )
        .args(settings)
        .args(["--print-timeout", "55s", "-p", prompt.trim()])
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .current_dir(cwd)
        .no_console_window()
        .kill_on_drop(true)
        .group_output(),
    )
    .await
    .map_err(|_| "Antigravity 命令超时（60s）".to_string())?
    .map_err(|e| format!("Antigravity 命令启动失败：{e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        let base = if code == 3 {
            format!("Antigravity 请求失败\n{stdout}")
        } else {
            format!("Antigravity 命令退出码：{code}\n{stdout}")
        };
        return Err(fold_error(base, &stderr));
    }
    Ok(if stdout.is_empty() {
        stderr.trim().to_string()
    } else {
        stdout
    })
}

pub fn command_catalog(native: Vec<ExternalCliSlashCommand>) -> Vec<ExternalCliSlashCommand> {
    let mut commands = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (name, description) in REPORTS {
        seen.insert((*name).to_owned());
        commands.push(ExternalCliSlashCommand {
            name: (*name).into(),
            slash: format!("/{name}"),
            description: Some((*description).into()),
            argument_hint: None,
            is_skill: false,
        });
    }
    for command in native {
        if !TERMINAL_COMMANDS.contains(&command.name.as_str()) && seen.insert(command.name.clone())
        {
            commands.push(command);
        }
    }
    for &name in TERMINAL_COMMANDS {
        commands.push(ExternalCliSlashCommand {
            name: name.into(),
            slash: format!("/{name}"),
            description: Some("在 Antigravity 交互式终端中使用".into()),
            argument_hint: None,
            is_skill: false,
        });
    }
    commands
}

fn help_text(commands: &[ExternalCliSlashCommand]) -> String {
    commands
        .iter()
        .map(|command| {
            format!(
                "{} — {}",
                command.slash,
                command.description.as_deref().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A versioned, inert payload rendered as a command panel by Kivio. Keep the raw
/// output for copying and for unknown future CLI formats; never embed executable HTML.
pub fn render_report(command: &str, output: &str) -> String {
    report_fence(serde_json::json!({
        "version": 1, "agent": "antigravity", "command": command, "output": output,
    }))
}

fn report_fence(payload: serde_json::Value) -> String {
    let payload = payload.to_string().replace('`', "\\u0060");
    format!("```kivio-cli-report\n{payload}\n```")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_report_roundtrips_raw_output_without_breaking_the_fence() {
        let raw = "skill\tDescription\n```html\n<script>noop</script>\n```";
        let rendered = render_report("skills", raw);
        let body = rendered
            .strip_prefix("```kivio-cli-report\n")
            .unwrap()
            .strip_suffix("\n```")
            .unwrap();
        assert!(!body.contains('`'));
        let payload: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(payload["output"], raw);
        assert_eq!(payload["version"], 1);
    }

    #[test]
    fn antigravity_catalog_combines_native_commands_reports_and_terminal_actions() {
        let native = super::super::slash::parse_slash_commands_from_init(
            &serde_json::json!({"slash_commands":["swarm", "plan", "model", "swarm", "teamwork", "custom-skill"]}),
        );
        let commands = command_catalog(native);
        let names: std::collections::HashSet<_> =
            commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names.len(), commands.len());
        for name in [
            "plugin",
            "plugins",
            "quota",
            "settings",
            "swarm",
            "teamwork",
            "custom-skill",
            "plan",
            "codesearch",
        ] {
            assert!(names.contains(name), "missing /{name} in the picker");
        }
        assert!(help_text(&commands).contains("/custom-skill"));
        assert_eq!(command_name("  /usage  "), Some("usage"));
        assert_eq!(command_name("hello /usage"), None);
    }

    #[tokio::test]
    #[ignore = "requires a signed-in local Antigravity CLI"]
    async fn antigravity_installed_cli_picker_and_dispatch() {
        let def = super::super::registry::get_agent_def("antigravity").unwrap();
        let bin = super::super::spawn::resolve_binary(def).await.unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let native =
            super::super::session::acp::detect_acp_commands(def, &bin, &["acp"], cwd.path(), 20)
                .await
                .unwrap();
        let commands = command_catalog(native);
        let ctx = RuntimeContext {
            resume_session_id: None,
            new_session_id: None,
            extra_allowed_dirs: vec![],
            include_partial_messages: false,
        };
        let opts = RuntimeBuildOptions {
            model: None,
            reasoning: None,
            sandbox: Some("sandbox".into()),
        };
        for name in ["swarm", "teamwork", "boost", "plan", "goal", "compact"] {
            let prompt = format!("/{name} inspect");
            assert!(commands.iter().any(|c| c.name == name), "{name}");
            assert_eq!(
                local_reply(&bin, cwd.path(), &ctx, &opts, &prompt, &commands).await,
                None
            );
        }
        let plugins = local_reply(&bin, cwd.path(), &ctx, &opts, "/plugins list", &commands)
            .await
            .unwrap();
        assert!(plugins.starts_with("```kivio-cli-report"), "{plugins}");
        let terminal = local_reply(&bin, cwd.path(), &ctx, &opts, "/swarm board", &commands)
            .await
            .unwrap();
        assert!(terminal.contains("\"terminal\":true") && terminal.contains("/swarm board"));
    }

    #[test]
    fn agy_126_structured_errors_are_human_readable() {
        let stderr = "debug line\nAGY_ERROR: {\"message\":\"quota exhausted\",\"canonical_status\":\"RESOURCE_EXHAUSTED\",\"http_code\":429,\"retryable\":true,\"error_id\":\"err-7\"}\n";
        let error = structured_error(stderr).expect("structured error");
        assert!(error.contains("quota exhausted"));
        assert!(error.contains("RESOURCE_EXHAUSTED"));
        assert!(error.contains("429"));
        assert!(error.contains("可重试"));
        assert!(error.contains("err-7"));
        assert!(!error.contains("AGY_ERROR"));
    }
}
