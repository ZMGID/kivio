//! Unified `OnDemand` Bot tools (`bot_items`, `bot_memory_forget`, `bot_send`),
//! shared across Kivio's built-in runtime (`tool://` & direct calls) and `Kivio-server` MCP.

use std::path::Path;

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::mcp::native_registry::NativeToolFuture;
use crate::mcp::registry::NativeToolContext;
use crate::mcp::types::{ChatToolDefinition, McpToolCallResult};

use super::items::{self, SaveBotItemArgs};
use super::peer::{self, PeerReplyKind, PeerSendArgs};
use super::routing::SendDestination;
use super::templates::builtin_templates;
use super::types::{BotCreateInput, BotItemLinkKind, BotItemQuestion, BotItemStatus, BotSummary};

pub const BOT_ITEMS_TOOL: &str = "bot_items";
pub const BOT_MEMORY_FORGET_TOOL: &str = "bot_memory_forget";
pub const BOT_SEND_TOOL: &str = "bot_send";

pub const CLI_BOT_TOOLS_HINT: &str = "You have Bot & workflow tools on Kivio-server (use `tool_search` then `tool_call`): `bot_items` (manage your Items board: list, get, save, comment, link with delegation/schedule/automation/url/file), `bot_memory_forget` (authorize removing outdated lines from MEMORY.md), `bot_send` (list Bots, inspect templates, create a new Bot and optionally dispatch initial work immediately, inspect chats/items, send a question/handoff/silent item note, or explicitly reply to a private message with reply_to, kind and body; reuse operation_key on retries), and `automation` (list, get, upsert, set_enabled, run, runs, delete canvas automations). When referring to a Bot in user-facing replies, write `@BotName` directly without internal `@slug` or `id` in parentheses.";

pub fn is_bot_tool_name(name: &str) -> bool {
    matches!(
        name,
        BOT_ITEMS_TOOL | BOT_MEMORY_FORGET_TOOL | BOT_SEND_TOOL
    )
}

fn has_any_bots(app: &AppHandle) -> bool {
    super::try_service(app).is_some_and(|bots| bots.store.has_any_bots())
}

fn can_mount_ordinary_bot_send(app: &AppHandle, conversation_id: &str) -> bool {
    let Some(bots) = super::try_service(app) else {
        return false;
    };
    if bots.store.has_any_bots() {
        return true;
    }
    if conversation_id.starts_with("conv_auto_") {
        return false;
    }
    crate::chat::storage::load_conversation(app, conversation_id)
        .is_ok_and(|conv| !conv.agent_runtime.is_chat())
}

pub fn has_create_initial_task(arguments: &Value) -> bool {
    arguments["action"].as_str() == Some("create")
        && (arguments["task"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
            || arguments["body"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()))
}

/// Appends Bot tools for a conversation:
/// - Bot conversations (`bot_id.is_some()`): `bot_items`, `bot_memory_forget` (unless `plan_mode`), and `bot_send`.
/// - Ordinary Agent conversations (`bot_id.is_none()`): `bot_send` whenever `Bots` service is active (even when 0 Bots exist, so the model can inspect templates or create the first Bot); pure `Chat` / headless workflow mounts `bot_send` when at least 1 Bot exists.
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
    } else if can_mount_ordinary_bot_send(app, conversation_id) {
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
        BOT_SEND_TOOL => matches!(action, "list" | "templates" | "items" | "chats"),
        _ => false,
    }
}

pub fn mcp_bot_send_definition() -> Value {
    let def = bot_send_definition();
    json!({
        "name": def.name,
        "description": def.description,
        "inputSchema": def.input_schema,
    })
}

/// MCP searchable JSON definitions for `Kivio-server` (full suite for Bot chats; `bot_send` for
/// writable ordinary CLI sessions even when 0 Bots exist, or read-only sessions when Bots exist).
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
    } else if super::try_service(app).is_some() && (writable || has_any_bots(app)) {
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
        description: "管理与协作数字员工（Bots）。templates 查看内置模板；create 新建持久数字员工（可传入 task 或 body 跳过破冰直接派活开干，默认跟随全局聊天默认大脑，也可指定 agent/model）；list 查看名录；chats 查询可用话题；items 查看对方事项；send 向已有 Bot 发信（默认主对话，可指定已有话题、事项或新建话题；status 只写事项备注）；两位 Bot 私聊用 reply_to、kind、body 显式回复或更正。每次发信使用独立 operation_key，重试复用原键。工作会话咨询请求用 request_id、reply_kind 回报。".into(),
        source: "native".into(),
        server_id: None,
        server_name: Some("Kivio".into()),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "templates", "create", "items", "chats", "send", "reply"]
                },
                "name": {
                    "type": "string",
                    "maxLength": 64,
                    "description": "action=create 时必填：新建 Bot 的显示名称（不可与已有 Bot 重名）。"
                },
                "role": {
                    "type": "string",
                    "maxLength": 4000,
                    "description": "action=create 时可选：Bot 的职责定位与工作方式说明，用于生成初始 SOUL.md（严禁引用通用临时工作空间路径；属于该 Bot 的长期资料目录请写家目录相对路径如 references/）。"
                },
                "template_id": {
                    "type": "string",
                    "description": "action=create 时可选：内置模板 ID（可先用 action=templates 查询）。"
                },
                "include_schedules": {
                    "type": "boolean",
                    "description": "action=create 且指定 template_id 时是否创建默认关闭的预置定时任务，默认 true。"
                },
                "agent": {
                    "type": "string",
                    "description": "action=create 时可选：底层大脑运行时（\"kivio\" 或已启用的本地 CLI 如 \"claude\"、\"codex\" 等）。省略则默认跟随全局聊天默认大脑。"
                },
                "provider_id": {
                    "type": "string",
                    "description": "action=create 时可选：指定模型服务商 ID。"
                },
                "model": {
                    "type": "string",
                    "description": "action=create 时可选：指定模型 ID。"
                },
                "reasoning": {
                    "type": "string",
                    "description": "action=create 时可选：指定思考/推理档位。"
                },
                "knowledge_base_ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "action=create 时可选：挂载给新 Bot 的知识库 ID 或精确名称列表。"
                },
                "task": {
                    "type": "string",
                    "maxLength": 8000,
                    "description": "action=create 时可选：创建后立即交给新 Bot 执行的首项任务说明（与 body 等效；传入后跳过首轮只打招呼破冰，直接写好 SOUL.md 并派活开干。新 Bot 默认工作目录即为其永久家目录，长期资料目录请写家目录相对路径如 references/；若需留给新 Bot 长期参考的文件当前在通用工作空间，请在任务中指示新 Bot 接手时先拷入自家 references/）。"
                },
                "to": {
                    "type": "string",
                    "description": "action=items、chats 或 send 时的目标 Bot 名称、@slug 或 ID。"
                },
                "include_closed": {
                    "type": "boolean",
                    "description": "可选：action=items 时是否包含已完成/已取消的历史事项，默认 false。"
                },
                "purpose": {
                    "type": "string",
                    "enum": ["question", "handoff", "status"],
                    "description": "question=提问并在对方回复后自动唤醒本对话；handoff=将已完成的前置结论与后续任务正式移交对方接手（create 附带初始任务时默认 handoff）；status=仅记录状态备注不唤醒对方。"
                },
                "subject": { "type": "string", "maxLength": 160 },
                "body": { "type": "string", "maxLength": 8000 },
                "item_number": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "status 必填，写入该事项备注。question 或 handoff 可指定事项，投递到负责该事项的对话。"
                },
                "conversation_id": {
                    "type": "string",
                    "description": "question 或 handoff 的已有接收话题 ID，从 action=chats 查询。与 item_number、new_topic 互斥。"
                },
                "new_topic": {
                    "type": "boolean",
                    "description": "question、handoff 或带初始任务的 create 可以新建对方的独立子话题。省略目的地时发往主对话。"
                },
                "operation_key": { "type": "string", "description": "本次显式操作的唯一键。重试必用原键，新消息须用新键；无键且结果不明时请先查回执。" },
                "reply_to": { "type": "string", "description":"要回复或更正的私聊消息 ID。" },
                "kind": { "type": "string", "enum": ["follow_up", "answer", "correction", "blocked", "progress", "acknowledged", "completed"] },
                "request_id": { "type": "string", "description": "工作会话咨询请求 ID。" },
                "reply_kind": {
                    "type": "string",
                    "enum": ["accepted", "progress", "needs_input", "completed", "failed"],
                    "description": "回复工作会话咨询时必填。accepted、progress 静默更新；其余回传并唤醒发起对话。"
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
                return Err("子代理不能创建 Bot 或使用父会话身份发信".into());
            }
            if ctx.plan_state.mode == crate::chat::types::AgentPlanMode::Plan {
                return Err("当前执行为只读计划模式，无法创建 Bot 或发信".into());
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
    pub(super) name: Option<String>,
    #[serde(default, alias = "soul", alias = "bot_purpose")]
    pub(super) role: Option<String>,
    #[serde(default, alias = "templateId")]
    pub(super) template_id: Option<String>,
    #[serde(default, alias = "includeSchedules")]
    pub(super) include_schedules: Option<bool>,
    #[serde(default)]
    pub(super) agent: Option<String>,
    #[serde(default, alias = "providerId")]
    pub(super) provider_id: Option<String>,
    #[serde(default)]
    pub(super) model: Option<String>,
    #[serde(default)]
    pub(super) reasoning: Option<String>,
    #[serde(default)]
    pub(super) task: Option<String>,
    #[serde(default)]
    pub(super) knowledge_base_ids: Option<Vec<String>>,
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
    conversation_id: Option<String>,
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
    pub(super) fn destination(&self) -> Result<SendDestination, String> {
        SendDestination::from_args(
            self.conversation_id.as_deref(),
            self.item_number,
            self.new_topic.unwrap_or(false),
        )
    }

    fn initial_task_body(&self) -> Option<&str> {
        self.task
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.body
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }

    fn parse(input: &Value) -> Result<Self, String> {
        if matches!(input["action"].as_str(), Some("send" | "reply" | "create"))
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
        let args: Self = serde_json::from_value(input.clone())
            .map_err(|e| format!("bot_send 参数格式错误: {e}"))?;
        if args.action == "reply"
            && (args.conversation_id.is_some()
                || args.item_number.is_some()
                || args.new_topic == Some(true))
        {
            return Err("回复沿原往来投递，接收话题请在私聊中重新选择".into());
        }
        if args.action == "create" && (args.conversation_id.is_some() || args.item_number.is_some())
        {
            return Err(
                "新建 Bot 尚无历史话题或事项，初始任务默认发往主对话（或设 new_topic=true）".into(),
            );
        }
        Ok(args)
    }
}

fn templates_list_json() -> Value {
    let entries: Vec<Value> = builtin_templates()
        .into_iter()
        .map(|tpl| {
            json!({
                "id": tpl.id,
                "category": tpl.category,
                "name": tpl.name,
                "line": tpl.line,
                "purpose": tpl.purpose,
                "skills": tpl.skills.into_iter().map(|s| json!({
                    "id": s.id,
                    "name": s.name,
                    "line": s.line,
                })).collect::<Vec<_>>(),
                "schedules": tpl.schedules.into_iter().map(|s| json!({
                    "id": s.id,
                    "name": s.name,
                    "whenLabel": s.when_label,
                    "whatLabel": s.what_label,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "templates": entries })
}

fn derive_task_subject(task_body: &str, bot_name: &str) -> String {
    let first_line = task_body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if first_line.is_empty() {
        return format!("{bot_name} 首项任务");
    }
    let mut chars = first_line.chars();
    let head: String = chars.by_ref().take(60).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn prepare_create_initial_task(
    args: &BotSendCallArgs,
    bot_name: &str,
) -> Result<Option<(String, String, String, SendDestination)>, String> {
    let Some(raw_body) = args.initial_task_body() else {
        return Ok(None);
    };
    let delivery_purpose = match args
        .purpose
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("handoff") => "handoff".to_string(),
        Some("question") => "question".to_string(),
        Some(other) => {
            return Err(format!(
                "create 附带初始任务时 purpose 仅支持 handoff 或 question，收到: {other}"
            ));
        }
    };
    let subject = args
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| derive_task_subject(raw_body, bot_name));
    let destination = if args.new_topic.unwrap_or(false) {
        SendDestination::NewTopic
    } else {
        SendDestination::Home
    };
    crate::chat::orchestration_queue::OrchestrationQueue::validate_submission(raw_body, None)?;
    crate::chat::commands::send::validate_automation_prompt(raw_body)?;
    Ok(Some((
        delivery_purpose,
        subject,
        raw_body.to_string(),
        destination,
    )))
}

fn contains_path_prefix_with_boundary(text: &str, prefix: &str) -> bool {
    let trimmed = prefix.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return false;
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let (haystack, needle) = (text.to_lowercase(), trimmed.to_lowercase());
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let (haystack, needle) = (text, trimmed);
    for (idx, _) in haystack.match_indices(&needle) {
        let after = &haystack[idx + needle.len()..];
        let boundary = after.chars().next().is_none_or(|ch| {
            matches!(
                ch,
                '/' | '\\'
                    | '`'
                    | '"'
                    | '\''
                    | ')'
                    | ']'
                    | '>'
                    | ','
                    | ';'
                    | '，'
                    | '。'
                    | '；'
                    | '）'
            ) || ch.is_whitespace()
        });
        if boundary {
            return true;
        }
    }
    false
}

fn validate_bot_role_not_in_generic_workspace(
    generic_workspace: Option<&Path>,
    user_home: Option<&Path>,
    bot_homes_root: &Path,
    role: Option<&str>,
) -> Result<(), String> {
    let Some(role_text) = role.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let Some(ws) = generic_workspace else {
        return Ok(());
    };
    // Skip degenerate root / user-home configurations or workspaces enclosing `bots/` itself.
    if ws.components().count() <= 3
        || user_home.is_some_and(|home| ws == home)
        || bot_homes_root.starts_with(ws)
    {
        return Ok(());
    }
    let ws_display = ws.to_string_lossy();
    let mut hit = contains_path_prefix_with_boundary(role_text, &ws_display);
    if !hit {
        if let Some(home) = user_home {
            if let Ok(rel) = ws.strip_prefix(home) {
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                if !rel_slash.is_empty() {
                    let tilde_form = format!("~/{rel_slash}");
                    hit = contains_path_prefix_with_boundary(role_text, &tilde_form);
                }
            }
        }
    }
    if hit {
        return Err(format!(
            "role（初始 SOUL.md）不能引用通用临时工作空间路径「{}」（工作空间清理会导致 Bot 失效）。新 Bot 默认在其独立永久家目录运行：属于该 Bot 的长期目录请直接写相对路径（如 `references/` 或自建子目录）；若已有需长期复用的参考文件，可在 `task` 中指示新 Bot 接手时先拷入家目录 `references/`",
            ws_display
        ));
    }
    Ok(())
}

fn check_bot_role_workspace_boundary(
    app: &AppHandle,
    store: &super::store::BotStore,
    role: Option<&str>,
) -> Result<(), String> {
    let configured = app
        .try_state::<crate::state::AppState>()
        .map(|state| {
            state
                .settings_read()
                .chat_tools
                .native_tools
                .working_directory
                .clone()
        })
        .unwrap_or_default();
    let generic_ws = crate::native_tools::default_working_directory(&configured).ok();
    let user_home = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf());
    validate_bot_role_not_in_generic_workspace(
        generic_ws.as_deref(),
        user_home.as_deref(),
        store.root_dir(),
        role,
    )
}

fn resolve_requested_knowledge_base_ids_from_pairs(
    libraries: &[(&str, &str)],
    requested: Option<&[String]>,
    allowed_for_bot: Option<&[String]>,
) -> Result<Option<Vec<String>>, String> {
    let Some(raw_list) = requested else {
        return Ok(None);
    };
    let cleaned: Vec<&str> = raw_list
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let visible: Vec<&(&str, &str)> = if let Some(allowed) = allowed_for_bot {
        libraries
            .iter()
            .filter(|(id, _)| allowed.iter().any(|allowed_id| allowed_id == id))
            .collect()
    } else {
        libraries.iter().collect()
    };
    let mut resolved = Vec::with_capacity(cleaned.len());
    for needle in cleaned {
        let Some((matched_id, _)) = visible
            .iter()
            .find(|(id, name)| *id == needle || name.eq_ignore_ascii_case(needle))
        else {
            if allowed_for_bot.is_some() {
                return Err(format!(
                    "找不到当前 Bot 已授权的知识库「{needle}」（Bot 只能为新 Bot 挂载自身已挂载的知识库）"
                ));
            }
            let available: Vec<String> = visible
                .iter()
                .map(|(id, name)| format!("{name} ({id})"))
                .collect();
            let hint = if available.is_empty() {
                "当前应用尚未创建任何知识库".to_string()
            } else {
                format!("可用知识库：{}", available.join("、"))
            };
            return Err(format!("找不到知识库「{needle}」；{hint}"));
        };
        if !resolved.iter().any(|id| id == matched_id) {
            resolved.push((*matched_id).to_string());
        }
    }
    Ok(Some(resolved))
}

fn resolve_requested_knowledge_base_ids(
    app: &AppHandle,
    requested: Option<&[String]>,
    allowed_for_bot: Option<&[String]>,
) -> Result<Option<Vec<String>>, String> {
    if requested.is_none() {
        return Ok(None);
    }
    let libraries = crate::chat::knowledge_base::load_libraries(app)?;
    let pairs: Vec<(&str, &str)> = libraries
        .iter()
        .map(|lib| (lib.id.as_str(), lib.name.as_str()))
        .collect();
    resolve_requested_knowledge_base_ids_from_pairs(&pairs, requested, allowed_for_bot)
}

fn build_bot_created_receipt(summary: &BotSummary, delivery: Option<Value>) -> Value {
    let runtime_agent = if summary.bot.runtime.follow_default {
        "default"
    } else if summary.bot.runtime.agent_runtime.is_external() {
        summary
            .bot
            .runtime
            .agent_runtime
            .external_agent_id
            .as_deref()
            .unwrap_or("kivio")
    } else {
        "kivio"
    };
    let mut out = json!({
        "receiptKind": "bot_created",
        "status": if delivery.is_some() { "created_and_dispatched" } else { "created" },
        "bot": {
            "id": summary.bot.id,
            "slug": summary.bot.slug,
            "name": summary.bot.name,
            "avatar": summary.bot.avatar,
            "color": summary.bot.color,
            "homePath": summary.home_path,
            "homeConversationId": summary.bot.home_conversation_id,
            "templateId": summary.bot.template_id,
            "soulSummary": summary.soul_summary,
            "followDefaultRuntime": summary.bot.runtime.follow_default,
            "agent": runtime_agent,
            "knowledgeBaseIds": summary.bot.knowledge_base_ids,
        },
    });
    if let Some(delivery_val) = delivery {
        if let Some(obj) = out.as_object_mut() {
            for key in [
                "botDirectMessage",
                "messageId",
                "threadId",
                "message_id",
                "thread_id",
                "toBotId",
                "toBotName",
                "fromBotName",
                "targetConversationId",
                "deliveryState",
                "subject",
            ] {
                if let Some(v) = delivery_val.get(key) {
                    obj.insert(key.to_string(), v.clone());
                }
            }
            obj.insert("delivery".to_string(), delivery_val);
        }
    }
    out
}

/// Shared execution entrypoint for both built-in runtime and `Kivio-server` MCP.
pub async fn execute_bot_tool(
    app: &AppHandle,
    conversation_id: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<Value, String> {
    let bots = super::try_service(app).ok_or_else(|| "Bots 服务尚未初始化".to_string())?;
    let (loaded_conv, caller_bot) = if let Some((bot_id, _)) =
        crate::automation::parse_bot_conversation_id(conversation_id)
    {
        (None, Some(bots.store.get_bot(bot_id)?))
    } else {
        let conv = crate::chat::storage::load_conversation(app, conversation_id)?;
        let in_plan_mode = !conv.agent_runtime.is_chat()
            && conv.agent_plan_state.mode == crate::chat::types::AgentPlanMode::Plan;
        if in_plan_mode && !is_read_only_bot_tool_call(tool_name, arguments) {
            return Err(
                    "当前对话处于只读计划模式（Plan），仅允许调用 list / templates / get / items / chats 查询操作"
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
                    let previous = args
                        .number
                        .map(|number| {
                            bots.store.with_conn(|conn| {
                                items::load_item_by_number(conn, Some(&bot.id), number)
                            })
                        })
                        .transpose()?;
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
                    if item.status == BotItemStatus::NeedsYou
                        && previous.as_ref().is_none_or(|before| {
                            before.status != BotItemStatus::NeedsYou
                                || before.question != item.question
                        })
                    {
                        let q_summary = item
                            .question
                            .as_ref()
                            .and_then(|q| {
                                q.comment
                                    .clone()
                                    .or_else(|| q.asks.first().map(|a| a.question.clone()))
                            })
                            .unwrap_or_else(|| item.description.clone());
                        crate::im::notify_proactive_for_bot(
                            app,
                            &bot.id,
                            &format!("{} · 事项 #{} 需要你拍板", bot.name, item.number),
                            &format!("**{}**\n\n{}", item.title, q_summary),
                        );
                    }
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
                let direct_reply = args.action == "reply" && args.reply_to.is_some();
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
                "templates" => Ok(templates_list_json()),
                "create" => {
                    if is_headless_automation {
                        return Err("无头自动化工作流运行中不能自动创建新 Bot".into());
                    }
                    let conv = loaded_conv
                        .as_ref()
                        .ok_or_else(|| "缺少发起创建的会话上下文".to_string())?;
                    if let (Some(caller), Some(op_key)) = (
                        caller_bot.as_ref(),
                        args.operation_key
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty()),
                    ) {
                        if let Some(existing_msg) = bots.store.direct_operation_receipt(
                            conversation_id,
                            &caller.id,
                            op_key,
                        )? {
                            let snap = bots.store.snapshot()?;
                            if let Some(summary) = snap
                                .bots
                                .into_iter()
                                .find(|s| s.bot.id == existing_msg.to_bot_id)
                            {
                                let receipt = super::direct::receipt(&bots.store, &existing_msg)?;
                                return Ok(build_bot_created_receipt(&summary, Some(receipt)));
                            }
                        }
                    }

                    let raw_name = args
                        .name
                        .as_deref()
                        .ok_or_else(|| "bot_send(action=\"create\") 需要传入 name".to_string())?;
                    let normalized_name = bots.store.validate_new_bot_name(raw_name)?;
                    let template_id = args
                        .template_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if let Some(ref tid) = template_id {
                        if super::templates::find_template(tid).is_none() {
                            return Err(format!("未知的 Bot 模板: {tid}"));
                        }
                    }
                    let initial_task = prepare_create_initial_task(&args, &normalized_name)?;
                    let runtime_selection =
                        crate::chat::orchestration::resolve_bot_runtime_for_conversation(
                            app,
                            conv,
                            args.agent.as_deref(),
                            args.provider_id.as_deref(),
                            args.model.as_deref(),
                            args.reasoning.as_deref(),
                            arguments,
                        )
                        .await?;

                    let explicit_role = args
                        .role
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let effective_role = match (&explicit_role, &template_id, initial_task.as_ref())
                    {
                        (Some(r), _, _) => Some(r.clone()),
                        (None, None, Some((_, subj, _, _))) => {
                            Some(format!("负责处理与持续跟进：{subj}"))
                        }
                        _ => None,
                    };

                    check_bot_role_workspace_boundary(app, &bots.store, effective_role.as_deref())?;
                    let caller_bot_allowed_kbs = conv
                        .bot_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(|_| super::effective_knowledge_base_ids(app, conv));
                    let knowledge_base_ids = resolve_requested_knowledge_base_ids(
                        app,
                        args.knowledge_base_ids.as_deref(),
                        caller_bot_allowed_kbs.as_deref(),
                    )?;
                    let (summary, _home_conv) = super::create_bot_and_home_chat_with_kickoff(
                        app,
                        BotCreateInput {
                            name: normalized_name,
                            purpose: effective_role,
                            template_id,
                            include_schedules: args.include_schedules,
                            runtime: Some(runtime_selection),
                            knowledge_base_ids,
                            ..Default::default()
                        },
                        initial_task.is_none(),
                    )
                    .await?;

                    let delivery_receipt = if let Some((
                        delivery_purpose,
                        subject,
                        body,
                        destination,
                    )) = initial_task
                    {
                        if let Some(caller) = caller_bot.as_ref() {
                            let last_user = conv.messages.iter().rev().find(|m| m.role == "user");
                            let selected = last_user.and_then(|m| m.bot_direct_reply_to.as_deref());
                            let causal = last_user
                                .and_then(|m| m.bot_direct_message.as_ref())
                                .and_then(|reference| reference["messageId"].as_str());
                            let direct_args = BotSendCallArgs {
                                action: "send".to_string(),
                                name: None,
                                role: None,
                                template_id: None,
                                include_schedules: None,
                                agent: None,
                                provider_id: None,
                                model: None,
                                reasoning: None,
                                task: None,
                                knowledge_base_ids: None,
                                to: Some(summary.bot.id.clone()),
                                include_closed: None,
                                purpose: Some(delivery_purpose),
                                subject: Some(subject),
                                body: Some(body),
                                item_number: None,
                                conversation_id: None,
                                new_topic: args.new_topic,
                                request_id: None,
                                reply_kind: None,
                                reply_to: None,
                                kind: None,
                                operation_key: args.operation_key.clone(),
                            };
                            Some(
                                super::direct::write(
                                    app,
                                    caller,
                                    conversation_id,
                                    false,
                                    causal,
                                    selected,
                                    &direct_args,
                                )
                                .await?,
                            )
                        } else {
                            let triggering_msg_id = conv
                                .messages
                                .iter()
                                .rev()
                                .find(|m| m.role == "user")
                                .map(|m| m.id.clone());
                            let from_label = {
                                let t = conv.title.trim();
                                (!t.is_empty()
                                    && t
                                        != crate::chat::commands::title::PLACEHOLDER_CONVERSATION_TITLE)
                                    .then(|| t.to_string())
                            };
                            let receipt = peer::dispatch_peer_send(
                                app,
                                &bots.store,
                                PeerSendArgs {
                                    from_bot_id: None,
                                    from_label,
                                    from_conversation_id: conversation_id.to_string(),
                                    triggering_message_id: triggering_msg_id,
                                    to_target: summary.bot.id.clone(),
                                    purpose: delivery_purpose,
                                    subject,
                                    body,
                                    destination,
                                },
                            )
                            .await?;
                            super::emit_changed(app);
                            Some(serde_json::to_value(receipt).map_err(|e| e.to_string())?)
                        }
                    } else {
                        None
                    };

                    Ok(build_bot_created_receipt(&summary, delivery_receipt))
                }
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
                                "knowledgeBaseIds": s.bot.knowledge_base_ids,
                                "needsYouCount": s.needs_you_count,
                                "workingCount": s.working_count,
                                "waitingCount": s.waiting_count,
                                "replyingNow": !bots.active_conversations(&s.bot.id).is_empty(),
                            })
                        })
                        .collect();
                    Ok(json!({ "bots": entries }))
                }
                "chats" => {
                    let to = args.to.as_deref().ok_or("bot_send(action=chats) 需要 to")?;
                    let target = bots
                        .store
                        .find_bot_by_name_or_id(to)
                        .ok_or_else(|| format!("找不到目标 Bot「{}」", to.trim()))?;
                    let conversations = super::routing::list_topics(app, &target).await?;
                    Ok(json!({
                        "bot": { "id": target.id, "name": target.name, "paused": target.paused },
                        "conversations": conversations,
                    }))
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
                    .map_err(|_| "未知的工作会话咨询回复类型")?;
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
                    Ok(peer::build_work_reply_receipt(
                        app,
                        &bots.store,
                        request_id,
                        &message_id,
                        kind.as_str(),
                    ))
                }
                "send" => {
                    let destination = args.destination()?;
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
                            destination,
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

/// Execution entrypoint for Voice Orchestrator (`Caller::Voice`) calling `bot_send`.
pub async fn execute_voice_bot_tool(app: &AppHandle, arguments: &Value) -> Result<Value, String> {
    let bots = super::try_service(app).ok_or_else(|| "Bots 服务尚未初始化".to_string())?;
    let args = BotSendCallArgs::parse(arguments)?;
    match args.action.as_str() {
        "templates" => Ok(templates_list_json()),
        "list" => {
            let snapshot = bots.store.snapshot()?;
            let entries: Vec<Value> = snapshot
                .bots
                .into_iter()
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
                        "replyingNow": !bots.active_conversations(&s.bot.id).is_empty(),
                    })
                })
                .collect();
            Ok(json!({ "bots": entries }))
        }
        "chats" => {
            let to = args.to.as_deref().ok_or("bot_send(action=chats) 需要 to")?;
            let target = bots
                .store
                .find_bot_by_name_or_id(to)
                .ok_or_else(|| format!("找不到目标 Bot「{}」", to.trim()))?;
            let conversations = super::routing::list_topics(app, &target).await?;
            Ok(json!({
                "bot": { "id": target.id, "name": target.name, "paused": target.paused },
                "conversations": conversations,
            }))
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
        "create" => {
            let raw_name = args
                .name
                .as_deref()
                .ok_or_else(|| "bot_send(action=\"create\") 需要传入 name".to_string())?;
            let normalized_name = bots.store.validate_new_bot_name(raw_name)?;
            let template_id = args
                .template_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref tid) = template_id {
                if super::templates::find_template(tid).is_none() {
                    return Err(format!("未知的 Bot 模板: {tid}"));
                }
            }
            let initial_task = prepare_create_initial_task(&args, &normalized_name)?;
            let runtime_selection = crate::chat::orchestration::resolve_bot_runtime_for_voice(
                app,
                args.agent.as_deref(),
                args.provider_id.as_deref(),
                args.model.as_deref(),
                args.reasoning.as_deref(),
            )
            .await?;

            let explicit_role = args
                .role
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let effective_role = match (&explicit_role, &template_id, initial_task.as_ref()) {
                (Some(r), _, _) => Some(r.clone()),
                (None, None, Some((_, subj, _, _))) => Some(format!("负责处理与持续跟进：{subj}")),
                _ => None,
            };

            check_bot_role_workspace_boundary(app, &bots.store, effective_role.as_deref())?;
            let knowledge_base_ids = resolve_requested_knowledge_base_ids(
                app,
                args.knowledge_base_ids.as_deref(),
                None,
            )?;
            let (summary, _home_conv) = super::create_bot_and_home_chat_with_kickoff(
                app,
                BotCreateInput {
                    name: normalized_name,
                    purpose: effective_role,
                    template_id,
                    include_schedules: args.include_schedules,
                    runtime: Some(runtime_selection),
                    knowledge_base_ids,
                    ..Default::default()
                },
                initial_task.is_none(),
            )
            .await?;

            let delivery_receipt =
                if let Some((_purpose, subject, body, destination)) = initial_task {
                    let route = super::routing::resolve_destination(
                        app,
                        &bots.store,
                        &summary.bot.id,
                        &destination,
                        &subject,
                    )
                    .await?;
                    let prompt = format!("【{subject}】\n\n{body}");
                    Some(
                        crate::chat::orchestration::enqueue_voice_to_bot_conversation(
                            app,
                            &route.conversation_id,
                            &prompt,
                        )
                        .await?,
                    )
                } else {
                    None
                };
            Ok(build_bot_created_receipt(&summary, delivery_receipt))
        }
        "send" => {
            let destination = args.destination()?;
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
            let target = bots
                .store
                .find_bot_by_name_or_id(&to_target)
                .ok_or_else(|| format!("找不到目标 Bot「{}」", to_target.trim()))?;
            if target.paused {
                return Err(format!(
                    "bot_paused: 目标数字员工「{}」当前已暂停，无法接收请求",
                    target.name
                ));
            }
            if purpose == "status" {
                let number = destination
                    .item_number()
                    .ok_or("状态同步需要指定事项编号")?;
                let note = format!(
                    "[来自「语音编排」的状态同步 · {}] {}",
                    subject.trim(),
                    body.trim()
                );
                items::add_comment(
                    &bots.store,
                    &target.id,
                    number,
                    &note,
                    &json!({ "kind": "voice", "name": "语音编排" }),
                    false,
                    None,
                )?;
                super::emit_changed(app);
                return Ok(json!({
                    "receiptKind": "item_note",
                    "status": "recorded_quietly",
                    "toBotId": target.id,
                    "toBotName": target.name,
                    "purpose": "status",
                }));
            }
            let route = super::routing::resolve_destination(
                app,
                &bots.store,
                &target.id,
                &destination,
                subject.trim(),
            )
            .await?;
            let prompt = format!("【{}】\n\n{}", subject.trim(), body.trim());
            let receipt = crate::chat::orchestration::enqueue_voice_to_bot_conversation(
                app,
                &route.conversation_id,
                &prompt,
            )
            .await?;
            super::emit_changed(app);
            Ok(receipt)
        }
        "reply" => Err("语音编排没有独立的 Bot 身份，不能调用 reply".into()),
        other => Err(format!("不支持的 bot_send action: {other}")),
    }
}

#[cfg(test)]
mod send_argument_tests {
    use super::*;
    #[test]
    fn send_destination_is_exclusive_and_a_reply_cannot_retarget_the_thread() {
        let send = |routing: Value| {
            let mut args = json!({"action": "send", "to": "Reader", "purpose": "question"});
            args.as_object_mut()
                .unwrap()
                .extend(routing.as_object().unwrap().clone());
            BotSendCallArgs::parse(&args)?.destination()
        };
        assert_eq!(send(json!({})).unwrap(), SendDestination::Home);
        assert_eq!(
            send(json!({"conversation_id":"conv_topic"})).unwrap(),
            SendDestination::Topic("conv_topic".into())
        );
        assert_eq!(
            send(json!({"item_number":2})).unwrap(),
            SendDestination::Item(2)
        );
        assert_eq!(
            send(json!({"new_topic":true})).unwrap(),
            SendDestination::NewTopic
        );
        for conflict in [
            json!({"conversation_id":"conv_topic", "item_number":2}),
            json!({"item_number":2, "new_topic":true}),
            json!({"conversation_id":"conv_topic", "new_topic":true}),
            json!({"conversation_id":""}),
            json!({"item_number":0}),
        ] {
            assert!(send(conflict).is_err());
        }
        assert!(BotSendCallArgs::parse(
            &json!({"action":"reply","reply_to":"msg_dm_a","conversation_id":"conv_topic"})
        )
        .is_err());
    }

    #[test]
    fn host_owns_sender_identity_for_bot_calls() {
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

    #[test]
    fn create_and_templates_arguments_distinct_looks_and_receipts() {
        let templates = templates_list_json();
        assert!(!templates["templates"].as_array().unwrap().is_empty());
        assert!(is_read_only_bot_tool_call(
            BOT_SEND_TOOL,
            &json!({"action": "templates"})
        ));
        assert!(!is_read_only_bot_tool_call(
            BOT_SEND_TOOL,
            &json!({"action": "create", "name": "Dev"})
        ));
        assert!(has_create_initial_task(
            &json!({"action": "create", "name": "Dev", "task": "Review PR #12"})
        ));
        assert!(!has_create_initial_task(
            &json!({"action": "create", "name": "Dev"})
        ));

        for forbidden in [
            json!({"action": "create", "name": "Dev", "conversation_id": "conv_old"}),
            json!({"action": "create", "name": "Dev", "item_number": 1}),
            json!({"action": "create", "name": "Dev", "from_bot_id": "spoof"}),
        ] {
            assert!(BotSendCallArgs::parse(&forbidden).is_err());
        }

        let parsed = BotSendCallArgs::parse(&json!({
            "action": "create",
            "name": "审查员",
            "task": "\n  审查 src-tauri/src/bots 模块的并发边界\n补充回归测试  "
        }))
        .unwrap();
        let (purpose, subject, body, dest) = prepare_create_initial_task(&parsed, "审查员")
            .unwrap()
            .expect("should parse initial task");
        assert_eq!(purpose, "handoff");
        assert_eq!(subject, "审查 src-tauri/src/bots 模块的并发边界");
        assert!(body.contains("补充回归测试"));
        assert_eq!(dest, SendDestination::Home);

        let status_parsed = BotSendCallArgs::parse(&json!({
            "action": "create",
            "name": "审查员",
            "purpose": "status",
            "task": "静默备注"
        }))
        .unwrap();
        assert!(prepare_create_initial_task(&status_parsed, "审查员").is_err());

        let dir = tempfile::tempdir().unwrap();
        let store = crate::bots::store::BotStore::open(dir.path().to_path_buf()).unwrap();
        let (b1, _) = store
            .create_bot(BotCreateInput {
                name: "Bot A".into(),
                ..Default::default()
            })
            .unwrap();
        let (b2, _) = store
            .create_bot(BotCreateInput {
                name: "Bot B".into(),
                ..Default::default()
            })
            .unwrap();
        assert_ne!((&b1.avatar, &b1.color), (&b2.avatar, &b2.color));
        assert!(store.validate_new_bot_name("bot a").is_err());

        store.set_home_conversation_id(&b1.id, "conv_b1").unwrap();
        store.end_first_run(&b1.id).unwrap();
        let snap = store.snapshot().unwrap();
        let s1 = snap.bots.iter().find(|s| s.bot.id == b1.id).unwrap();
        let receipt = build_bot_created_receipt(
            s1,
            Some(json!({
                "receiptKind": "work_request",
                "status": "queued",
                "messageId": "msg_peer_1",
                "targetConversationId": "conv_b1",
            })),
        );
        assert_eq!(receipt["receiptKind"], "bot_created");
        assert_eq!(receipt["status"], "created_and_dispatched");
        assert_eq!(receipt["bot"]["homeConversationId"], "conv_b1");
        assert!(receipt["bot"]["avatar"].is_object());
        assert_eq!(receipt["messageId"], "msg_peer_1");

        let home_dir = Path::new("/Users/demo");
        let generic_ws = Path::new("/Users/demo/Kivio/workspace");
        let bots_root = Path::new("/Users/demo/Library/Application Support/com.zmair.kivio/bots");
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("在 `/Users/demo/Kivio/workspace/prompt-master-vault/` 维护资产库"),
        )
        .is_err());
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("长期参考资料放 ~/Kivio/workspace/refs 目录"),
        )
        .is_err());
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("长期参考资料统一存放在家目录 `references/` 或 `./prompt-master-vault/`"),
        )
        .is_ok());
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("负责审查项目 /Users/demo/Kivio/workspace-other 与 /Users/demo/Projects/app"),
        )
        .is_ok());
        // Degenerate workspace == user home must never false-positive.
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(home_dir),
            Some(home_dir),
            bots_root,
            Some("审查 /Users/demo/Projects/app"),
        )
        .is_ok());

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        assert!(validate_bot_role_not_in_generic_workspace(
            Some(generic_ws),
            Some(home_dir),
            bots_root,
            Some("把资料放到 /users/demo/kivio/workspace/refs/ 目录"),
        )
        .is_err());

        // Bot callers can only mount KBs already authorized on themselves and errors must not leak unmounted KBs.
        let libs = [
            ("kb_public", "Public Docs"),
            ("kb_secret", "Secret Finance"),
        ];
        let allowed = vec!["kb_public".to_string()];
        assert_eq!(
            resolve_requested_knowledge_base_ids_from_pairs(
                &libs,
                Some(&["Public Docs".into()]),
                Some(&allowed),
            )
            .unwrap(),
            Some(vec!["kb_public".into()])
        );
        let err = resolve_requested_knowledge_base_ids_from_pairs(
            &libs,
            Some(&["kb_secret".into()]),
            Some(&allowed),
        )
        .unwrap_err();
        assert!(!err.contains("Secret Finance"));
        assert!(!err.contains("Public Docs"));
    }
}
