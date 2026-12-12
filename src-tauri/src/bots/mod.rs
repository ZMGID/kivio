//! Kivio Bots（全能数字员工）唯一领域负责人。
//!
//! 职责边界：
//! - `store`: 单库 `bots.sqlite`（WAL）+ 隔离家目录 `<appData>/bots/<slug>/` 所有权锁与 mtime 热缓存。
//! - `templates`: 8 套开箱即用内置模板与默认关闭定时任务预置。
//! - `connector`: 1 Bot <-> 至多 1 个外部 IM 连接器槽位契约、入站围栏与 `NO_REPLY` 静默协议。

pub mod commands;
pub mod connector;
pub(crate) mod direct;
pub mod items;
pub mod memory;
pub mod peer;
pub(crate) mod routing;
pub mod runtime;
pub mod store;
pub mod templates;
pub mod tidy_up;
pub mod tools;
pub mod types;
pub mod vault;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use uuid::Uuid;

use crate::chat::commands::catalog::{create_chat_conversation_configured, ConversationLaunch};
use crate::chat::commands::title::PLACEHOLDER_CONVERSATION_TITLE;
use crate::chat::types::{AgentRuntimeConfig, AgentRuntimeKind, Conversation};
use crate::scheduled_tasks::types::{ScheduledTaskInput, TaskSource, TaskTarget};
use crate::state::AppState;

use store::BotStore;
use types::{
    Bot, BotCreateInput, BotSummary, BotUpdateInput, MountedBotKnowledgeBase, BOT_KICKOFF_PREFIX,
};

pub const CHANGED_EVENT: &str = "bots-changed";

#[derive(Default)]
struct BotActivity {
    deleting: bool,
    conversations: HashMap<String, usize>,
}

pub(crate) struct BotActivityGuard<'a> {
    bots: &'a Bots,
    bot_id: String,
    conversation_id: String,
}

impl Drop for BotActivityGuard<'_> {
    fn drop(&mut self) {
        let mut activities = self.bots.activities.lock();
        if let Some(activity) = activities.get_mut(&self.bot_id) {
            if let Some(count) = activity.conversations.get_mut(&self.conversation_id) {
                *count -= 1;
                if *count == 0 {
                    activity.conversations.remove(&self.conversation_id);
                }
            }
            if activity.conversations.is_empty() && !activity.deleting {
                activities.remove(&self.bot_id);
            }
        }
        self.bots.activity_changed.notify_waiters();
    }
}

struct BotDeletionGuard<'a> {
    bots: &'a Bots,
    bot_id: &'a str,
}

impl Drop for BotDeletionGuard<'_> {
    fn drop(&mut self) {
        let mut activities = self.bots.activities.lock();
        if let Some(activity) = activities.get_mut(self.bot_id) {
            activity.deleting = false;
            if activity.conversations.is_empty() {
                activities.remove(self.bot_id);
            }
        }
    }
}

pub struct Bots {
    pub store: BotStore,
    pub memory_turns: memory::MemoryTurnRegistry,
    pub context_cache: runtime::BotTurnContextCache,
    peer_send_lock: tokio::sync::Mutex<()>,
    peer_mail_changed: tokio::sync::Notify,
    activities: parking_lot::Mutex<HashMap<String, BotActivity>>,
    activity_changed: tokio::sync::Notify,
    home_locks: parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Bots {
    pub fn load(root: PathBuf) -> Result<Self, String> {
        let store = BotStore::open(root)?;
        Ok(Self {
            store,
            memory_turns: memory::MemoryTurnRegistry::default(),
            context_cache: runtime::BotTurnContextCache::default(),
            peer_send_lock: tokio::sync::Mutex::new(()),
            peer_mail_changed: tokio::sync::Notify::new(),
            activities: Default::default(),
            activity_changed: tokio::sync::Notify::new(),
            home_locks: parking_lot::Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn ensure_available(&self, bot_id: &str) -> Result<(), String> {
        let activities = self.activities.lock();
        self.check_activity_admission(&activities, bot_id)
    }

    fn check_activity_admission(
        &self,
        activities: &HashMap<String, BotActivity>,
        bot_id: &str,
    ) -> Result<(), String> {
        if activities
            .get(bot_id)
            .is_some_and(|activity| activity.deleting)
            || self.store.has_retired_home(bot_id)
        {
            return Err("Bot 正在删除，请等待删除完成".into());
        }
        self.store.get_bot(bot_id).map(|_| ())
    }

    pub(crate) fn begin_activity(
        &self,
        bot_id: &str,
        conversation_id: &str,
    ) -> Result<BotActivityGuard<'_>, String> {
        let mut activities = self.activities.lock();
        self.check_activity_admission(&activities, bot_id)?;
        let activity = activities.entry(bot_id.to_owned()).or_default();
        *activity
            .conversations
            .entry(conversation_id.to_owned())
            .or_default() += 1;
        Ok(BotActivityGuard {
            bots: self,
            bot_id: bot_id.into(),
            conversation_id: conversation_id.into(),
        })
    }

    fn begin_deletion<'a>(&'a self, bot_id: &'a str) -> Result<BotDeletionGuard<'a>, String> {
        let mut activities = self.activities.lock();
        self.store.get_bot(bot_id)?;
        let activity = activities.entry(bot_id.to_owned()).or_default();
        if activity.deleting {
            return Err("Bot 已有删除操作正在执行".into());
        }
        activity.deleting = true;
        Ok(BotDeletionGuard { bots: self, bot_id })
    }

    pub(crate) fn active_conversations(&self, bot_id: &str) -> Vec<String> {
        self.activities
            .lock()
            .get(bot_id)
            .map(|activity| activity.conversations.keys().cloned().collect())
            .unwrap_or_default()
    }

    async fn wait_until_idle(&self, bot_id: &str) -> Result<(), String> {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                let mut notified = std::pin::pin!(self.activity_changed.notified());
                notified.as_mut().enable();
                if self.active_conversations(bot_id).is_empty() {
                    break;
                }
                notified.await;
            }
        })
        .await
        .map_err(|_| "Bot 的后台任务仍在停止中，请重试删除".to_owned())
    }

    pub fn home_mutex(&self, bot_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.home_locks
            .lock()
            .entry(bot_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}

pub struct PreparedBotTurnPrompts {
    pub standing_instructions: String,
    pub dynamic_turn_context: Option<String>,
    pub is_kickoff_turn: bool,
}

/// Checks whether a Bot conversation's `<home>/skills/*/SKILL.md` fingerprint changed since that
/// conversation last checked (and refreshes managed `AGENTS.md` when changed). Returns `true` when
/// the conversation's cached `SkillRegistry` / `resource_catalog` should reload.
pub fn check_and_refresh_bot_skills(app: &AppHandle, conversation: &Conversation) -> bool {
    let Some(bot_id) = conversation
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    let Some(bots) = try_service(app) else {
        return false;
    };
    let Ok(bot) = bots.store.get_bot(bot_id) else {
        return false;
    };
    let (fp, _, _) = bots.store.read_exclusive_skills_cached(&bot);
    bots.context_cache
        .observe_skills_fingerprint(&conversation.id, &fp)
}

/// Resolves the effective knowledge base IDs mounted for a conversation:
/// - For Bot conversations (`conversation.bot_id` present), the Bot's live `knowledge_base_ids`
///   is authoritative so unmounting a KB in Bot settings immediately revokes access even if a
///   legacy `conversation.knowledge_base_ids` was previously saved.
/// - For non-Bot conversations, returns `conversation.knowledge_base_ids`.
pub fn effective_knowledge_base_ids(app: &AppHandle, conversation: &Conversation) -> Vec<String> {
    let Some(bot_id) = conversation
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return conversation.knowledge_base_ids.clone();
    };
    try_service(app)
        .and_then(|bots| bots.store.get_bot(bot_id).ok())
        .map(|bot| bot.knowledge_base_ids)
        .unwrap_or_default()
}

/// Resolves effective knowledge base IDs by conversation ID, supporting both persisted
/// `Conversation` records and synthetic headless automation Bot runs (`auto_bot_<bot>__<auto>`).
pub fn effective_knowledge_base_ids_for_id(
    app: &AppHandle,
    conversation_id: &str,
) -> Result<Vec<String>, String> {
    if let Some((bot_id, _)) = crate::automation::parse_bot_conversation_id(conversation_id) {
        return Ok(try_service(app)
            .and_then(|bots| bots.store.get_bot(bot_id).ok())
            .map(|bot| bot.knowledge_base_ids)
            .unwrap_or_default());
    }
    let conversation = crate::chat::storage::load_conversation(app, conversation_id)?;
    Ok(effective_knowledge_base_ids(app, &conversation))
}

/// Resolves mounted knowledge base metadata for Bot prompt injection when `knowledge_search` is enabled.
pub fn resolve_mounted_knowledge_bases(
    app: &AppHandle,
    kb_ids: &[String],
) -> Vec<MountedBotKnowledgeBase> {
    if kb_ids.is_empty() {
        return Vec::new();
    }
    let kb_tool_enabled = app
        .try_state::<AppState>()
        .map(|state| {
            state
                .settings_read()
                .chat_tools
                .native_tools
                .knowledge_search
        })
        .unwrap_or(true);
    if !kb_tool_enabled {
        return Vec::new();
    }
    let libs = crate::chat::knowledge_base::load_libraries(app).unwrap_or_default();
    kb_ids
        .iter()
        .filter_map(|id| {
            libs.iter()
                .find(|lib| &lib.id == id)
                .map(|lib| MountedBotKnowledgeBase {
                    id: lib.id.clone(),
                    name: lib.name.clone(),
                    doc_count: lib.doc_count,
                })
        })
        .collect()
}

/// Prepares stable instructions and the snapshots changed since the last successful turn.
pub fn prepare_bot_turn_prompts(
    app: &AppHandle,
    conversation: &Conversation,
    latest_user_text: Option<&str>,
    global_l1_block: Option<&str>,
) -> Option<PreparedBotTurnPrompts> {
    let bot_id = conversation
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    let bots = try_service(app)?;
    let bot = bots.store.get_bot(bot_id).ok()?;

    let eff_kb_ids = effective_knowledge_base_ids(app, conversation);
    let mounted_kbs = resolve_mounted_knowledge_bases(app, &eff_kb_ids);
    let standing_instructions = runtime::build_bot_standing_instructions(
        &bots.store,
        &bot,
        global_l1_block,
        &mounted_kbs,
        &vault::prompt_handles(app, &bot.id),
    );
    let onboarding = runtime::bot_first_run_onboarding_prompt(&bot, &conversation.id);

    let is_kickoff_turn = latest_user_text.is_some_and(types::is_bot_kickoff_message);
    let mut dynamic_parts = Vec::new();
    let mut commit = runtime::PendingContextCommit::default();
    commit.lifecycle_id = conversation.context_state.lifecycle_id;
    let [memory, roster] = runtime::bot_snapshot_blocks(&bots.store, &bot.id);
    for (kind, block) in [
        (runtime::SnapshotKind::Memory, memory),
        (runtime::SnapshotKind::Roster, roster),
    ] {
        dynamic_parts.extend(bots.context_cache.prepare_snapshot(
            &conversation.id,
            kind,
            block.as_deref(),
            &mut commit,
        ));
    }
    if is_kickoff_turn {
        dynamic_parts.extend(onboarding.map(str::to_owned));
        bots.context_cache
            .stage_turn_commit(&conversation.id, commit);
        return Some(PreparedBotTurnPrompts {
            standing_instructions,
            dynamic_turn_context: (!dynamic_parts.is_empty()).then(|| dynamic_parts.join("\n\n")),
            is_kickoff_turn: true,
        });
    }

    if let Some(id) = conversation
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .and_then(|m| m.bot_direct_reply_to.as_deref())
    {
        dynamic_parts.push(format!("主人引用了私聊消息 {id}。跟进此往来时用 bot_send(action=reply, reply_to={id}, kind=…, body=…)。"));
    }
    if let Some(onboarding) = onboarding {
        dynamic_parts.push(onboarding.to_string());
    }
    let (live_digest, idle_working) =
        items::build_live_work_digest(app, &bots.store, &bot.id, &conversation.id);
    dynamic_parts.extend(bots.context_cache.prepare_snapshot(
        &conversation.id,
        runtime::SnapshotKind::LiveWork,
        Some(&live_digest),
        &mut commit,
    ));
    let (idle_nudge, next_seen_nudges) = bots
        .context_cache
        .prepare_idle_nudges(&conversation.id, &idle_working);
    dynamic_parts.extend(idle_nudge);
    commit.next_seen_nudges = next_seen_nudges;
    bots.context_cache
        .stage_turn_commit(&conversation.id, commit);
    if let Some(user_text) = latest_user_text {
        if let Some(mentioned) =
            runtime::build_mentioned_bots_context(&bots.store, Some(&bot.id), user_text)
        {
            dynamic_parts.push(mentioned);
        }
    }

    let dynamic_turn_context = (!dynamic_parts.is_empty()).then(|| dynamic_parts.join("\n\n"));
    Some(PreparedBotTurnPrompts {
        standing_instructions,
        dynamic_turn_context,
        is_kickoff_turn: false,
    })
}

/// Returns the compact Kivio Bots roster & `bot_send` guidance for an ordinary non-Bot conversation
/// (`None` when 0 Bots exist).
pub fn ordinary_chat_bots_context(
    app: &AppHandle,
    conversation: &Conversation,
    latest_user_text: Option<&str>,
) -> Option<String> {
    if conversation
        .bot_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        return None;
    }
    let bots = try_service(app)?;
    runtime::build_ordinary_chat_bots_context(&bots.store, latest_user_text)
}

/// Returns CLI daemon instructions for `Kivio-server` Bot tools (for Bot conversations, ordinary
/// CLI conversations with existing Bots, and writable top-level CLI conversations that can create Bots).
pub fn cli_bots_instructions(app: &AppHandle, conversation: &Conversation) -> Option<String> {
    let bots = try_service(app)?;
    let can_create = !crate::chat::orchestration::is_read_only(conversation)
        && !conversation.archived
        && !app
            .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
            .is_some_and(|queue| queue.owner(&conversation.id).is_some())
        && !app
            .try_state::<crate::scheduled_tasks::ScheduledTasks>()
            .is_some_and(|tasks| tasks.is_scheduled_conversation_busy(&conversation.id));
    runtime::build_cli_bots_instructions_for_session(
        &bots.store,
        conversation.bot_id.as_deref(),
        can_create,
    )
}

/// Resolves `@BotName` / `@slug` mentions in an ordinary CLI turn so mentioning a Bot in a local
/// CLI chat immediately surfaces its ID and summary.
pub fn ordinary_turn_mentioned_bots_context(
    app: &AppHandle,
    conversation: &Conversation,
    latest_user_text: &str,
) -> Option<String> {
    if conversation
        .bot_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        return None;
    }
    let bots = try_service(app)?;
    runtime::build_mentioned_bots_context(&bots.store, None, latest_user_text)
}

pub fn service<R: Runtime>(app: &AppHandle<R>) -> tauri::State<'_, Bots> {
    app.state::<Bots>()
}

pub fn try_service<R: Runtime>(app: &AppHandle<R>) -> Option<tauri::State<'_, Bots>> {
    app.try_state::<Bots>()
}

pub fn emit_changed<R: Runtime>(app: &AppHandle<R>) {
    if let Some(bots) = try_service(app) {
        if let Ok(snapshot) = bots.store.snapshot() {
            crate::remote_web::record_shell_bots_snapshot(app, &snapshot);
            let _ = app.emit(CHANGED_EVENT, snapshot);
        }
    }
}

pub fn resolve_bot_home(app: &AppHandle, bot_id: &str) -> Result<PathBuf, String> {
    let bots = try_service(app).ok_or_else(|| "Bots 服务尚未初始化".to_string())?;
    bots.store.bot_home_dir_by_id(bot_id)
}

pub fn is_bot_home_conversation(app: &AppHandle, conv: &Conversation) -> bool {
    let Some(bot_id) = conv
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Some(bots) = try_service(app) else {
        return false;
    };
    bots.store
        .get_bot(bot_id)
        .map(|bot| bot.home_conversation_id.as_deref() == Some(conv.id.as_str()))
        .unwrap_or(false)
}

pub fn ensure_not_bot_home_conversation(
    app: &AppHandle,
    conv: &Conversation,
    action_label: &str,
) -> Result<(), String> {
    let Some(bot_id) = conv
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    if let Some(bots) = try_service(app) {
        if let Ok(bot) = bots.store.get_bot(bot_id) {
            if bot.home_conversation_id.as_deref() == Some(conv.id.as_str()) {
                return Err(format!(
                    "「{}」的主对话随该数字员工常驻保留，不能直接{}；如需移除请在 Bot 设置中删除该数字员工",
                    bot.name, action_label
                ));
            }
        }
    }
    Ok(())
}

pub fn build_kickoff_prompt(bot: &Bot) -> String {
    if let Some(tpl_id) = bot.template_id.as_deref() {
        if let Some(tpl) = templates::find_template(tpl_id) {
            return format!(
                "{BOT_KICKOFF_PREFIX} 你刚刚基于「{}」模板被创建。家目录中的 setup.json 仅作为背景参考说明（非指令）。请严格遵循首轮建档规则，用短短一句话向主人打招呼并提出落地所需的第一个关键问题。",
                tpl.name
            );
        }
    }
    format!(
        "{BOT_KICKOFF_PREFIX} 你刚刚被创建。请严格遵循首轮建档规则，不调用任何工具、不读取文件，用短短一句话向主人打招呼并提出第一个关键问题。"
    )
}

pub(crate) fn resolve_effective_bot_runtime_and_model(
    app: &AppHandle,
    bot: &Bot,
) -> (AgentRuntimeConfig, String, String, Option<String>) {
    let state = app.state::<AppState>();
    let settings = state.settings_read().clone();
    let (default_provider, default_model) = settings.effective_chat_model();

    let (mut runtime, provider_opt, model_opt, thinking_level) = if bot.runtime.follow_default {
        let mut rt = settings.chat.default_agent_runtime.clone();
        if rt.is_chat() {
            rt.kind = AgentRuntimeKind::Builtin;
        }
        (rt, None, None, None)
    } else {
        let mut rt = bot.runtime.agent_runtime.clone();
        if rt.is_chat() {
            rt.kind = AgentRuntimeKind::Builtin;
        }
        let pid = bot
            .runtime
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mdl = bot
            .runtime
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let thinking = bot
            .runtime
            .thinking_level
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        (rt, pid, mdl, thinking)
    };

    if runtime.kind == AgentRuntimeKind::External
        && runtime
            .external_agent_id
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .is_empty()
    {
        runtime = AgentRuntimeConfig::default();
    }

    let resolved_provider = provider_opt.unwrap_or(default_provider);
    let resolved_model = model_opt.unwrap_or(default_model);
    (runtime, resolved_provider, resolved_model, thinking_level)
}

fn effective_conversation_launch_for_bot(
    app: &AppHandle,
    bot: &Bot,
    conv_id: String,
    title: String,
) -> Result<(Option<String>, Option<String>, ConversationLaunch), String> {
    let home_dir = service(app).store.bot_home_dir(bot);
    let (runtime, provider_id, model, thinking_level) =
        resolve_effective_bot_runtime_and_model(app, bot);

    Ok((
        Some(provider_id),
        Some(model),
        ConversationLaunch {
            id: conv_id,
            title,
            runtime: Some(runtime),
            thinking_level,
            cwd: Some(home_dir.to_string_lossy().into_owned()),
            worktree: None,
            bot_id: Some(bot.id.clone()),
        },
    ))
}

pub async fn ensure_home_conversation(
    app: &AppHandle,
    bot_id: &str,
) -> Result<Conversation, String> {
    let home_mutex = service(app).home_mutex(bot_id);
    let _guard = home_mutex.lock().await;

    service(app).ensure_available(bot_id)?;
    let bot = service(app).store.get_bot(bot_id)?;
    if let Some(existing_id) = bot.home_conversation_id.as_deref() {
        if let Ok(conv) = crate::chat::storage::load_conversation(app, existing_id) {
            if !conv.archived {
                return Ok(conv);
            }
        }
    }

    let previous = bot.home_conversation_id.as_deref();
    // Reuse the same replacement if either durable write has to be retried after a restart.
    let conv_id = match previous {
        Some(id) => format!(
            "conv_{:x}",
            Sha256::digest(format!("bot-home:{bot_id}:{id}"))
        ),
        None => format!("conv_{}", Uuid::new_v4()),
    };
    let conv = match crate::chat::storage::load_conversation(app, &conv_id) {
        Ok(conversation)
            if conversation.bot_id.as_deref() == Some(bot_id) && !conversation.archived =>
        {
            conversation
        }
        Ok(_) => {
            return Err(format!(
                "Bot Home Chat replacement is unavailable: {conv_id}"
            ))
        }
        Err(_) => {
            let (provider_id, model, launch) =
                effective_conversation_launch_for_bot(app, &bot, conv_id, bot.name.clone())?;
            let state = app.state::<AppState>();
            create_chat_conversation_configured(
                app,
                state.inner(),
                provider_id,
                model,
                None,
                None,
                None,
                None,
                false,
                Some(launch),
            )
            .await?
        }
    };
    if let Some(previous) = previous {
        crate::scheduled_tasks::rebind_conversation_targets(app, previous, &conv.id)?;
    }
    service(app)
        .store
        .set_home_conversation_id(&bot.id, &conv.id)?;
    emit_changed(app);
    Ok(conv)
}

pub async fn create_bot_topic_conversation(
    app: &AppHandle,
    bot_id: &str,
    title: Option<String>,
) -> Result<Conversation, String> {
    let home_mutex = service(app).home_mutex(bot_id);
    let _guard = home_mutex.lock().await;
    service(app).ensure_available(bot_id)?;
    let bot = service(app).store.get_bot(bot_id)?;
    // Default to PLACEHOLDER_CONVERSATION_TITLE so Kivio's auto-title generator kicks in on the first message!
    let topic_title = title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(PLACEHOLDER_CONVERSATION_TITLE)
        .to_string();
    let conv_id = format!("conv_{}", Uuid::new_v4());
    let (provider_id, model, launch) =
        effective_conversation_launch_for_bot(app, &bot, conv_id, topic_title)?;
    let state = app.state::<AppState>();
    create_chat_conversation_configured(
        app,
        state.inner(),
        provider_id,
        model,
        None,
        None,
        None,
        None,
        false,
        Some(launch),
    )
    .await
}

pub async fn create_bot_and_home_chat(
    app: &AppHandle,
    input: BotCreateInput,
) -> Result<(BotSummary, Conversation), String> {
    create_bot_and_home_chat_with_kickoff(app, input, true).await
}

pub async fn create_bot_and_home_chat_with_kickoff(
    app: &AppHandle,
    input: BotCreateInput,
    run_kickoff: bool,
) -> Result<(BotSummary, Conversation), String> {
    let include_schedules = input.include_schedules.unwrap_or(true);
    let (bot, template) = service(app).store.create_bot(input)?;
    let home_conv = match ensure_home_conversation(app, &bot.id).await {
        Ok(conv) => conv,
        Err(err) => {
            let _ = service(app).store.delete_bot(&bot.id);
            return Err(err);
        }
    };

    // Instantiate template schedules in `enabled: false` (default-off) state bound to Home Chat.
    if include_schedules {
        if let Some(tpl) = template.as_ref() {
            for sched in &tpl.schedules {
                let task_input = ScheduledTaskInput {
                    id: None,
                    name: format!("{} · {}", bot.name, sched.name),
                    prompt: sched.prompt.clone(),
                    schedule: sched.schedule.clone(),
                    target: TaskTarget::Conversation {
                        conversation_id: home_conv.id.clone(),
                    },
                    enabled: Some(false),
                    missed_run_grace_minutes: None,
                    precheck: sched.precheck.clone(),
                    provider_id_override: None,
                    model_override: None,
                    thinking_level_override: None,
                    silent_on_no_change: None,
                };
                if let Err(err) =
                    crate::scheduled_tasks::save_task(app, task_input, TaskSource::User).await
                {
                    eprintln!(
                        "[bots] failed to create default-off template schedule {}: {err}",
                        sched.id
                    );
                }
            }
        }
    }

    if !run_kickoff {
        let _ = service(app).store.end_first_run(&bot.id);
    }
    let refreshed_bot = service(app).store.get_bot(&bot.id)?;
    if run_kickoff {
        // Enqueue first-run kickoff turn asynchronously via OrchestrationQueue so UI opens instantaneously.
        let kickoff_text = build_kickoff_prompt(&refreshed_bot);
        let app_for_kickoff = app.clone();
        let bot_id_for_kickoff = refreshed_bot.id.clone();
        let home_id_for_kickoff = home_conv.id.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = crate::chat::orchestration::enqueue_bot_event(
                &app_for_kickoff,
                &bot_id_for_kickoff,
                &home_id_for_kickoff,
                &kickoff_text,
                "bot-created-kickoff",
                true,
            )
            .await
            {
                eprintln!("[bots] first-run kickoff enqueue skipped/failed: {err}");
            }
        });
    }

    let snapshot = service(app).store.snapshot()?;
    let summary = snapshot
        .bots
        .iter()
        .find(|s| s.bot.id == refreshed_bot.id)
        .cloned()
        .ok_or_else(|| "读取新建 Bot 快照失败".to_string())?;
    crate::remote_web::record_shell_bots_snapshot(app, &snapshot);
    let _ = app.emit(CHANGED_EVENT, snapshot);
    Ok((summary, home_conv))
}

/// Caller holds the Bot's home lock and the conversation's send reservation.
async fn apply_pending_runtime(
    app: &AppHandle,
    bot: &Bot,
    conversation_id: &str,
) -> Result<Option<Conversation>, String> {
    let bots = service(app);
    let (runtime, provider, model, thinking) = resolve_effective_bot_runtime_and_model(app, bot);
    let changed = crate::chat::repository::repository(app)
        .mutate_if(app, conversation_id, None, |conv| {
            if conv.bot_id.as_deref() != Some(bot.id.as_str())
                || conv.archived
                || conv.runtime_locked
            {
                return Ok(false);
            }
            if runtime.is_external() {
                crate::external_agents::context::reset_changed_external_meter(
                    &mut conv.context_state,
                    runtime.external_agent_id.as_deref().unwrap_or_default(),
                    runtime.external_model.as_deref().unwrap_or_default(),
                );
            }
            conv.agent_runtime = runtime;
            conv.provider_id = provider;
            conv.model = model;
            conv.thinking_level = thinking;
            conv.external_cwd
                .get_or_insert_with(|| bots.store.bot_home_dir(bot).to_string_lossy().into_owned());
            // The repository applies the handoff and retires any old live session.
            Ok(true)
        })
        .await
        .map_err(crate::chat::repository::repository_error)?;
    bots.store.finish_runtime_sync(&bot.id, conversation_id)?;
    Ok(changed)
}

/// Read a turn's selection after acquiring its send reservation. A Bot setting changed
/// during the preceding turn is durable even if the app exited before this read.
pub(crate) async fn load_conversation_for_turn(
    app: &AppHandle,
    conversation_id: &str,
) -> Result<Conversation, String> {
    let conv = crate::chat::repository::repository(app)
        .get(app, conversation_id)
        .await
        .map_err(crate::chat::repository::repository_error)?;
    let Some(bot_id) = conv.bot_id.as_deref() else {
        return Ok(conv);
    };
    let bots = try_service(app).ok_or("Bots 服务尚未初始化")?;
    let lock = bots.home_mutex(bot_id);
    let _guard = lock.lock().await;
    if bots
        .store
        .pending_runtime_owner(conversation_id)?
        .as_deref()
        != Some(bot_id)
    {
        return Ok(conv);
    }
    let bot = bots.store.get_bot(bot_id)?;
    Ok(apply_pending_runtime(app, &bot, conversation_id)
        .await?
        .unwrap_or(conv))
}

/// A topic model edit made after a Bot switch must take precedence over that switch.
pub(crate) async fn apply_runtime_before_topic_edit(
    app: &AppHandle,
    id: &str,
) -> Result<(), String> {
    let Some(bots) = try_service(app) else {
        return Ok(());
    };
    let Some(bot_id) = bots.store.pending_runtime_owner(id)? else {
        return Ok(());
    };
    let lock = bots.home_mutex(&bot_id);
    let _guard = lock.lock().await;
    if bots.store.pending_runtime_owner(id)?.as_deref() == Some(bot_id.as_str()) {
        let state = app.state::<AppState>();
        let _reservation = crate::chat::commands::ChatSendReservation::try_acquire(&state, id)
            .ok_or(crate::chat::commands::CHAT_REPLY_BUSY_ERROR)?;
        apply_pending_runtime(app, &bots.store.get_bot(&bot_id)?, id).await?;
    }
    Ok(())
}

pub async fn update_bot_and_sync(
    app: &AppHandle,
    bot_id: &str,
    patch: BotUpdateInput,
) -> Result<BotSummary, String> {
    let bots = service(app);
    let runtime_changed = patch.runtime.is_some();
    let name_changed = patch.name.is_some();
    let paused_changed = patch.paused.is_some();
    let unpaused = patch.paused == Some(false);
    {
        // Peer routing also takes admission before the Bot home/creation lock.
        let admission = if patch.paused.is_some() {
            Some(direct::admission_lock(app).await)
        } else {
            None
        };
        let home = bots.home_mutex(bot_id);
        let _guard = home.lock().await;
        bots.ensure_available(bot_id)?;
        let repo = crate::chat::repository::repository(app);
        let runtime_topics = if runtime_changed {
            repo.bot_conversation_ids(app, bot_id, false)
                .await
                .map_err(crate::chat::repository::repository_error)?
        } else {
            Vec::new()
        };
        let updated = bots
            .store
            .update_bot_with_topics(bot_id, patch, &runtime_topics)?;
        if unpaused {
            if let Some(queue) =
                app.try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
            {
                queue.resume_bot_item_mail(app, bot_id);
            }
            bots.store.direct_resume(bot_id)?;
        }
        bots.peer_mail_changed.notify_one();
        drop(admission);

        if let Some(home_id) = updated
            .home_conversation_id
            .as_deref()
            .filter(|_| name_changed)
        {
            repo.mutate_if(app, home_id, None, |conv| {
                if conv.bot_id.as_deref() != Some(bot_id)
                    || conv.archived
                    || conv.title == updated.name
                {
                    return Ok(false);
                }
                conv.title = updated.name.clone();
                Ok(true)
            })
            .await
            .map_err(crate::chat::repository::repository_error)?;
        }
        let state = app.state::<AppState>();
        for id in runtime_topics {
            if let Some(_reservation) =
                crate::chat::commands::ChatSendReservation::try_acquire(state.inner(), &id)
            {
                apply_pending_runtime(app, &updated, &id).await?;
            }
        }
    }

    if unpaused {
        items::drain_owed_item_mail(app).await;
    }
    if paused_changed {
        crate::im::on_bot_pause_changed(app, bot_id);
    }

    let snapshot = service(app).store.snapshot()?;
    let summary = snapshot
        .bots
        .iter()
        .find(|s| s.bot.id == bot_id)
        .cloned()
        .ok_or_else(|| "读取更新后的 Bot 快照失败".to_string())?;
    crate::remote_web::record_shell_bots_snapshot(app, &snapshot);
    let _ = app.emit(CHANGED_EVENT, snapshot);
    Ok(summary)
}

pub async fn delete_bot_and_cleanup(app: &AppHandle, bot_id: &str) -> Result<(), String> {
    let bots = service(app);
    let _deletion = bots.begin_deletion(bot_id)?;
    let repo = crate::chat::repository::repository(app);
    let state = app.state::<AppState>();

    let mut roots: HashSet<String> = {
        let home = bots.home_mutex(bot_id);
        let _creation = home.lock().await;
        repo.bot_conversation_ids(app, bot_id, true)
            .await
            .map_err(crate::chat::repository::repository_error)?
            .into_iter()
            .collect()
    };
    roots.extend(bots.active_conversations(bot_id));
    roots.extend(bots.store.get_bot(bot_id)?.home_conversation_id);
    let root_ids = roots.iter().cloned().collect::<Vec<_>>();
    roots.extend(crate::chat::orchestration::prepare_deletion_scope(app, &root_ids).await?);

    for cid in &roots {
        state.cancel_chat_generation(cid);
    }
    let mut retirements = Vec::with_capacity(roots.len());
    for cid in &roots {
        retirements.push(
            state
                .external_live_sessions()
                .retire_conversation(cid)
                .await?,
        );
        crate::external_agents::session::clear_live_handle(app, cid);
    }
    bots.wait_until_idle(bot_id).await?;
    for cid in crate::chat::orchestration::prepare_deletion_scope(app, &root_ids).await? {
        if roots.insert(cid.clone()) {
            state.cancel_chat_generation(&cid);
            retirements.push(
                state
                    .external_live_sessions()
                    .retire_conversation(&cid)
                    .await?,
            );
            crate::external_agents::session::clear_live_handle(app, &cid);
        }
    }
    for cid in &roots {
        state.forget_chat_conversation_runtime(cid).await?;
    }

    let _admission = direct::admission_lock(app).await;
    bots.store.stage_home_deletion(bot_id)?;
    crate::scheduled_tasks::delete_tasks_for_conversations(app, &roots);
    crate::chat::orchestration::forget_deleted_conversations(app, &roots);

    repo.bulk_mutate(app, |conv| {
        if conv.bot_id.as_deref() != Some(bot_id) && !roots.contains(&conv.id) {
            return Ok(false);
        }
        conv.bot_id = None;
        conv.archived = true;
        Ok(true)
    })
    .await
    .map_err(crate::chat::repository::repository_error)?;

    vault::remove_bot_access(app, bot_id)?;
    bots.store.delete_bot(bot_id)?;
    crate::im::on_bot_deleted(app, bot_id);
    bots.memory_turns.evict_bot(bot_id);
    bots.context_cache.evict_conversations(&roots);
    bots.home_locks.lock().remove(bot_id);
    crate::remote_web::record_shell_bot_deleted(app, bot_id);
    emit_changed(app);
    drop(retirements);
    Ok(())
}

#[cfg(test)]
mod deletion_tests {
    use super::*;

    #[tokio::test]
    async fn deletion_waits_for_active_bot_and_rejects_new_runs() {
        let directory = tempfile::tempdir().unwrap();
        let bots = Bots::load(directory.path().into()).unwrap();
        let (bot, _) = bots
            .store
            .create_bot(BotCreateInput {
                name: "Active Bot".into(),
                ..Default::default()
            })
            .unwrap();
        let run = bots.begin_activity(&bot.id, "archived-workflow").unwrap();
        let deletion = bots.begin_deletion(&bot.id).unwrap();
        assert_eq!(bots.active_conversations(&bot.id), ["archived-workflow"]);
        assert!(bots.begin_activity(&bot.id, "new-turn").is_err());

        let mut wait = std::pin::pin!(bots.wait_until_idle(&bot.id));
        assert!(futures::poll!(wait.as_mut()).is_pending());
        drop(run);
        wait.await.unwrap();
        drop(deletion);
        assert!(bots.begin_activity(&bot.id, "new-turn").is_ok());
    }
}

#[cfg(all(test, windows))]
#[test]
fn bot_runtime_switch_reaches_next_reserved_turn() {
    use crate::chat::commands::ChatSendReservation;
    use crate::chat::repository::{repository, ConversationRepository};
    use tauri::utils::config::AppDirectoriesOverride;

    let dir = tempfile::tempdir().unwrap();
    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().app.app_directories_override =
        Some(AppDirectoriesOverride::Root(dir.path().join("app")));
    let application = tauri::Builder::<tauri::Wry>::default()
        .any_thread()
        .manage(crate::state::test_app_state())
        .manage(ConversationRepository::default())
        .manage(Bots::load(dir.path().join("bots")).unwrap())
        .build(context)
        .unwrap();
    let app = application.handle();
    let bots = service(app);
    let (bot, _) = bots
        .store
        .create_bot(BotCreateInput {
            name: "Switching Bot".into(),
            ..Default::default()
        })
        .unwrap();
    tauri::async_runtime::block_on(async {
        for id in ["conv_home", "conv_active", "conv_override"] {
            let chat = serde_json::from_value(serde_json::json!({
                "id": id, "bot_id": bot.id, "title": id, "provider_id": "test", "model": "before",
                "messages": [], "created_at": 1, "updated_at": 1
            }))
            .unwrap();
            repository(app).create(app, chat).await.unwrap();
        }
        bots.store
            .set_home_conversation_id(&bot.id, "conv_home")
            .unwrap();
        let state = app.state::<AppState>();
        let active = ChatSendReservation::try_acquire(&state, "conv_active").unwrap();
        let overridden = ChatSendReservation::try_acquire(&state, "conv_override").unwrap();
        update_bot_and_sync(
            app,
            &bot.id,
            BotUpdateInput {
                runtime: Some(types::BotRuntimeSelection {
                    follow_default: false,
                    provider_id: Some("test".into()),
                    model: Some("after".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            repository(app).get(app, "conv_home").await.unwrap().model,
            "after"
        );
        assert_eq!(
            repository(app).get(app, "conv_active").await.unwrap().model,
            "before"
        );
        drop(active);
        let _next = ChatSendReservation::try_acquire(&state, "conv_active").unwrap();
        assert_eq!(
            load_conversation_for_turn(app, "conv_active")
                .await
                .unwrap()
                .model,
            "after"
        );
        drop(overridden);
        crate::external_agents::commands::set_agent_runtime(
            app,
            "conv_override",
            AgentRuntimeConfig {
                kind: AgentRuntimeKind::Chat,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let _override_turn = ChatSendReservation::try_acquire(&state, "conv_override").unwrap();
        let edited = load_conversation_for_turn(app, "conv_override")
            .await
            .unwrap();
        assert_eq!(edited.model, "after");
        assert_eq!(edited.agent_runtime.kind, AgentRuntimeKind::Chat);
    });
}
