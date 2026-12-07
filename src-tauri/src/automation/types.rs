use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;

pub const ALLOWED_NODE_TYPES: &[&str] = &[
    "trigger.manual",
    "trigger.schedule",
    "trigger.hotkey",
    "action.bot",
    "action.agent",
    "action.notify",
    "action.http",
    "action.set",
    "action.clipboard",
    "action.file",
    "action.command",
    "logic.if",
    "logic.switch",
    "logic.delay",
    "agent.runtime",
    "agent.context",
    "agent.tool",
    "agent.skill",
];

pub fn allowed_node_types_csv() -> String {
    ALLOWED_NODE_TYPES.join(", ")
}

/// Compact schema returned on `automation action=upsert` validation errors so the
/// model can fix a graph without probing. The always-on tool description stays
/// short; detailed guidance can live in ordinary skills.
pub const UPSERT_MINIMAL_EXAMPLE: &str = r#"{
  "name": "AI briefing",
  "enabled": false,
  "nodes": [
    {"id": "t", "type": "trigger.manual", "data": {"label": "Manual"}},
    {"id": "a", "type": "action.agent", "data": {"label": "Write"}},
    {"id": "ctx", "type": "agent.context", "data": {"label": "Prompt", "agent": {"prompt": "Do the user's task using {{output}}."}}},
    {"id": "rt", "type": "agent.runtime", "data": {"label": "Runtime", "agent": {"runtimeKind": "builtin"}}},
    {"id": "n", "type": "action.notify", "data": {"label": "Notify", "notify": {"body": "{{output}}"}}}
  ],
  "edges": [
    {"id": "e1", "source": "t", "target": "a"},
    {"id": "e2", "source": "a", "target": "n"},
    {"id": "er", "source": "rt", "target": "a", "sourceHandle": "slot", "targetHandle": "runtime"},
    {"id": "ec", "source": "ctx", "target": "a", "sourceHandle": "slot", "targetHandle": "context"}
  ]
}"#;

pub fn upsert_schema_hint() -> String {
    format!(
        "Allowed node types (exact strings): {types}.\n\
Submit ONE complete graph. Do NOT glob the repo and do NOT dry_run-probe types one at a time. dry_run is only for a finished candidate.\n\
Node data:\n\
- trigger.manual: {{}}\n\
- trigger.schedule: data.schedule {{kind: daily|weekdays|interval, hour 0-23, minute 0-59, intervalMinutes}}\n\
- trigger.hotkey: data.hotkey {{accelerator e.g. CommandOrControl+Shift+B}}\n\
- action.bot: data.bot {{botId, mode: inline|handoff, prompt, subject?, newTopic?}} — preferred single-node way to run a Kivio Bot inline in the pipeline or hand off to its chat!\n\
- action.agent: label only. Put prompt/runtime/tools/skills on slot nodes (agent.context / agent.runtime / agent.tool / agent.skill) with edges sourceHandle=slot, targetHandle=runtime|context|tool|skill, target=the action.agent id.\n\
- action.notify: data.notify {{body}}  action.http: data.http {{method GET|POST|PUT|PATCH|DELETE, url, headers, body}}\n\
- action.set: data.set {{fields:[{{key,value}}]}}  action.clipboard: data.clipboard {{op: copy|read, text}}\n\
- action.file: data.file {{op: read|write, path, content}}  action.command: data.command {{command, cwd, timeoutSeconds, continueOnFail}}\n\
- logic.if: data.if {{op: contains|equals|notEmpty, value}}; outgoing sourceHandle true|false\n\
- logic.switch: data.switch {{cases:[{{id, op, value}}]}}; handles = case ids + default\n\
- logic.delay: data.delay {{seconds>=1}}\n\
- agent.runtime: data.agent {{runtimeKind: builtin|chat|external|bot, botId, providerId, model, externalAgentId}}\n\
- agent.context: data.agent {{prompt}}  agent.tool: data.agent {{toolIds}}  agent.skill: data.agent {{skillIds}}\n\
Main edges: {{id, source, target}}. Templates: {{{{output}}}} previous text; {{{{json.path}}}} previous JSON; {{{{nodes.<nodeId>#/json/path}}}} upstream node JSON pointer; automation action=run input is {{{{json.input.*}}}}.\n\
Omit node positions (auto-layout). Leave enabled=false until the user wants schedule/hotkey live. PDF/Word/Excel output = action.agent; attach an installed document skill with agent.skill if one exists — there is no dedicated output node.\n\
Minimal example: {example}",
        types = allowed_node_types_csv(),
        example = UPSERT_MINIMAL_EXAMPLE,
    )
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Vec2 {
    pub x: f64,
    pub y: f64,
}

impl Default for Vec2 {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Viewport {
    pub x: f64,
    pub y: f64,
    pub zoom: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowNode {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(default)]
    pub position: Vec2,
    #[serde(default)]
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Automation {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub nodes: Vec<FlowNode>,
    #[serde(default)]
    pub edges: Vec<FlowEdge>,
    #[serde(default)]
    pub viewport: Viewport,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationMeta {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub trigger_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_ids: Vec<String>,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunOrigin {
    Manual,
    Schedule,
    Hotkey,
    Agent,
}

impl RunOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Schedule => "schedule",
            Self::Hotkey => "hotkey",
            Self::Agent => "agent",
        }
    }

    pub fn is_production(self) -> bool {
        matches!(self, Self::Schedule | Self::Hotkey)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeOutput {
    pub text: String,
    pub json: serde_json::Value,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub sources: std::collections::BTreeMap<String, serde_json::Value>,
}

/// Application-layer request for executing an `action.agent` node. The graph runner owns only
/// automation data; settings, chat generations, MCP tools and runtime selection are assembled by
/// the application coordinator.
#[derive(Debug, Clone)]
pub(crate) struct AgentNodeRequest {
    pub automation_id: String,
    pub run_id: String,
    pub node_id: String,
    pub spec: serde_json::Value,
}

#[derive(Debug, Clone)]
pub(crate) struct BotNodeRequest {
    pub automation_id: String,
    pub automation_name: String,
    pub run_id: String,
    pub node_id: String,
    pub bot_id: String,
    pub mode: String,
    pub prompt: String,
    pub subject: Option<String>,
    pub new_topic: bool,
}

impl NodeOutput {
    pub fn from_text(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            json: serde_json::json!({ "text": text }),
            text,
            sources: Default::default(),
        }
    }

    pub fn with_json(text: impl Into<String>, json: serde_json::Value) -> Self {
        Self {
            text: text.into(),
            json,
            sources: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunEvent {
    pub kind: String,
    pub automation_id: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationHandoff {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<crate::bots::peer::PeerRequestStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunNode {
    pub node_id: String,
    pub node_type: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<NodeOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<NodeOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<AutomationHandoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRun {
    pub id: String,
    pub automation_id: String,
    pub origin: String,
    pub status: String,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub nodes: Vec<AutomationRunNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunSummary {
    pub id: String,
    pub origin: String,
    pub status: String,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunStarted {
    pub run_id: String,
}

impl Automation {
    pub fn meta(&self) -> AutomationMeta {
        let first_trigger = self
            .nodes
            .iter()
            .find(|node| {
                node.node_type.starts_with("trigger.")
                    && !node
                        .data
                        .get("disabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
            })
            .or_else(|| {
                self.nodes
                    .iter()
                    .find(|node| node.node_type.starts_with("trigger."))
            });
        let trigger_type = first_trigger.map(|node| node.node_type.clone());
        let trigger_detail = first_trigger.and_then(|node| match node.node_type.as_str() {
            "trigger.schedule" => {
                let sched = node.data.get("schedule")?;
                let kind = sched
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("daily");
                if kind == "interval" {
                    let mins = sched
                        .get("intervalMinutes")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(60);
                    Some(format!("interval:{mins}"))
                } else {
                    let hour = sched.get("hour").and_then(|v| v.as_u64()).unwrap_or(9);
                    let minute = sched.get("minute").and_then(|v| v.as_u64()).unwrap_or(0);
                    Some(format!("{kind}:{hour:02}:{minute:02}"))
                }
            }
            "trigger.hotkey" => node
                .data
                .get("hotkey")
                .and_then(|h| h.get("accelerator"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            _ => None,
        });
        let mut bot_ids = Vec::new();
        for node in &self.nodes {
            if node
                .data
                .get("disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                continue;
            }
            let candidate = if node.node_type == "action.bot" {
                node.data
                    .get("bot")
                    .and_then(|b| b.get("botId"))
                    .and_then(|v| v.as_str())
            } else if node.node_type == "agent.runtime" || node.node_type == "action.agent" {
                node.data
                    .get("agent")
                    .filter(|a| a.get("runtimeKind").and_then(|v| v.as_str()) == Some("bot"))
                    .and_then(|a| a.get("botId"))
                    .and_then(|v| v.as_str())
            } else {
                None
            };
            if let Some(bot_id) = candidate.map(str::trim).filter(|s| !s.is_empty()) {
                if !bot_ids.iter().any(|existing| existing == bot_id) {
                    bot_ids.push(bot_id.to_string());
                }
            }
        }
        AutomationMeta {
            id: self.id.clone(),
            name: self.name.clone(),
            enabled: self.enabled,
            trigger_type,
            trigger_detail,
            bot_ids,
            updated_at: self.updated_at.clone(),
            last_run_status: None,
            last_run_at: None,
        }
    }
}

pub fn is_allowed_node_type(node_type: &str) -> bool {
    ALLOWED_NODE_TYPES.contains(&node_type)
}

pub fn is_slot_target_handle(handle: Option<&str>) -> bool {
    matches!(handle, Some("runtime" | "context" | "tool" | "skill"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationChangedEvent {
    pub kind: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationIssue {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    pub severity: String,
    pub message: String,
}

impl ValidationIssue {
    pub fn error(node_id: Option<String>, message: impl Into<String>) -> Self {
        Self {
            node_id,
            severity: "error".into(),
            message: message.into(),
        }
    }

    pub fn warning(node_id: Option<String>, message: impl Into<String>) -> Self {
        Self {
            node_id,
            severity: "warning".into(),
            message: message.into(),
        }
    }

    pub fn is_error(&self) -> bool {
        self.severity == "error"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_picks_first_trigger() {
        let automation = Automation {
            schema_version: SCHEMA_VERSION,
            id: "a1".into(),
            name: "demo".into(),
            enabled: false,
            nodes: vec![FlowNode {
                id: "n1".into(),
                node_type: "trigger.hotkey".into(),
                position: Vec2 { x: 0.0, y: 0.0 },
                data: serde_json::json!({}),
            }],
            edges: vec![],
            viewport: Viewport::default(),
            created_at: "t0".into(),
            updated_at: "t1".into(),
        };
        assert_eq!(
            automation.meta().trigger_type.as_deref(),
            Some("trigger.hotkey")
        );
    }

    #[test]
    fn meta_collects_enabled_bot_runtime_ids() {
        let automation = Automation {
            schema_version: SCHEMA_VERSION,
            id: "a1".into(),
            name: "bot-flow".into(),
            enabled: true,
            nodes: vec![
                FlowNode {
                    id: "rt1".into(),
                    node_type: "agent.runtime".into(),
                    position: Vec2::default(),
                    data: serde_json::json!({ "agent": { "runtimeKind": "bot", "botId": "bot_a" } }),
                },
                FlowNode {
                    id: "rt2".into(),
                    node_type: "agent.runtime".into(),
                    position: Vec2::default(),
                    data: serde_json::json!({ "disabled": true, "agent": { "runtimeKind": "bot", "botId": "bot_disabled" } }),
                },
                FlowNode {
                    id: "rt3".into(),
                    node_type: "agent.runtime".into(),
                    position: Vec2::default(),
                    data: serde_json::json!({ "agent": { "runtimeKind": "builtin", "botId": "leftover" } }),
                },
            ],
            edges: vec![],
            viewport: Viewport::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert_eq!(automation.meta().bot_ids, vec!["bot_a".to_string()]);
    }

    #[test]
    fn meta_collects_action_bot_and_trigger_detail() {
        let automation = Automation {
            schema_version: SCHEMA_VERSION,
            id: "a2".into(),
            name: "relay".into(),
            enabled: true,
            nodes: vec![
                FlowNode {
                    id: "t1".into(),
                    node_type: "trigger.schedule".into(),
                    position: Vec2::default(),
                    data: serde_json::json!({
                        "schedule": { "kind": "weekdays", "hour": 8, "minute": 30 }
                    }),
                },
                FlowNode {
                    id: "b1".into(),
                    node_type: "action.bot".into(),
                    position: Vec2::default(),
                    data: serde_json::json!({
                        "bot": { "botId": "bot_first", "mode": "inline", "prompt": "step 1" }
                    }),
                },
                FlowNode {
                    id: "b2".into(),
                    node_type: "action.bot".into(),
                    position: Vec2::default(),
                    data: serde_json::json!({
                        "bot": { "botId": "bot_second", "mode": "handoff", "prompt": "{{output}}" }
                    }),
                },
            ],
            edges: vec![],
            viewport: Viewport::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let meta = automation.meta();
        assert_eq!(meta.trigger_detail.as_deref(), Some("weekdays:08:30"));
        assert_eq!(
            meta.bot_ids,
            vec!["bot_first".to_string(), "bot_second".to_string()]
        );
    }

    #[test]
    fn missing_identity_and_timestamps_deserialize_as_defaults() {
        let automation: Automation = serde_json::from_value(serde_json::json!({
            "name": "Example"
        }))
        .unwrap();
        assert!(automation.id.is_empty());
        assert_eq!(automation.schema_version, 0);
        assert!(automation.created_at.is_empty());
        assert!(automation.updated_at.is_empty());
    }
}
