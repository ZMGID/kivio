use super::*;
use crate::chat::repository::ConversationMetadataMutation;
use std::time::Duration;

static CREATE_BATCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn batch(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    args: Value,
    dispatch: Option<DelegationDispatch>,
) -> Result<Value, String> {
    let items = args["threads"]
        .as_array()
        .ok_or("threads must be an array")?;
    if !(1..=20).contains(&items.len()) {
        return Err("Provide 1 to 20 threads".into());
    }
    let request = args["request_id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    OrchestrationQueue::validate_submission("batch", Some(&request))?;
    let digest = format!("{:x}", Sha256::digest(args["threads"].to_string()));
    let _batch = CREATE_BATCH.lock().await;
    let mut results = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if let Caller::Chat { source, grant } = caller {
            workspace_source(app, source, grant, true)?;
        }
        if let Some(previous) =
            queue.batch_item(caller.owner(), &request, &digest, items.len(), index)?
        {
            results.push(previous);
            continue;
        }
        let mut args = json!({"title":item["title"].as_str().unwrap_or("New thread")});
        for key in [
            "agent",
            "provider_id",
            "model",
            "reasoning",
            "project_id",
            "workspace_strategy",
        ] {
            if let Some(value) = item.get(key) {
                args[key] = value.clone();
            }
        }
        let result = if let Some(prompt) = item.get("prompt") {
            args["task"] = prompt.clone();
            args["wake_on_completion"] = json!(false);
            args["request_id"] = json!(format!("batch:{:x}:{index}", Sha256::digest(&request)));
            Box::pin(Tool::Delegate.call_inner(app, caller, args, None, dispatch.clone())).await
        } else {
            Box::pin(Tool::Launch.call(app, caller, args)).await
        };
        let mut result = result.unwrap_or_else(|e| json!({"status":"failed","error":e}));
        if result.get("status").is_none() {
            result["status"] = json!("idle");
        }
        result["index"] = json!(index);
        queue.finish_batch_item(caller.owner(), &request, index, &result)?;
        results.push(result);
    }
    Ok(json!({"request_id":request,"threads":results}))
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReadView {
    #[default]
    Messages,
    Activity,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum SendMode {
    #[default]
    Queue,
    Auto,
    Steer,
    Restart,
}

pub(super) async fn send_now(
    app: &AppHandle,
    entry: QueuedMessage,
    mode: SendMode,
    promoted: bool,
    followup_wake_grant: Option<String>,
) -> Result<QueuedMessage, String> {
    // A disconnected MCP client must not strand the reserved message in Steering.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let queue = app.state::<OrchestrationQueue>();
        let _effect = queue.steering_effects.read().await;
        let deliver = async {
            let target = load_conversation(&app, &entry.thread_id)?;
            queue.check_delivery(&app, &entry.id, &target)?;
            if mode == SendMode::Restart {
                if app
                    .state::<AppState>()
                    .chat_runtime()
                    .has_active_reply(&target.id)
                {
                    super::super::commands::interaction::cancel_stream(&app, &target.id).await?;
                }
                return Ok(QueueStatus::Queued);
            }
            let state = app.state::<AppState>();
            let external_unavailable = target.agent_runtime.is_external()
                && state
                    .external_live_sessions()
                    .injection_control(&target.id)
                    .is_none();
            let accepted = if external_unavailable {
                false
            } else {
                super::super::commands::interaction::chat_steer_message(
                    state,
                    target.id,
                    entry.id.clone(),
                    entry.text.clone(),
                    None,
                    None,
                )
                .await?
            };
            if accepted {
                Ok(QueueStatus::Completed)
            } else if mode == SendMode::Auto {
                Ok(QueueStatus::Queued)
            } else {
                Err("The runtime did not accept steering for an active turn".to_owned())
            }
        }
        .await;
        let error = deliver.as_ref().err().cloned();
        let status = deliver.unwrap_or(if promoted {
            QueueStatus::Queued
        } else {
            QueueStatus::Failed
        });
        let result = queue.settle_steer(
            &entry.owner,
            &entry.id,
            status,
            error.clone(),
            followup_wake_grant,
        )?;
        queue.start_worker(&app, &entry.thread_id);
        if promoted {
            if let Some(error) = error {
                return Err(error);
            }
        }
        Ok(result)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn parse_attributed_sender_thread_id(content: &str) -> Option<String> {
    let rest = content.strip_prefix("[Kivio: the agent in thread \"")?;
    let end = rest.find("\" (\"")?;
    let id = &rest[..end];
    (!id.is_empty()).then(|| id.to_owned())
}

pub(super) fn read(
    queue: Option<&OrchestrationQueue>,
    thread: &Conversation,
    args: Read,
) -> Result<Value, String> {
    let limit = bounded_limit(args.limit)?;
    let mut messages = thread
        .messages
        .iter()
        .filter(|m| matches!(m.role.as_str(), "user" | "assistant"))
        .collect::<Vec<_>>();
    if args.tool_offset.is_some() && (args.item_id.is_none() || args.view != ReadView::Activity) {
        return Err("tool_offset needs item_id and view=activity".into());
    }
    let tool_offset = args.tool_offset.unwrap_or(0);
    let offset = args.text_offset.unwrap_or(0);
    if args.item_id.is_none() && offset != 0 {
        return Err("text_offset needs item_id".into());
    }
    if args.after_id.is_some() && (args.before_id.is_some() || args.item_id.is_some()) {
        return Err("Choose one of before_id, after_id or item_id".into());
    }
    if let Some(id) = args.before_id {
        if args.item_id.is_some() {
            return Err("Use before_id or item_id".into());
        }
        let end = messages
            .iter()
            .position(|m| m.id == id)
            .ok_or("Unknown before_id")?;
        messages.truncate(end);
    }
    if let Some(id) = args.item_id {
        messages.retain(|m| m.id == id);
        if messages.is_empty() {
            return Err("Unknown item_id".into());
        }
    }
    let start = match args.after_id.as_deref() {
        Some("") => 0,
        Some(id) => {
            messages
                .iter()
                .position(|m| m.id == id)
                .ok_or("Unknown after_id")?
                + 1
        }
        None => messages.len().saturating_sub(limit),
    };
    let end = (start + limit).min(messages.len());
    let page = &messages[start..end];
    let items: Vec<_> = page
        .iter()
        .map(|m| {
            let mut chars = m.content.chars().skip(offset);
            let text: String = chars.by_ref().take(2_000).collect();
            let mut item = json!({"id":m.id, "role":m.role, "text":text,
            "next_text_offset":chars.next().map(|_| offset + 2_000)});
            if m.role == "user" {
                if let Some(sender) = queue
                    .and_then(|q| q.sender_thread_id(&thread.id, &m.id))
                    .or_else(|| parse_attributed_sender_thread_id(&m.content))
                {
                    item["sender_thread_id"] = json!(sender);
                }
            }
            if args.view == ReadView::Activity {
                item["outcome"] = json!(m.stream_outcome);
                item["attachments"] = json!(m
                    .attachments
                    .iter()
                    .take(50)
                    .map(|a| json!({"id":a.id,"name":a.name,"type":a.attachment_type}))
                    .collect::<Vec<_>>());
                let next = tool_offset.saturating_add(50);
                item["next_tool_offset"] = json!((next < m.tool_calls.len()).then_some(next));
                item["tools"] = json!(m
                    .tool_calls
                    .iter()
                    .skip(tool_offset)
                    .take(50)
                    .map(tool_activity)
                    .collect::<Vec<_>>());
            }
            item
        })
        .collect();
    Ok(
        json!({"messages":items,"next_before_id":page.first().filter(|_| start > 0).map(|m| &m.id),"next_after_id":page.last().filter(|_| end < messages.len()).map(|m| &m.id)}),
    )
}

fn tool_activity(call: &crate::chat::ToolCallRecord) -> Value {
    let mut item =
        json!({"id":call.id,"name":call.name,"status":call.status,"duration_ms":call.duration_ms});
    if call.sensitive {
        return item;
    }
    if !call.artifacts.is_empty() {
        item["artifacts"] = json!(call.artifacts.iter().take(16).map(|a|
            json!({"id":a.id,"name":a.name,"mime_type":a.mime_type,"size_bytes":a.size_bytes})).collect::<Vec<_>>());
    }
    let short = |text: &str| text.chars().take(512).collect::<String>();
    if let Some(card) = call
        .structured_content
        .as_ref()
        .and_then(|v| v.get("askUser"))
    {
        let mut questions = Vec::new();
        for question in card["questions"].as_array().into_iter().flatten() {
            if question["is_secret"] == true {
                continue;
            }
            let Some(id) = question["id"].as_str() else {
                continue;
            };
            let answer = &card["answers"][id];
            let choices: Vec<_> = answer["selected_option_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(16)
                .map(short)
                .collect();
            questions.push(json!({
                "id":id, "prompt":question["prompt"].as_str().map(short),
                "selected_option_ids":choices,"custom_text":answer["custom_text"].as_str().map(short)
            }));
            if questions.len() == 3 {
                break;
            }
        }
        item["questions"] = json!(questions);
    }
    item
}

#[cfg(test)]
#[test]
fn thread_activity_exposes_only_public_answers() {
    let mut call: crate::chat::ToolCallRecord = serde_json::from_value(json!({
        "id":"q","name":"ask_user","status":"success","result_preview":"hidden-raw-result",
        "structured_content":{"askUser":{"questions":[{"id":"a","prompt":"Color?"},{"id":"b","is_secret":true}],
        "answers":{"a":{"custom_text":"blue"},"b":{"custom_text":"hidden-answer"}}}}
    })).unwrap();
    assert_eq!(tool_activity(&call)["questions"][0]["custom_text"], "blue");
    assert!(!tool_activity(&call).to_string().contains("hidden"));
    call.sensitive = true;
    assert!(tool_activity(&call).get("questions").is_none());
}

#[cfg(test)]
#[test]
fn thread_activity_can_read_beyond_the_first_fifty_calls() {
    let tools: Vec<_> = (0..52)
        .map(|i| json!({"id":i.to_string(),"name":"read","status":"success"}))
        .collect();
    let thread: Conversation = serde_json::from_value(
        json!({"id":"t","title":"t","provider_id":"","model":"","created_at":0,"updated_at":0,
        "messages":[{"role":"assistant","id":"m","content":"","timestamp":0,"tool_calls":tools}]}),
    )
    .unwrap();
    let page = |args| {
        read(None, &thread, serde_json::from_value(args).unwrap()).unwrap()["messages"][0].clone()
    };
    let first = page(json!({"view":"activity"}));
    assert_eq!(first["tools"].as_array().unwrap().len(), 50);
    let second =
        page(json!({"view":"activity","item_id":"m","tool_offset":first["next_tool_offset"]}));
    assert_eq!(second["tools"][0]["id"], "50");
    assert_eq!(second["tools"].as_array().unwrap().len(), 2);
    assert!(second["next_tool_offset"].is_null());
}

#[derive(Deserialize)]
pub(super) struct Search {
    query: String,
    #[serde(flatten)]
    page: Page,
}

pub(super) async fn search(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    source: Option<&Conversation>,
    args: Search,
) -> Result<Value, String> {
    let query = args.query.trim().to_lowercase();
    if query.is_empty() {
        return Err("A search query is required".into());
    }
    let limit = args.page.limit()?;
    let mut matches = vec![];
    let mut offset = args.page.offset;
    let search_thread = |thread: Conversation| {
        let source = if thread.title.to_lowercase().contains(&query) {
            "title"
        } else {
            thread
                .messages
                .iter()
                .rev()
                .find(|m| {
                    matches!(m.role.as_str(), "user" | "assistant")
                        && m.content.to_lowercase().contains(&query)
                })?
                .role
                .as_str()
        };
        Some(json!({"thread_id":thread.id,"title":thread.title,"source":source}))
    };
    let mut scanned = 0;
    let next = if let Some(source) = source {
        let ids = discoverable_thread_ids(app, queue, source, None, false, true)?;
        for id in ids.iter().skip(offset) {
            offset += 1;
            scanned += 1;
            matches.extend(
                accessible_thread(app, queue, source, id)
                    .ok()
                    .and_then(&search_thread),
            );
            if matches.len() == limit || scanned >= 100 {
                break;
            }
        }
        (offset < ids.len()).then_some(offset)
    } else {
        loop {
            let page = super::super::voice_orchestrator::list_threads(
                app,
                offset,
                limit - matches.len(),
                None,
            )
            .await?;
            let rows = page["threads"].as_array().ok_or("Invalid thread page")?;
            // The list cursor also counts hidden conversations. Request one page at
            // a time so a continuation never skips matches inside a filtered page.
            for row in rows {
                if let Some(thread) = row["id"]
                    .as_str()
                    .and_then(|id| load_conversation(app, id).ok())
                {
                    if check_voice_target(&thread).is_ok() {
                        matches.extend(search_thread(thread));
                    }
                }
            }
            scanned += rows.len();
            let next = page["next_offset"].as_u64().map(|n| n as usize);
            if matches.len() >= limit || scanned >= 100 || next.is_none() {
                break next;
            }
            offset = next.unwrap();
        }
    };
    Ok(json!({"matches": matches, "next_offset":next}))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Update {
    Rename {
        thread_id: Option<String>,
        title: String,
    },
    RegenerateTitle {
        thread_id: Option<String>,
    },
}

fn read_target(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    source: Option<&Conversation>,
    id: Option<&str>,
) -> Result<Conversation, String> {
    match source {
        Some(source) => accessible_thread(app, queue, source, id.unwrap_or(&source.id)),
        None => caller.read_target(app, queue, id.ok_or("thread_id is required")?),
    }
}

fn write_target(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    source: Option<&Conversation>,
    id: Option<&str>,
    require_writable_target: bool,
) -> Result<Conversation, String> {
    let target_id = id
        .or_else(|| source.map(|s| s.id.as_str()))
        .ok_or("thread_id is required")?;
    caller.write_target(app, queue, target_id, require_writable_target)
}

pub(super) async fn update(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    source: Option<&Conversation>,
    args: Update,
) -> Result<Value, String> {
    let id = match &args {
        Update::Rename { thread_id, .. } | Update::RegenerateTitle { thread_id } => {
            thread_id.as_deref()
        }
    };
    let thread = write_target(app, queue, caller, source, id, false)?;
    let title = match args {
        Update::Rename { title, .. } => {
            let title = title.trim();
            if title.is_empty() || super::super::commands::title::is_placeholder_title(title) {
                return Err("A descriptive title is required".into());
            }
            repository(app)
                .update_metadata(
                    app,
                    &thread.id,
                    ConversationMetadataMutation::Title(title.into()),
                )
                .await
                .map_err(repository_error)?
                .title
        }
        Update::RegenerateTitle { .. } => {
            let result = super::super::commands::title::chat_regenerate_title(
                app.clone(),
                app.state(),
                thread.id.clone(),
            )
            .await?;
            result["conversation"]["title"]
                .as_str()
                .ok_or("No title generated")?
                .to_owned()
        }
    };
    Ok(json!({"thread_id":thread.id,"title":title}))
}

#[derive(Deserialize)]
pub(super) struct Wait {
    task_id: Option<String>,
    run_id: Option<String>,
    thread_id: Option<String>,
    timeout_ms: Option<u64>,
    until_delegated_work_settled: Option<bool>,
    until_output: Option<bool>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Organization {
    Pin,
    Unpin,
    Archive,
    Unarchive,
    Snooze,
    Unsnooze,
    Settle,
    Unsettle,
    MarkUnread,
    MarkRead,
}

#[derive(Deserialize)]
pub(super) struct Organize {
    thread_id: Option<String>,
    action: Organization,
    snoozed_until: Option<String>,
}

pub(super) async fn organize(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    source: Option<&Conversation>,
    args: Organize,
) -> Result<Value, String> {
    let thread = if args.action == Organization::Unarchive {
        let id = args
            .thread_id
            .as_deref()
            .ok_or("thread_id is required to unarchive")?;
        let mut candidate = load_conversation(app, id)?;
        candidate.archived = false;
        if let Some(parent) = source {
            if queue.owner(id).as_deref() == Some(parent.id.as_str()) {
                check_scope(app, queue, parent, id)?;
                verify_workspace(app, parent, &candidate, queue.target_scope(id).as_deref())?;
            } else {
                assert_target_within_limits(app, queue, parent, &candidate, false)?;
            }
        } else {
            check_voice_target(&candidate)?;
        }
        candidate
    } else {
        write_target(app, queue, caller, source, args.thread_id.as_deref(), false)?
    };
    let pinned = match args.action {
        Organization::Pin => Some(true),
        Organization::Unpin => Some(false),
        _ => None,
    };
    let archived = match args.action {
        Organization::Archive => {
            crate::bots::ensure_not_bot_home_conversation(app, &thread, "归档")?;
            Some(true)
        }
        Organization::Unarchive => Some(false),
        _ => None,
    };
    let snooze = match (args.action == Organization::Snooze, args.snoozed_until) {
        (true, Some(value)) => {
            let until = chrono::DateTime::parse_from_rfc3339(&value)
                .map_err(|_| "snoozed_until must be RFC 3339")?
                .timestamp_millis();
            if until <= chrono::Utc::now().timestamp_millis() {
                return Err("snoozed_until must be in the future".into());
            }
            Some(until)
        }
        (true, None) => return Err("snoozed_until is required".into()),
        (false, Some(_)) => return Err("snoozed_until is only valid for snooze".into()),
        (false, None) => None,
    };
    if pinned.is_none() && archived.is_none() {
        let active = app
            .state::<AppState>()
            .chat_runtime()
            .has_active_reply(&thread.id);
        queue.update_triage(&thread.id, |marks| match args.action {
            Organization::Snooze | Organization::Unsnooze => marks.snoozed_until = snooze,
            Organization::Settle => marks.set_settled(&thread, active),
            Organization::Unsettle => marks.unsettle(),
            Organization::MarkUnread => marks.unread = true,
            Organization::MarkRead => marks.unread = false,
            _ => unreachable!(),
        })?;
        let _ = app.emit("chat-conversations-changed", ());
        return Ok(json!({"thread_id":thread.id,"triage":queue.triage_status(&thread,active)}));
    }
    super::super::commands::mutations::chat_update_conversation(
        app.clone(),
        app.state(),
        thread.id.clone(),
        None,
        pinned,
        archived,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await?;
    let current = load_conversation(app, &thread.id)?;
    Ok(json!({"thread_id":thread.id,"pinned":current.pinned,"archived":current.archived}))
}

#[derive(Deserialize)]
pub(super) struct Configure {
    thread_id: Option<String>,
    model: Option<String>,
    provider_id: Option<String>,
    reasoning: Option<String>,
}

pub(super) struct RuntimeSelection {
    pub(super) provider_id: String,
    pub(super) model: Option<String>,
    pub(super) reasoning: Option<String>,
}

pub(in crate::chat) async fn model_catalog(
    app: &AppHandle,
    agent: &str,
    thread: Option<String>,
) -> Result<Value, String> {
    crate::external_agents::commands::chat_detect_external_agent_models(
        app.clone(),
        app.state(),
        agent.to_owned(),
        thread,
        None,
        None,
        Some(true),
    )
    .await
}

pub(in crate::chat) fn catalog_reasoning_choices(
    catalog: &Value,
    model: Option<&str>,
) -> Vec<String> {
    let extract = |items: &Value| -> Vec<String> {
        items
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["id"].as_str())
            .map(str::trim)
            .filter(|id| !id.is_empty() && !id.eq_ignore_ascii_case("default"))
            .map(str::to_owned)
            .collect()
    };
    if let Some(model) = model.filter(|m| !m.is_empty() && *m != "default") {
        if let Some(per_model) = catalog
            .get("reasoningByModel")
            .and_then(Value::as_object)
            .and_then(|map| map.get(model))
        {
            return extract(per_model);
        }
    }
    extract(&catalog["reasoningOptions"])
}

pub(in crate::chat) fn builtin_reasoning_choices(
    provider: Option<&crate::settings::ModelProvider>,
    model: &str,
) -> Vec<String> {
    let capabilities =
        crate::chat::model_metadata::thinking_capabilities_for_model(provider, model);
    if capabilities.off_mode == crate::chat::model_metadata::ThinkingOffMode::NotApplicable {
        return Vec::new();
    }
    let mut out = Vec::new();
    if capabilities.off_mode != crate::chat::model_metadata::ThinkingOffMode::Unsupported {
        out.push("off".to_owned());
    }
    out.extend(capabilities.levels);
    out
}

pub(in crate::chat) fn finalize_external_reasoning(
    agent_id: &str,
    effective_model: Option<&str>,
    requested: Option<&str>,
    resolved: Option<String>,
) -> Result<Option<String>, String> {
    if agent_id != "antigravity" {
        return Ok(resolved);
    }
    let Some(level) = resolved.as_deref() else {
        return Ok(None);
    };
    if crate::external_agents::providers::antigravity::effective_reasoning(
        effective_model,
        Some(level),
    )
    .is_some()
    {
        return Ok(resolved);
    }
    let suffixed = effective_model
        .and_then(|m| m.trim().rsplit_once('-').map(|(_, s)| s))
        .unwrap_or_default();
    if requested.is_some() && !suffixed.eq_ignore_ascii_case(level) {
        return Err(format!(
            "Model '{}' already encodes reasoning level '{}'; select the matching model variant or omit reasoning",
            effective_model.unwrap_or_default(),
            suffixed
        ));
    }
    Ok(None)
}

pub(in crate::chat) fn resolve_reasoning_choice(
    requested: Option<&str>,
    inherited: Option<&str>,
    inherit_on_unset: bool,
    choices: &[String],
    target_label: &str,
) -> Result<Option<String>, String> {
    if let Some(raw) = requested {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return Err("Invalid reasoning level".into());
        }
        if trimmed.eq_ignore_ascii_case("default") {
            return Ok(None);
        }
        if choices.is_empty() {
            return Err(format!(
                "Model '{target_label}' does not support reasoning levels"
            ));
        }
        if let Some(matched) = choices
            .iter()
            .find(|choice| choice.eq_ignore_ascii_case(trimmed))
        {
            return Ok(Some(matched.clone()));
        }
        return Err(format!(
            "Reasoning level '{trimmed}' is unavailable for '{target_label}'; supported: {} (or \"default\")",
            choices.join(", ")
        ));
    }
    if !inherit_on_unset {
        return Ok(None);
    }
    Ok(inherited.and_then(|prev| {
        choices
            .iter()
            .find(|choice| choice.eq_ignore_ascii_case(prev.trim()))
            .cloned()
    }))
}

/// Resolve explicit model and reasoning choices against the same catalog and capability
/// snapshots as the chat picker.
pub(super) async fn select_runtime_config(
    app: &AppHandle,
    thread: &Conversation,
    runtime: &AgentRuntimeConfig,
    provider: Option<&str>,
    model: Option<&str>,
    reasoning: Option<&str>,
    clear_reasoning_on_model_change: bool,
) -> Result<Option<RuntimeSelection>, String> {
    if provider.is_none() && model.is_none() && reasoning.is_none() {
        return Ok(None);
    }
    let model = model.map(str::trim);
    if model.is_some_and(|m| m.is_empty() || m.len() > 256) {
        return Err("Invalid model identifier".into());
    }
    if !runtime.is_external() {
        let state = app.state::<AppState>();
        let settings = state.settings_read();
        let (default_provider_id, default_model) =
            if !thread.agent_runtime.is_external() && !thread.provider_id.trim().is_empty() {
                (thread.provider_id.clone(), thread.model.clone())
            } else {
                settings.effective_chat_model()
            };
        let p = match provider {
            Some(provider_id) => settings
                .providers
                .iter()
                .find(|p| p.enabled && p.id == provider_id),
            None => settings
                .providers
                .iter()
                .find(|p| {
                    p.enabled
                        && p.id == default_provider_id
                        && model
                            .is_none_or(|requested| p.enabled_models.iter().any(|m| m == requested))
                })
                .or_else(|| match model {
                    Some(requested) => settings
                        .providers
                        .iter()
                        .find(|p| p.enabled && p.enabled_models.iter().any(|m| m == requested)),
                    None => settings
                        .providers
                        .iter()
                        .find(|p| p.enabled && !p.enabled_models.is_empty()),
                }),
        }
        .ok_or("Unknown or disabled provider")?;
        let m = match model {
            Some(model) => p.enabled_models.iter().find(|m| m.as_str() == model),
            None => p
                .enabled_models
                .iter()
                .find(|m| **m == default_model)
                .or_else(|| p.enabled_models.first()),
        }
        .ok_or("Model is unavailable for the selected provider")?;
        let same_runtime = !thread.agent_runtime.is_external();
        let same_target = same_runtime && p.id == thread.provider_id && m == &thread.model;
        let inherit_on_unset = if clear_reasoning_on_model_change {
            same_target
        } else {
            same_runtime
        };
        let choices = builtin_reasoning_choices(Some(p), m);
        let resolved_reasoning = resolve_reasoning_choice(
            reasoning,
            thread.thinking_level.as_deref(),
            inherit_on_unset,
            &choices,
            m,
        )?;
        return Ok(Some(RuntimeSelection {
            provider_id: p.id.clone(),
            model: Some(m.clone()),
            reasoning: resolved_reasoning,
        }));
    }
    use crate::external_agents::types::ProviderProfileStrategy::{Dsh, OpenCode, Pi};
    let id = runtime
        .external_agent_id
        .as_deref()
        .ok_or("Missing CLI agent")?;
    let def = registry::get_agent_def(id).ok_or("Unknown CLI agent")?;
    let catalog = model_catalog(app, id, Some(thread.id.clone())).await?;
    let model_out = if provider.is_some() || model.is_some() {
        let mut selected = model
            .or(runtime.external_model.as_deref())
            .map(str::to_owned);
        // A shared CLI profile can only be changed per thread when the native model ID encodes it.
        if let Some(provider) = provider.filter(|provider| *provider != id) {
            let config = overrides::agent_config(id).unwrap_or_default();
            let profile = config
                .providers
                .iter()
                .filter(|p| !p.disabled)
                .find(|p| p.id == provider || p.native_provider_id == provider);
            if matches!(def.provider_profile, OpenCode | Pi | Dsh) {
                let native = match profile {
                    Some(p) => {
                        crate::external_agents::provider_profile::resolve_native_provider_id(p)?
                    }
                    None => provider.to_owned(), // The native CLI catalog also contains unmanaged profiles.
                };
                let sep = if matches!(def.provider_profile, Dsh) {
                    ':'
                } else {
                    '/'
                };
                let bare = model
                    .or_else(|| {
                        profile
                            .map(|p| p.default_model.as_str())
                            .filter(|m| !m.is_empty())
                    })
                    .or(selected.as_deref())
                    .ok_or("Choose a model for this native provider")?;
                let prefix = format!("{native}{sep}");
                selected = Some(if bare.starts_with(&prefix) {
                    bare.to_owned()
                } else {
                    format!("{prefix}{bare}")
                });
            } else if !profile.is_some_and(|p| config.current_provider == p.id) {
                return Err(
                    "This CLI supports only its current configured provider per conversation"
                        .into(),
                );
            }
        }
        let selected = selected.unwrap_or_else(|| "default".into());
        if !catalog["models"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|m| m["id"].as_str() == Some(selected.as_str()))
        }) && catalog["currentModel"].as_str() != Some(&selected)
            && runtime.external_model.as_deref() != Some(&selected)
        {
            return Err("Model is unavailable for the selected CLI provider".into());
        }
        Some(selected)
    } else {
        runtime.external_model.clone()
    };
    let effective_model = model_out
        .as_deref()
        .filter(|m| !m.is_empty() && *m != "default")
        .or_else(|| catalog["currentModel"].as_str());
    let base_effective_model = thread
        .agent_runtime
        .external_model
        .as_deref()
        .filter(|m| !m.is_empty() && *m != "default")
        .or_else(|| catalog["currentModel"].as_str());
    let same_runtime = thread.agent_runtime.is_external()
        && thread.agent_runtime.external_agent_id.as_deref() == Some(id);
    let same_target = same_runtime && effective_model == base_effective_model;
    let inherit_on_unset = if clear_reasoning_on_model_change {
        same_target
    } else {
        same_runtime
    };
    let choices = catalog_reasoning_choices(&catalog, effective_model);
    let resolved_reasoning = resolve_reasoning_choice(
        reasoning,
        thread.agent_runtime.external_reasoning.as_deref(),
        inherit_on_unset,
        &choices,
        effective_model.unwrap_or(id),
    )?;
    let resolved_reasoning =
        finalize_external_reasoning(id, effective_model, reasoning, resolved_reasoning)?;
    Ok(Some(RuntimeSelection {
        provider_id: id.to_owned(),
        model: model_out,
        reasoning: resolved_reasoning,
    }))
}

pub(super) async fn configure(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    source: Option<&Conversation>,
    args: Configure,
) -> Result<Value, String> {
    let writing = args.provider_id.is_some() || args.model.is_some() || args.reasoning.is_some();
    let mut thread = if writing {
        write_target(app, queue, caller, source, args.thread_id.as_deref(), false)?
    } else {
        read_target(app, queue, caller, source, args.thread_id.as_deref())?
    };
    if let Some(selection) = select_runtime_config(
        app,
        &thread,
        &thread.agent_runtime,
        args.provider_id.as_deref(),
        args.model.as_deref(),
        args.reasoning.as_deref(),
        false,
    )
    .await?
    {
        if thread.agent_runtime.is_external() {
            // Only change the selected model/reasoning in this conversation; the adapter's
            // provider profile belongs to the user's global CLI settings.
            thread = repository(app)
                .mutate(app, &thread.id, |current| {
                    if current.agent_runtime.external_agent_id
                        != thread.agent_runtime.external_agent_id
                        || !current.agent_runtime.is_external()
                    {
                        return Err("The thread's runtime changed".into());
                    }
                    if let Some(model) = selection.model.as_deref() {
                        if current.agent_runtime.external_model.as_deref() != Some(model) {
                            crate::external_agents::context::reset_changed_external_meter(
                                &mut current.context_state,
                                current
                                    .agent_runtime
                                    .external_agent_id
                                    .as_deref()
                                    .unwrap_or_default(),
                                model,
                            );
                        }
                        current.agent_runtime.external_model = Some(model.to_owned());
                    }
                    current.agent_runtime.external_reasoning = selection.reasoning.clone();
                    Ok(())
                })
                .await
                .map_err(repository_error)?;
        } else {
            super::super::commands::mutations::chat_update_conversation(
                app.clone(),
                app.state(),
                thread.id.clone(),
                None,
                None,
                None,
                None,
                None,
                None,
                Some(selection.provider_id),
                selection.model,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(selection.reasoning.unwrap_or_default()),
                None,
                None,
            )
            .await?;
            thread = load_conversation(app, &thread.id)?;
        }
    }
    let reasoning = if thread.agent_runtime.is_external() {
        thread.agent_runtime.external_reasoning.as_deref()
    } else {
        thread.thinking_level.as_deref()
    };
    Ok(
        json!({"thread_id":thread.id,"provider_id":thread.provider_id,"runtime":thread.agent_runtime.external_agent_id.as_deref().unwrap_or("kivio"),
        "model":if thread.agent_runtime.is_external(){thread.agent_runtime.external_model.as_deref()}else{Some(thread.model.as_str())},
        "reasoning":reasoning,
        "sandbox":thread.agent_runtime.external_sandbox,"mode":thread.agent_plan_state.mode}),
    )
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Transfer {
    Fork {
        thread_id: Option<String>,
        message_id: Option<String>,
    },
    Status {
        thread_id: Option<String>,
    },
    MergeBack {
        thread_id: Option<String>,
        target_thread_id: String,
        message_id: Option<String>,
    },
}

pub(super) async fn transfer(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    source: Option<&Conversation>,
    args: Transfer,
) -> Result<Value, String> {
    let id = match &args {
        Transfer::Fork { thread_id, .. }
        | Transfer::MergeBack { thread_id, .. }
        | Transfer::Status { thread_id } => thread_id.as_deref(),
    };
    let thread = match &args {
        Transfer::Fork { .. } => write_target(app, queue, caller, source, id, false)?,
        Transfer::MergeBack { .. } | Transfer::Status { .. } => {
            read_target(app, queue, caller, source, id)?
        }
    };
    if let Transfer::MergeBack {
        target_thread_id,
        message_id,
        ..
    } = args
    {
        let destination = write_target(app, queue, caller, source, Some(&target_thread_id), true)?;
        let origin = thread
            .forked_from
            .as_ref()
            .filter(|o| o.conversation_id == destination.id)
            .ok_or("Merge context back into the original thread of this fork")?;
        if is_read_only(&destination)
            || resolve_conversation_project(app, &thread)?.map(|p| p.id)
                != resolve_conversation_project(app, &destination)?.map(|p| p.id)
            || thread.folder != destination.folder
            || thread.worktree != destination.worktree
        {
            return Err(
                "The fork and its destination must share the same writable workspace".into(),
            );
        }
        let start = match origin.display_after_message_id.as_ref() {
            Some(id) => {
                thread
                    .messages
                    .iter()
                    .position(|m| m.id == *id)
                    .ok_or("The fork point no longer exists")?
                    + 1
            }
            None => 0,
        };
        let end = match message_id {
            Some(id) => {
                thread
                    .messages
                    .iter()
                    .position(|m| m.id == id)
                    .ok_or("Unknown source message_id")?
                    + 1
            }
            None => thread.messages.len(),
        };
        if start >= end {
            return Err("No new messages after the fork point".into());
        }
        let mut parts = Vec::new();
        let mut budget = 16_000;
        for m in thread.messages[start..end].iter().rev().filter(|m| {
            matches!(m.role.as_str(), "user" | "assistant") && !m.content.trim().is_empty()
        }) {
            if budget < 16 {
                break;
            }
            let text = m.content.chars().take(budget - 12).collect::<String>();
            budget -= text.chars().count() + 12;
            parts.push(format!("{}: {text}", m.role));
        }
        if parts.is_empty() {
            return Err("The fork has no visible text to transfer".into());
        }
        parts.reverse();
        let text = parts.join("\n\n");
        let anchor = thread.messages[end - 1].id.clone();
        let stamp = credential_stamp(app, &destination)?;
        let id = format!(
            "{:x}",
            Sha256::digest(json!([thread.id, destination.id, anchor, text, stamp]).to_string())
        );
        let transfer =
            queue.store_transfer(super::super::orchestration_queue::ContextTransfer {
                id,
                source: thread.id,
                target: destination.id,
                message_id: anchor,
                text,
                target_scope: stamp,
                delivered_to: None,
            })?;
        return Ok(
            json!({"id":transfer.id,"target_thread_id":transfer.target,"delivered_to":transfer.delivered_to}),
        );
    }
    let Transfer::Fork { message_id, .. } = args else {
        let origin = thread.forked_from.as_ref().filter(|origin| {
            read_target(app, queue, caller, source, Some(&origin.conversation_id)).is_ok()
        });
        let transfers=queue.transfers(&thread.id).into_iter().filter(|t|
            read_target(app,queue,caller,source,Some(&t.source)).is_ok() && read_target(app,queue,caller,source,Some(&t.target)).is_ok())
            .map(|t|json!({"id":t.id,"source_thread_id":t.source,"target_thread_id":t.target,"message_id":t.message_id,"delivered_to":t.delivered_to})).collect::<Vec<_>>();
        return Ok(json!({"thread_id":thread.id,"forked_from":origin,"transfers":transfers}));
    };
    let _creation = CREATE_CHILD.lock().await;
    if let Some(parent) = source {
        queue.check_delegation_depth(app, &parent.id)?;
        queue.reclaim_thread_capacity(app, &parent.id).await?;
        // An existing cross-runtime grant belongs only to its original child.
        verify_workspace(app, parent, &thread, None)?;
    }
    let active = app
        .state::<AppState>()
        .chat_runtime()
        .has_active_reply(&thread.id);
    let anchor = match message_id {
        Some(id) => thread.messages.iter().find(|m| m.id == id),
        None => thread.messages.iter().rev().find(|m| {
            !active
                || m.role == "user"
                || matches!(
                    m.stream_outcome.as_deref(),
                    Some("completed" | "failed" | "cancelled" | "aborted")
                )
        }),
    }
    .ok_or("No persisted message exists at the requested fork point")?;
    if active
        && anchor.role == "assistant"
        && anchor.stream_outcome.is_none()
        && !thread
            .messages
            .iter()
            .skip_while(|m| m.id != anchor.id)
            .skip(1)
            .any(|m| m.role == "user")
    {
        return Err("Choose a saved user message or a completed reply as the fork point".into());
    }
    let anchor = anchor.id.clone();
    let source_id = thread.id.clone();
    let result = super::super::commands::mutations::fork_conversation_snapshot(
        app,
        app.state(),
        thread,
        anchor,
        None,
    )
    .await?;
    let new_id = result["conversation"]["id"].as_str().ok_or_else(|| {
        result["error"]
            .as_str()
            .unwrap_or("Fork did not create a thread")
            .to_owned()
    })?;
    if let Some(parent) = source {
        let new_thread = load_conversation(app, new_id)?;
        verify_workspace(app, parent, &new_thread, None)?;
        queue.register_scoped_thread(
            &parent.id,
            new_id,
            &registration_scope(app, parent)?,
            None,
        )?;
    }
    Ok(json!({"thread_id":new_id,"source_thread_id":source_id,"warning":result["warning"]}))
}

pub(super) async fn wait(
    app: &AppHandle,
    queue: &OrchestrationQueue,
    caller: Caller<'_>,
    source: Option<&Conversation>,
    args: Wait,
) -> Result<Value, String> {
    let timeout = Duration::from_millis(args.timeout_ms.unwrap_or(10_000).clamp(1, 60_000));
    let deadline = tokio::time::Instant::now() + timeout;
    let wait_delegated = args.until_delegated_work_settled.unwrap_or(false);
    let wait_output = args.until_output.unwrap_or(false);
    let state = app.state::<AppState>();

    if let Some(id) = args.task_id {
        if args.run_id.is_some() {
            return Err("Choose task_id or run_id".into());
        }
        let initial = queue.get(caller.owner(), &id)?;
        if args
            .thread_id
            .as_deref()
            .is_some_and(|thread| thread != initial.thread_id)
        {
            return Err("Task does not belong to the requested thread".into());
        }
        let thread_id = initial.thread_id.clone();
        caller.read_target(app, queue, &thread_id)?;
        let (mut entry, mut human) = {
            let _wait_guard = queue.guard_task_wait(caller.owner(), &id);
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let (mut current, mut awaiting) = tokio::select! {
                result = queue.wait(caller.owner(), &id, remaining) => (result?, false),
                _ = state.chat_protocol().wait_for_human_input(&thread_id) => (queue.get(caller.owner(), &id)?, true),
            };
            if !awaiting
                && !current.status.is_pending()
                && (wait_delegated || wait_output)
                && tokio::time::Instant::now() < deadline
            {
                tokio::select! {
                    _ = queue.wait_until(deadline, || {
                        (!wait_delegated || !queue.has_pending_delegated_work(&thread_id))
                            && (!wait_output || !queue.owes_structured_output(&thread_id))
                    }) => {}
                    _ = state.chat_protocol().wait_for_human_input(&thread_id) => {
                        awaiting = true;
                    }
                }
                current = queue.get(caller.owner(), &id)?;
            }
            (current, awaiting)
        };
        if let Caller::Chat { source, grant } = caller {
            workspace_source(app, source, grant, false)?;
        }
        caller.read_target(app, queue, &thread_id)?;
        if state.chat_protocol().has_pending_input(&thread_id) {
            human = true;
        }
        let extra_unsettled = (wait_delegated && queue.has_pending_delegated_work(&thread_id))
            || (wait_output && queue.owes_structured_output(&thread_id));
        let timed_out = (entry.status.is_pending() || extra_unsettled) && !human;
        if timed_out {
            queue.catch_up_after_wait_timeout(app, caller.owner(), &thread_id);
        } else if !entry.status.is_pending() && !human {
            entry = queue.acknowledge(caller.owner(), &id)?;
        }
        let mut result = receipt_with_app(app, entry)?;
        result["timed_out"] = json!(timed_out);
        result["awaiting_input"] = json!(human);
        return Ok(result);
    }

    let thread = read_target(app, queue, caller, source, args.thread_id.as_deref())?;
    let owned_pending = queue.pending_owned_delegation(caller.owner(), &thread.id);
    let runtime = state.chat_runtime();
    let mut human = false;
    let mut timed_out;
    let mut base_payload = {
        let _wait_guard = owned_pending
            .as_ref()
            .map(|(task_id, _)| queue.guard_task_wait(caller.owner(), task_id));
        if let Some(run) = args
            .run_id
            .or_else(|| state.chat_protocol().single_running_id(&thread.id))
        {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let outcome = tokio::select! {
                res = tokio::time::timeout(remaining, state.chat_protocol().wait_run(&thread.id, &run)) => Some(res),
                _ = state.chat_protocol().wait_for_human_input(&thread.id) => {
                    human = true;
                    None
                }
            };
            timed_out = matches!(outcome, Some(Err(_)));
            let (status, message_id) = match outcome {
                Some(Ok(result)) => result?,
                _ => state
                    .chat_protocol()
                    .run_status(&thread.id, &run)
                    .ok_or("Run no longer retained")?,
            };
            json!({"thread_id":thread.id,"run_id":run,"message_id":message_id,"status":status})
        } else {
            let replies = runtime.active_reply_ids(&thread.id);
            let idle = replies.is_empty();
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let outcome = tokio::select! {
                res = tokio::time::timeout(remaining, runtime.wait_for_replies(&thread.id, &replies)) => Some(res),
                _ = state.chat_protocol().wait_for_human_input(&thread.id) => {
                    human = true;
                    None
                }
            };
            timed_out = matches!(outcome, Some(Err(_)));
            let status = if timed_out || human {
                "running"
            } else if idle {
                "idle"
            } else {
                "ended"
            };
            json!({"thread_id":thread.id,"status":status})
        }
    };

    if !timed_out && !human && (wait_delegated || wait_output) {
        let _wait_guard = owned_pending
            .as_ref()
            .map(|(task_id, _)| queue.guard_task_wait(caller.owner(), task_id));
        tokio::select! {
            settled = queue.wait_until(deadline, || {
                (!wait_delegated || !queue.has_pending_delegated_work(&thread.id))
                    && (!wait_output || !queue.owes_structured_output(&thread.id))
            }) => {
                if !settled {
                    timed_out = true;
                }
            }
            _ = state.chat_protocol().wait_for_human_input(&thread.id) => {
                human = true;
            }
        }
    }

    if state.chat_protocol().has_pending_input(&thread.id) {
        human = true;
        timed_out = false;
    }
    if timed_out && owned_pending.is_some() {
        queue.catch_up_after_wait_timeout(app, caller.owner(), &thread.id);
    }
    let question_ids = super::pending_question_ids_for_thread(app, &thread.id);
    base_payload["timed_out"] = json!(timed_out);
    base_payload["awaiting_input"] = json!(human || !question_ids.is_empty());
    if !question_ids.is_empty() {
        base_payload["has_pending_question"] = json!(true);
        base_payload["pending_question_ids"] = json!(question_ids);
    }
    if let Some(output) = queue.latest_submitted_output(&thread.id) {
        base_payload["output"] = output;
    } else if wait_output {
        base_payload["output"] = Value::Null;
    }
    if timed_out
        && !human
        && question_ids.is_empty()
        && owned_pending.is_some_and(|(_, wakes)| wakes)
    {
        base_payload["next"] = json!(super::RUNNING_TASK_NEXT);
    }
    Ok(base_payload)
}

#[cfg(test)]
mod reasoning_tests {
    use super::*;

    #[test]
    fn catalog_reasoning_choices_prefers_per_model_entries_including_empty_lists() {
        let catalog = json!({
            "reasoningOptions": [
                {"id": "default", "label": "Default"},
                {"id": "low", "label": "Low"},
                {"id": "high", "label": "High"}
            ],
            "reasoningByModel": {
                "grok-4.7": [
                    {"id": "low"}, {"id": "medium"}, {"id": "high"}, {"id": "xhigh"}
                ],
                "grok-4.5": [
                    {"id": "low"}, {"id": "medium"}, {"id": "high"}
                ],
                "opencode/no-effort": []
            }
        });
        assert_eq!(
            catalog_reasoning_choices(&catalog, Some("grok-4.7")),
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            catalog_reasoning_choices(&catalog, Some("grok-4.5")),
            vec!["low", "medium", "high"]
        );
        assert!(catalog_reasoning_choices(&catalog, Some("opencode/no-effort")).is_empty());
        assert_eq!(
            catalog_reasoning_choices(&catalog, Some("unknown-model")),
            vec!["low", "high"]
        );
        assert_eq!(
            catalog_reasoning_choices(&catalog, None),
            vec!["low", "high"]
        );
    }

    #[test]
    fn resolve_reasoning_choice_handles_override_clear_inherit_and_validation() {
        let choices: Vec<String> = ["low", "medium", "high"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        // Explicit override normalizes case against catalog choices.
        assert_eq!(
            resolve_reasoning_choice(Some("HIGH"), Some("low"), true, &choices, "grok-4.5")
                .unwrap(),
            Some("high".to_owned())
        );

        // Explicit "default" clears inherited reasoning.
        assert_eq!(
            resolve_reasoning_choice(Some("default"), Some("high"), true, &choices, "grok-4.5")
                .unwrap(),
            None
        );

        // Unset keeps inherited reasoning only when same target and still supported.
        assert_eq!(
            resolve_reasoning_choice(None, Some("high"), true, &choices, "grok-4.5").unwrap(),
            Some("high".to_owned())
        );
        assert_eq!(
            resolve_reasoning_choice(None, Some("xhigh"), true, &choices, "grok-4.5").unwrap(),
            None
        );
        assert_eq!(
            resolve_reasoning_choice(None, Some("high"), false, &choices, "grok-4.5").unwrap(),
            None
        );

        // Unsupported explicit reasoning reports allowed values.
        let err =
            resolve_reasoning_choice(Some("xhigh"), None, false, &choices, "grok-4.5").unwrap_err();
        assert!(err.contains("low, medium, high"), "{err}");

        // Models with no reasoning options reject explicit non-default levels.
        let unsupported =
            resolve_reasoning_choice(Some("high"), None, false, &[], "plain-model").unwrap_err();
        assert!(unsupported.contains("does not support"), "{unsupported}");
        assert_eq!(
            resolve_reasoning_choice(Some("default"), Some("high"), true, &[], "plain-model")
                .unwrap(),
            None
        );
    }

    #[test]
    fn orchestration_tool_schemas_expose_reasoning_parameter() {
        for tool in [Tool::Delegate, Tool::Launch, Tool::Configure] {
            let def = tool.definition();
            assert!(
                def["inputSchema"]["properties"]["reasoning"].is_object(),
                "{} must expose reasoning property",
                tool.name()
            );
        }
        let batch = Tool::CreateThreads.definition();
        assert!(
            batch["inputSchema"]["properties"]["threads"]["items"]["properties"]["reasoning"]
                .is_object()
        );
    }

    #[test]
    fn antigravity_suffixed_model_rejects_conflicting_explicit_reasoning() {
        let err = finalize_external_reasoning(
            "antigravity",
            Some("gemini-4-neon-low"),
            Some("high"),
            Some("high".into()),
        )
        .unwrap_err();
        assert!(
            err.contains("already encodes reasoning level 'low'"),
            "{err}"
        );

        assert_eq!(
            finalize_external_reasoning(
                "antigravity",
                Some("gemini-4-neon-low"),
                Some("low"),
                Some("low".into()),
            )
            .unwrap(),
            None
        );
        assert_eq!(
            finalize_external_reasoning(
                "antigravity",
                Some("gemini-4-neon"),
                Some("high"),
                Some("high".into()),
            )
            .unwrap(),
            Some("high".into())
        );
    }

    #[test]
    fn delegation_receipt_includes_next_hint_only_when_pending_and_waking_parent() {
        let make = |status: &str, wake: bool, delegated: bool| {
            let entry: QueuedMessage = serde_json::from_value(json!({
                "id": "msg_1",
                "owner": "owner",
                "thread_id": "child",
                "text": "task",
                "status": status,
                "created_at": 1,
                "updated_at": 1,
                "delegated": delegated,
                "wake_grant": wake.then_some("grant"),
            }))
            .unwrap();
            receipt(entry).unwrap()
        };

        let waking = make("running", true, true);
        assert_eq!(waking["next"], RUNNING_TASK_NEXT);
        assert_eq!(waking["work_state"], "working");

        let no_wake = make("running", false, true);
        assert!(no_wake.get("next").is_none());

        let finished = make("completed", true, true);
        assert!(finished.get("next").is_none());
        assert_eq!(finished["work_state"], "result_available");
    }
}
