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

use std::path::PathBuf;

use tauri::{AppHandle, Emitter, Manager, Runtime};
use uuid::Uuid;

use crate::chat::commands::catalog::{create_chat_conversation_configured, ConversationLaunch};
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
}

impl Bots {
    pub fn load(root: PathBuf) -> Result<Self, String> {
        let store = BotStore::open(root)?;
        Ok(Self {
            store,
            memory_turns: memory::MemoryTurnRegistry::default(),
            context_cache: runtime::BotTurnContextCache::default(),
        })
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

    let is_kickoff_turn = latest_user_text.is_some_and(types::is_bot_kickoff_message);
    if is_kickoff_turn {
        return Some(PreparedBotTurnPrompts {
            standing_instructions,
            dynamic_turn_context: None,
            is_kickoff_turn: true,
        });
    }

    let mut dynamic_parts = Vec::new();
    let (live_digest, idle_working) =
        items::build_live_work_digest(app, &bots.store, &bot.id, &conversation.id);
    if let Some(changed_digest) = bots
        .context_cache
        .diff_live_work(&conversation.id, &live_digest)
    {
        dynamic_parts.push(changed_digest);
    }
    if let Some(idle_nudge) = bots
        .context_cache
        .take_unseen_idle_nudges(&conversation.id, &idle_working)
    {
        dynamic_parts.push(idle_nudge);
    }
    if let Some(user_text) = latest_user_text {
        if let Some(mentioned) =
            runtime::build_mentioned_bots_context(&bots.store, &bot.id, user_text)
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

fn effective_conversation_launch_for_bot(
    app: &AppHandle,
    bot: &Bot,
    conv_id: String,
    title: String,
) -> Result<(Option<String>, Option<String>, ConversationLaunch), String> {
    let state = app.state::<AppState>();
    let settings = state.settings_read().clone();
    let home_dir = service(app).store.bot_home_dir(bot);

    let (mut runtime, provider_id, model, thinking_level) = if bot.runtime.follow_default {
        let mut rt = settings.chat.default_agent_runtime.clone();
        // Bots must have tool/agent capabilities; upgrade pure Chat default to Builtin Agent.
        if rt.is_chat() {
            rt.kind = AgentRuntimeKind::Builtin;
        }
        (rt, None, None, None)
    } else {
        let mut rt = bot.runtime.agent_runtime.clone();
        if rt.is_chat() {
            rt.kind = AgentRuntimeKind::Builtin;
        }
        (
            rt,
            bot.runtime.provider_id.clone(),
            bot.runtime.model.clone(),
            bot.runtime.thinking_level.clone(),
        )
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

    Ok((
        provider_id,
        model,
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
    let bot = service(app).store.get_bot(bot_id)?;
    if let Some(existing_id) = bot.home_conversation_id.as_deref() {
        if let Ok(conv) = crate::chat::storage::load_conversation(app, existing_id) {
            if !conv.archived {
                return Ok(conv);
            }
        }
    }

    let conv_id = format!("conv_{}", Uuid::new_v4());
    let (provider_id, model, launch) =
        effective_conversation_launch_for_bot(app, &bot, conv_id, bot.name.clone())?;
    let state = app.state::<AppState>();
    let conv = create_chat_conversation_configured(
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
    .await?;
    service(app)
        .store
        .set_home_conversation_id(&bot.id, &conv.id)?;
    // 模板定时任务一次性绑在旧 Home Chat 上：旧会话被归档/删除后重建，必须把任务一并重绑，
    // 否则它们会继续投递到已归档（用户看不到）或已删除（每次都报错）的会话。
    if let Some(previous) = bot.home_conversation_id.as_deref() {
        let _ = crate::scheduled_tasks::rebind_conversation_targets(app, previous, &conv.id);
    }
    emit_changed(app);
    Ok(conv)
}

pub async fn create_bot_topic_conversation(
    app: &AppHandle,
    bot_id: &str,
    title: Option<String>,
) -> Result<Conversation, String> {
    let bot = service(app).store.get_bot(bot_id)?;
    let topic_title = title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("新子话题")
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
    let updated = service(app).store.update_bot(bot_id, patch)?;

    // Keep Home Chat runtime/model and title synchronized when switched in Bot Settings.
    if (runtime_changed || name_changed) && updated.home_conversation_id.is_some() {
        if let Some(home_id) = updated.home_conversation_id.as_deref() {
            let state = app.state::<AppState>();
            let settings = state.settings_read().clone();
            let (default_provider, default_model) = settings.effective_chat_model();
            let _ = crate::chat::repository::repository(app)
                .mutate(app, home_id, |conv| {
                    if name_changed {
                        conv.title = updated.name.clone();
                    }
                    if runtime_changed {
                        if updated.runtime.follow_default {
                            let mut rt = settings.chat.default_agent_runtime.clone();
                            if rt.is_chat() {
                                rt.kind = AgentRuntimeKind::Builtin;
                            }
                            conv.agent_runtime = rt;
                            conv.provider_id = default_provider.clone();
                            conv.model = default_model.clone();
                            conv.thinking_level = None;
                        } else {
                            let mut rt = updated.runtime.agent_runtime.clone();
                            if rt.is_chat() {
                                rt.kind = AgentRuntimeKind::Builtin;
                            }
                            conv.agent_runtime = rt;
                            if let Some(pid) = updated.runtime.provider_id.as_deref() {
                                if !pid.trim().is_empty() {
                                    conv.provider_id = pid.trim().to_string();
                                }
                            }
                            if let Some(m) = updated.runtime.model.as_deref() {
                                if !m.trim().is_empty() {
                                    conv.model = m.trim().to_string();
                                }
                            }
                            conv.thinking_level = updated.runtime.thinking_level.clone();
                        }
                    }
                    Ok(())
                })
                .await;
        }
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
    let _deleted = service(app).store.delete_bot(bot_id, delete_home_folder)?;
    // Archive and detach Bot conversations so history isn't silently lost nor dumped into Recent.
    let _ = crate::chat::repository::repository(app)
        .bulk_mutate(app, |conv| {
            if conv.bot_id.as_deref() != Some(bot_id) {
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
