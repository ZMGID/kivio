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
        ""
    } else {
        " Find Kivio services for web search, webpage fetching, knowledge base search and image generation when configured."
    };
    let schedule_hint = if schedules {
        " Search for schedule to manage this chat's scheduled tasks and reminders."
    } else {
        ""
    };
    [
        json!({
            "name": TOOL_SEARCH,
            "description": format!("Find available Kivio tools.{schedule_hint}{services} Use names_only with an empty query to list names cheaply, then search by name for parameters. Run deferred tools with tool_call."),
            "inputSchema": {
                "type": "object",
                "properties": {"query": {"type": "string", "maxLength": MAX_QUERY_LENGTH},"names_only":{"type":"boolean","default":false}},
                "required": ["query"],
            },
        }),
        json!({
            "name": TOOL_CALL,
            "description": "Run a searchable Kivio tool by its exact name. Use tool_search for its inputSchema, then pass its parameters as arguments.",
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
                let description = tool["description"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase();
                let score: usize = terms
                    .iter()
                    .map(|&term| {
                        if name == term {
                            10
                        } else if name.contains(term) {
                            3
                        } else {
                            usize::from(description.contains(term))
                        }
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
}
