//! Goal evidence is drawn from saved messages AND the exact live protocol run.
//! Tool results are folded into that run synchronously, including within a tool batch.
use serde::Deserialize;

use crate::chat::protocol::{
    ChatRunSnapshot, ChatRunStatus, ChatToolArtifactPayload, ChatToolPayload,
};
use crate::chat::types::{Conversation, GoalCriterion, GoalEvidenceKind, GoalStatus};
use crate::native_tools::{BackgroundCommandStatus, ShellToolOutcome};

fn normalized_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = if let Some(rest) = path.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_string()
    };
    if path.as_bytes().get(1) == Some(&b':') || path.starts_with("//") {
        path.to_lowercase()
    } else {
        path
    }
}

fn artifact_matches(artifact: &ChatToolArtifactPayload, reference: &str) -> bool {
    artifact.id.as_deref() == Some(reference)
        || artifact.name == reference
        || artifact
            .path
            .as_deref()
            .is_some_and(|path| normalized_path(path) == normalized_path(reference))
}

/// Shared by progress reporting and completion: never label an unresolved claim verified.
/// `current_run` is a model attestation bound to its real assistant message, not a test result.
pub(super) fn refresh(
    conversation: &mut Conversation,
    live: Option<&ChatRunSnapshot>,
    workspace_busy: bool,
) -> Vec<String> {
    let live = live.filter(|run| {
        run.status == ChatRunStatus::Running
            && run.conversation_id == conversation.id
            && conversation
                .goal_state
                .as_ref()
                .is_some_and(|goal| goal.active_run_id.as_deref() == Some(run.run_id.as_str()))
    });
    let messages = &conversation.messages[conversation.context_clear_start_index()..];
    let mut tools: Vec<ChatToolPayload> = messages
        .iter()
        .flat_map(|message| message.tool_calls.iter())
        .map(|record| ChatToolPayload::from_record(record, String::new()))
        .collect();
    if let Some(run) = live {
        for tool in &run.tools {
            if let Some(existing) = tools.iter_mut().find(|item| item.id == tool.id) {
                *existing = tool.clone();
            } else {
                tools.push(tool.clone());
            }
        }
    }
    let artifacts: Vec<ChatToolArtifactPayload> = messages
        .iter()
        .flat_map(|message| message.artifacts.iter())
        .map(Into::into)
        .chain(
            tools
                .iter()
                .filter(|tool| tool.status == "success")
                .flat_map(|tool| tool.artifacts.clone()),
        )
        .collect();
    let message_ids: Vec<_> = messages
        .iter()
        .filter(|message| message.role == "assistant")
        .map(|message| message.id.as_str())
        .collect();
    let Some(goal) = conversation.goal_state.as_mut() else {
        return Vec::new();
    };
    let mut errors = Vec::new();
    for criterion in &mut goal.criteria {
        if criterion.evidence_kind.as_deref() == Some("model_self_check")
            && criterion.evidence_ref.as_deref() == Some("current_run")
        {
            if let Some(run) = live {
                criterion.evidence_ref = Some(run.message_id.clone());
            }
        }
        let error = validate(
            criterion,
            &tools,
            &artifacts,
            &message_ids,
            live,
            workspace_busy,
        );
        criterion.verified = error.is_none();
        if let Some(error) = error {
            errors.push(format!("{}: {error}", criterion.id));
        }
    }
    if super::is_running(goal.status) {
        goal.status = if !goal.criteria.is_empty() && errors.is_empty() {
            GoalStatus::Verifying
        } else {
            GoalStatus::Active
        };
    }
    errors
}

fn validate(
    criterion: &GoalCriterion,
    tools: &[ChatToolPayload],
    artifacts: &[ChatToolArtifactPayload],
    message_ids: &[&str],
    live: Option<&ChatRunSnapshot>,
    workspace_busy: bool,
) -> Option<&'static str> {
    let Some(kind) = criterion.required_evidence_kind else {
        return Some("call initialize_goal_criteria with the existing criteria and their required evidence kinds");
    };
    if criterion
        .evidence
        .as_deref()
        .is_none_or(|text| text.trim().is_empty())
    {
        return Some("report concrete evidence for this criterion");
    }
    let reference = criterion.evidence_ref.as_deref().unwrap_or("").trim();
    if reference.is_empty() {
        return Some("evidence reference is empty");
    }
    if criterion.evidence_kind.as_deref() != Some(kind.as_str()) {
        return Some(match kind {
            GoalEvidenceKind::ToolResult => {
                "this criterion requires tool_result evidence from a successful command exit"
            }
            GoalEvidenceKind::Artifact => "this criterion requires artifact evidence",
            GoalEvidenceKind::Source => "this criterion requires source evidence",
            GoalEvidenceKind::ModelSelfCheck => "this criterion requires model_self_check evidence",
        });
    }
    match kind {
        GoalEvidenceKind::ToolResult => {
            if workspace_busy {
                return Some("wait for this conversation's background work to finish before verifying a command check");
            }
            validate_command_check(tools, reference)
        }
        GoalEvidenceKind::Artifact => {
            (!artifacts.iter().any(|artifact| artifact_matches(artifact, reference)))
                .then_some("artifact not found in successful tool results or saved deliverables; use its returned artifact ID or full path")
        }
        GoalEvidenceKind::Source => {
            (!(reference.starts_with("https://") || reference.starts_with("http://")))
                .then_some("source evidence requires an http(s) URL")
        }
        GoalEvidenceKind::ModelSelfCheck => {
            (!(message_ids.contains(&reference) || live.is_some_and(|run| run.message_id == reference)))
                .then_some("model self-check requires current_run or an existing assistant message ID")
        }
    }
}

fn shell_outcome(tool: &ChatToolPayload) -> Option<ShellToolOutcome> {
    if tool.source != "native" || !matches!(tool.name.as_str(), "bash" | "bash_output") {
        return None;
    }
    ShellToolOutcome::deserialize(tool.structured_content.as_ref()?).ok()
}

fn workspace_may_have_changed(tool: &ChatToolPayload) -> bool {
    if !matches!(
        tool.status.as_str(),
        "running" | "success" | "error" | "cancelled"
    ) {
        return false;
    }
    if tool.source != "native" {
        return true;
    }
    let name = tool.name.as_str();
    !super::is_goal_tool_name(name)
        && !crate::chat::todo::is_agent_todo_tool_name(name)
        && (name == "wait"
            || !crate::mcp::native_registry::find_entry(name).is_some_and(|entry| entry.read_only))
}

fn legacy_background_work_unsettled(tools: &[ChatToolPayload]) -> bool {
    let mut jobs = std::collections::HashSet::new();
    for tool in tools {
        if tool.source == "native"
            && matches!(tool.name.as_str(), "task" | "eval")
            && matches!(
                tool.status.as_str(),
                "running" | "success" | "cancelled" | "error"
            )
        {
            // These legacy calls could return before a worker finished. Their
            // result can be updated later and does not prove when a worker settled.
            return true;
        }
        let Some(outcome) = shell_outcome(tool) else {
            continue;
        };
        let Some(job) = outcome.job_id else { continue };
        match (tool.name.as_str(), outcome.status) {
            ("bash", BackgroundCommandStatus::Running) => {
                jobs.insert(job);
            }
            (
                "bash_output",
                BackgroundCommandStatus::Exited { .. } | BackgroundCommandStatus::Killed,
            ) => {
                jobs.remove(&job);
            }
            _ => {}
        }
    }
    !jobs.is_empty()
}

fn validate_command_check(tools: &[ChatToolPayload], reference: &str) -> Option<&'static str> {
    let Some(index) = tools.iter().position(|tool| tool.id == reference) else {
        return Some("tool call not found; cite the tool-call ID for the command check");
    };
    let tool = &tools[index];
    let Some(outcome) = shell_outcome(tool).filter(|outcome| {
        matches!(
            outcome.status,
            BackgroundCommandStatus::Exited { code: Some(0) }
        ) && tool.status == "success"
            && tool.error.is_none()
    }) else {
        return Some("cite a native command with exit code 0; use bash_output for a finished background command");
    };
    let anchor = if tool.name == "bash_output" {
        let Some(job) = outcome.job_id else {
            return Some(
                "the background command receipt has no job ID; re-run the check in the foreground",
            );
        };
        let Some(launch) = tools[..index].iter().position(|candidate| {
            candidate.name == "bash"
                && shell_outcome(candidate).is_some_and(|launch| {
                    matches!(launch.status, BackgroundCommandStatus::Running)
                        && launch.job_id.as_deref() == Some(job.as_str())
                })
        }) else {
            return Some("the background command launch is absent from this history; re-run the check in the foreground");
        };
        launch
    } else {
        index
    };
    if shell_outcome(&tools[anchor])
        .and_then(|launch| launch.workspace_busy_at_start)
        .unwrap_or_else(|| legacy_background_work_unsettled(&tools[..anchor]))
    {
        return Some("background work could change the workspace during this check; wait for it to finish, then re-run the check");
    }
    tools[anchor + 1..]
        .iter()
        .any(workspace_may_have_changed)
        .then_some("the workspace may have changed after this check started; re-run the check and cite its new ID")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn conversation() -> Conversation {
        let mut conversation: Conversation = serde_json::from_value(json!({
            "id":"conv", "title":"Goal test", "provider_id":"test", "model":"test",
            "messages":[], "created_at":0, "updated_at":0
        }))
        .unwrap();
        super::super::start(&mut conversation, "Produce a document and check it").unwrap();
        let goal = conversation.goal_state.as_mut().unwrap();
        goal.active_run_id = Some("run".into());
        goal.criteria = vec![
            criterion("c1", "artifact", "art_doc"),
            criterion("c2", "model_self_check", "current_run"),
        ];
        conversation
    }

    fn criterion(id: &str, kind: &str, reference: &str) -> GoalCriterion {
        GoalCriterion {
            id: id.into(),
            text: "Requirement".into(),
            required_evidence_kind: Some(serde_json::from_value(json!(kind)).unwrap()),
            verified: false,
            evidence: Some("The delivered plan contains four focus sessions and breaks".into()),
            evidence_kind: Some(kind.into()),
            evidence_ref: Some(reference.into()),
        }
    }

    fn tool(id: &str, name: &str, status: &str) -> ChatToolPayload {
        serde_json::from_value(json!({
            "id":id,"name":name,"source":"native","status":status,"argumentsPreview":"{}",
            "round":1,"sensitive":false,"artifacts":[],"completedAt":1
        }))
        .unwrap()
    }

    fn successful_check(id: &str) -> ChatToolPayload {
        let mut check = tool(id, "bash", "success");
        check.structured_content = Some(json!({"status":"exited","code":0}));
        check
    }

    fn live() -> ChatRunSnapshot {
        let mut write = tool("call_write", "write", "success");
        write.artifacts.push(
            serde_json::from_value(json!({
                "id":"art_doc", "name":"plan.md", "mimeType":"text/markdown", "dataUrl":"",
                "path":r"\\?\C:\Users\tester\plan.md"
            }))
            .unwrap(),
        );
        serde_json::from_value(json!({
            "protocolVersion":1,"conversationId":"conv","runId":"run","messageId":"assistant",
            "lastSeq":3,"baseRevision":0,"status":"running","content":"Delivered plan", "reasoning":"",
            "segments":[],"tools":[write],"subagents":[],"pendingInteractions":[],"warnings":[]
        })).unwrap()
    }

    #[test]
    fn live_artifact_and_self_check_validate_before_final_message_is_saved() {
        let mut conversation = conversation();
        assert!(conversation.messages.is_empty());
        assert!(refresh(&mut conversation, Some(&live()), false).is_empty());
        let goal = conversation.goal_state.unwrap();
        assert_eq!(goal.status, GoalStatus::Verifying);
        assert!(goal.criteria.iter().all(|item| item.verified));
        assert_eq!(goal.criteria[1].evidence_ref.as_deref(), Some("assistant"));
    }

    #[test]
    fn windows_artifact_id_name_and_path_spellings_resolve_the_same_record() {
        for reference in [
            "art_doc",
            "plan.md",
            "C:/Users/tester/plan.md",
            r"C:\Users\tester\plan.md",
            r"\\?\C:\Users\tester\plan.md",
        ] {
            let mut conversation = conversation();
            conversation.goal_state.as_mut().unwrap().criteria[0].evidence_ref =
                Some(reference.into());
            assert!(
                refresh(&mut conversation, Some(&live()), false).is_empty(),
                "{reference}"
            );
        }
    }

    #[test]
    fn missing_failed_or_foreign_run_evidence_is_not_verified() {
        let mut conversation = conversation();
        let mut run = live();
        run.tools[0].status = "error".into();
        assert!(!refresh(&mut conversation, Some(&run), false).is_empty());
        assert!(!conversation.goal_state.as_ref().unwrap().criteria[0].verified);
        run = live();
        run.run_id = "old-run".into();
        assert_eq!(refresh(&mut conversation, Some(&run), false).len(), 2);
        run = live();
        run.conversation_id = "other".into();
        assert_eq!(refresh(&mut conversation, Some(&run), false).len(), 2);
    }

    #[test]
    fn check_followed_by_a_write_in_the_same_second_requires_rechecking() {
        let mut conversation = conversation();
        conversation.goal_state.as_mut().unwrap().criteria =
            vec![criterion("c1", "tool_result", "check")];
        let mut run = live();
        run.tools = vec![successful_check("check")];
        assert!(refresh(&mut conversation, Some(&run), false).is_empty());
        run.tools.push(tool("write", "write", "success"));
        assert!(refresh(&mut conversation, Some(&run), false)[0].contains("re-run"));
        assert!(!conversation.goal_state.as_ref().unwrap().criteria[0].verified);
        run.tools.push(successful_check("recheck"));
        conversation.goal_state.as_mut().unwrap().criteria[0].evidence_ref = Some("recheck".into());
        assert!(refresh(&mut conversation, Some(&run), false).is_empty());
    }

    #[test]
    fn command_evidence_remembers_overlapping_work_after_the_job_exits() {
        let mut launch = tool("launch", "bash", "success");
        launch.structured_content = Some(json!({"status":"running","job_id":"writer"}));
        let mut check = successful_check("check");
        let mut finished = tool("finished", "bash_output", "success");
        finished.structured_content = Some(json!({"status":"exited","code":0,"job_id":"writer"}));

        for busy in [None, Some(true)] {
            if let Some(busy) = busy {
                check.structured_content.as_mut().unwrap()["workspace_busy_at_start"] = json!(busy);
            }
            let tools = [launch.clone(), check.clone(), finished.clone()];
            assert!(validate_command_check(&tools, "check").is_some());
        }
        let recheck = successful_check("recheck");
        assert!(
            validate_command_check(&[launch.clone(), finished, recheck.clone()], "recheck")
                .is_none()
        );
        let mut recheck = recheck;
        recheck.structured_content.as_mut().unwrap()["workspace_busy_at_start"] = json!(false);
        assert!(validate_command_check(&[launch, recheck], "recheck").is_none());
    }

    #[test]
    fn eval_and_external_tools_invalidate_command_evidence() {
        for (name, source) in [("eval", "native"), ("write_file", "mcp")] {
            let mut mutation = tool("mutation", name, "success");
            mutation.source = source.into();
            assert!(
                validate_command_check(&[successful_check("check"), mutation], "check").is_some()
            );
        }
        for name in ["task", "eval"] {
            assert!(validate_command_check(
                &[tool("earlier", name, "success"), successful_check("check")],
                "check"
            )
            .is_some());
        }
    }

    #[test]
    fn executable_criterion_requires_a_current_successful_command_exit() {
        let mut conversation = conversation();
        let mut check = serde_json::to_value(criterion("c1", "artifact", "art_doc")).unwrap();
        check["required_evidence_kind"] = json!("tool_result");
        conversation.goal_state.as_mut().unwrap().criteria =
            vec![serde_json::from_value(check).unwrap()];
        let mut run = live();
        assert!(!refresh(&mut conversation, Some(&run), false).is_empty());

        let check = &mut conversation.goal_state.as_mut().unwrap().criteria[0];
        check.evidence_kind = Some("tool_result".into());
        check.evidence_ref = Some("start".into());
        let mut started = tool("start", "bash", "success");
        started.structured_content = Some(json!({"status":"running","job_id":"job"}));
        run.tools.push(started);
        assert!(!refresh(&mut conversation, Some(&run), false).is_empty());

        let check = &mut conversation.goal_state.as_mut().unwrap().criteria[0];
        check.evidence_ref = Some("exit".into());
        let mut exited = tool("exit", "bash_output", "success");
        exited.structured_content = Some(json!({"status":"exited","code":0,"job_id":"job"}));
        run.tools.push(exited);
        run.tools.push(tool("todo", "todo_write", "success"));
        assert!(refresh(&mut conversation, Some(&run), false).is_empty());
        assert!(!refresh(&mut conversation, Some(&run), true).is_empty());

        run.tools.push(tool("changed", "bash", "error"));
        assert!(!refresh(&mut conversation, Some(&run), false).is_empty());
        let changed = run.tools.pop().unwrap();
        let poll = run.tools.iter().position(|tool| tool.id == "exit").unwrap();
        run.tools.insert(poll, changed);
        assert!(!refresh(&mut conversation, Some(&run), false).is_empty());
    }

    #[test]
    fn only_native_successful_process_exits_can_verify_a_command_check() {
        let mut conversation = conversation();
        conversation.goal_state.as_mut().unwrap().criteria =
            vec![criterion("c1", "tool_result", "check")];
        let mut run = live();
        run.tools = vec![successful_check("check")];
        assert!(refresh(&mut conversation, Some(&run), false).is_empty());

        let mut check = successful_check("check");
        check.source = "mcp".into();
        run.tools[0] = check;
        assert!(!refresh(&mut conversation, Some(&run), false).is_empty());
        for code in [json!(null), json!(1)] {
            run.tools[0] = successful_check("check");
            run.tools[0].structured_content = Some(json!({"status":"exited","code":code}));
            assert!(!refresh(&mut conversation, Some(&run), false).is_empty());
        }
    }

    #[test]
    fn saved_tool_artifacts_work_without_message_level_artifacts() {
        let mut conversation = conversation();
        conversation.messages.push(serde_json::from_value(json!({
            "id":"assistant","role":"assistant","content":"Plan","timestamp":0,
            "artifacts":[], "tool_calls":[{
                "id":"write", "name":"write", "source":"native", "arguments":"{}", "status":"success",
                "round":1,"sensitive":false,"artifacts":[{
                    "id":"art_doc","name":"plan.md","mime_type":"text/markdown","data_url":""
                }]
            }]
        })).unwrap());
        conversation.goal_state.as_mut().unwrap().criteria[1].evidence_ref =
            Some("assistant".into());
        assert!(refresh(&mut conversation, None, false).is_empty());
    }
}
