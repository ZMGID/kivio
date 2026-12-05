use super::{acp_result_content, acp_session_update, acp_tool_call_id, head_chars};
use crate::external_agents::types::UnifiedAgentEvent;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

pub(crate) type LateSubagentSink = Arc<dyn Fn(UnifiedAgentEvent) + Send + Sync>;

#[derive(Default)]
pub(super) struct GrokSubagents {
    launches: HashMap<String, Launch>,
    polls: HashMap<String, Option<Uuid>>,
    kills: HashMap<String, Vec<Uuid>>,
    pub(super) late: Option<LateSubagentSink>,
}

struct Launch {
    child: Option<Uuid>,
    attempt: Option<String>,
    in_turn: bool,
    finished: bool,
    steps: Vec<String>,
}

impl GrokSubagents {
    pub(super) fn end_turn(&mut self) {
        self.polls.clear();
        self.kills.clear();
        self.launches.retain(|_, launch| !launch.finished);
        for launch in self.launches.values_mut() {
            launch.in_turn = false;
        }
    }

    pub(super) fn apply(
        &mut self,
        method: &str,
        params: &Value,
        parent: &str,
        mut current: Option<&mut dyn FnMut(UnifiedAgentEvent)>,
    ) -> bool {
        let Some(update) = acp_session_update(params, parent) else {
            return false;
        };
        if matches!(
            method,
            "_x.ai/session_notification" | "x.ai/session_notification" | "_x.ai/session/update"
        ) {
            if update
                .get("parent_session_id")
                .and_then(Value::as_str)
                .is_none_or(|id| id == parent)
            {
                self.notice(update, &mut current);
            }
            return false;
        }
        if method != "session/update" {
            return false;
        }
        if params
            .pointer("/_meta/promptId")
            .and_then(Value::as_str)
            .is_some_and(|id| id.starts_with("subagent-completed-"))
        {
            return true;
        }
        if update.get("sessionUpdate").and_then(Value::as_str) == Some("user_message_chunk") {
            let text = update
                .get("content")
                .and_then(|content| content.get("text"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some((child, status, body)) = parse_grok_subagent_end_notice(text) {
                if let Some((id, launch)) = self
                    .launches
                    .iter_mut()
                    .find(|(_, launch)| launch.child == Some(child) && !launch.finished)
                {
                    publish(
                        id,
                        launch,
                        status,
                        &strip_grok_machine_tags(body),
                        &self.late,
                        &mut current,
                    );
                }
                return true;
            }
            return false;
        }
        if !matches!(
            update.get("sessionUpdate").and_then(Value::as_str),
            Some("tool_call" | "tool_call_update")
        ) {
            return false;
        }
        let Some(id) = acp_tool_call_id(update) else {
            return false;
        };
        let raw = update.get("rawInput").unwrap_or(&Value::Null);
        let output = update.get("rawOutput").unwrap_or(&Value::Null);
        let tool = &update.get("_meta").unwrap_or(&Value::Null)["x.ai/tool"];
        let name = tool["name"]
            .as_str()
            .or_else(|| update.get("title").and_then(Value::as_str));
        let lower_name = name.map(str::to_ascii_lowercase).unwrap_or_default();
        let lower_variant = raw["variant"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let subagent_type = raw["subagent_type"]
            .as_str()
            .or_else(|| raw["subagentType"].as_str());
        let is_spawn = matches!(lower_name.as_str(), "spawn_subagent" | "task")
            || lower_name.contains("spawn subagent")
            || matches!(
                lower_variant.as_str(),
                "task" | "cursortask" | "spawn_subagent"
            );
        if !self.launches.contains_key(&id)
            && tool["namespace"]
                .as_str()
                .is_none_or(|ns| ns == "grok_build")
            && is_spawn
        {
            let Some(emit) = current.as_deref_mut() else {
                return false;
            };
            self.launches.insert(
                id.clone(),
                Launch {
                    child: None,
                    attempt: None,
                    in_turn: true,
                    finished: false,
                    steps: Vec::new(),
                },
            );
            emit(UnifiedAgentEvent::ToolUse {
                id: id.clone(),
                name: "subagent".into(),
                input: json!({
                    "provider": "grok",
                    "description": raw["description"].as_str(),
                    "prompt": raw["prompt"].as_str(),
                    "model": raw["model"].as_str(),
                    "subagent_type": subagent_type,
                }),
            });
        }
        if let Some(launch) = self.launches.get_mut(&id) {
            if !launch.finished {
                let status = update
                    .get("status")
                    .and_then(Value::as_str)
                    .and_then(terminal_status);
                if let Some(status) = status {
                    let content = tool_text(update, output);
                    if status == "completed" && is_grok_async_launch_ack(&content) {
                        launch.child = extract_grok_child_uuid(&content);
                    } else {
                        let result = strip_grok_sync_trailer(&strip_grok_machine_tags(&content));
                        publish(&id, launch, status, result.trim(), &self.late, &mut current);
                    }
                }
            }
            return true;
        }
        // Kill tool calls also target background shell commands; only consume kills of known children.
        if matches!(lower_name.as_str(), "kill_command_or_subagent" | "killtask")
            || matches!(lower_variant.as_str(), "kill" | "killtask")
            || output["type"] == "KillTask"
        {
            let target_ids = grok_target_ids(raw, output);
            if !target_ids.is_empty()
                && target_ids.iter().all(|target| {
                    self.launches
                        .values()
                        .any(|launch| launch.child == Some(*target))
                })
            {
                self.kills.insert(id.clone(), target_ids);
            }
        }
        if let Some(known_targets) = self.kills.get(&id).cloned() {
            if update.get("status").and_then(Value::as_str) == Some("completed") {
                let result = output
                    .get("Result")
                    .or_else(|| output.get("result"))
                    .unwrap_or(&Value::Null);
                let outcome = result["status"]
                    .as_str()
                    .or_else(|| result["outcome"].as_str());
                if matches!(
                    outcome,
                    None | Some("killed" | "already_exited" | "cancelled" | "canceled" | "stopped")
                ) {
                    for child in known_targets {
                        if let Some((id, launch)) = self
                            .launches
                            .iter_mut()
                            .find(|(_, launch)| launch.child == Some(child) && !launch.finished)
                        {
                            publish(id, launch, "cancelled", "", &self.late, &mut current);
                        }
                    }
                }
            }
            return true;
        }
        // Polling is also used for shell commands. Consume only calls explicitly targeting known children.
        if matches!(
            lower_name.as_str(),
            "get_command_or_subagent_output" | "wait_commands_or_subagents" | "taskoutput"
        ) || lower_variant == "taskoutput"
        {
            let ids = grok_target_ids(raw, &Value::Null);
            if !ids.is_empty()
                && ids.iter().all(|id| {
                    self.launches
                        .values()
                        .any(|launch| launch.child == Some(*id))
                })
            {
                self.polls
                    .insert(id.clone(), (ids.len() == 1).then(|| ids[0]));
            }
        }
        let poll = self.polls.get(&id).copied();
        if update.get("status").and_then(Value::as_str) == Some("completed")
            && (poll.is_some() || output["type"] == "TaskOutput")
        {
            let content = tool_text(update, output);
            let result = output
                .get("Result")
                .or_else(|| output.get("result"))
                .unwrap_or(&Value::Null);
            let child = result["task_id"]
                .as_str()
                .or_else(|| result["taskId"].as_str())
                .or_else(|| output["task_id"].as_str())
                .or_else(|| output["taskId"].as_str())
                .and_then(|id| Uuid::parse_str(id.trim()).ok())
                .or_else(|| extract_grok_child_uuid(&content))
                .or_else(|| poll.flatten());
            let (header, body) = content
                .split_once("\n=== Output ===")
                .unwrap_or((&content, ""));
            let status = match result["status"].as_str().or_else(|| {
                header
                    .lines()
                    .find_map(|line| line.strip_prefix("Status: "))
            }) {
                Some(status) => terminal_status(status),
                None => {
                    result["exit_code"]
                        .as_i64()
                        .map(|code| if code == 0 { "completed" } else { "failed" })
                }
            };
            if let (Some(child), Some(status)) = (child, status) {
                if let Some((id, launch)) = self
                    .launches
                    .iter_mut()
                    .find(|(_, launch)| launch.child == Some(child) && !launch.finished)
                {
                    let output = result["output"].as_str().unwrap_or(body);
                    let cleaned = strip_grok_machine_tags(output);
                    publish(id, launch, status, cleaned.trim(), &self.late, &mut current);
                }
            }
        }
        poll.is_some()
    }

    fn notice(
        &mut self,
        update: &Map<String, Value>,
        current: &mut Option<&mut dyn FnMut(UnifiedAgentEvent)>,
    ) {
        let Some(child) = update.get("child_session_id").and_then(uuid) else {
            return;
        };
        let Some((id, launch)) = self
            .launches
            .iter_mut()
            .find(|(_, launch)| launch.child == Some(child) && !launch.finished)
        else {
            return;
        };
        let attempt = update.get("attempt_id").and_then(Value::as_str);
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("subagent_spawned") => launch.attempt = attempt.map(str::to_owned),
            _ if launch
                .attempt
                .as_deref()
                .zip(attempt)
                .is_some_and(|(known, incoming)| known != incoming) => {}
            Some("subagent_progress") => {
                let steps: Vec<_> = update
                    .get("tools_used")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .take(20)
                    .map(|s| head_chars(s, 240))
                    .collect();
                if launch.steps != steps {
                    launch.steps = steps;
                    publish(id, launch, "running", "", &self.late, current);
                }
            }
            Some("subagent_finished") => {
                if let Some(status) = update
                    .get("status")
                    .and_then(Value::as_str)
                    .and_then(terminal_status)
                {
                    let key = if status == "completed" {
                        "output"
                    } else {
                        "error"
                    };
                    let output = update.get(key).and_then(Value::as_str).unwrap_or_default();
                    let cleaned = strip_grok_machine_tags(output);
                    publish(id, launch, status, cleaned.trim(), &self.late, current);
                }
            }
            _ => {}
        }
    }
}

fn publish(
    id: &str,
    launch: &mut Launch,
    status: &str,
    preview: &str,
    late: &Option<LateSubagentSink>,
    current: &mut Option<&mut dyn FnMut(UnifiedAgentEvent)>,
) {
    launch.finished = status != "running";
    let event = UnifiedAgentEvent::SubagentProgress {
        task_id: id.to_owned(),
        status: status.into(),
        preview: head_chars(preview, 4000),
        steps: launch.steps.clone(),
    };
    if launch.in_turn {
        if let Some(emit) = current.as_deref_mut() {
            emit(event);
        }
    } else if let Some(emit) = late {
        emit(event);
    }
}

fn uuid(value: &Value) -> Option<Uuid> {
    Uuid::parse_str(value.as_str()?.trim()).ok()
}

fn grok_target_ids(raw: &Value, output: &Value) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for key in ["task_ids", "taskIds"] {
        if let Some(items) = raw[key].as_array() {
            for item in items {
                let Some(parsed) = uuid(item) else {
                    return Vec::new();
                };
                if !ids.contains(&parsed) {
                    ids.push(parsed);
                }
            }
        }
    }
    for candidate in [
        &raw["task_id"],
        &raw["taskId"],
        &output["task_id"],
        &output["taskId"],
        &output["Result"]["task_id"],
        &output["Result"]["taskId"],
        &output["result"]["task_id"],
        &output["result"]["taskId"],
    ] {
        if let Some(raw_str) = candidate.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            let Ok(parsed) = Uuid::parse_str(raw_str) else {
                return Vec::new();
            };
            if !ids.contains(&parsed) {
                ids.push(parsed);
            }
        }
    }
    ids
}

fn is_grok_async_launch_ack(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    lower.contains("subagent started in background")
        || (lower.contains("subagent_id:") && lower.contains("get_command_or_subagent_output"))
}

fn extract_grok_child_uuid(content: &str) -> Option<Uuid> {
    for line in content.lines() {
        let trimmed = line.trim();
        for prefix in ["subagent_id:", "Agent ID:"] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                let token = rest.split_whitespace().next().unwrap_or("");
                if let Ok(parsed) = Uuid::parse_str(token) {
                    return Some(parsed);
                }
            }
        }
        if let Some(inner) = trimmed
            .strip_prefix("=== Task ")
            .and_then(|rest| rest.strip_suffix(" ==="))
        {
            if let Ok(parsed) = Uuid::parse_str(inner.trim()) {
                return Some(parsed);
            }
        }
    }
    None
}

fn strip_grok_sync_trailer(content: &str) -> String {
    content
        .lines()
        .take_while(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with("Agent ID:") && !trimmed.starts_with("subagent_id:")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_grok_machine_tags(text: &str) -> String {
    let mut out = text.to_owned();
    for (open, close) in [
        ("<subagent_meta>", "</subagent_meta>"),
        ("<subagent_result>", "</subagent_result>"),
    ] {
        loop {
            let Some(start) = out.find(open) else {
                break;
            };
            if let Some(rel_end) = out[start + open.len()..].find(close) {
                let end = start + open.len() + rel_end + close.len();
                out.replace_range(start..end, "");
            } else {
                out.truncate(start);
                break;
            }
        }
    }
    out
}

fn parse_grok_subagent_end_notice(text: &str) -> Option<(Uuid, &'static str, &str)> {
    let rest = text.trim_start().strip_prefix("Background subagent \"")?;
    let (raw_id, mut after) = rest.split_once('"')?;
    let id = Uuid::parse_str(raw_id.trim()).ok()?;
    after = after.trim_start();
    // Skip optional `(description)` with balanced parentheses.
    if after.starts_with('(') {
        let mut depth = 0usize;
        let mut end_idx = None;
        for (idx, ch) in after.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end_idx = Some(idx + ch.len_utf8());
                        break;
                    }
                }
                _ => {}
            }
        }
        after = &after[end_idx?..];
        after = after.trim_start();
    }
    for (word, mapped) in [
        ("completed", "completed"),
        ("succeeded", "completed"),
        ("failed", "failed"),
        ("cancelled", "cancelled"),
        ("canceled", "cancelled"),
    ] {
        if let Some(tail) = after.strip_prefix(word) {
            let body = tail
                .trim_start_matches(['.', ':', ' ', '\t'])
                .trim_start_matches('\n');
            return Some((id, mapped, body));
        }
    }
    None
}

fn tool_text(update: &Map<String, Value>, output: &Value) -> String {
    output["text"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| acp_result_content(update, None))
        .unwrap_or_default()
}

fn terminal_status(status: &str) -> Option<&'static str> {
    match status {
        "completed" | "success" => Some("completed"),
        "failed" | "error" => Some("failed"),
        "cancelled" | "canceled" => Some("cancelled"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grok_subagent_poll_uses_the_returned_identity_and_task_status() {
        let mut state = GrokSubagents::default();
        let a = "00000000-0000-4000-8000-000000000001";
        let b = "00000000-0000-4000-8000-000000000002";
        let mut events = Vec::new();
        let mut update = |value| {
            state.apply(
                "session/update",
                &json!({"sessionId":"parent","update":value}),
                "parent",
                Some(&mut |event| events.push(event)),
            )
        };
        for (call, child) in [("spawn-a", a), ("spawn-b", b)] {
            assert!(update(
                json!({"sessionUpdate":"tool_call", "toolCallId":call,
                "title":"spawn_subagent", "rawInput":{"description":"Review"}})
            ));
            assert!(update(
                json!({"sessionUpdate":"tool_call_update", "toolCallId":call, "status":"completed",
                "rawOutput":{"type":"Text", "text":format!("Subagent started in background.\nsubagent_id: {child}")}})
            ));
        }
        assert!(update(
            json!({"sessionUpdate":"tool_call", "toolCallId":"wait", "title":"get_command_or_subagent_output",
            "rawInput":{"task_ids":[a,b]}})
        ));
        assert!(update(
            json!({"sessionUpdate":"tool_call_update", "toolCallId":"wait", "status":"completed",
            "rawOutput":{"type":"TaskOutput","Result":{"task_id":a,"status":"running","exit_code":0}}})
        ));
        assert!(update(
            json!({"sessionUpdate":"tool_call_update", "toolCallId":"wait", "status":"completed",
            "rawOutput":{"type":"TaskOutput","Result":{"task_id":b,"status":"completed","output":"Only B is done"}}})
        ));
        assert!(!update(
            json!({"sessionUpdate":"tool_call", "toolCallId":"shell-wait", "title":"get_command_or_subagent_output",
            "rawInput":{"task_ids":["call-shell"]}})
        ));
        assert_eq!(events.len(), 3);
        assert!(
            matches!(&events[2], UnifiedAgentEvent::SubagentProgress { task_id, status, preview, .. }
            if task_id == "spawn-b" && status == "completed" && preview == "Only B is done")
        );
    }

    #[test]
    fn grok_subagents_handle_extension_update_singular_ids_machine_tags_kill_and_wake_notice() {
        let mut state = GrokSubagents::default();
        let a = "00000000-0000-4000-8000-000000000011";
        let b = "00000000-0000-4000-8000-000000000012";
        let c = "00000000-0000-4000-8000-000000000013";
        let mut events = Vec::new();
        let mut apply = |method: &str, value: Value| {
            state.apply(
                method,
                &json!({"sessionId":"parent","update":value}),
                "parent",
                Some(&mut |event| events.push(event)),
            )
        };
        for (call, child) in [("spawn-a", a), ("spawn-b", b), ("spawn-c", c)] {
            assert!(apply(
                "session/update",
                json!({"sessionUpdate":"tool_call","toolCallId":call,"title":"Spawn Subagent",
                    "rawInput":{"description":"Audit","subagentType":"research","variant":"task"}}),
            ));
            assert!(apply(
                "session/update",
                json!({"sessionUpdate":"tool_call_update","toolCallId":call,"status":"completed",
                    "rawOutput":{"text":format!("subagent_id: {child}\nUse get_command_or_subagent_output to inspect.")}}),
            ));
        }
        // 1) _x.ai/session/update progress + singular task_id poll stripping <subagent_result>
        assert!(!apply(
            "_x.ai/session/update",
            json!({"sessionUpdate":"subagent_progress","child_session_id":a,"tools_used":["Read src/main.rs"]}),
        ));
        assert!(apply(
            "session/update",
            json!({"sessionUpdate":"tool_call","toolCallId":"poll-a","title":"TaskOutput","rawInput":{"taskId":a}}),
        ));
        assert!(apply(
            "session/update",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"poll-a","status":"completed",
                "rawOutput":{"type":"TaskOutput","Result":{"taskId":a,"status":"completed",
                    "output":"Clean report\n<subagent_result>{\"tokens\":42}</subagent_result>\n<subagent_meta>hidden"}}}),
        ));
        // 2) kill_command_or_subagent marks child b cancelled
        assert!(apply(
            "session/update",
            json!({"sessionUpdate":"tool_call","toolCallId":"kill-b","title":"kill_command_or_subagent","rawInput":{"task_id":b}}),
        ));
        assert!(apply(
            "session/update",
            json!({"sessionUpdate":"tool_call_update","toolCallId":"kill-b","status":"completed","rawOutput":{"Result":{"status":"killed"}}}),
        ));
        // 3) user_message_chunk wake notice marks child c completed
        assert!(apply(
            "session/update",
            json!({"sessionUpdate":"user_message_chunk","content":{"text":format!("Background subagent \"{c}\" (Audit (phase 1)) completed: Wake summary<subagent_meta>meta</subagent_meta>")}}),
        ));

        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::SubagentProgress { task_id, status, preview, steps }
                if task_id == "spawn-a" && status == "completed" && preview == "Clean report" && steps == &vec!["Read src/main.rs".to_string()]
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::SubagentProgress { task_id, status, .. }
                if task_id == "spawn-b" && status == "cancelled"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            UnifiedAgentEvent::SubagentProgress { task_id, status, preview, .. }
                if task_id == "spawn-c" && status == "completed" && preview == "Wake summary"
        )));
    }
}
