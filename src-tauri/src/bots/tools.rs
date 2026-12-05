//! Unified `OnDemand` Bot tools (`bot_items`, `bot_memory_forget`, `bot_send`),
//! shared across Kivio's built-in runtime (`tool://` & direct calls) and `Kivio-server` MCP.

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::mcp::native_registry::NativeToolFuture;
use crate::mcp::registry::NativeToolContext;
use crate::mcp::types::{ChatToolDefinition, McpToolCallResult};

use super::items::{self, SaveBotItemArgs};
use super::peer::{self, PeerReplyKind, PeerSendArgs};
use super::types::{BotItemLinkKind, BotItemQuestion, BotItemStatus};

pub const BOT_ITEMS_TOOL: &str = "bot_items";
pub const BOT_MEMORY_FORGET_TOOL: &str = "bot_memory_forget";
pub const BOT_SEND_TOOL: &str = "bot_send";

pub const CLI_BOT_TOOLS_HINT: &str = "You have Bot & workflow tools on Kivio-server (use `tool_search` then `tool_call`): `bot_items` (manage your Items board: list, get, save, comment, link with delegation/schedule/automation/url/file), `bot_memory_forget` (authorize removing outdated lines from MEMORY.md), `bot_send` (list or inspect peer Bots' items, or send a question, handoff or silent item note, or explicitly reply to a private message with reply_to, kind and body; reuse operation_key on retries), and `automation` (list, get, upsert, set_enabled, run, runs, delete canvas automations).";

pub fn is_bot_tool_name(name: &str) -> bool {
    matches!(
        name,
        BOT_ITEMS_TOOL | BOT_MEMORY_FORGET_TOOL | BOT_SEND_TOOL
    )
}

fn has_any_bots(app: &AppHandle) -> bool {
    super::try_service(app).is_some_and(|bots| bots.store.has_any_bots())
}

/// Appends Bot tools for a conversation:
/// - Bot conversations (`bot_id.is_some()`): `bot_items`, `bot_memory_forget` (unless `plan_mode`), and `bot_send`.
/// - Ordinary conversations (`bot_id.is_none()`): `bot_send` when at least 1 Bot exists in Kivio (0 tools when no Bots exist).
/// - In `plan_mode`, tools with read-only actions are stamped `restrict_to_read_only_calls("plan")`.
pub fn append_tools(
    app: &AppHandle,
    conversation_id: &str,
    plan_mode: bool,
    tools: &mut Vec<ChatToolDefinition>,
) {
    let is_bot_conv = resolve_conversation_bot_id(app, conversation_id).is_some();
    if is_bot_conv {
        let mut items_def = bot_items_definition();
        if plan_mode {
            items_def.restrict_to_read_only_calls("plan");
        }
        tools.push(items_def);
        if !plan_mode {
            tools.push(bot_memory_forget_definition());
        }
        let mut send_def = bot_send_definition();
        if plan_mode {
            send_def.restrict_to_read_only_calls("plan");
        }
        tools.push(send_def);
    } else if has_any_bots(app) {
        let mut send_def = bot_send_definition();
        if plan_mode {
            send_def.restrict_to_read_only_calls("plan");
        }
        tools.push(send_def);
    }
}

pub fn is_read_only_bot_tool_call(name: &str, arguments: &Value) -> bool {
    let action = arguments
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match name {
        BOT_ITEMS_TOOL => matches!(action, "list" | "get"),
        BOT_SEND_TOOL => matches!(action, "list" | "items"),
        _ => false,
    }
}

/// MCP searchable JSON definitions for `Kivio-server` (full suite for Bot chats; `bot_send` for
/// ordinary CLI sessions whenever at least 1 Kivio Bot exists).
pub fn mcp_definitions_for_conversation(
    app: &AppHandle,
    conversation_id: &str,
    writable: bool,
) -> Vec<Value> {
    let is_bot_conv = resolve_conversation_bot_id(app, conversation_id).is_some();
    let mut defs = Vec::with_capacity(3);
    if is_bot_conv {
        defs.push(bot_items_definition());
        if writable {
            defs.push(bot_memory_forget_definition());
        }
        defs.push(bot_send_definition());
    } else if has_any_bots(app) {
        defs.push(bot_send_definition());
    }
    defs.into_iter()
        .map(|def| {
            json!({
                "name": def.name,
                "description": def.description,
                "inputSchema": def.input_schema,
            })
        })
        .collect()
}

pub fn bot_items_definition() -> ChatToolDefinition {
    ChatToolDefinition {
        id: "native__bot_items".into(),
        name: BOT_ITEMS_TOOL.into(),
        description: "管理当前数字员工的事项看板（Items）：list 查看开放或全部事项；get 读取单条 #number 详情与事件历史；save 新建或更新事项（planned / working / waiting / needs_you / done / canceled，设为 needs_you 时附带结构化问题与选项请主人拍板）；comment 添加进展备注；link 绑定或解绑子代理任务(delegation)、定时任务(schedule)、自动化工作流(automation)、链接(url)或本地文件(file)。".into(),
        source: "native".into(),
        server_id: None,
        server_name: Some("Kivio".into()),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "get", "save", "comment", "link"]
                },
                "number": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "事项编号（如 1 表示 #1）。get / comment / link / 更新已有事项时必填；新建事项时省略。"
                },
                "include_closed": {
                    "type": "boolean",
                    "description": "list 时是否包含已完成/已取消的历史事项，默认 false。"
                },
                "title": { "type": "string", "maxLength": 200 },
                "description": { "type": "string", "maxLength": 20000 },
                "done_means": { "type": "string", "maxLength": 2000, "description": "验收完成标准。" },
                "status": {
                    "type": "string",
                    "enum": ["planned", "working", "waiting", "needs_you", "done", "canceled"]
                },
                "expected_version": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "可选乐观锁版本号；与当前版本不一致时拒绝覆盖并返回最新状态。"
                },
                "wait_summary": {
                    "type": "string",
                    "maxLength": 200,
                    "description": "status=waiting 时说明正在等待什么唤醒条件。"
                },
                "close_note": {
                    "type": "string",
                    "maxLength": 1000,
                    "description": "status=done 或 canceled 时的结项说明。"
                },
                "question": {
                    "type": "object",
                    "description": "status=needs_you 时必填：向主人展示的结构化拍板卡片。",
                    "properties": {
                        "comment": { "type": "string" },
                        "asks": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 4,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "question": { "type": "string" },
                                    "options": { "type": "array", "items": { "type": "string" } },
                                    "multi": { "type": "boolean" },
                                    "recommended": { "type": "string" }
                                },
                                "required": ["id", "question"]
                            }
                        }
                    },
                    "required": ["asks"]
                },
                "body": { "type": "string", "description": "action=comment 时的进展备注正文。" },
                "link_kind": {
                    "type": "string",
                    "enum": ["delegation", "schedule", "automation", "url", "file"],
                    "description": "action=link 时的关联类型。"
                },
                "ref": { "type": "string", "description": "action=link 时的目标 ID、URL 或文件路径。" },
                "label": { "type": "string" },
                "remove": { "type": "boolean", "description": "action=link 时设为 true 表示移除该关联。" }
            },
            "required": ["action"]
        }),
        sensitive: false,
        annotations: None,
        output_schema: None,
    }
}

pub fn bot_memory_forget_definition() -> ChatToolDefinition {
    ChatToolDefinition {
        id: "native__bot_memory_forget".into(),
        name: BOT_MEMORY_FORGET_TOOL.into(),
        description: "显式移除家目录 MEMORY.md 中已过时或被新事实替代的旧记录（同时授权本轮移除，避免回合末防误删守卫将其自动放回）。传入要移除的原句片段数组 facts。".into(),
        source: "native".into(),
        server_id: None,
        server_name: Some("Kivio".into()),
        input_schema: json!({
            "type": "object",
            "properties": {
                "facts": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 20,
                    "items": { "type": "string", "minLength": 2 },
                    "description": "需要从 MEMORY.md 移除的事实原句（无需包含前导 `- `）。"
                }
            },
            "required": ["facts"]
        }),
        sensitive: false,
        annotations: None,
        output_schema: None,
    }
}

pub fn bot_send_definition() -> ChatToolDefinition {
    ChatToolDefinition {
        id: "native__bot_send".into(),
        name: BOT_SEND_TOOL.into(),
        description: "数字员工协作。list 查看 Bot 名录；items 查看对方事项；send 提问、移交或写入静默事项备注；两位 Bot 私聊用 reply_to、kind、body 显式回复或更正。每次发信使用独立 operation_key，重试复用原键。旧协作请求用 request_id、reply_kind 回报。".into(),
        source: "native".into(),
        server_id: None,
        server_name: Some("Kivio".into()),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "items", "send", "reply"]
                },
                "to": {
                    "type": "string",
                    "description": "action=items 或 action=send 时的目标 Bot 名称、@slug 或 ID。"
                },
                "include_closed": {
                    "type": "boolean",
                    "description": "可选：action=items 时是否包含已完成/已取消的历史事项，默认 false。"
                },
                "purpose": {
                    "type": "string",
                    "enum": ["question", "handoff", "status"],
                    "description": "question=提问并在对方回复后自动唤醒本对话；handoff=将已完成的前置结论与后续任务正式移交对方接手；status=仅记录状态备注不唤醒对方。"
                },
                "subject": { "type": "string", "maxLength": 160 },
                "body": { "type": "string", "maxLength": 8000 },
                "item_number": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "status 必填，写入该事项备注。question 或 handoff 可指定事项，投递到负责该事项的对话。"
                },
                "new_topic": {
                    "type": "boolean",
                    "description": "可选：purpose=handoff 时是否在对方名下新建独立子话题会话，默认 false（发往对方主对话）。"
                },
                "operation_key": { "type": "string", "description": "本次显式操作的唯一键。重试必用原键，新消息须用新键；无键且结果不明时请先查回执。" },
                "reply_to": { "type": "string", "description":"要回复或更正的私聊消息 ID。" },
                "kind": { "type": "string", "enum": ["follow_up", "answer", "correction", "blocked", "progress", "acknowledged", "completed"] },
                "request_id": { "type": "string", "description": "旧协作请求 ID。" },
                "reply_kind": {
                    "type": "string",
                    "enum": ["accepted", "progress", "needs_input", "completed", "failed"],
                    "description": "reply 时必填。accepted、progress 静默更新；其余回传并唤醒发起对话。"
                }
            },
            "required": ["action"]
        }),
        sensitive: false,
        annotations: None,
        output_schema: None,
    }
}

fn resolve_conversation_bot_id(app: &AppHandle, conversation_id: &str) -> Option<String> {
    if let Some((bot_id, _)) = crate::automation::parse_bot_conversation_id(conversation_id) {
        return Some(bot_id.to_string());
    }
    let conv = crate::chat::storage::load_conversation(app, conversation_id).ok()?;
    conv.bot_id.filter(|id| !id.trim().is_empty())
}

pub fn call_native_bot_items<'a>(
    app: &'a AppHandle,
    ctx: &'a NativeToolContext<'a>,
    _tool_name: &'a str,
    arguments: Value,
) -> NativeToolFuture<'a> {
    Box::pin(async move {
        let out = execute_bot_tool(app, &ctx.conversation_id, BOT_ITEMS_TOOL, &arguments).await?;
        Ok(text_result(out))
    })
}

pub fn call_native_bot_memory_forget<'a>(
    app: &'a AppHandle,
    ctx: &'a NativeToolContext<'a>,
    _tool_name: &'a str,
    arguments: Value,
) -> NativeToolFuture<'a> {
    Box::pin(async move {
        let out = execute_bot_tool(
            app,
            &ctx.conversation_id,
            BOT_MEMORY_FORGET_TOOL,
            &arguments,
        )
        .await?;
        Ok(text_result(out))
    })
}

pub fn call_native_bot_send<'a>(
    app: &'a AppHandle,
    ctx: &'a NativeToolContext<'a>,
    _tool_name: &'a str,
    mut arguments: Value,
) -> NativeToolFuture<'a> {
    Box::pin(async move {
        if !is_read_only_bot_tool_call(BOT_SEND_TOOL, &arguments) {
            if ctx.depth > 0 {
                return Err("子代理不能使用父 Bot 的身份发信".into());
            }
            if ctx.plan_state.mode == crate::chat::types::AgentPlanMode::Plan {
                return Err("当前执行为只读计划模式，无法发信".into());
            }
        }
        if let (Some(call), Some(args)) = (&ctx.tool_call_id, arguments.as_object_mut()) {
            if !ctx.run_id.is_empty() && !args.contains_key("operation_key") {
                // A provider may reuse a call ID in another round of the same run.
                use sha2::{Digest, Sha256};
                let scope = serde_json::to_vec(&(&ctx.run_id, ctx.round, call))
                    .map_err(|error| error.to_string())?;
                args.insert(
                    "operation_key".into(),
                    format!("native-{:x}", Sha256::digest(scope)).into(),
                );
            }
        }
        let out = execute_bot_tool(app, &ctx.conversation_id, BOT_SEND_TOOL, &arguments).await?;
        Ok(text_result(out))
    })
}

fn text_result(value: Value) -> McpToolCallResult {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    let mut res = crate::mcp::native_registry::text_tool_result(text);
    res.structured_content = Some(value);
    res
}

#[derive(Deserialize)]
struct BotItemsCallArgs {
    action: String,
    #[serde(default)]
    number: Option<i64>,
    #[serde(default)]
    include_closed: Option<bool>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    done_means: Option<String>,
    #[serde(default)]
    status: Option<BotItemStatus>,
    #[serde(default)]
    expected_version: Option<i64>,
    #[serde(default)]
    wait_summary: Option<String>,
    #[serde(default)]
    close_note: Option<String>,
    #[serde(default)]
    question: Option<BotItemQuestion>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    link_kind: Option<BotItemLinkKind>,
    #[serde(default, rename = "ref")]
    target_ref: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    remove: Option<bool>,
}

#[derive(Deserialize)]
struct MemoryForgetArgs {
    facts: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct BotSendCallArgs {
    pub(super) action: String,
    #[serde(default)]
    pub(super) to: Option<String>,
    #[serde(default)]
    pub(super) include_closed: Option<bool>,
    #[serde(default)]
    pub(super) purpose: Option<String>,
    #[serde(default)]
    pub(super) subject: Option<String>,
    #[serde(default)]
    pub(super) body: Option<String>,
    #[serde(default)]
    pub(super) item_number: Option<i64>,
    #[serde(default)]
    pub(super) new_topic: Option<bool>,
    #[serde(default)]
    pub(super) request_id: Option<String>,
    #[serde(default)]
    pub(super) reply_kind: Option<String>,
    pub(super) reply_to: Option<String>,
    pub(super) kind: Option<String>,
    pub(super) operation_key: Option<String>,
}

impl BotSendCallArgs {
    fn parse(input: &Value) -> Result<Self, String> {
        if matches!(input["action"].as_str(), Some("send" | "reply"))
            && [
                "from",
                "sender",
                "from_bot_id",
                "fromBotId",
                "sender_bot_id",
                "senderBotId",
                "source_conversation_id",
                "sourceConversationId",
                "from_conversation_id",
                "fromConversationId",
            ]
            .iter()
            .any(|name| input.get(*name).is_some())
        {
            return Err("发件身份和来源话题由宿主确定，不能在 bot_send 参数中指定".into());
        }
        serde_json::from_value(input.clone()).map_err(|e| format!("bot_send 参数格式错误: {e}"))
    }
}

/// Shared execution entrypoint for both built-in runtime and `Kivio-server` MCP.
pub async fn execute_bot_tool(
    app: &AppHandle,
    conversation_id: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<Value, String> {
    let bots = super::try_service(app).ok_or_else(|| "Bots 服务尚未初始化".to_string())?;
    let (loaded_conv, caller_bot) =
        if let Some((bot_id, _)) = crate::automation::parse_bot_conversation_id(conversation_id) {
            (None, Some(bots.store.get_bot(bot_id)?))
        } else {
            let conv = crate::chat::storage::load_conversation(app, conversation_id)?;
            let in_plan_mode = !conv.agent_runtime.is_chat()
                && conv.agent_plan_state.mode == crate::chat::types::AgentPlanMode::Plan;
            if in_plan_mode && !is_read_only_bot_tool_call(tool_name, arguments) {
                return Err(
                    "当前对话处于只读计划模式（Plan），仅允许调用 list / get / items 查询操作"
                        .to_string(),
                );
            }
            let bot = conv
                .bot_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(|id| bots.store.get_bot(id))
                .transpose()?;
            (Some(conv), bot)
        };
    let is_headless_automation = crate::automation::parse_bot_conversation_id(conversation_id)
        .is_some()
        || conversation_id.starts_with("conv_auto_");

    match tool_name {
        BOT_ITEMS_TOOL => {
            let bot = caller_bot.ok_or_else(|| {
                "当前对话不属于任何 Bot，无法直接改写事项看板；如需查看某个 Bot 的事项或移交任务，请调用 bot_send".to_string()
            })?;
            let args: BotItemsCallArgs = serde_json::from_value(arguments.clone())
                .map_err(|e| format!("bot_items 参数格式错误: {e}"))?;
            let actor = json!({ "kind": "bot", "id": bot.id, "name": bot.name });
            match args.action.as_str() {
                "list" => {
                    let list = items::list_items(
                        &bots.store,
                        &bot.id,
                        args.include_closed.unwrap_or(false),
                    )?;
                    Ok(json!({ "items": list }))
                }
                "get" => {
                    let num = args
                        .number
                        .ok_or_else(|| "bot_items(action=\"get\") 需要传入 number".to_string())?;
                    let detail = items::get_item_detail(&bots.store, &bot.id, num)?;
                    Ok(serde_json::to_value(detail).map_err(|e| e.to_string())?)
                }
                "save" => {
                    let owner_conv_id = if is_headless_automation {
                        bot.home_conversation_id
                            .as_deref()
                            .unwrap_or(conversation_id)
                    } else {
                        conversation_id
                    };
                    let item = items::save_item(
                        &bots.store,
                        &bot.id,
                        owner_conv_id,
                        SaveBotItemArgs {
                            number: args.number,
                            title: args.title,
                            description: args.description,
                            done_means: args.done_means,
                            status: args.status,
                            question: args.question,
                            wait_summary: args.wait_summary,
                            close_note: args.close_note,
                            expected_version: args.expected_version,
                            conversation_id: args
                                .number
                                .is_none()
                                .then(|| owner_conv_id.to_string()),
                            actor,
                            wake_on_working: false,
                        },
                    )?;
                    super::emit_changed(app);
                    Ok(json!({ "item": item }))
                }
                "comment" => {
                    let num = args.number.ok_or_else(|| {
                        "bot_items(action=\"comment\") 需要传入 number".to_string()
                    })?;
                    let body = args
                        .body
                        .as_deref()
                        .ok_or_else(|| "bot_items(action=\"comment\") 需要传入 body".to_string())?;
                    let item =
                        items::add_comment(&bots.store, &bot.id, num, body, &actor, false, None)?;
                    super::emit_changed(app);
                    Ok(json!({ "item": item }))
                }
                "link" => {
                    let num = args
                        .number
                        .ok_or_else(|| "bot_items(action=\"link\") 需要传入 number".to_string())?;
                    let kind = args.link_kind.ok_or_else(|| {
                        "bot_items(action=\"link\") 需要传入 link_kind".to_string()
                    })?;
                    let target_ref = args
                        .target_ref
                        .as_deref()
                        .ok_or_else(|| "bot_items(action=\"link\") 需要传入 ref".to_string())?;
                    let item = items::set_link(
                        &bots.store,
                        &bot.id,
                        num,
                        kind,
                        target_ref,
                        args.label.as_deref(),
                        args.remove.unwrap_or(false),
                        &actor,
                    )?;
                    super::emit_changed(app);
                    Ok(json!({ "item": item }))
                }
                other => Err(format!("不支持的 bot_items action: {other}")),
            }
        }
        BOT_MEMORY_FORGET_TOOL => {
            let bot = caller_bot
                .ok_or_else(|| "当前对话不属于任何 Bot，无法调用 bot_memory_forget".to_string())?;
            let args: MemoryForgetArgs = serde_json::from_value(arguments.clone())
                .map_err(|e| format!("bot_memory_forget 参数格式错误: {e}"))?;
            let removed = bots.memory_turns.forget_facts(
                &bots.store,
                &bot.id,
                Some(conversation_id),
                &args.facts,
            )?;
            super::emit_changed(app);
            Ok(json!({
                "removedCount": removed,
                "authorizedFacts": args.facts.len(),
            }))
        }
        BOT_SEND_TOOL => {
            let args = BotSendCallArgs::parse(arguments)?;
            if matches!(args.action.as_str(), "send" | "reply") {
                if let Some(conv) = loaded_conv.as_ref() {
                    // Ordinary Chat exposes bot_send for consultations and silent item notes.
                    // It has no Bot identity and cannot create or reply in bilateral history.
                    let ordinary_consultation = caller_bot.is_none()
                        && args.action == "send"
                        && conv.agent_runtime.is_chat()
                        && conv.agent_plan_state.mode != crate::chat::types::AgentPlanMode::Plan
                        && !matches!(
                            conv.agent_runtime.external_sandbox.as_deref(),
                            Some("plan" | "read-only" | "readonly" | "read_only")
                        );
                    if (crate::chat::orchestration::is_read_only(conv) && !ordinary_consultation)
                        || (conv.archived && !is_headless_automation)
                        || app
                            .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
                            .is_some_and(|queue| queue.owner(conversation_id).is_some())
                    {
                        return Err("当前会话没有 Bot 发信权限".into());
                    }
                }
                if is_headless_automation
                    && !caller_bot.as_ref().is_some_and(|bot| {
                        bots.memory_turns
                            .is_active_bot_turn(&bot.id, conversation_id)
                    })
                {
                    return Err("无头工作流缺少当前 Bot 的执行授权".into());
                }
                let direct_reply = args.action == "reply"
                    && (args.reply_to.is_some()
                        || args
                            .request_id
                            .as_deref()
                            .is_some_and(|id| id.starts_with(super::direct::PREFIX)));
                if direct_reply
                    || (args.action == "send"
                        && caller_bot.is_some()
                        && args.purpose.as_deref() != Some("status"))
                {
                    let caller = caller_bot.as_ref().ok_or("只有私聊双方的 Bot 可以回复")?;
                    let last_user = loaded_conv
                        .as_ref()
                        .and_then(|c| c.messages.iter().rev().find(|m| m.role == "user"));
                    let selected = last_user.and_then(|m| m.bot_direct_reply_to.as_deref());
                    let causal = last_user
                        .and_then(|m| m.bot_direct_message.as_ref())
                        .and_then(|reference| reference["messageId"].as_str());
                    return super::direct::write(
                        app,
                        caller,
                        conversation_id,
                        is_headless_automation,
                        causal,
                        selected,
                        &args,
                    )
                    .await;
                }
            }
            match args.action.as_str() {
                "list" => {
                    let caller_id = caller_bot.as_ref().map(|b| b.id.as_str());
                    let snapshot = bots.store.snapshot()?;
                    let entries: Vec<Value> = snapshot
                        .bots
                        .into_iter()
                        .filter(|s| caller_id != Some(s.bot.id.as_str()))
                        .map(|s| {
                            json!({
                                "id": s.bot.id,
                                "slug": s.bot.slug,
                                "name": s.bot.name,
                                "paused": s.bot.paused,
                                "soulSummary": s.soul_summary,
                                "homeConversationId": s.bot.home_conversation_id,
                                "needsYouCount": s.needs_you_count,
                                "workingCount": s.working_count,
                                "waitingCount": s.waiting_count,
                            })
                        })
                        .collect();
                    Ok(json!({ "bots": entries }))
                }
                "items" => {
                    let to_target = args
                        .to
                        .ok_or_else(|| "bot_send(action=\"items\") 需要传入 to".to_string())?;
                    let target = bots
                        .store
                        .find_bot_by_name_or_id(&to_target)
                        .ok_or_else(|| format!("找不到目标 Bot「{}」", to_target.trim()))?;
                    let list = items::list_items(
                        &bots.store,
                        &target.id,
                        args.include_closed.unwrap_or(false),
                    )?;
                    Ok(json!({
                        "bot": {
                            "id": target.id,
                            "slug": target.slug,
                            "name": target.name,
                            "paused": target.paused,
                        },
                        "items": list,
                    }))
                }
                "reply" => {
                    let responder = caller_bot.as_ref().ok_or("仅接收请求的 Bot 可以回复")?;
                    let request_id = args.request_id.as_deref().ok_or("reply 需要 request_id")?;
                    let kind: PeerReplyKind = serde_json::from_value(json!(args
                        .reply_kind
                        .ok_or("reply 需要 reply_kind")?))
                    .map_err(|_| "未知的旧协作回复类型")?;
                    let body = args.body.as_deref().ok_or("reply 需要 body")?;
                    let message_id = peer::record_peer_reply(
                        &bots.store,
                        request_id,
                        conversation_id,
                        &responder.id,
                        kind,
                        body,
                    )?;
                    peer::notify_changed(app, request_id);
                    Ok(
                        json!({ "status": "saved", "requestId": request_id, "messageId": message_id }),
                    )
                }
                "send" => {
                    let to_target = args
                        .to
                        .ok_or_else(|| "bot_send(action=\"send\") 需要传入 to".to_string())?;
                    let purpose = args
                        .purpose
                        .ok_or_else(|| "bot_send(action=\"send\") 需要传入 purpose".to_string())?;
                    let subject = args
                        .subject
                        .ok_or_else(|| "bot_send(action=\"send\") 需要传入 subject".to_string())?;
                    let body = args
                        .body
                        .ok_or_else(|| "bot_send(action=\"send\") 需要传入 body".to_string())?;
                    let triggering_msg_id = loaded_conv.as_ref().and_then(|c| {
                        c.messages
                            .iter()
                            .rev()
                            .find(|m| m.role == "user")
                            .map(|m| m.id.clone())
                    });
                    let from_label = if caller_bot.is_none() {
                        loaded_conv.as_ref().and_then(|c| {
                            let t = c.title.trim();
                            (!t.is_empty()
                                && t
                                    != crate::chat::commands::title::PLACEHOLDER_CONVERSATION_TITLE)
                                .then(|| t.to_string())
                        })
                    } else {
                        None
                    };
                    let effective_from_conv_id = if is_headless_automation {
                        caller_bot
                            .as_ref()
                            .and_then(|b| b.home_conversation_id.clone())
                            .unwrap_or_else(|| conversation_id.to_string())
                    } else {
                        conversation_id.to_string()
                    };
                    let receipt = peer::dispatch_peer_send(
                        app,
                        &bots.store,
                        PeerSendArgs {
                            from_bot_id: caller_bot.map(|b| b.id),
                            from_label,
                            from_conversation_id: effective_from_conv_id,
                            triggering_message_id: triggering_msg_id,
                            to_target,
                            purpose,
                            subject,
                            body,
                            item_number: args.item_number,
                            new_topic: args.new_topic.unwrap_or(false),
                        },
                    )
                    .await?;
                    super::emit_changed(app);
                    Ok(serde_json::to_value(receipt).map_err(|e| e.to_string())?)
                }
                other => Err(format!("不支持的 bot_send action: {other}")),
            }
        }
        other => Err(format!("未知的 Bot 工具: {other}")),
    }
}

#[cfg(test)]
mod send_argument_tests {
    use super::*;
    #[test]
    fn host_owns_sender_identity_for_new_and_legacy_bot_calls() {
        for (action, field) in [
            ("send", "from_bot_id"),
            ("reply", "senderBotId"),
            ("send", "sourceConversationId"),
        ] {
            let mut input = json!({"action":action,"body":"Message"});
            input[field] = json!("other-bot");
            assert!(BotSendCallArgs::parse(&input).is_err());
        }
        assert!(BotSendCallArgs::parse(
            &json!({"action":"send","to":"Reader","legacy_note":"old client"})
        )
        .is_ok());
    }
}
