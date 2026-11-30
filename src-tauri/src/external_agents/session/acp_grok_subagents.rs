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
            "_x.ai/session_notification" | "x.ai/session_notification"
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
        if !self.launches.contains_key(&id)
            && tool["namespace"]
                .as_str()
                .is_none_or(|ns| ns == "grok_build")
            && (matches!(name, Some("spawn_subagent" | "Task" | "task"))
                || matches!(raw["variant"].as_str(), Some("Task" | "CursorTask")))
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
                    "subagent_type": raw["subagent_type"].as_str(),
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
                    if status == "completed"
                        && content.starts_with("Subagent started in background.")
                    {
                        launch.child = content.lines().find_map(|line| {
                            Uuid::parse_str(line.strip_prefix("subagent_id:")?.trim()).ok()
                        });
                    } else {
                        let result = content
                            .lines()
                            .take_while(|line| !line.starts_with("Agent ID:"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        publish(&id, launch, status, result.trim(), &self.late, &mut current);
                    }
                }
            }
            return true;
        }
        // Polling is also used for shell commands. Consume only calls explicitly targeting known children.
        if matches!(
            name,
            Some("get_command_or_subagent_output" | "wait_commands_or_subagents")
        ) || raw["variant"] == "TaskOutput"
        {
            if let Some(ids) = raw["task_ids"].as_array().filter(|ids| !ids.is_empty()) {
                let is_child = |value: &Value| {
                    let id = uuid(value);
                    id.is_some() && self.launches.values().any(|launch| launch.child == id)
                };
                if ids.iter().all(is_child) {
                    self.polls.insert(
                        id.clone(),
                        (ids.len() == 1).then(|| uuid(&ids[0])).flatten(),
                    );
                }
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
            let child = result["task_id"].as_str().or_else(|| {
                content
                    .lines()
                    .next()?
                    .strip_prefix("=== Task ")?
                    .strip_suffix(" ===")
            });
            let child = match child {
                Some(id) => Uuid::parse_str(id).ok(),
                None => poll.flatten(),
            };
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
                    let output = output.split("<subagent_meta>").next().unwrap_or_default();
                    publish(id, launch, status, output.trim(), &self.late, &mut current);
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
                    publish(id, launch, status, output, &self.late, current);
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
    Uuid::parse_str(value.as_str()?).ok()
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
}
