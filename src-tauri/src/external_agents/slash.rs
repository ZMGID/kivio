use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use tauri::{AppHandle, State};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::external_agents::detection::detect_availability_single;
use crate::external_agents::registry::get_agent_def;
use crate::external_agents::session::acp::detect_acp_commands;
use crate::external_agents::spawn::{
    parse_json_line, resolve_binary, spawn_agent, spawn_stderr_tail,
};
use crate::external_agents::types::{
    ExternalCliSlashCommand, RuntimeBuildOptions, RuntimeContext, SlashStrategy,
};
use crate::external_agents::workspace::resolve_detection_cwd;
use crate::state::AppState;

pub const SLASH_COMMANDS_CACHE_TTL: Duration = Duration::from_secs(300);
/// 空结果负缓存 TTL（与模型探测 fallback 负缓存对齐）：CLI 不上报斜杠命令 / 探测超时得空列表时，
/// 短 TTL 内不再重探，避免切会话/切 agent 每次都重发 session/new（kimi 侧每次落一个空壳会话）。
pub const SLASH_COMMANDS_EMPTY_CACHE_TTL: Duration = Duration::from_secs(30);

pub fn cache_key(agent_id: &str, cwd: &str) -> String {
    format!("{agent_id}:{cwd}")
}

pub(super) fn workspace_command_key(agent_id: &str, revision: u64, cwd: &str) -> String {
    format!("slash-workspace:{agent_id}:{revision}:{cwd}")
}

/// Native CLIs expect their command first. Adapt only a known command from the
/// same catalog used by the picker, keeping the stored/displayed user text intact.
pub(super) fn inline_command_prompt(
    content: &str,
    commands: &[ExternalCliSlashCommand],
) -> Result<Option<String>, String> {
    let matches: Vec<_> = crate::chat::slash_commands::command_ranges(content)
        .into_iter()
        .filter_map(|range| {
            let spelling = &content[range.clone()];
            commands
                .iter()
                .find(|command| command.slash == spelling)
                .or_else(|| {
                    commands
                        .iter()
                        .find(|command| command.slash.eq_ignore_ascii_case(spelling))
                })
                .map(|command| (range, command.slash.as_str()))
        })
        .collect();
    if matches.len() > 1 {
        return Err("一次只能执行一个外部 CLI 斜杠命令，请拆成多条消息发送。".into());
    }
    let Some((range, command)) = matches.into_iter().next() else {
        return Ok(None);
    };
    let prefix = content[..range.start].trim();
    let suffix = content[range.end..].trim();
    if prefix.is_empty() {
        let normalized = if suffix.is_empty() {
            command.to_string()
        } else {
            format!("{command} {suffix}")
        };
        return Ok((normalized != content.trim()).then_some(normalized));
    }
    // Keep positional arguments immediately after the command, then the context
    // written before it. Never drop or persistently reorder the user's draft.
    Ok(Some(if suffix.is_empty() {
        format!("{command} {prefix}")
    } else {
        format!("{command} {suffix}\n{prefix}")
    }))
}

pub fn parse_slash_commands_from_init(value: &Value) -> Vec<ExternalCliSlashCommand> {
    let Some(items) = value.get("slash_commands").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    claude_command_catalog(items, value.get("skills"))
}

fn claude_command_catalog(items: &[Value], skills: Option<&Value>) -> Vec<ExternalCliSlashCommand> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let skills: std::collections::HashSet<&str> = skills
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|skill| {
            [
                skill.as_str(),
                skill["name"].as_str(),
                skill["display_name"].as_str(),
            ]
        })
        .flatten()
        .collect();
    for item in items {
        let parsed = parse_slash_command_item(item);
        if let Some(mut cmd) = parsed {
            if seen.insert(cmd.name.clone()) {
                cmd.is_skill = skills.contains(cmd.name.as_str());
                out.push(cmd);
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn parse_slash_command_item(item: &Value) -> Option<ExternalCliSlashCommand> {
    let name = item.as_str().or_else(|| item["name"].as_str())?.trim();
    if name.is_empty() {
        return None;
    }
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Some(ExternalCliSlashCommand {
        is_skill: false,
        slash: format!("/{name}"),
        name: name.to_string(),
        description: text(&item["description"]),
        argument_hint: text(&item["argumentHint"]).or_else(|| text(&item["argument_hint"])),
    })
}

pub fn is_claude_init(value: &Value) -> bool {
    value.get("type").and_then(|v| v.as_str()) == Some("system")
        && value.get("subtype").and_then(|v| v.as_str()) == Some("init")
}

pub async fn probe_claude_slash_commands(
    resolved_bin: &Path,
    cwd: &Path,
    args: &[String],
) -> Result<Vec<ExternalCliSlashCommand>, String> {
    let def = get_agent_def("claude").ok_or_else(|| "Claude agent def missing".to_string())?;
    let extra_env = HashMap::new();
    let mut spawned = spawn_agent(def, resolved_bin, args, cwd, &extra_env).await?;
    let _stderr = spawn_stderr_tail(spawned.child.stderr.take());
    let mut stdin = spawned.child.stdin.take().ok_or("stdin unavailable")?;
    let stdout = spawned.child.stdout.take().ok_or("stdout unavailable")?;
    // Both requests only read metadata. Closing stdin lets older CLIs finish even
    // when they don't implement the optional get_skills_dialog request.
    for subtype in ["initialize", "get_skills_dialog"] {
        let request = serde_json::json!({
            "type": "control_request", "request_id": subtype, "request": { "subtype": subtype }
        });
        stdin
            .write_all(format!("{request}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
    }
    drop(stdin);
    let mut reader = tokio::io::BufReader::new(stdout).lines();
    let mut commands = None;
    let mut skills = None;
    let mut live_init = None;
    let mut received_skill_reply = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while let Ok(line) = tokio::time::timeout_at(deadline, reader.next_line()).await {
        let Some(line) = line.map_err(|e| e.to_string())? else {
            break;
        };
        let Some(frame) = parse_json_line(&line) else {
            continue;
        };
        if is_claude_init(&frame) {
            live_init = Some(frame);
        } else if frame["type"] == "control_response" {
            let reply = &frame["response"];
            let data = (reply["subtype"] == "success").then_some(&reply["response"]);
            match reply["request_id"].as_str() {
                Some("initialize") => {
                    commands = data.and_then(|v| v["commands"].as_array()).cloned()
                }
                Some("get_skills_dialog") => {
                    skills = data.and_then(|v| v.get("skills")).cloned();
                    received_skill_reply = true;
                }
                _ => {}
            }
            if commands.is_some() && received_skill_reply {
                break;
            }
        }
    }
    let _ = spawned.child.start_kill();
    let _ = spawned.child.wait().await;
    if let Some(commands) = commands {
        let skills = skills
            .as_ref()
            .or_else(|| live_init.as_ref()?.get("skills"));
        return Ok(claude_command_catalog(&commands, skills));
    }
    live_init
        .as_ref()
        .map(parse_slash_commands_from_init)
        .ok_or_else(|| "Claude 未上报斜杠命令列表".to_string())
}

pub(super) fn picker_cwd(
    app: &AppHandle,
    conversation_id: Option<&str>,
    project_id: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    if let Some(id) = conversation_id {
        let conversation = crate::chat::history_projection::get_metadata(app, id)?;
        let cwd = super::workspace::resolve_loaded_cwd(app, &conversation)?;
        if cwd.is_dir() {
            return Ok(cwd);
        }
        // An untouched conversation may not have a directory yet. Don't create
        // it just to open a picker; use the default probe workspace until it does.
        return resolve_detection_cwd(app, Some(id));
    }
    if let Some(id) = project_id {
        return super::workspace::project_cli_root_by_id(app, id);
    }
    resolve_detection_cwd(app, None)
}

pub(super) async fn list_external_cli_slash_commands(
    state: &State<'_, AppState>,
    agent_id: &str,
    conversation_id: Option<&str>,
    cwd: &Path,
) -> Result<(bool, Vec<ExternalCliSlashCommand>, Option<String>), String> {
    let def = get_agent_def(agent_id).ok_or_else(|| format!("未知外部 Agent: {agent_id}"))?;
    if def.slash_strategy == SlashStrategy::None {
        return Ok((
            false,
            Vec::new(),
            Some(format!(
                "{} 的斜杠命令仅在其交互式终端中可用；这里可以直接输入任务。",
                def.name,
            )),
        ));
    }
    let revision =
        super::overrides::launch_revision(agent_id).ok_or("外部 CLI 配置正在更新，请重试。")?;
    let cwd_text = cwd.to_string_lossy();
    let key = workspace_command_key(agent_id, revision, &cwd_text);
    let discovery = state.external_discovery();
    let cached = |key: &str| {
        discovery.get_cached_external_slash_commands(
            key,
            SLASH_COMMANDS_CACHE_TTL,
            SLASH_COMMANDS_EMPTY_CACHE_TTL,
        )
    };
    let live = || {
        let mut commands = state.external_live_sessions().slash_commands(
            conversation_id?,
            agent_id,
            &cwd_text,
            revision,
        )?;
        // A live Claude session owns the list and skill flags. Its system/init
        // names can reuse descriptions already probed in this exact workspace.
        if def.slash_strategy == SlashStrategy::ClaudeInit {
            if let Some(metadata) = cached(&key) {
                for command in &mut commands {
                    if let Some(other) = metadata.iter().find(|other| other.name == command.name) {
                        command.description = command
                            .description
                            .take()
                            .or_else(|| other.description.clone());
                        command.argument_hint = command
                            .argument_hint
                            .take()
                            .or_else(|| other.argument_hint.clone());
                    }
                }
            }
        }
        Some(commands)
    };
    let present = |mut commands: Vec<ExternalCliSlashCommand>| {
        let commands = if def.slash_strategy == SlashStrategy::Antigravity {
            super::antigravity_slash::command_catalog(commands)
        } else {
            // Older OpenCode ACP versions execute /compact but omit it from the catalog.
            if let Some(slash) = def.compact_prompt.filter(|slash| {
                def.id == "opencode"
                    && !commands
                        .iter()
                        .any(|command| command.slash.eq_ignore_ascii_case(slash))
            }) {
                commands.insert(
                    0,
                    ExternalCliSlashCommand {
                        name: slash.trim_start_matches('/').into(),
                        slash: slash.into(),
                        description: Some("压缩对话历史".into()),
                        argument_hint: None,
                        is_skill: false,
                    },
                );
            }
            commands
        };
        let message = commands
            .is_empty()
            .then(|| format!("{} 未上报任何斜杠命令。", def.name));
        (true, commands, message)
    };
    if let Some(commands) = live() {
        return Ok(present(commands));
    }
    if def.slash_strategy == SlashStrategy::Dsh {
        return Ok(present(super::providers::dsh::builtin_slash_commands()));
    }
    if let Some(commands) = cached(&key) {
        return Ok(present(commands));
    }
    // Multiple pickers and sends can ask for the same workspace; none should
    // spawn a second probe while the first populates this exact scope.
    let _guard = discovery.acquire_model_probe(&key).await;
    if super::overrides::launch_revision(agent_id) != Some(revision) {
        return Err("外部 CLI 配置已更改，请重试。".into());
    }
    if let Some(commands) = live().or_else(|| cached(&key)) {
        return Ok(present(commands));
    }

    // ClaudeInit / Acp / PiRpc all probe with an identical fresh runtime context + empty build
    // options; only the resolved binary + discovery call differ per arm.
    let runtime_ctx = RuntimeContext {
        extra_allowed_dirs: Vec::new(),
        resume_session_id: None,
        new_session_id: Some(Uuid::new_v4().to_string()),
        include_partial_messages: false,
    };
    let build_options = RuntimeBuildOptions {
        model: None,
        reasoning: None,
        sandbox: None,
    };

    let commands = match def.slash_strategy {
        SlashStrategy::ClaudeInit => {
            let detected = detect_availability_single(def)
                .await
                .map_err(|error| error.to_string())?;
            if !detected.available {
                return Err(format!(
                    "{} 未安装或不可用，请确认 CLI 在 PATH 中，或已安装到 WSL。",
                    def.name
                ));
            }
            let resolved_bin = resolve_binary(def)
                .await
                .ok_or_else(|| format!("无法定位 {} 可执行文件", def.bin))?;
            let args = crate::external_agents::providers::claude::ephemeral_probe_args(&(def
                .build_args)(
                &runtime_ctx,
                &build_options,
                None,
            ));
            probe_claude_slash_commands(&resolved_bin, cwd, &args).await?
        }
        SlashStrategy::Acp => {
            let detected = detect_availability_single(def)
                .await
                .map_err(|error| error.to_string())?;
            if !detected.available {
                return Err(format!(
                    "{} 未安装或不可用，请确认 CLI 在 PATH 中，或已安装到 WSL。",
                    def.name
                ));
            }
            let resolved_bin = resolve_binary(def)
                .await
                .ok_or_else(|| format!("无法定位 {} 可执行文件", def.bin))?;
            let args = (def.build_args)(&runtime_ctx, &build_options, None);
            let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
            detect_acp_commands(def, &resolved_bin, &args_ref, cwd, 10)
                .await
                .unwrap_or_default()
        }
        SlashStrategy::CodexAppServer => {
            let resolved_bin = resolve_binary(def)
                .await
                .ok_or_else(|| format!("无法定位 {} 可执行文件", def.bin))?;
            crate::external_agents::session::codex_app_server::detect_codex_commands(
                &resolved_bin,
                cwd,
                12,
            )
            .await
            .unwrap_or_default()
        }
        SlashStrategy::PiRpc => {
            let resolved_bin = resolve_binary(def)
                .await
                .ok_or_else(|| format!("无法定位 {} 可执行文件", def.bin))?;
            let args = (def.build_args)(&runtime_ctx, &build_options, None);
            let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
            crate::external_agents::session::pi_rpc::detect_pi_commands(
                &resolved_bin,
                &args_ref,
                cwd,
                10,
            )
            .await
            .unwrap_or_default()
        }
        SlashStrategy::Antigravity => match resolve_binary(def).await {
            Some(bin) => detect_acp_commands(def, &bin, &["acp"], cwd, 12)
                .await
                .unwrap_or_default(),
            None => Vec::new(),
        },
        SlashStrategy::Dsh | SlashStrategy::None => unreachable!("handled above"),
    };
    if super::overrides::launch_revision(agent_id) != Some(revision) {
        return Err("外部 CLI 配置已更改，请重试。".into());
    }
    discovery.set_cached_external_slash_commands(key.clone(), commands.clone());
    // The requested session may have published a more precise catalog while
    // the workspace probe was running. Never overwrite it with probe output.
    Ok(present(live().unwrap_or(commands)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_keys_separate_all_registered_agents_workspaces_and_revisions() {
        let mut keys = std::collections::HashSet::new();
        for agent in super::super::registry::AGENT_DEFS {
            for cwd in ["/project", "/worktree"] {
                for revision in [0, 1] {
                    assert!(keys.insert(workspace_command_key(agent.id, revision, cwd)));
                }
            }
        }
    }

    #[test]
    fn inline_cli_command_is_adapted_only_from_the_known_catalog() {
        let commands = parse_slash_commands_from_init(
            &serde_json::json!({"slash_commands": ["commit", "compact"]}),
        );
        assert_eq!(
            inline_command_prompt("请用/commit fix login", &commands)
                .unwrap()
                .as_deref(),
            Some("/commit fix login\n请用")
        );
        assert_eq!(
            inline_command_prompt("/commit fix login", &commands).unwrap(),
            None
        );
        assert_eq!(
            inline_command_prompt("/COMPACT", &commands)
                .unwrap()
                .as_deref(),
            Some("/compact")
        );
        for text in [
            "please /unknown args",
            "https://host/commit",
            "`/commit`",
            "/commit/file",
        ] {
            assert_eq!(inline_command_prompt(text, &commands).unwrap(), None);
        }
        assert!(inline_command_prompt("/commit fix /compact", &commands).is_err());
    }

    #[test]
    fn inline_skill_slash_separates_chinese_arguments_even_at_the_start() {
        let commands =
            parse_slash_commands_from_init(&serde_json::json!({"slash_commands":["skill:wizard"]}));
        for (input, expected) in [
            ("/skill:wizard配置环境", "/skill:wizard 配置环境"),
            ("/skill:wizard，配置环境", "/skill:wizard ，配置环境"),
            ("/skill:wizard\n配置环境", "/skill:wizard 配置环境"),
            ("请用/skill:wizard 配置环境", "/skill:wizard 配置环境\n请用"),
        ] {
            assert_eq!(
                inline_command_prompt(input, &commands).unwrap().as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            inline_command_prompt("/skill:wizard", &commands).unwrap(),
            None
        );
    }
    use serde_json::json;

    #[test]
    fn parses_string_slash_commands_from_init() {
        let init = json!({
            "type": "system",
            "subtype": "init",
            "skills": ["frontend-design:frontend-design"],
            "slash_commands": ["compact", "clear", "frontend-design:frontend-design"]
        });
        let commands = parse_slash_commands_from_init(&init);
        assert_eq!(commands.len(), 3);
        assert!(commands
            .iter()
            .any(|c| c.slash == "/compact" && !c.is_skill));
        assert!(commands
            .iter()
            .any(|c| c.slash == "/frontend-design:frontend-design" && c.is_skill));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_slash_probe_reads_commands_and_optional_skills_without_a_user_turn() {
        let script = r#"
          while IFS= read -r frame; do
            case "$frame" in *'"type":"control_request"'*) ;; *) exit 1 ;; esac
            id=$(echo "$frame" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            case "$frame" in
              *'"subtype":"initialize"'*) data='{"commands":[{"name":"review","description":"Review changes","argumentHint":"<path>"}]}' ;;
              *'"subtype":"get_skills_dialog"'*)
                if [ "$1" = legacy ]; then
                  echo "{\"type\":\"control_response\",\"response\":{\"request_id\":\"$id\",\"subtype\":\"error\"}}"
                  continue
                fi
                data='{"skills":[{"name":"review"}]}' ;;
              *) exit 1 ;;
            esac
            echo "{\"type\":\"control_response\",\"response\":{\"request_id\":\"$id\",\"subtype\":\"success\",\"response\":$data}}"
          done
        "#;
        let cwd = tempfile::tempdir().unwrap();
        for version in ["current", "legacy"] {
            let args = ["-c", script, "claude", version].map(str::to_owned);
            let commands = probe_claude_slash_commands(Path::new("/bin/sh"), cwd.path(), &args)
                .await
                .unwrap();
            assert_eq!(commands.len(), 1);
            assert_eq!(commands[0].slash, "/review");
            assert_eq!(commands[0].description.as_deref(), Some("Review changes"));
            assert_eq!(commands[0].argument_hint.as_deref(), Some("<path>"));
            assert_eq!(commands[0].is_skill, version == "current");
        }
    }

    #[test]
    fn parses_object_slash_commands_from_init() {
        let init = json!({
            "type": "system",
            "subtype": "init",
            "slash_commands": [
                {"name": "compact", "description": "Compact history", "argument_hint": "[instructions]"}
            ]
        });
        let commands = parse_slash_commands_from_init(&init);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].slash, "/compact");
        assert_eq!(commands[0].description.as_deref(), Some("Compact history"));
        assert_eq!(commands[0].argument_hint.as_deref(), Some("[instructions]"));
    }
}
