//! Kivio Bots（全能数字员工）唯一领域负责人。
//!
//! 职责边界：
//! - `store`: 单库 `bots.sqlite`（WAL）+ 隔离家目录 `<appData>/bots/<slug>/` 所有权锁与 mtime 热缓存。
//! - `templates`: 8 套开箱即用内置模板与默认关闭定时任务预置。
//! - `connector`: 1 Bot <-> 至多 1 个外部 IM 连接器槽位契约、入站围栏与 `NO_REPLY` 静默协议。

pub mod commands;
pub mod connector;
pub mod items;
pub mod memory;
pub mod peer;
pub mod runtime;
pub mod store;
pub mod templates;
pub mod tidy_up;
pub mod tools;
pub mod types;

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
use types::{Bot, BotCreateInput, BotSummary, BotUpdateInput, BOT_KICKOFF_PREFIX};

pub const CHANGED_EVENT: &str = "bots-changed";

pub struct Bots {
    pub store: BotStore,
    pub memory_turns: memory::MemoryTurnRegistry,
    pub context_cache: runtime::BotTurnContextCache,
    home_locks: parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Bots {
    pub fn load(root: PathBuf) -> Result<Self, String> {
        let store = BotStore::open(root)?;
        Ok(Self {
            store,
            memory_turns: memory::MemoryTurnRegistry::default(),
            context_cache: runtime::BotTurnContextCache::default(),
            home_locks: parking_lot::Mutex::new(HashMap::new()),
        })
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

/// Computes both the standing Bot instructions (`SOUL.md` + `MEMORY.md` + optional global L1 +
/// `first_run` rules) and the SHA-256 differential per-turn context (`Live Work` + idle-item
/// nudge + `@Bot` mentions) in one fast call for both built-in runtime and external CLIs.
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

    let standing_instructions = runtime::build_bot_standing_instructions(
        &bots.store,
        &bot,
        &conversation.id,
        global_l1_block,
    );
    let onboarding = runtime::bot_first_run_onboarding_prompt(&bot, &conversation.id);

    let is_kickoff_turn = latest_user_text.is_some_and(types::is_bot_kickoff_message);
    if is_kickoff_turn {
        return Some(PreparedBotTurnPrompts {
            standing_instructions,
            dynamic_turn_context: onboarding.map(str::to_string),
            is_kickoff_turn: true,
        });
    }

    let mut dynamic_parts = Vec::new();
    if let Some(onboarding) = onboarding {
        dynamic_parts.push(onboarding.to_string());
    }
    let (live_digest, idle_working) =
        items::build_live_work_digest(app, &bots.store, &bot.id, &conversation.id);
    let (changed_digest, next_live_hash) = bots
        .context_cache
        .prepare_live_work_diff(&conversation.id, &live_digest);
    if let Some(changed) = changed_digest {
        dynamic_parts.push(changed);
    }
    let (idle_nudge, next_seen_nudges) = bots
        .context_cache
        .prepare_idle_nudges(&conversation.id, &idle_working);
    if let Some(nudge) = idle_nudge {
        dynamic_parts.push(nudge);
    }
    bots.context_cache
        .stage_turn_commit(&conversation.id, next_live_hash, next_seen_nudges);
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

/// Returns CLI daemon instructions for `Kivio-server` Bot tools (for both Bot conversations and
/// ordinary CLI conversations when at least 1 Bot exists; `None` when 0 Bots exist).
pub fn cli_bots_instructions(app: &AppHandle, conversation: &Conversation) -> Option<String> {
    let bots = try_service(app)?;
    runtime::build_cli_bots_instructions(&bots.store, conversation.bot_id.as_deref())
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

pub fn emit_changed(app: &AppHandle) {
    if let Some(bots) = try_service(app) {
        if let Ok(snapshot) = bots.store.snapshot() {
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
            web_search_providers: None,
        },
    ))
}

pub async fn ensure_home_conversation(
    app: &AppHandle,
    bot_id: &str,
) -> Result<Conversation, String> {
    let home_mutex = service(app).home_mutex(bot_id);
    let _guard = home_mutex.lock().await;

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
    let include_schedules = input.include_schedules.unwrap_or(true);
    let (bot, template) = service(app).store.create_bot(input)?;
    let home_conv = match ensure_home_conversation(app, &bot.id).await {
        Ok(conv) => conv,
        Err(err) => {
            let _ = service(app).store.delete_bot(&bot.id, true);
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
                    precheck: None,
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

    let refreshed_bot = service(app).store.get_bot(&bot.id)?;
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

    let snapshot = service(app).store.snapshot()?;
    let summary = snapshot
        .bots
        .iter()
        .find(|s| s.bot.id == refreshed_bot.id)
        .cloned()
        .ok_or_else(|| "读取新建 Bot 快照失败".to_string())?;
    let _ = app.emit(CHANGED_EVENT, snapshot);
    Ok((summary, home_conv))
}

pub async fn update_bot_and_sync(
    app: &AppHandle,
    bot_id: &str,
    patch: BotUpdateInput,
) -> Result<BotSummary, String> {
    let runtime_changed = patch.runtime.is_some();
    let name_changed = patch.name.is_some();
    let unpaused = patch.paused == Some(false);
    let updated = service(app).store.update_bot(bot_id, patch)?;

    // Synchronize Home Chat + Topic Chats through `agent_handoff::update_selection` (parking live CLI
    // processes, preserving/suspending history, and resetting context meters cleanly).
    if runtime_changed || name_changed {
        let (target_runtime, target_provider, target_model, target_thinking) =
            resolve_effective_bot_runtime_and_model(app, &updated);
        let home_dir_str = service(app)
            .store
            .bot_home_dir(&updated)
            .to_string_lossy()
            .into_owned();
        let repo = crate::chat::repository::repository(app);
        let state = app.state::<AppState>();

        let mut target_conv_ids: Vec<String> = repo
            .list(app, 0, 10_000, None, None, None)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|c| !c.archived && c.bot_id.as_deref() == Some(bot_id))
            .map(|c| c.id)
            .collect();
        if let Some(home_id) = updated.home_conversation_id.as_ref() {
            if !target_conv_ids.contains(home_id) {
                target_conv_ids.push(home_id.clone());
            }
        }

        for conv_id in target_conv_ids {
            let is_home = updated.home_conversation_id.as_deref() == Some(conv_id.as_str());
            if !runtime_changed && !is_home {
                continue;
            }
            let _reservation = if runtime_changed {
                crate::chat::commands::ChatSendReservation::try_acquire(state.inner(), &conv_id)
            } else {
                None
            };
            if runtime_changed && _reservation.is_none() {
                // Skip runtime handoff on a currently streaming chat; rename still applies if Home Chat.
                if is_home && name_changed {
                    let _ = repo
                        .mutate(app, &conv_id, |conv| {
                            conv.title = updated.name.clone();
                            Ok(())
                        })
                        .await;
                }
                continue;
            }
            let mut retires_old_cli = false;
            let _ = repo
                .mutate(app, &conv_id, |conv| {
                    if conv.bot_id.as_deref() != Some(bot_id) || conv.archived {
                        return Ok(());
                    }
                    if is_home && name_changed {
                        conv.title = updated.name.clone();
                    }
                    if runtime_changed && !conv.runtime_locked {
                        let prev_runtime = conv.agent_runtime.clone();
                        let prev_provider = conv.provider_id.clone();
                        let prev_model = conv.model.clone();
                        conv.agent_runtime = target_runtime.clone();
                        conv.provider_id = target_provider.clone();
                        conv.model = target_model.clone();
                        conv.thinking_level = target_thinking.clone();
                        if conv.external_cwd.is_none() {
                            conv.external_cwd = Some(home_dir_str.clone());
                        }
                        if target_runtime.is_external() {
                            crate::external_agents::context::reset_changed_external_meter(
                                &mut conv.context_state,
                                target_runtime
                                    .external_agent_id
                                    .as_deref()
                                    .unwrap_or_default(),
                                target_runtime.external_model.as_deref().unwrap_or_default(),
                            );
                        }
                        retires_old_cli = crate::chat::agent_handoff::update_selection(
                            app,
                            conv,
                            &prev_runtime,
                            &prev_provider,
                            &prev_model,
                            conv.runtime_locked,
                        )?;
                    }
                    Ok(())
                })
                .await;
            if retires_old_cli {
                let _ = state
                    .external_live_sessions()
                    .retire_conversation(&conv_id)
                    .await;
            }
        }
    }

    if unpaused {
        items::drain_owed_item_mail(app).await;
    }

    let snapshot = service(app).store.snapshot()?;
    let summary = snapshot
        .bots
        .iter()
        .find(|s| s.bot.id == updated.id)
        .cloned()
        .ok_or_else(|| "读取更新后的 Bot 快照失败".to_string())?;
    let _ = app.emit(CHANGED_EVENT, snapshot);
    Ok(summary)
}

pub async fn delete_bot_and_cleanup(
    app: &AppHandle,
    bot_id: &str,
    delete_home_folder: bool,
) -> Result<(), String> {
    let repo = crate::chat::repository::repository(app);
    let state = app.state::<AppState>();

    // 1. Collect all conversations owned by this Bot (+ delegated worker descendants).
    let mut bot_conv_ids: Vec<String> = repo
        .list(app, 0, 10_000, None, None, None)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.bot_id.as_deref() == Some(bot_id))
        .map(|c| c.id)
        .collect();
    if let Ok(bot) = service(app).store.get_bot(bot_id) {
        if let Some(home_id) = bot.home_conversation_id {
            if !bot_conv_ids.contains(&home_id) {
                bot_conv_ids.push(home_id);
            }
        }
    }
    let descendants = app
        .try_state::<crate::chat::orchestration_queue::OrchestrationQueue>()
        .map(|q| q.delegated_descendants(&bot_conv_ids))
        .unwrap_or_default();
    let mut all_conv_ids: HashSet<String> = bot_conv_ids.into_iter().collect();
    all_conv_ids.extend(descendants);

    // 2. Retire any running built-in/external CLI turns BEFORE touching/deleting the home folder!
    for cid in &all_conv_ids {
        state.cancel_chat_generation(cid);
        let _ = state
            .external_live_sessions()
            .retire_conversation(cid)
            .await;
        crate::external_agents::session::clear_live_handle(app, cid);
    }

    // 3. Delete scheduled tasks & queued orchestration events targeting this Bot's conversations.
    crate::scheduled_tasks::delete_tasks_for_conversations(app, &all_conv_ids);
    crate::chat::orchestration::forget_deleted_conversations(app, &all_conv_ids);

    // 4. Delete Bot row (cascades items/events/links/requests/history) & optional home folder.
    let _deleted = service(app).store.delete_bot(bot_id, delete_home_folder)?;
    service(app).memory_turns.evict_bot(bot_id);
    service(app)
        .context_cache
        .evict_conversations(&all_conv_ids);
    service(app).home_locks.lock().remove(bot_id);

    // 5. Archive and detach Bot conversations so history isn't silently lost nor dumped into Recent.
    let _ = repo
        .bulk_mutate(app, |conv| {
            if conv.bot_id.as_deref() != Some(bot_id) && !all_conv_ids.contains(&conv.id) {
                return Ok(false);
            }
            conv.bot_id = None;
            conv.archived = true;
            Ok(true)
        })
        .await;
    emit_changed(app);
    Ok(())
}
