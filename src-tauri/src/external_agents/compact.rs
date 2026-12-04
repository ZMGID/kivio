use tauri::{AppHandle, State};

use crate::chat::types::{Conversation, ConversationContextState};
use crate::external_agents::context::compute_external_context_state_with_probe;
use crate::external_agents::registry::get_agent_def;
use crate::external_agents::run::run_external_cli_slash_command;
use crate::external_agents::workspace::resolve_effective_cwd;
use crate::state::AppState;

pub fn compact_prompt_for_agent(agent_id: &str) -> Option<&'static str> {
    get_agent_def(agent_id).and_then(|def| def.compact_prompt)
}

pub async fn request_external_compaction(
    app: &AppHandle,
    state: &State<'_, AppState>,
    conversation: &mut Conversation,
) -> Result<ConversationContextState, String> {
    let agent_id = conversation
        .agent_runtime
        .external_agent_id
        .clone()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| "未选择外部 Agent".to_string())?;
    let compact_prompt = compact_prompt_for_agent(&agent_id).ok_or_else(|| {
        format!(
            "{} 不支持从 Kivio 手动触发压缩，请在该 CLI 内使用其自带的 context 命令。",
            get_agent_def(&agent_id)
                .map(|def| def.name)
                .unwrap_or(agent_id.as_str())
        )
    })?;

    if agent_id == "antigravity" {
        let cwd = super::slash::picker_cwd(app, Some(&conversation.id), None)?;
        let (_, commands, _) = super::slash::list_external_cli_slash_commands(
            state,
            &agent_id,
            Some(&conversation.id),
            &cwd,
        )
        .await?;
        if !commands
            .iter()
            .any(|command| command.slash == compact_prompt)
        {
            return Err(
                "当前 Antigravity 会话未公布 /compact；可在 agy 终端中查看可用命令。".into(),
            );
        }
    }
    run_external_cli_slash_command(app, state, conversation, compact_prompt)
        .await?
        .require_completed()?;

    let cwd = resolve_effective_cwd(app, &conversation.id, conversation.project_id.as_deref())?;
    let mut updated =
        compute_external_context_state_with_probe(app, state.inner(), conversation, &cwd).await;

    updated.summary = None;
    updated.last_compressed_at = Some(chrono::Local::now().timestamp());
    updated.warning = None;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_prompt_supported_for_pi_and_claude() {
        assert_eq!(compact_prompt_for_agent("pi"), Some("/compact"));
        assert_eq!(compact_prompt_for_agent("claude"), Some("/compact"));
        assert_eq!(compact_prompt_for_agent("grok"), Some("/compact"));
        assert_eq!(compact_prompt_for_agent("codex"), Some("/compact"));
        assert_eq!(compact_prompt_for_agent("dsh"), Some("/compact"));
        assert_eq!(compact_prompt_for_agent("antigravity"), Some("/compact"));
        assert!(compact_prompt_for_agent("kimi").is_none());
    }
}
