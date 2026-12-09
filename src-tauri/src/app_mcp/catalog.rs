use serde_json::{json, Value};

use super::{gemini_questions, ToolOutput, ToolScope};
use crate::{chat::orchestration::Tool, html_render};

pub(crate) const TOOL_SEARCH: &str = "tool_search";
pub(crate) const TOOL_CALL: &str = "tool_call";
pub(crate) const CHAT_ORCHESTRATION_TOOLS: [&str; 3] = [
    Tool::Capabilities.name(),
    Tool::Delegate.name(),
    Tool::TaskStatus.name(),
];
const MAX_QUERY_LENGTH: usize = 256;
const MAX_SEARCH_RESULTS: usize = 5;
const MAX_SEARCH_ENTRY_BYTES: usize = 12 * 1024;

pub(super) fn discovery_definitions(scope: ToolScope, schedules: bool) -> [Value; 2] {
    let services = if matches!(scope, ToolScope::Voice) {
        " Search by name or purpose: threads and tasks (kivio_thread_*, delegate_task, task_status, task_cancel) and Bots creation/collaboration (bot_send)."
    } else {
        " Search by name or purpose: threads and tasks (kivio_thread_*, create_threads, task_cancel), Bots creation/items/memory/messaging (bot_send, bot_items, bot_memory_forget), canvas automations (automation), projects, Git worktrees and workflows (kivio_project_*, kivio_worktree_*, kivio_background_*, kivio_workflow), HTML and live browser preview (html_preview, html_render, kivio_preview), GitHub PRs, issues, review guides and CI (pull_request_*, link_pull_request, watch_pull_request, ci_*, *_issue*), mobile devices and simulators (device_*), secrets (request_secret), user messages and attachments (send_to_user, kivio_attachment_*), structured output (kivio_submit_output), linked environments (kivio_environment_links), Kivio settings/theme (kivio_environment, kivio_theme), and configured services (kivio_web_search, kivio_web_fetch, kivio_knowledge_search, kivio_generate_image)."
    };
    let schedule_hint = if schedules {
        " Search for schedule to manage this chat's scheduled tasks and reminders."
    } else {
        ""
    };
    [
        json!({
            "name": TOOL_SEARCH,
            "description": format!("Find available Kivio tools.{schedule_hint}{services} Use names_only with an empty query to list names cheaply, then search by name for schemas. Run deferred tools with tool_call, or call them directly by name if dynamically loaded."),
            "inputSchema": {
                "type": "object",
                "properties": {"query": {"type": "string", "maxLength": MAX_QUERY_LENGTH},"names_only":{"type":"boolean","default":false}},
                "required": ["query"],
            },
        }),
        json!({
            "name": TOOL_CALL,
            "description": "Run a searchable Kivio tool by its exact name. Call tool_search first when you need its inputSchema, then pass its parameters as arguments.",
            "inputSchema": {
                "type": "object",
                "properties": {"name": {"type": "string"}, "arguments": {"type": "object"}},
                "required": ["name", "arguments"],
            },
        }),
    ]
}

#[derive(Default)]
pub(super) struct ToolCatalog {
    direct_only: Vec<Value>,
    searchable: Vec<Value>,
}

impl<B: super::Backend> super::ServerCredential<B> {
    pub(crate) fn listed_tool_names(&self) -> Vec<&str> {
        let session = &self._lease.session;
        session
            .catalog
            .listed(session.scope)
            .into_iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect()
    }

    pub(crate) fn tool_names(&self) -> std::collections::HashSet<String> {
        let catalog = &self._lease.session.catalog;
        catalog
            .direct_only
            .iter()
            .chain(&catalog.searchable)
            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
            .collect()
    }
}

#[derive(Clone, Copy)]
pub(super) enum CatalogCall<'a> {
    Names(&'a str),
    Search(&'a str),
    Invoke { name: &'a str, arguments: &'a Value },
}

impl ToolCatalog {
    pub(super) fn new(scope: ToolScope, searchable: Vec<Value>) -> Self {
        let mut catalog = Self::default();
        match scope {
            ToolScope::Chat | ToolScope::AntigravityChat | ToolScope::GeminiChat => {
                for tool in html_render::tool_definitions() {
                    match tool["name"].as_str() {
                        Some(html_render::HTML_RENDER_TOOL)
                            if !matches!(scope, ToolScope::AntigravityChat) =>
                        {
                            catalog.direct_only.push(tool);
                        }
                        Some(html_render::HTML_RENDER_TOOL | html_render::HTML_PREVIEW_TOOL) => {
                            catalog.searchable.push(tool);
                        }
                        _ => {}
                    }
                }
            }
            ToolScope::Voice => {}
        }
        catalog.searchable.extend(searchable);
        catalog
            .direct_only
            .extend(discovery_definitions(scope, catalog.has_schedule()));
        if matches!(scope, ToolScope::GeminiChat) {
            let ask = crate::chat::ask_user::ask_user_tool();
            catalog.direct_only.push(json!({
                "name": gemini_questions::TOOL,
                "description": ask.description,
                "inputSchema": ask.input_schema,
            }));
        }
        catalog
    }

    pub(super) fn has_schedule(&self) -> bool {
        self.searchable
            .iter()
            .any(|tool| tool["name"] == Tool::Schedule.name())
    }

    pub(super) fn listed(&self, scope: ToolScope) -> Vec<&Value> {
        let orchestration = self.searchable.iter().filter(|tool| {
            !matches!(scope, ToolScope::Voice)
                && tool["name"]
                    .as_str()
                    .is_some_and(|name| CHAT_ORCHESTRATION_TOOLS.contains(&name))
        });
        self.direct_only.iter().chain(orchestration).collect()
    }

    pub(super) fn discovered_tools<'a>(
        &'a self,
        names: &'a std::collections::BTreeSet<String>,
    ) -> impl Iterator<Item = &'a Value> {
        self.searchable.iter().filter(move |tool| {
            tool["name"]
                .as_str()
                .is_some_and(|name| names.contains(name))
        })
    }

    pub(super) fn resolve<'a>(
        &self,
        name: &'a str,
        arguments: &'a Value,
    ) -> Result<CatalogCall<'a>, &'static str> {
        if !self
            .direct_only
            .iter()
            .chain(&self.searchable)
            .any(|tool| tool["name"] == name)
        {
            return Err("Unknown tool");
        }
        if !arguments.is_object() {
            return Err("Invalid tool arguments");
        }
        match name {
            TOOL_SEARCH => {
                let query = arguments["query"]
                    .as_str()
                    .filter(|query| {
                        query.chars().take(MAX_QUERY_LENGTH + 1).count() <= MAX_QUERY_LENGTH
                    })
                    .ok_or("Invalid tool_search query")?;
                match arguments.get("names_only") {
                    None | Some(Value::Bool(false)) => Ok(CatalogCall::Search(query.trim())),
                    Some(Value::Bool(true)) => Ok(CatalogCall::Names(query.trim())),
                    _ => Err("names_only must be a boolean"),
                }
            }
            TOOL_CALL => {
                let name = arguments["name"].as_str().ok_or("Invalid tool_call name")?;
                if !self.searchable.iter().any(|tool| tool["name"] == name) {
                    return Err("Unknown deferred tool");
                }
                let arguments = &arguments["arguments"];
                if !arguments.is_object() {
                    return Err("Invalid tool_call arguments");
                }
                Ok(CatalogCall::Invoke { name, arguments })
            }
            _ => Ok(CatalogCall::Invoke { name, arguments }),
        }
    }

    fn ranked(&self, query: &str) -> Vec<&Value> {
        let query = query.to_lowercase();
        let terms: Vec<_> = query
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|term| !term.is_empty())
            .collect();
        let mut matches = self
            .searchable
            .iter()
            .filter_map(|tool| {
                let name = tool["name"].as_str().unwrap_or_default().to_lowercase();
                let name_parts: Vec<_> = name.split('_').filter(|part| !part.is_empty()).collect();
                let description = tool["description"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase();
                let score: usize = terms
                    .iter()
                    .map(|&term| {
                        let synonym_bonus = match term {
                            "pr" | "prs" if name.contains("pull_request") => 8,
                            "remind" | "reminder" | "reminders" | "cron" | "timer"
                                if name == "schedule" =>
                            {
                                8
                            }
                            "subagent" | "subagents" | "cli"
                                if matches!(
                                    name.as_str(),
                                    "delegate_task"
                                        | "orchestrator_capabilities"
                                        | "task_status"
                                        | "task_cancel"
                                ) =>
                            {
                                6
                            }
                            "simulator" | "emulator" | "android" | "ios"
                                if name.starts_with("device_") =>
                            {
                                6
                            }
                            "secret" | "secrets" | "password" | "token" | "credential"
                            | "apikey"
                                if matches!(
                                    name.as_str(),
                                    "request_secret" | "kivio_secret_file"
                                ) =>
                            {
                                8
                            }
                            "browser"
                                if matches!(
                                    name.as_str(),
                                    html_render::live::NAME | html_render::HTML_PREVIEW_TOOL
                                ) =>
                            {
                                6
                            }
                            _ => 0,
                        };
                        let lexical = if name == term {
                            10
                        } else if name_parts.contains(&term) {
                            6
                        } else if name.contains(term) {
                            if term.len() >= 3 {
                                3
                            } else {
                                1
                            }
                        } else {
                            usize::from(description.contains(term))
                        };
                        synonym_bonus.max(lexical)
                    })
                    .sum();
                (query.is_empty() || score > 0).then_some((
                    name != query,
                    std::cmp::Reverse(score),
                    tool,
                ))
            })
            .collect::<Vec<_>>();
        matches.sort_by_key(|(partial, score, _)| (*partial, *score));
        matches.into_iter().map(|(_, _, tool)| tool).collect()
    }

    pub(super) fn dynamic_search(&self, query: &str) -> ToolOutput {
        let ranked = self.ranked(query);
        let tools: Vec<_> = ranked
            .iter()
            .take(10)
            .map(|tool| json!({"name":tool["name"],"description":tool["description"]}))
            .collect();
        json!({"tools":tools,"truncated":ranked.len()>10}).into()
    }

    pub(super) fn search(&self, query: &str) -> ToolOutput {
        let mut tools = Vec::new();
        let mut remaining = MAX_SEARCH_ENTRY_BYTES;
        let mut truncated = false;
        for tool in self.ranked(query) {
            if tools.len() == MAX_SEARCH_RESULTS {
                truncated = true;
                break;
            }
            let size = tool.to_string().len();
            if size > remaining {
                truncated = true;
                continue;
            }
            remaining -= size;
            tools.push(tool);
        }
        let structured = json!({"tools": tools, "truncated": truncated});
        structured.into()
    }

    pub(super) fn names(&self, query: &str) -> ToolOutput {
        let mut names: Vec<_> = self
            .ranked(query)
            .into_iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        if query.is_empty() {
            names.sort_unstable();
        }
        json!({"names":names}).into()
    }
}

/// dsh PTC 模式的 `jsonSchemaToTs` 只接受受限 JSON Schema 子集（`type`/`oneOf`/`properties`/
/// `required`/`additionalProperties`/`items`/`enum`/`const` + 注解）；遇到 `minLength`、
/// `minimum`、无 `type` 的 `enum`/`const` 或 `type`+`oneOf` 并存会把整个工具签名降成 `unknown`。
pub(super) fn simplify_tool_for_dsh(tool: &Value) -> Value {
    let mut tool = tool.clone();
    if let Some(schema) = tool.get("inputSchema") {
        tool["inputSchema"] = simplify_schema_for_dsh(schema);
    }
    tool
}

fn scalar_json_type(value: &Value) -> Option<&'static str> {
    match value {
        Value::String(_) => Some("string"),
        Value::Bool(_) => Some("boolean"),
        Value::Null => Some("null"),
        Value::Number(n) => Some(if n.is_i64() || n.is_u64() {
            "integer"
        } else {
            "number"
        }),
        _ => None,
    }
}

fn infer_enum_type(values: &[Value]) -> Option<&'static str> {
    let mut inferred: Option<&'static str> = None;
    for value in values {
        let current = scalar_json_type(value)?;
        inferred = match (inferred, current) {
            (None, t) => Some(t),
            (Some(a), b) if a == b => Some(a),
            (Some("integer"), "number") | (Some("number"), "integer") => Some("number"),
            _ => return None,
        };
    }
    inferred
}

pub(super) fn simplify_schema_for_dsh(schema: &Value) -> Value {
    let Some(obj) = schema.as_object() else {
        return json!({});
    };
    let mut out = serde_json::Map::new();
    for key in ["description", "title"] {
        if let Some(text) = obj.get(key).and_then(Value::as_str) {
            out.insert(key.to_string(), Value::String(text.to_string()));
        }
    }
    for key in ["default", "examples"] {
        if let Some(value) = obj.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    if let Some(branches) = obj.get("oneOf").and_then(Value::as_array) {
        if branches.len() >= 2 {
            out.insert(
                "oneOf".to_string(),
                Value::Array(branches.iter().map(simplify_schema_for_dsh).collect()),
            );
            return Value::Object(out);
        }
    }
    let schema_type = obj
        .get("type")
        .and_then(Value::as_str)
        .filter(|t| {
            matches!(
                *t,
                "object" | "array" | "string" | "number" | "integer" | "boolean" | "null"
            )
        })
        .or_else(|| obj.get("const").and_then(scalar_json_type))
        .or_else(|| {
            obj.get("enum")
                .and_then(Value::as_array)
                .and_then(|values| infer_enum_type(values))
        })
        .or_else(|| obj.get("properties").is_some().then_some("object"))
        .or_else(|| obj.get("items").is_some().then_some("array"));
    let Some(schema_type) = schema_type else {
        return Value::Object(out);
    };
    out.insert("type".to_string(), Value::String(schema_type.to_string()));
    match schema_type {
        "object" => {
            if let Some(props) = obj.get("properties").and_then(Value::as_object) {
                let simplified: serde_json::Map<String, Value> = props
                    .iter()
                    .map(|(key, value)| (key.clone(), simplify_schema_for_dsh(value)))
                    .collect();
                if let Some(required) = obj.get("required").and_then(Value::as_array) {
                    let filtered: Vec<Value> = required
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|key| simplified.contains_key(*key))
                        .map(|key| Value::String(key.to_string()))
                        .collect();
                    if !filtered.is_empty() {
                        out.insert("required".to_string(), Value::Array(filtered));
                    }
                }
                out.insert("properties".to_string(), Value::Object(simplified));
            }
            if let Some(additional) = obj.get("additionalProperties").and_then(Value::as_bool) {
                out.insert("additionalProperties".to_string(), Value::Bool(additional));
            }
        }
        "array" => {
            if let Some(items) = obj.get("items") {
                out.insert("items".to_string(), simplify_schema_for_dsh(items));
            }
        }
        _ => {
            if let Some(values) = obj.get("enum").and_then(Value::as_array) {
                if !values.is_empty() {
                    out.insert("enum".to_string(), Value::Array(values.clone()));
                }
            }
            if let Some(value) = obj.get("const") {
                out.insert("const".to_string(), value.clone());
            }
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_words_do_not_hide_a_tool_and_name_matches_rank_first() {
        let catalog = ToolCatalog {
            direct_only: vec![],
            searchable: vec![
                json!({"name":"calendar","description":"schedule"}),
                json!({"name":"schedule","description":"create reminders"}),
            ],
        };
        assert_eq!(
            catalog
                .names("schedule reminder tomorrow")
                .structured
                .unwrap()["names"],
            json!(["schedule", "calendar"])
        );
        assert_eq!(
            catalog
                .search("schedule reminder tomorrow")
                .structured
                .unwrap()["tools"][0]["name"],
            "schedule"
        );
    }

    #[test]
    fn exact_name_wins_before_the_result_limit() {
        let mut catalog = ToolCatalog {
            searchable: (1..=6)
                .map(|i| json!({"name": format!("preview_{i}"), "inputSchema":{"type":"object"}}))
                .collect(),
            ..ToolCatalog::default()
        };
        catalog
            .searchable
            .push(json!({"name":"preview", "inputSchema":{"type":"object"}}));
        let result = catalog.search("PREVIEW").structured.unwrap();
        let names: Vec<_> = result["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "preview",
                "preview_1",
                "preview_2",
                "preview_3",
                "preview_4"
            ]
        );
        assert_eq!(result["truncated"], true);
    }

    #[test]
    fn schema_budget_keeps_full_definitions_and_reports_truncation() {
        let large_schema = json!({"type":"object", "description":"x".repeat(7 * 1024)});
        let small_schema = json!({"type":"object"});
        let catalog = ToolCatalog {
            searchable: vec![
                json!({"name":"preview_a", "inputSchema":large_schema}),
                json!({"name":"preview_b", "inputSchema":large_schema}),
                json!({"name":"preview_c", "inputSchema":small_schema}),
            ],
            ..ToolCatalog::default()
        };
        let output = catalog.search("preview");
        assert!(output.text.len() <= 12 * 1024);
        assert_eq!(
            output.structured.unwrap(),
            json!({
                "tools":[
                    {"name":"preview_a", "inputSchema":large_schema},
                    {"name":"preview_c", "inputSchema":small_schema},
                ],
                "truncated":true,
            })
        );
    }

    fn assert_dsh_supported_schema(node: &Value, path: &str) {
        let obj = node
            .as_object()
            .unwrap_or_else(|| panic!("{path} must be object"));
        const ALLOWED: &[&str] = &[
            "type",
            "oneOf",
            "properties",
            "required",
            "additionalProperties",
            "items",
            "enum",
            "const",
            "description",
            "title",
            "default",
            "examples",
        ];
        for key in obj.keys() {
            assert!(
                ALLOWED.contains(&key.as_str()),
                "{path}.{key} is unsupported by dsh-tools"
            );
        }
        if let Some(one_of) = obj.get("oneOf") {
            assert!(
                !obj.contains_key("type"),
                "{path} cannot have both type and oneOf"
            );
            let branches = one_of.as_array().expect("oneOf array");
            assert!(branches.len() >= 2, "{path}.oneOf needs >= 2 branches");
            for (idx, branch) in branches.iter().enumerate() {
                assert_dsh_supported_schema(branch, &format!("{path}.oneOf[{idx}]"));
            }
            return;
        }
        if obj.contains_key("enum")
            || obj.contains_key("const")
            || obj.contains_key("properties")
            || obj.contains_key("items")
        {
            assert!(
                obj.get("type").and_then(Value::as_str).is_some(),
                "{path} requires type beside constraint keywords: {node}"
            );
        }
        if let Some(props) = obj.get("properties").and_then(Value::as_object) {
            if let Some(required) = obj.get("required").and_then(Value::as_array) {
                for key in required {
                    let key = key.as_str().expect("required string");
                    assert!(props.contains_key(key), "{path}.required missing {key}");
                }
            }
            for (key, value) in props {
                assert_dsh_supported_schema(value, &format!("{path}.properties.{key}"));
            }
        }
        if let Some(items) = obj.get("items") {
            assert_dsh_supported_schema(items, &format!("{path}.items"));
        }
        if let Some(additional) = obj.get("additionalProperties") {
            assert!(
                additional.is_boolean(),
                "{path}.additionalProperties must be bool"
            );
        }
    }

    #[test]
    fn dsh_schema_simplification_preserves_html_render_and_passes_subset_rules() {
        let searchable: Vec<Value> = Tool::definitions(true)
            .map(|def| {
                super::super::peers::include_peer_targets(
                    def,
                    true,
                    &super::super::ChatMcpClient::Dsh,
                )
            })
            .collect();
        let catalog = ToolCatalog::new(ToolScope::Chat, searchable);
        let listed: Vec<Value> = catalog
            .listed(ToolScope::Chat)
            .into_iter()
            .map(simplify_tool_for_dsh)
            .collect();
        let render = listed
            .iter()
            .find(|tool| tool["name"] == html_render::HTML_RENDER_TOOL)
            .expect("html_render listed");
        assert_eq!(render["inputSchema"]["required"], json!(["title"]));
        assert_eq!(
            render["inputSchema"]["properties"]["path"]["type"],
            "string"
        );
        assert_eq!(
            render["inputSchema"]["properties"]["html"]["type"],
            "string"
        );
        assert_eq!(
            render["inputSchema"]["properties"]["title"]["type"],
            "string"
        );
        assert_eq!(
            render["inputSchema"]["properties"]["height"]["type"],
            "integer"
        );
        for tool in &listed {
            assert_dsh_supported_schema(
                &tool["inputSchema"],
                tool["name"].as_str().unwrap_or("tool"),
            );
        }
        // Also verify oneOf + type collision gets cleaned up if present.
        let cleaned = simplify_schema_for_dsh(&json!({
            "type": "object",
            "oneOf": [
                {"type": "object", "properties": {"a": {"const": "x"}}},
                {"type": "object", "properties": {"b": {"enum": ["y", "z"]}}}
            ]
        }));
        assert_dsh_supported_schema(&cleaned, "oneOf_root");
        assert_eq!(cleaned["oneOf"][0]["properties"]["a"]["type"], "string");
        assert_eq!(cleaned["oneOf"][1]["properties"]["b"]["type"], "string");
    }

    #[test]
    fn purpose_synonyms_and_word_parts_rank_target_tools_ahead_of_substring_noise() {
        let mut searchable: Vec<Value> = Tool::definitions(true)
            .chain(super::super::workspace::definitions(true))
            .chain(super::super::developer::definitions(true, true))
            .chain(super::super::client::ClientTool::definitions(false, true))
            .collect();
        searchable.push(super::super::html_render::live::definition());
        let catalog = ToolCatalog::new(ToolScope::Chat, searchable);

        let top_names = |query: &str| -> Vec<String> {
            catalog.search(query).structured.unwrap()["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["name"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(top_names("pr")[0].contains("pull_request"));
        assert_eq!(top_names("password")[0], "request_secret");
        assert!(top_names("subagent").contains(&"delegate_task".to_string()));
        assert!(top_names("emulator")[0].starts_with("device_"));
        assert!(top_names("browser").contains(&html_render::live::NAME.to_string()));
        assert!(top_names("ci")[0].starts_with("ci_"));

        let without_schedule = discovery_definitions(ToolScope::Chat, false);
        let desc = without_schedule[0]["description"].as_str().unwrap();
        assert!(!desc.contains("schedule"));
        assert!(desc.contains("pull_request_*"));
        assert!(desc.contains("request_secret"));
        assert!(desc.contains("kivio_submit_output"));
    }
}
