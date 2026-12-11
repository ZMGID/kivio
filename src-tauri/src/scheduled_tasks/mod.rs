//! 定时任务：按计划把一段提示词以用户消息发送到一条绑定的对话里。
//!
//! Independent of the canvas `automation` domain (no shared code or state).
//! Every task is bound to exactly one conversation: the editor either picks an
//! existing one or has a new one created (named after the task) when the task
//! is saved; chat tools bind the current conversation. Sending goes through
//! Chat's normal send transaction and waits in line while the conversation is
//! still replying.
//!
//! `ScheduledTasks` is the single owner of task/run state; the scheduler loop,
//! Tauri commands and chat tools all call into it.

pub mod commands;
mod rule;
mod store;
pub mod tools;
pub mod types;
mod watch;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, Runtime};
use uuid::Uuid;

use store::Store;
use types::{
    DashboardRunEntry, PrecheckResult, RunStatus, RunTrigger, RunsDashboardCounts, ScheduleRule,
    ScheduledTask, ScheduledTaskInput, ScheduledTasksRunsDashboard, ScheduledTasksSnapshot,
    TaskPrecheck, TaskRun, TaskRunUsage, TaskSkipKind, TaskSource, TaskStatus, TaskTarget,
    TaskUsageSummary, DEFAULT_NEW_GRACE_MINUTES, DEFAULT_PRECHECK_TIMEOUT_SECS, MAX_GRACE_MINUTES,
    MAX_PRECHECK_TIMEOUT_SECS,
};

pub const CHANGED_EVENT: &str = "scheduled-tasks-changed";
const MAX_SLEEP_SECS: i64 = 60;
/// Small jitter allowance when a task opts into "No grace" (0 min), so normal scheduler
/// wake latency never falsely skips an on-time slot.
const ZERO_GRACE_JITTER_SECS: i64 = 59;
const MAX_PRECHECK_OUTPUT_CHARS: usize = 4_000;
const MAX_OUTPUT_SNAPSHOT_BYTES: usize = 8 * 1024;
const MISSED_REASON: &str = "错过了计划时间（电脑休眠或应用未运行），本次未发送";
const STILL_QUEUED_REASON: &str = "上一次运行仍在等待对话空闲，本次未重复排队";
const CANCELLED_REASON: &str = "任务已暂停、删除或修改，本次未发送";
const MANUAL_CANCELLED_REASON: &str = "已手动取消本次运行";
const TASK_NOT_BOUND: &str = "这个对话下没有该定时任务";

pub struct ScheduledTasks {
    store: Store,
    tasks: Mutex<Vec<ScheduledTask>>,
    runs_lock: Mutex<()>,
    wake: tokio::sync::Notify,
    /// All in-flight runs, including replies already sending while another run queues.
    active_runs: Mutex<HashMap<String, ActiveRun>>,
    file_watchers: watch::FileWatchRegistry,
}

pub(crate) struct Fire {
    task: ScheduledTask,
    scheduled_at: i64,
}

struct ActiveRun {
    run: TaskRun,
    cancel: tokio::sync::watch::Sender<bool>,
    /// Admission after obtaining Chat's send reservation is the cancellation boundary.
    sending: bool,
    reply_active: bool,
}

fn same_execution(a: &ScheduledTask, b: &ScheduledTask) -> bool {
    a.revision == b.revision
        && a.prompt == b.prompt
        && a.conversation_id == b.conversation_id
        && a.schedule == b.schedule
}

impl ScheduledTasks {
    pub fn load(dir: PathBuf) -> Result<Self, String> {
        let store = Store::new(dir);
        let tasks = store.load_tasks()?;
        // A run cannot survive a restart: close out whatever was in flight.
        let now = now_secs();
        for task in &tasks {
            let mut runs = store.load_runs(&task.id)?;
            let mut changed = false;
            for run in runs.iter_mut().filter(|run| !run.status.is_terminal()) {
                run.status = RunStatus::Interrupted;
                run.error = Some("应用退出时该次运行尚未完成".into());
                run.finished_at = Some(now);
                changed = true;
            }
            if changed {
                if let Err(err) = store.save_runs(&task.id, &runs) {
                    eprintln!("[scheduled-tasks] reconcile runs failed: {err}");
                }
            }
        }
        Ok(Self {
            store,
            tasks: Mutex::new(tasks),
            runs_lock: Mutex::new(()),
            wake: tokio::sync::Notify::new(),
            active_runs: Mutex::new(HashMap::new()),
            file_watchers: Default::default(),
        })
    }

    pub fn list(&self) -> Vec<ScheduledTask> {
        let mut tasks = self.lock_tasks().clone();
        tasks.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        tasks
    }

    pub fn get(&self, id: &str) -> Result<ScheduledTask, String> {
        self.lock_tasks()
            .iter()
            .find(|task| task.id == id)
            .cloned()
            .ok_or_else(|| "定时任务不存在".to_string())
    }

    /// Publish only after the candidate snapshot is durable. Keep the lock across
    /// both steps so concurrent edits and the scheduler see one committed value.
    /// Invalidating edits cancel waiters inside the same lock as the durable commit.
    fn mutate_tasks<T>(
        &self,
        invalidate: Option<&str>,
        mutate: impl FnOnce(&mut Vec<ScheduledTask>) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut current = self.lock_tasks();
        let mut candidate = current.clone();
        let result = mutate(&mut candidate)?;
        self.store.save_tasks(&candidate)?;
        *current = candidate;
        if let Some(id) = invalidate {
            self.cancel_waiters(id);
        }
        Ok(result)
    }

    fn rebind_targets(&self, from: &str, to: &str, now: i64) -> Result<Vec<String>, String> {
        let mut current = self.lock_tasks();
        if from == to || !current.iter().any(|task| task.conversation_id == from) {
            return Ok(Vec::new());
        }
        let mut candidate = current.clone();
        let mut rebound = Vec::new();
        for task in candidate
            .iter_mut()
            .filter(|task| task.conversation_id == from)
        {
            task.conversation_id = to.to_string();
            task.updated_at = now;
            task.revision = task.revision.wrapping_add(1);
            task.last_error = None;
            rebound.push(task.id.clone());
        }
        self.store.save_tasks(&candidate)?;
        *current = candidate;
        for id in &rebound {
            self.cancel_waiters(id);
        }
        Ok(rebound)
    }

    /// Creates (no id) or fully replaces a task bound to an existing
    /// conversation. Run history and counters survive edits. A
    /// `NewConversation` target must first be resolved by [`save_task`].
    pub fn save(
        &self,
        input: ScheduledTaskInput,
        source: TaskSource,
        now: i64,
    ) -> Result<ScheduledTask, String> {
        self.save_checked(input, source, now, None)
    }

    fn save_checked(
        &self,
        input: ScheduledTaskInput,
        source: TaskSource,
        now: i64,
        expected: Option<&ScheduledTask>,
    ) -> Result<ScheduledTask, String> {
        let TaskTarget::Conversation { conversation_id } = &input.target else {
            return Err("新对话需要先创建再绑定".into());
        };
        let conversation_id = conversation_id.trim().to_string();
        if conversation_id.is_empty() {
            return Err("请选择要发送到的对话".into());
        }
        let ValidInput {
            name,
            prompt,
            schedule,
            enabled,
            next_run_at,
            missed_run_grace_minutes,
            precheck,
        } = validate_input(&input, now)?;

        let provider_id_override = clean_selection(input.provider_id_override.as_deref());
        let model_override = clean_selection(input.model_override.as_deref());
        let thinking_level_override = input
            .thinking_level_override
            .as_deref()
            .and_then(types::normalize_thinking_override);
        let task = self.mutate_tasks(input.id.as_deref().map(str::trim), |tasks| {
            let task = match input
                .id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                Some(id) => {
                    let existing = tasks
                        .iter_mut()
                        .find(|task| task.id == id)
                        .ok_or("定时任务不存在")?;
                    if let Some(expected) = expected {
                        if existing.conversation_id != expected.conversation_id {
                            return Err(TASK_NOT_BOUND.into());
                        }
                        if existing.revision != expected.revision {
                            return Err("定时任务已修改，请重新读取后再试".into());
                        }
                    }
                    existing.name = name;
                    existing.prompt = prompt;
                    existing.schedule = schedule;
                    existing.conversation_id = conversation_id;
                    existing.enabled = enabled;
                    existing.status = TaskStatus::Active;
                    existing.next_run_at = next_run_at;
                    existing.last_error = None;
                    if let Some(grace) = missed_run_grace_minutes {
                        existing.missed_run_grace_minutes = grace;
                    }
                    existing.precheck = precheck;
                    existing.provider_id_override = provider_id_override;
                    existing.model_override = model_override;
                    existing.thinking_level_override = thinking_level_override;
                    if let Some(silent) = input.silent_on_no_change {
                        existing.silent_on_no_change = silent;
                    }
                    existing.updated_at = now;
                    existing.revision = existing.revision.wrapping_add(1);
                    existing.clone()
                }
                None => {
                    let task = ScheduledTask {
                        id: format!("sched_{}", Uuid::new_v4()),
                        name,
                        prompt,
                        schedule,
                        conversation_id,
                        enabled,
                        status: TaskStatus::Active,
                        next_run_at,
                        last_run_at: None,
                        last_run_status: None,
                        run_count: 0,
                        last_error: None,
                        missed_run_grace_minutes: missed_run_grace_minutes
                            .unwrap_or(DEFAULT_NEW_GRACE_MINUTES),
                        precheck,
                        provider_id_override,
                        model_override,
                        thinking_level_override,
                        silent_on_no_change: input.silent_on_no_change.unwrap_or_default(),
                        usage_summary: TaskUsageSummary::default(),
                        source,
                        created_at: now,
                        updated_at: now,
                        revision: 0,
                    };
                    tasks.push(task.clone());
                    task
                }
            };
            Ok(task)
        })?;
        self.wake.notify_one();
        Ok(task)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        self.delete_checked(id, None).map(|_| ())
    }

    fn delete_checked(
        &self,
        id: &str,
        conversation_id: Option<&str>,
    ) -> Result<ScheduledTask, String> {
        let removed = self.mutate_tasks(Some(id), |tasks| {
            let index = tasks
                .iter()
                .position(|task| {
                    task.id == id
                        && conversation_id.is_none_or(|owner| owner == task.conversation_id)
                })
                .ok_or(if conversation_id.is_some() {
                    TASK_NOT_BOUND
                } else {
                    "定时任务不存在"
                })?;
            Ok(tasks.remove(index))
        })?;
        let _runs = self.lock_runs();
        self.store.delete_runs(id);
        self.wake.notify_one();
        Ok(removed)
    }

    /// Re-enabling reschedules from now so a paused task never fires a stale slot.
    pub fn set_enabled(&self, id: &str, enabled: bool, now: i64) -> Result<ScheduledTask, String> {
        let task = self.mutate_tasks(Some(id), |tasks| {
            let task = tasks
                .iter_mut()
                .find(|task| task.id == id)
                .ok_or("定时任务不存在")?;
            if enabled && !task.enabled {
                let next = rule::next_after(&task.schedule, now)?;
                if next.is_none() && !task.schedule.is_event_driven() {
                    return Err("计划时间已过，请编辑任务选择新的时间".into());
                }
                task.status = TaskStatus::Active;
                task.next_run_at = next;
            }
            task.enabled = enabled;
            task.revision = task.revision.wrapping_add(1);
            task.updated_at = now;
            Ok(task.clone())
        })?;
        self.wake.notify_one();
        Ok(task)
    }

    pub fn runs(&self, task_id: &str) -> Result<Vec<TaskRun>, String> {
        let _runs = self.lock_runs();
        self.store.load_runs(task_id)
    }

    pub(crate) fn runs_for_conversations(
        &self,
        conversations: &std::collections::HashSet<String>,
    ) -> Result<Vec<TaskRun>, String> {
        let tasks = self.lock_tasks();
        let _runs = self.lock_runs();
        let mut result = Vec::new();
        for task in tasks.iter() {
            for mut run in self.store.load_runs(&task.id)? {
                // Older run records omitted the binding until delivery.
                let bound = run
                    .conversation_id
                    .get_or_insert_with(|| task.conversation_id.clone());
                if conversations.contains(bound.as_str()) {
                    result.push(run);
                }
            }
        }
        Ok(result)
    }

    pub fn delete_run(&self, task_id: &str, run_id: &str) -> Result<(), String> {
        let mut tasks = self.lock_tasks();
        let _runs = self.lock_runs();
        let mut runs = self.store.load_runs(task_id)?;
        let index = runs
            .iter()
            .position(|run| run.id == run_id)
            .ok_or("运行记录不存在")?;
        if !runs[index].status.is_terminal() {
            return Err("排队或运行中的记录不能删除".into());
        }
        runs.remove(index);
        self.store.save_runs(task_id, &runs)?;
        if let Some(task) = tasks.iter_mut().find(|task| task.id == task_id) {
            task.usage_summary = summarize_runs_usage(&runs);
            if let Err(err) = self.store.save_tasks(&tasks) {
                eprintln!("[scheduled-tasks] save usage summary after delete_run failed: {err}");
            }
        }
        Ok(())
    }

    pub fn runs_dashboard(
        &self,
        limit: usize,
        now: i64,
    ) -> Result<ScheduledTasksRunsDashboard, String> {
        let tasks = self.lock_tasks().clone();
        let active: Vec<TaskRun> = self
            .lock_active()
            .values()
            .map(|entry| entry.run.clone())
            .collect();
        let _runs = self.lock_runs();
        let since_24h = now - 24 * 3600;
        let since_7d = now - 7 * 24 * 3600;
        let mut counts = RunsDashboardCounts::default();
        let mut entries = Vec::new();
        for task in &tasks {
            let mut task_runs = self.store.load_runs(&task.id)?;
            for live in active.iter().filter(|run| run.task_id == task.id) {
                if !task_runs.iter().any(|existing| existing.id == live.id) {
                    task_runs.push(live.clone());
                }
            }
            for run in task_runs {
                let ts = run.listed_at();
                if ts >= since_7d {
                    match run.status {
                        RunStatus::Succeeded => {
                            counts.successful_7d += 1;
                            if ts >= since_24h {
                                counts.successful_24h += 1;
                            }
                        }
                        RunStatus::Failed => {
                            counts.failed_7d += 1;
                            if ts >= since_24h {
                                counts.failed_24h += 1;
                            }
                        }
                        RunStatus::Skipped => {
                            counts.skipped_7d += 1;
                            if ts >= since_24h {
                                counts.skipped_24h += 1;
                            }
                        }
                        RunStatus::Queued | RunStatus::Running | RunStatus::Interrupted => {}
                    }
                }
                entries.push(DashboardRunEntry {
                    run,
                    task_name: task.name.clone(),
                    task_enabled: task.enabled,
                });
            }
        }
        entries.sort_by(|a, b| {
            b.run
                .listed_at()
                .cmp(&a.run.listed_at())
                .then_with(|| b.run.created_at.cmp(&a.run.created_at))
        });
        entries.truncate(limit.clamp(1, 500));
        Ok(ScheduledTasksRunsDashboard {
            counts,
            runs: entries,
        })
    }

    /// Takes every due task, advances its schedule and returns what to send.
    /// Fires later than the task's grace window are recorded as skipped instead.
    pub(crate) fn claim_due(&self, now: i64) -> (Vec<Fire>, Vec<TaskRun>) {
        let mut fires = Vec::new();
        let mut missed = Vec::new();
        let mut current = self.lock_tasks();
        let mut tasks = current.clone();
        let mut changed = false;
        for task in tasks.iter_mut() {
            let Some(due) = task.next_run_at.filter(|due| *due <= now) else {
                continue;
            };
            if !task.enabled || task.status != TaskStatus::Active {
                continue;
            }
            changed = true;
            match rule::next_after(&task.schedule, now) {
                Ok(Some(next)) => task.next_run_at = Some(next),
                Ok(None) => {
                    task.next_run_at = None;
                    task.status = TaskStatus::Completed;
                }
                Err(err) => {
                    task.next_run_at = None;
                    task.enabled = false;
                    task.last_error = Some(err);
                    continue;
                }
            }
            task.updated_at = now;
            let grace_secs = if task.missed_run_grace_minutes == 0 {
                ZERO_GRACE_JITTER_SECS
            } else {
                i64::from(task.missed_run_grace_minutes) * 60
            };
            if now - due > grace_secs {
                task.last_run_status = Some(RunStatus::Skipped);
                missed.push(TaskRun {
                    id: new_run_id(),
                    task_id: task.id.clone(),
                    trigger: RunTrigger::Schedule,
                    scheduled_at: Some(due),
                    status: RunStatus::Skipped,
                    skip_kind: Some(TaskSkipKind::Missed),
                    conversation_id: Some(task.conversation_id.clone()),
                    user_message_id: None,
                    assistant_message_id: None,
                    output_snapshot: None,
                    output_truncated: false,
                    precheck_result: None,
                    usage: None,
                    occurrence_count: 1,
                    last_occurrence_at: None,
                    error: Some(MISSED_REASON.into()),
                    created_at: now,
                    started_at: None,
                    finished_at: Some(now),
                });
            } else {
                fires.push(Fire {
                    task: task.clone(),
                    scheduled_at: due,
                });
            }
        }
        if changed {
            if let Err(err) = self.store.save_tasks(&tasks) {
                eprintln!("[scheduled-tasks] save after claim failed: {err}");
                return (Vec::new(), Vec::new());
            }
        }
        *current = tasks;
        drop(current);
        let mut recorded_missed = Vec::with_capacity(missed.len());
        for run in missed {
            if let Some(saved) = self.record_run(&run) {
                recorded_missed.push(saved);
            }
        }
        (fires, recorded_missed)
    }

    fn next_wake(&self) -> Option<i64> {
        self.lock_tasks()
            .iter()
            .filter(|task| task.enabled && task.status == TaskStatus::Active)
            .filter_map(|task| task.next_run_at)
            .min()
    }

    /// Lock order: tasks -> active runs -> run files. No lock crosses an await.
    pub fn snapshot(&self) -> ScheduledTasksSnapshot {
        let tasks = self.lock_tasks();
        let active = self.lock_active();
        let live_runs = active
            .values()
            .filter(|entry| tasks.iter().any(|task| task.id == entry.run.task_id))
            .map(|entry| entry.run.clone())
            .collect();
        let mut tasks = tasks.clone();
        tasks.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        ScheduledTasksSnapshot { tasks, live_runs }
    }

    fn persist_run(&self, run: &TaskRun) -> Result<TaskRun, String> {
        let _runs = self.lock_runs();
        self.store.upsert_run(run)
    }

    fn record_run(&self, run: &TaskRun) -> Option<TaskRun> {
        let tasks = self.lock_tasks();
        if !tasks.iter().any(|task| task.id == run.task_id) {
            return None;
        }
        match self.persist_run(run) {
            Ok(saved) => Some(saved),
            Err(err) => {
                eprintln!("[scheduled-tasks] save run failed: {err}");
                None
            }
        }
    }

    pub fn record_filter_skip(
        &self,
        task: &ScheduledTask,
        trigger: RunTrigger,
        reason: String,
        now: i64,
    ) -> Option<TaskRun> {
        let mut tasks = self.lock_tasks();
        let latest = tasks.iter_mut().find(|t| t.id == task.id)?;
        if !same_execution(latest, task) || !latest.enabled {
            return None;
        }
        let run = TaskRun {
            id: new_run_id(),
            task_id: task.id.clone(),
            trigger,
            scheduled_at: None,
            status: RunStatus::Skipped,
            skip_kind: Some(TaskSkipKind::Filter),
            conversation_id: Some(task.conversation_id.clone()),
            user_message_id: None,
            assistant_message_id: None,
            output_snapshot: None,
            output_truncated: false,
            precheck_result: None,
            usage: None,
            occurrence_count: 1,
            last_occurrence_at: None,
            error: Some(reason),
            created_at: now,
            started_at: None,
            finished_at: Some(now),
        };
        let saved = self.persist_run(&run).ok()?;
        if latest.last_run_status != Some(RunStatus::Skipped) {
            latest.last_run_status = Some(RunStatus::Skipped);
            let _ = self.store.save_tasks(&tasks);
        }
        Some(saved)
    }

    fn queue_run(
        &self,
        task: &ScheduledTask,
        trigger: RunTrigger,
        scheduled_at: Option<i64>,
        now: i64,
    ) -> Result<(TaskRun, Option<tokio::sync::watch::Receiver<bool>>), String> {
        let mut tasks = self.lock_tasks();
        let latest = tasks
            .iter_mut()
            .find(|latest| latest.id == task.id)
            .ok_or("定时任务不存在")?;
        if !same_execution(latest, task) || (trigger != RunTrigger::Manual && !latest.enabled) {
            return Err(CANCELLED_REASON.into());
        }
        let mut active = self.lock_active();
        let duplicate = active
            .values()
            .any(|entry| entry.run.task_id == task.id && entry.run.status == RunStatus::Queued);
        let run = TaskRun {
            id: new_run_id(),
            task_id: task.id.clone(),
            trigger,
            scheduled_at,
            status: if duplicate {
                RunStatus::Skipped
            } else {
                RunStatus::Queued
            },
            skip_kind: duplicate.then_some(TaskSkipKind::DuplicateQueued),
            conversation_id: Some(task.conversation_id.clone()),
            user_message_id: None,
            assistant_message_id: None,
            output_snapshot: None,
            output_truncated: false,
            precheck_result: None,
            usage: None,
            occurrence_count: 1,
            last_occurrence_at: None,
            error: duplicate.then(|| STILL_QUEUED_REASON.into()),
            created_at: now,
            started_at: None,
            finished_at: duplicate.then_some(now),
        };
        let persisted = self.persist_run(&run)?;
        if duplicate {
            return Ok((persisted, None));
        }
        latest.run_count += 1;
        latest.last_run_at = Some(now);
        if let Err(err) = self.store.save_tasks(&tasks) {
            eprintln!("[scheduled-tasks] save after fire failed: {err}");
        }
        let (cancel, receiver) = tokio::sync::watch::channel(false);
        active.insert(
            persisted.id.clone(),
            ActiveRun {
                run: persisted.clone(),
                cancel,
                sending: false,
                reply_active: false,
            },
        );
        Ok((persisted, Some(receiver)))
    }

    /// Called only after Chat has atomically reserved the idle conversation.
    fn begin_send(
        &self,
        task: &ScheduledTask,
        run_id: &str,
        target_bot: Option<(&crate::bots::Bots, &str)>,
    ) -> bool {
        let tasks = self.lock_tasks();
        if !tasks
            .iter()
            .any(|latest| latest.id == task.id && same_execution(latest, task))
        {
            return false;
        }
        let mut active = self.lock_active();
        let Some(entry) = active.get_mut(run_id) else {
            return false;
        };
        if entry.run.trigger != RunTrigger::Manual && target_bot_paused(target_bot) {
            return false;
        }
        entry.sending = true;
        entry.reply_active = true;
        true
    }

    fn end_send(&self, run_id: &str) {
        if let Some(entry) = self.lock_active().get_mut(run_id) {
            entry.reply_active = false;
        }
    }

    fn mark_running(&self, run_id: &str, now: i64) -> Option<TaskRun> {
        let tasks = self.lock_tasks();
        let mut active = self.lock_active();
        let entry = active.get_mut(run_id)?;
        entry.run.status = RunStatus::Running;
        entry.run.started_at = Some(now);
        if !tasks.iter().any(|task| task.id == entry.run.task_id) {
            return None;
        }
        if let Err(err) = self.persist_run(&entry.run) {
            eprintln!("[scheduled-tasks] save running state failed: {err}");
        }
        Some(entry.run.clone())
    }

    fn finish_run(
        &self,
        task: &ScheduledTask,
        run_id: &str,
        status: RunStatus,
        error: Option<String>,
        disable: bool,
        now: i64,
        details: RunFinishDetails,
    ) -> Option<TaskRun> {
        let mut tasks = self.lock_tasks();
        let mut active = self.lock_active();
        let mut run = active.remove(run_id)?.run;
        drop(active);
        run.status = status;
        run.skip_kind = details.skip_kind;
        run.precheck_result = details.precheck_result;
        run.user_message_id = details.user_message_id;
        run.assistant_message_id = details.assistant_message_id;
        run.output_snapshot = details.output_snapshot;
        run.output_truncated = details.output_truncated;
        run.usage = details.usage;
        run.error = error.clone();
        run.finished_at = Some(now);
        let latest = tasks.iter_mut().find(|latest| latest.id == task.id)?;
        let saved_run = match self.persist_run(&run) {
            Ok(saved) => saved,
            Err(err) => {
                eprintln!("[scheduled-tasks] save outcome failed: {err}");
                run
            }
        };
        if same_execution(latest, task) {
            latest.last_run_status = Some(status);
            if let Ok(all_runs) = self.runs_unchecked(&task.id) {
                latest.usage_summary = summarize_runs_usage(&all_runs);
            }
            // A reply from an old definition must not clear errors or disable its replacement.
            if status != RunStatus::Skipped {
                latest.last_error = error;
                if disable {
                    latest.enabled = false;
                    latest.revision = latest.revision.wrapping_add(1);
                }
            }
            if let Err(err) = self.store.save_tasks(&tasks) {
                eprintln!("[scheduled-tasks] save task outcome failed: {err}");
            }
            if status != RunStatus::Skipped && disable {
                self.cancel_waiters(&task.id);
            }
        }
        Some(saved_run)
    }

    fn runs_unchecked(&self, task_id: &str) -> Result<Vec<TaskRun>, String> {
        let _runs = self.lock_runs();
        self.store.load_runs(task_id)
    }

    /// Cancels a queued/prechecking run directly, or returns the active conversation id
    /// so the caller can interrupt the live reply stream.
    fn prepare_cancel_run(
        &self,
        task_id: &str,
        run_id: &str,
        now: i64,
    ) -> Result<CancelRunAction, String> {
        {
            let mut active = self.lock_active();
            if let Some(entry) = active.get(run_id) {
                if entry.run.task_id != task_id {
                    return Err("运行记录不属于该任务".into());
                }
                if entry.sending {
                    let conversation_id = entry
                        .run
                        .conversation_id
                        .clone()
                        .ok_or("运行记录缺少目标对话")?;
                    return Ok(CancelRunAction::InterruptConversation(conversation_id));
                }
                let mut entry = active.remove(run_id).unwrap();
                entry.cancel.send_replace(true);
                entry.run.status = RunStatus::Skipped;
                entry.run.skip_kind = Some(TaskSkipKind::Cancelled);
                entry.run.error = Some(MANUAL_CANCELLED_REASON.into());
                entry.run.finished_at = Some(now);
                let saved = self.persist_run(&entry.run)?;
                return Ok(CancelRunAction::Cancelled(saved));
            }
        }
        // Fallback for a persisted run stuck in a non-terminal state.
        let _runs = self.lock_runs();
        let mut runs = self.store.load_runs(task_id)?;
        let Some(run) = runs.iter_mut().find(|run| run.id == run_id) else {
            return Err("运行记录不存在".into());
        };
        if run.status.is_terminal() {
            return Err("该次运行已结束".into());
        }
        run.status = RunStatus::Interrupted;
        run.error = Some(MANUAL_CANCELLED_REASON.into());
        run.finished_at = Some(now);
        let updated = run.clone();
        self.store.save_runs(task_id, &runs)?;
        Ok(CancelRunAction::Cancelled(updated))
    }

    /// Caller holds the task-definition lock after a successful edit commit.
    fn cancel_waiters(&self, task_id: &str) {
        self.lock_active().retain(|_, entry| {
            if entry.run.task_id != task_id || entry.sending {
                return true;
            }
            entry.cancel.send_replace(true);
            entry.run.status = RunStatus::Skipped;
            entry.run.skip_kind = Some(TaskSkipKind::Cancelled);
            entry.run.error = Some(CANCELLED_REASON.into());
            entry.run.finished_at = Some(now_secs());
            if let Err(err) = self.persist_run(&entry.run) {
                eprintln!("[scheduled-tasks] save cancellation failed: {err}");
            }
            false
        });
    }

    /// Only actual scheduled sends/replies suppress recursive task mutations.
    pub fn is_scheduled_conversation_busy(&self, conversation_id: &str) -> bool {
        self.lock_active().values().any(|entry| {
            entry.reply_active && entry.run.conversation_id.as_deref() == Some(conversation_id)
        })
    }

    fn lock_tasks(&self) -> std::sync::MutexGuard<'_, Vec<ScheduledTask>> {
        self.tasks.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn lock_runs(&self) -> std::sync::MutexGuard<'_, ()> {
        self.runs_lock.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn lock_active(&self) -> std::sync::MutexGuard<'_, HashMap<String, ActiveRun>> {
        self.active_runs
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }
}

pub fn service<R: Runtime>(app: &AppHandle<R>) -> tauri::State<'_, ScheduledTasks> {
    app.state::<ScheduledTasks>()
}

/// Deletes all scheduled tasks bound to any conversation in `conv_ids` (used when deleting a Bot).
pub fn delete_tasks_for_conversations(
    app: &AppHandle,
    conv_ids: &std::collections::HashSet<String>,
) {
    if conv_ids.is_empty() {
        return;
    }
    let Some(svc) = app.try_state::<ScheduledTasks>() else {
        return;
    };
    let matching_ids: Vec<String> = svc
        .list()
        .into_iter()
        .filter(|task| conv_ids.contains(&task.conversation_id))
        .map(|task| task.id)
        .collect();
    for id in matching_ids {
        if svc.delete(&id).is_ok() {
            emit_changed(app, &id, None);
        }
    }
}

pub fn now_secs() -> i64 {
    chrono::Local::now().timestamp()
}

fn new_run_id() -> String {
    format!("run_{}", Uuid::new_v4())
}

#[derive(Default)]
struct RunFinishDetails {
    skip_kind: Option<TaskSkipKind>,
    precheck_result: Option<PrecheckResult>,
    user_message_id: Option<String>,
    assistant_message_id: Option<String>,
    output_snapshot: Option<String>,
    output_truncated: bool,
    usage: Option<TaskRunUsage>,
}

enum CancelRunAction {
    Cancelled(TaskRun),
    InterruptConversation(String),
}

fn summarize_runs_usage(runs: &[TaskRun]) -> TaskUsageSummary {
    let mut summary = TaskUsageSummary::default();
    for run in runs {
        let Some(usage) = run.usage.as_ref() else {
            continue;
        };
        let tokens = usage.total_tokens.or_else(|| {
            usage
                .input_tokens
                .zip(usage.output_tokens)
                .map(|(a, b)| a.saturating_add(b))
        });
        if let Some(tokens) = tokens {
            summary.known_runs += 1;
            summary.total_tokens = summary.total_tokens.saturating_add(tokens);
        } else if usage.cost_usd.is_some() {
            summary.known_runs += 1;
        }
        if let Some(cost) = usage
            .cost_usd
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
        {
            summary.priced_runs += 1;
            summary.cost_usd += cost;
        }
    }
    summary
}

fn clean_selection(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

struct ValidInput {
    name: String,
    prompt: String,
    schedule: ScheduleRule,
    enabled: bool,
    next_run_at: Option<i64>,
    missed_run_grace_minutes: Option<u32>,
    precheck: Option<TaskPrecheck>,
}

/// Everything about a task except its conversation; checked before a new
/// conversation is created so a bad schedule never leaves an orphan behind.
fn validate_input(input: &ScheduledTaskInput, now: i64) -> Result<ValidInput, String> {
    let prompt = input.prompt.trim().to_string();
    if prompt.is_empty() {
        return Err("提示词不能为空".into());
    }
    let name = match input.name.trim() {
        "" => prompt.chars().take(24).collect(),
        name => name.to_string(),
    };
    let schedule = normalize_schedule(input.schedule.clone(), now)?;
    let enabled = input.enabled.unwrap_or(true);
    let next_run_at = rule::next_after(&schedule, now)?;
    if next_run_at.is_none() && enabled && !schedule.is_event_driven() {
        return Err("计划时间已过，请选择将来的时间".into());
    }
    if let Some(grace) = input.missed_run_grace_minutes {
        if grace > MAX_GRACE_MINUTES {
            return Err(format!("漏跑宽限期不能超过 {MAX_GRACE_MINUTES} 分钟"));
        }
    }
    let precheck = input.precheck.as_ref().and_then(|spec| {
        let command = spec.command.trim().to_string();
        if command.is_empty() {
            None
        } else {
            Some(TaskPrecheck {
                command,
                timeout_seconds: if spec.timeout_seconds == 0 {
                    DEFAULT_PRECHECK_TIMEOUT_SECS
                } else {
                    spec.timeout_seconds.clamp(1, MAX_PRECHECK_TIMEOUT_SECS)
                },
            })
        }
    });
    Ok(ValidInput {
        name,
        prompt,
        schedule,
        enabled,
        next_run_at,
        missed_run_grace_minutes: input.missed_run_grace_minutes,
        precheck,
    })
}

/// Editor/command entry: resolves the target to one concrete conversation
/// (creating it for `NewConversation`), then saves the task bound to it.
pub async fn save_task(
    app: &AppHandle,
    mut input: ScheduledTaskInput,
    source: TaskSource,
) -> Result<ScheduledTask, String> {
    let now = now_secs();
    let valid = validate_input(&input, now)?;
    let conversation_id = match &input.target {
        TaskTarget::NewConversation {
            agent_runtime,
            provider_id,
            model,
            project_id,
            thinking_level,
        } => {
            let (provider_id, model) = (
                clean_selection(provider_id.as_deref()),
                clean_selection(model.as_deref()),
            );
            if provider_id.is_some() != model.is_some() {
                return Err("模型需要同时指定服务商和模型".into());
            }
            let thinking_level = clean_selection(thinking_level.as_deref());
            if thinking_level
                .as_deref()
                .is_some_and(|level| !matches!(level, "off" | "low" | "medium" | "high"))
            {
                return Err("思考等级无效".into());
            }
            use crate::chat::commands::catalog::{
                create_chat_conversation_configured, ConversationLaunch,
            };
            use crate::chat::types::{AgentRuntimeConfig, AgentRuntimeKind};
            let runtime = agent_runtime
                .clone()
                .or_else(|| provider_id.as_ref().map(|_| AgentRuntimeConfig::default()));
            if let Some(runtime) = runtime
                .as_ref()
                .filter(|r| r.kind == AgentRuntimeKind::External)
            {
                if provider_id.is_some() || thinking_level.is_some() {
                    return Err("外部 CLI 的模型和思考等级应在代理配置中指定".into());
                }
                let id = runtime.external_agent_id.as_deref().unwrap_or_default();
                let def = crate::external_agents::registry::get_agent_def(id)
                    .ok_or_else(|| format!("未知外部 CLI：{id}"))?;
                if !crate::external_agents::spawn::external_agent_available(def, false).await {
                    return Err(format!("{} 已停用、未安装或不可用", def.name));
                }
            }
            create_chat_conversation_configured(
                app,
                app.state::<crate::state::AppState>().inner(),
                provider_id,
                model,
                None,
                clean_selection(project_id.as_deref()),
                None,
                None,
                false,
                Some(ConversationLaunch {
                    id: format!("conv_{}", Uuid::new_v4()),
                    title: valid.name.clone(),
                    runtime,
                    thinking_level,
                    cwd: None,
                    worktree: None,
                    bot_id: None,
                }),
            )
            .await?
            .id
        }
        TaskTarget::Conversation { conversation_id } => {
            let conversation_id = conversation_id.trim().to_string();
            if crate::chat::storage::load_conversation(app, &conversation_id).is_err() {
                return Err("选择的对话不存在".into());
            }
            conversation_id
        }
    };
    input.target = TaskTarget::Conversation { conversation_id };
    service(app).save(input, source, now)
}

/// Rekey task targets without changing their schedule or pause state.
pub(crate) fn rebind_conversation_targets<R: Runtime>(
    app: &AppHandle<R>,
    from: &str,
    to: &str,
) -> Result<(), String> {
    let svc = service(app);
    let rebound = svc.rebind_targets(from, to, now_secs())?;
    if !rebound.is_empty() {
        for id in rebound {
            emit_changed(app, &id, None);
        }
        svc.wake.notify_one();
    }
    Ok(())
}

fn normalize_schedule(schedule: ScheduleRule, now: i64) -> Result<ScheduleRule, String> {
    rule::validate(&schedule)?;
    Ok(match schedule {
        ScheduleRule::Interval { minutes, anchor_at } => ScheduleRule::Interval {
            minutes,
            anchor_at: Some(anchor_at.unwrap_or(now + i64::from(minutes) * 60)),
        },
        ScheduleRule::Weekly {
            mut weekdays,
            hour,
            minute,
        } => {
            weekdays.sort_unstable();
            weekdays.dedup();
            ScheduleRule::Weekly {
                weekdays,
                hour,
                minute,
            }
        }
        ScheduleRule::Monthly {
            mut days,
            hour,
            minute,
        } => {
            days.sort_unstable();
            days.dedup();
            ScheduleRule::Monthly { days, hour, minute }
        }
        ScheduleRule::Cron { expr } => ScheduleRule::Cron {
            expr: expr.split_whitespace().collect::<Vec<_>>().join(" "),
        },
        ScheduleRule::Webhook { filters } => ScheduleRule::Webhook {
            filters: filters
                .into_iter()
                .map(|mut f| {
                    f.source = f.source.trim().to_string();
                    f
                })
                .collect(),
        },
        ScheduleRule::FileWatch {
            path,
            patterns,
            debounce_seconds,
            recursive,
        } => {
            let mut normalized_patterns = Vec::with_capacity(patterns.len());
            for pat in patterns {
                let trimmed = pat.trim().to_string();
                if !trimmed.is_empty() && !normalized_patterns.contains(&trimmed) {
                    normalized_patterns.push(trimmed);
                }
            }
            ScheduleRule::FileWatch {
                path: path.trim().to_string(),
                patterns: normalized_patterns,
                debounce_seconds,
                recursive,
            }
        }
        other => other,
    })
}

pub fn preview(schedule: &ScheduleRule) -> Result<Vec<i64>, String> {
    let now = now_secs();
    let schedule = normalize_schedule(schedule.clone(), now)?;
    rule::preview(&schedule, now, 5)
}

fn emit_changed<R: Runtime>(app: &AppHandle<R>, task_id: &str, run: Option<&TaskRun>) {
    let _ = app.emit(
        CHANGED_EVENT,
        serde_json::json!({ "taskId": task_id, "run": run }),
    );
}

/// Scheduler loop: sleeps until the earliest next run (at most a minute, so
/// wall-clock jumps after sleep are noticed), woken early by task edits.
pub fn spawn_scheduler(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let svc = service(&app);
            let notified = svc.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            svc.file_watchers.reconcile(&app, &svc.list());
            let now = now_secs();
            let (fires, missed) = svc.claim_due(now);
            for run in &missed {
                emit_changed(&app, &run.task_id, Some(run));
            }
            for fire in fires {
                if let Err(err) = start_run(
                    &app,
                    fire.task,
                    RunTrigger::Schedule,
                    Some(fire.scheduled_at),
                ) {
                    eprintln!("[scheduled-tasks] start run failed: {err}");
                }
            }
            let wait = svc
                .next_wake()
                .map(|next| (next - now).clamp(1, MAX_SLEEP_SECS))
                .unwrap_or(MAX_SLEEP_SECS);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait as u64)) => {}
                _ = notified => {}
            }
        }
    });
}

/// Records the run and executes it in the background. Returns the initial record.
pub fn start_run(
    app: &AppHandle,
    task: ScheduledTask,
    trigger: RunTrigger,
    scheduled_at: Option<i64>,
) -> Result<TaskRun, String> {
    start_run_with_prompt(app, task, trigger, scheduled_at, None)
}

/// Records a folded webhook pre-wake filter skip without waking any model.
pub fn record_webhook_filter_skip(app: &AppHandle, task: &ScheduledTask, reason: String) {
    if let Some(saved) =
        service(app).record_filter_skip(task, RunTrigger::Webhook, reason, now_secs())
    {
        emit_changed(app, &task.id, Some(&saved));
    }
}

/// Like [`start_run`], allowing a webhook trigger to supply a framed per-delivery prompt
/// without mutating the task's stored template.
pub fn start_run_with_prompt(
    app: &AppHandle,
    task: ScheduledTask,
    trigger: RunTrigger,
    scheduled_at: Option<i64>,
    prompt_override: Option<String>,
) -> Result<TaskRun, String> {
    let (run, receiver) = service(app).queue_run(&task, trigger, scheduled_at, now_secs())?;
    emit_changed(app, &task.id, Some(&run));
    let Some(receiver) = receiver else {
        return Ok(run);
    };
    let initial = run.clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let outcome = execute(&app, &task, trigger, &run.id, prompt_override, receiver).await;
        let (status, error, disable, details) = match outcome {
            ExecuteOutcome::Completed {
                no_change,
                user_message_id,
                assistant_message_id,
                output_snapshot,
                output_truncated,
                precheck_result,
                usage,
            } => (
                if no_change {
                    RunStatus::Skipped
                } else {
                    RunStatus::Succeeded
                },
                None,
                false,
                RunFinishDetails {
                    skip_kind: no_change.then_some(TaskSkipKind::NoChange),
                    precheck_result,
                    user_message_id: Some(user_message_id),
                    assistant_message_id,
                    output_snapshot,
                    output_truncated,
                    usage,
                },
            ),
            ExecuteOutcome::Interrupted { precheck_result } => (
                RunStatus::Interrupted,
                None,
                false,
                RunFinishDetails {
                    precheck_result,
                    ..Default::default()
                },
            ),
            ExecuteOutcome::Cancelled => (
                RunStatus::Skipped,
                Some(CANCELLED_REASON.into()),
                false,
                RunFinishDetails {
                    skip_kind: Some(TaskSkipKind::Cancelled),
                    ..Default::default()
                },
            ),
            ExecuteOutcome::SkippedPrecheck { result, reason } => (
                RunStatus::Skipped,
                Some(reason),
                false,
                RunFinishDetails {
                    skip_kind: Some(TaskSkipKind::Precheck),
                    precheck_result: Some(result),
                    ..Default::default()
                },
            ),
            ExecuteOutcome::Failed {
                message,
                disable,
                precheck_result,
            } => (
                RunStatus::Failed,
                Some(message),
                disable,
                RunFinishDetails {
                    precheck_result,
                    ..Default::default()
                },
            ),
        };
        if let Some(finished) =
            service(&app).finish_run(&task, &run.id, status, error, disable, now_secs(), details)
        {
            emit_changed(&app, &task.id, Some(&finished));
            crate::bots::items::on_schedule_settled(&app, &task, &finished);
        }
    });
    Ok(initial)
}

pub async fn cancel_run(
    app: &AppHandle,
    task_id: &str,
    run_id: &str,
) -> Result<Option<TaskRun>, String> {
    match service(app).prepare_cancel_run(task_id, run_id, now_secs())? {
        CancelRunAction::Cancelled(run) => {
            emit_changed(app, task_id, Some(&run));
            Ok(Some(run))
        }
        CancelRunAction::InterruptConversation(conversation_id) => {
            crate::chat::commands::interaction::cancel_stream(app, &conversation_id).await?;
            Ok(None)
        }
    }
}

enum ExecuteOutcome {
    Completed {
        no_change: bool,
        user_message_id: String,
        assistant_message_id: Option<String>,
        output_snapshot: Option<String>,
        output_truncated: bool,
        precheck_result: Option<PrecheckResult>,
        usage: Option<TaskRunUsage>,
    },
    Interrupted {
        precheck_result: Option<PrecheckResult>,
    },
    Cancelled,
    SkippedPrecheck {
        result: PrecheckResult,
        reason: String,
    },
    Failed {
        message: String,
        disable: bool,
        precheck_result: Option<PrecheckResult>,
    },
}

enum PrecheckStep {
    Passed(PrecheckResult),
    Skipped {
        result: PrecheckResult,
        reason: String,
    },
    Cancelled,
}

fn truncate_tail_chars(text: &str, max_chars: usize) -> (String, bool) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text.to_string(), false);
    }
    let tail: String = text.chars().skip(total - max_chars).collect();
    (tail, true)
}

fn truncate_head_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

fn resolve_precheck_cwd(app: &AppHandle, conversation_id: &str) -> PathBuf {
    if let Ok(conv) = crate::chat::storage::load_conversation(app, conversation_id) {
        if let Some(worktree) = conv.worktree.as_ref() {
            let path = PathBuf::from(&worktree.path);
            if path.is_dir() {
                return path;
            }
        }
        if let Some(bot_id) = conv.bot_id.as_deref() {
            if let Ok(home) = crate::bots::resolve_bot_home(app, bot_id) {
                if home.is_dir() {
                    return home;
                }
            }
        }
        if let Ok(Some(project)) = crate::chat::storage::resolve_conversation_project(app, &conv) {
            if let Some(root) = project.root_path.as_deref() {
                let path = PathBuf::from(root);
                if path.is_dir() {
                    return path;
                }
            }
        }
        if let Some(folder) = conv.folder.as_deref() {
            let path = PathBuf::from(folder);
            if path.is_dir() {
                return path;
            }
        }
    }
    let configured = app
        .state::<crate::state::AppState>()
        .settings_read()
        .chat_tools
        .native_tools
        .working_directory
        .clone();
    let configured_path = PathBuf::from(configured.trim());
    if !configured.trim().is_empty() && configured_path.is_dir() {
        return configured_path;
    }
    crate::native_tools::user_home_dir()
        .or_else(|_| std::env::current_dir().map_err(|e| e.to_string()))
        .unwrap_or_else(|_| PathBuf::from("."))
}

async fn run_precheck(
    app: &AppHandle,
    precheck: &TaskPrecheck,
    cwd: PathBuf,
    cancelled: &mut tokio::sync::watch::Receiver<bool>,
) -> PrecheckStep {
    if *cancelled.borrow() {
        return PrecheckStep::Cancelled;
    }
    let started = std::time::Instant::now();
    let timeout_ms = u64::from(precheck.timeout_seconds.clamp(1, MAX_PRECHECK_TIMEOUT_SECS)) * 1000;
    let state = app.state::<crate::state::AppState>();
    let outcome = tokio::select! {
        biased;
        _ = cancelled.wait_for(|value| *value) => return PrecheckStep::Cancelled,
        result = crate::native_tools::run_captured_command(
            &precheck.command,
            cwd,
            timeout_ms,
            Some(state.inner()),
        ) => result,
    };
    let duration_ms = started.elapsed().as_millis() as u64;
    match outcome {
        Ok(captured) => {
            let (stdout, stdout_truncated) =
                truncate_tail_chars(&captured.stdout, MAX_PRECHECK_OUTPUT_CHARS);
            let (stderr, stderr_truncated) =
                truncate_tail_chars(&captured.stderr, MAX_PRECHECK_OUTPUT_CHARS);
            let result = PrecheckResult {
                command: precheck.command.clone(),
                exit_code: Some(captured.exit_code),
                timed_out: false,
                duration_ms,
                stdout,
                stderr,
                stdout_truncated,
                stderr_truncated,
                error: None,
            };
            if captured.exit_code == 0 {
                PrecheckStep::Passed(result)
            } else {
                let reason = format!(
                    "前置预检未通过（退出码 {}），本次已跳过",
                    captured.exit_code
                );
                PrecheckStep::Skipped { result, reason }
            }
        }
        Err(err) => {
            let lowered = err.to_ascii_lowercase();
            let timed_out = lowered.contains("timed out") || err.contains("超时");
            let reason = if timed_out {
                format!(
                    "前置预检超时（超过 {} 秒），本次已跳过",
                    precheck.timeout_seconds
                )
            } else {
                format!("前置预检执行失败：{err}")
            };
            let result = PrecheckResult {
                command: precheck.command.clone(),
                exit_code: None,
                timed_out,
                duration_ms,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                error: Some(err),
            };
            PrecheckStep::Skipped { result, reason }
        }
    }
}

fn build_run_usage(
    app: &AppHandle,
    conversation_id: &str,
    assistant_message_id: Option<&str>,
    turn_started_at: i64,
    fallback: Option<crate::chat::model::ModelUsage>,
) -> Option<TaskRunUsage> {
    if let Some(state) = app.try_state::<crate::state::AppState>() {
        if let Some(summary) = crate::usage::summarize_conversation_turn(
            state.inner(),
            conversation_id,
            assistant_message_id,
            turn_started_at,
        ) {
            return Some(TaskRunUsage {
                input_tokens: summary.input_tokens,
                output_tokens: summary.output_tokens,
                total_tokens: summary.total_tokens,
                cost_usd: summary.cost_usd,
            });
        }
    }
    let usage = fallback?;
    let total_tokens = usage.total_tokens.or_else(|| {
        usage
            .input_tokens
            .zip(usage.output_tokens)
            .map(|(a, b)| a.saturating_add(b))
    });
    if usage.input_tokens.is_none() && usage.output_tokens.is_none() && total_tokens.is_none() {
        return None;
    }
    Some(TaskRunUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens,
        cost_usd: None,
    })
}

fn target_bot_paused(target: Option<(&crate::bots::Bots, &str)>) -> bool {
    target
        .and_then(|(bots, id)| bots.store.get_bot(id).ok())
        .is_some_and(|bot| bot.paused)
}

async fn execute(
    app: &AppHandle,
    task: &ScheduledTask,
    trigger: RunTrigger,
    run_id: &str,
    prompt_override: Option<String>,
    mut cancelled: tokio::sync::watch::Receiver<bool>,
) -> ExecuteOutcome {
    let bot_id = if trigger == RunTrigger::Manual {
        None
    } else {
        crate::chat::storage::load_conversation(app, &task.conversation_id)
            .ok()
            .and_then(|conv| conv.bot_id)
    };
    let bots = crate::bots::try_service(app);
    let target_bot = bots.as_deref().zip(bot_id.as_deref());
    if target_bot_paused(target_bot) {
        return ExecuteOutcome::Cancelled;
    }
    let mut precheck_result = None;
    if matches!(trigger, RunTrigger::Schedule | RunTrigger::FileWatch) {
        if let Some(precheck) = task.precheck.as_ref() {
            let cwd = resolve_precheck_cwd(app, &task.conversation_id);
            match run_precheck(app, precheck, cwd, &mut cancelled).await {
                PrecheckStep::Passed(result) => precheck_result = Some(result),
                PrecheckStep::Skipped { result, reason } => {
                    return ExecuteOutcome::SkippedPrecheck { result, reason };
                }
                PrecheckStep::Cancelled => return ExecuteOutcome::Cancelled,
            }
        }
    }
    let turn_started_at = now_secs();
    // The binding and prompt are always from the same claimed definition.
    let on_send_ready = || service(app).begin_send(task, run_id, target_bot);
    let on_user_message_saved = || {
        if let Some(running) = service(app).mark_running(run_id, now_secs()) {
            emit_changed(app, &task.id, Some(&running));
        }
    };
    let on_send_finished = || service(app).end_send(run_id);
    use crate::chat::commands::send::{
        send_user_message_when_idle, QueuedSendOutcome, ReplyOptions,
    };
    let mut prompt = prompt_override.unwrap_or_else(|| task.prompt.clone());
    if task.silent_on_no_change {
        prompt.push_str("\n\n[静默巡检模式：若经核查本次无实质新变化、无需打扰主人，请仅回复精确标记 NO_CHANGE，不要附带其他文字。]");
    }
    let outcome = send_user_message_when_idle(
        app,
        &task.conversation_id,
        prompt,
        ReplyOptions {
            provider_id: task.provider_id_override.as_deref(),
            model: task.model_override.as_deref(),
            thinking_level: task.thinking_level_override.as_deref(),
            silent_on_no_change: task.silent_on_no_change,
            ..Default::default()
        },
        cancelled,
        &on_send_ready,
        &on_user_message_saved,
        &on_send_finished,
    )
    .await;
    match outcome {
        Ok(QueuedSendOutcome::Sent {
            user_message_id,
            assistant_message_id,
            reply_text,
            no_change,
            usage,
        }) => {
            let trimmed = reply_text.trim();
            if !no_change
                && !trimmed.is_empty()
                && !crate::bots::connector::should_suppress_outbound_reply(trimmed)
            {
                if let Ok(conv) =
                    crate::chat::storage::load_conversation(app, &task.conversation_id)
                {
                    if let Some(bot_id) = conv.bot_id.as_deref() {
                        let preview: String = trimmed.chars().take(1800).collect();
                        crate::im::notify_proactive_for_bot(
                            app,
                            bot_id,
                            &format!("定时任务完成 · {}", task.name),
                            &preview,
                        );
                    }
                }
            }
            let (output_snapshot, output_truncated) = if no_change {
                (Some("NO_CHANGE".into()), false)
            } else if trimmed.is_empty() {
                (None, false)
            } else {
                let (text, truncated) = truncate_head_bytes(trimmed, MAX_OUTPUT_SNAPSHOT_BYTES);
                (Some(text), truncated)
            };
            let usage = build_run_usage(
                app,
                &task.conversation_id,
                assistant_message_id.as_deref(),
                turn_started_at,
                usage,
            );
            ExecuteOutcome::Completed {
                no_change,
                user_message_id,
                assistant_message_id,
                output_snapshot,
                output_truncated,
                precheck_result,
                usage,
            }
        }
        Ok(QueuedSendOutcome::Interrupted) => ExecuteOutcome::Interrupted { precheck_result },
        Ok(QueuedSendOutcome::Cancelled) => ExecuteOutcome::Cancelled,
        Err(message) => ExecuteOutcome::Failed {
            // A binding deleted during the idle wait must also disable the task.
            disable: crate::chat::storage::load_conversation(app, &task.conversation_id).is_err(),
            message,
            precheck_result,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service_in(dir: &std::path::Path) -> ScheduledTasks {
        ScheduledTasks::load(dir.to_path_buf()).unwrap()
    }

    fn input(schedule: ScheduleRule) -> ScheduledTaskInput {
        ScheduledTaskInput {
            id: None,
            name: "日报".into(),
            prompt: "总结今天的进展".into(),
            schedule,
            target: TaskTarget::Conversation {
                conversation_id: "conv_1".into(),
            },
            enabled: None,
            missed_run_grace_minutes: None,
            precheck: None,
            provider_id_override: None,
            model_override: None,
            thinking_level_override: None,
            silent_on_no_change: None,
        }
    }

    #[test]
    fn scheduled_turn_overrides_round_trip_and_legacy_tasks_default() {
        use serde_json::{json, Value};

        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let draft = json!({
            "name": "Overview",
            "prompt": "Check stock",
            "schedule": {"kind": "webhook"},
            "target": {"kind": "conversation", "conversationId": "conv_1"},
            "providerIdOverride": " low-cost ",
            "modelOverride": " gpt-5-mini ",
            "thinkingLevelOverride": "low",
            "silentOnNoChange": true
        });
        let saved = svc
            .save(
                serde_json::from_value(draft.clone()).unwrap(),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        drop(svc);
        let reopened = service_in(dir.path());
        let wire = serde_json::to_value(reopened.get(&saved.id).unwrap()).unwrap();
        assert_eq!(wire["providerIdOverride"], "low-cost");
        assert_eq!(wire["modelOverride"], "gpt-5-mini");
        assert_eq!(wire["thinkingLevelOverride"], "low");
        assert_eq!(wire["silentOnNoChange"], true);

        let mut legacy = wire;
        for key in [
            "providerIdOverride",
            "modelOverride",
            "thinkingLevelOverride",
            "silentOnNoChange",
        ] {
            legacy.as_object_mut().unwrap().remove(key);
        }
        let legacy: ScheduledTask = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy.provider_id_override, None);
        assert_eq!(legacy.model_override, None);
        assert_eq!(legacy.thinking_level_override, None);
        assert!(!legacy.silent_on_no_change);

        let mut edit = draft;
        edit["id"] = json!(saved.id);
        edit["providerIdOverride"] = Value::Null;
        edit["modelOverride"] = Value::Null;
        edit["thinkingLevelOverride"] = json!("unsupported");
        edit["silentOnNoChange"] = json!(false);
        let edited = reopened
            .save(
                serde_json::from_value(edit).unwrap(),
                TaskSource::User,
                1_001,
            )
            .unwrap();
        assert_eq!(edited.provider_id_override, None);
        assert_eq!(edited.model_override, None);
        assert_eq!(edited.thinking_level_override, None);
        assert!(!edited.silent_on_no_change);
    }

    #[test]
    fn consecutive_no_change_runs_keep_each_usage_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Once { at: 2_000 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        for (now, tokens) in [(1_100, 31), (1_300, 46)] {
            let (active, _cancel) = svc.queue_run(&task, RunTrigger::Manual, None, now).unwrap();
            assert!(svc.begin_send(&task, &active.id, None));
            svc.mark_running(&active.id, now).unwrap();
            let finished = svc
                .finish_run(
                    &task,
                    &active.id,
                    RunStatus::Skipped,
                    None,
                    false,
                    now + 1,
                    RunFinishDetails {
                        skip_kind: Some(TaskSkipKind::NoChange),
                        output_snapshot: Some("NO_CHANGE".into()),
                        usage: Some(TaskRunUsage {
                            total_tokens: Some(tokens),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(
                serde_json::to_value(finished).unwrap()["skipKind"],
                "noChange"
            );
        }
        drop(svc);
        let reopened = service_in(dir.path());
        let runs = reopened.runs(&task.id).unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs.iter().all(|run| run.status == RunStatus::Skipped
            && run.skip_kind == Some(TaskSkipKind::NoChange)
            && run.output_snapshot.as_deref() == Some("NO_CHANGE")));
        let summary = reopened.get(&task.id).unwrap().usage_summary;
        assert_eq!((summary.known_runs, summary.total_tokens), (2, 77));
    }

    #[cfg(windows)]
    #[test]
    fn scheduled_no_change_retracts_the_bound_turn_and_charges_the_override_model() {
        use crate::bots::{commands::bots_get_usage, types::BotCreateInput, Bots};
        use crate::chat::agent::loop_::tests::{test_provider, MockModelServer, MockResponse};
        use crate::chat::repository::repository;
        use crate::external_agents::run::regression_tests::{
            conversation, isolated_peer_test, run_peer, with_acp_peer,
        };
        use serde_json::{json, Value};

        if isolated_peer_test() {
            return;
        }
        with_acp_peer("complete", |app, directory| {
            let provider_server = MockModelServer::start(vec![MockResponse::Sse(vec![
                json!({"choices":[{"delta":{"content":"`NO_CHANGE`"},"finish_reason":"stop"}]}).to_string(),
                json!({"choices":[],"usage":{"prompt_tokens":17,"completion_tokens":4,"total_tokens":21}}).to_string(),
                "[DONE]".into(),
            ])]);
            let mut override_provider = test_provider(&provider_server.base_url);
            override_provider.id = "routine".into();
            let mut default_provider = test_provider("http://127.0.0.1:1/v1");
            default_provider.id = "interactive".into();
            app.state::<crate::state::AppState>()
                .update_settings_for_test(|settings| {
                    settings.providers = vec![default_provider, override_provider];
                    settings.chat_completion_notifications = false;
                });
            app.manage(Bots::load(directory.join("bots")).unwrap());
            app.manage(service_in(&directory.join("schedules")));
            let bot = crate::bots::service(app)
                .store
                .create_bot(BotCreateInput {
                    name: "Stock Watcher".into(),
                    ..Default::default()
                })
                .unwrap()
                .0;

            run_peer(async {
                let mut chat = conversation("conv_routine");
                chat.bot_id = Some(bot.id.clone());
                chat.agent_runtime = Default::default();
                chat.provider_id = "interactive".into();
                chat.model = "gpt-5".into();
                chat.thinking_level = Some("high".into());
                let chat = repository(app).create(app, chat).await.unwrap();

                let mut draft = input(ScheduleRule::Webhook { filters: vec![] });
                draft.target = TaskTarget::Conversation {
                    conversation_id: chat.id.clone(),
                };
                draft.provider_id_override = Some("routine".into());
                draft.model_override = Some("gpt-5-mini".into());
                draft.thinking_level_override = Some("low".into());
                draft.silent_on_no_change = Some(true);
                let task = service(app)
                    .save(draft, TaskSource::User, now_secs())
                    .unwrap();
                let active = start_run(app, task.clone(), RunTrigger::Manual, None).unwrap();
                let run = loop {
                    let run = service(app)
                        .runs(&task.id)
                        .unwrap()
                        .into_iter()
                        .find(|run| run.id == active.id)
                        .unwrap();
                    if run.status.is_terminal() {
                        break run;
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                };
                assert_eq!(run.status, RunStatus::Skipped, "{run:?}");
                assert_eq!(run.skip_kind, Some(TaskSkipKind::NoChange));
                assert_eq!(run.output_snapshot.as_deref(), Some("NO_CHANGE"));
                assert_eq!(run.usage.unwrap().total_tokens, Some(21));

                let saved = repository(app).get(app, &chat.id).await.unwrap();
                assert!(saved.messages.is_empty());
                assert_eq!(saved.provider_id, "interactive");
                assert_eq!(saved.model, "gpt-5");
                assert_eq!(saved.thinking_level.as_deref(), Some("high"));
                let requests = provider_server.captured_bodies();
                assert_eq!(requests.len(), 1);
                let request: Value = serde_json::from_str(&requests[0]).unwrap();
                assert_eq!(request["model"], "gpt-5-mini");
                assert_eq!(request["reasoning_effort"], "low");
                assert!(request["messages"].to_string().contains("静默巡检模式"));

                let report = bots_get_usage(app.clone(), bot.id.clone(), Some(7))
                    .await
                    .unwrap();
                assert_eq!(report.routine_runs_silent, 1);
                assert_eq!(report.scheduled.total_tokens, 21);
                assert_eq!(report.interactive.total_tokens, 0);
            });
        });
    }

    #[test]
    fn scoped_edits_cannot_overwrite_newer_edits_or_a_rebound_task() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let mut edit = input(ScheduleRule::Once { at: 2_000 });
        let old = svc.save(edit.clone(), TaskSource::User, 1_000).unwrap();
        edit.id = Some(old.id.clone());
        let mut newer = edit.clone();
        newer.name = "Edited by the user".into();
        let current = svc.save(newer.clone(), TaskSource::User, 1_100).unwrap();
        assert!(svc
            .save_checked(edit.clone(), TaskSource::User, 1_100, Some(&old))
            .is_err());
        assert_eq!(svc.get(&old.id).unwrap().name, newer.name);

        newer.target = TaskTarget::Conversation {
            conversation_id: "conv_2".into(),
        };
        svc.save(newer, TaskSource::User, 1_100).unwrap();
        assert_eq!(
            svc.save_checked(edit, TaskSource::User, 1_100, Some(&current))
                .unwrap_err(),
            TASK_NOT_BOUND
        );
        assert_eq!(
            svc.delete_checked(&old.id, Some("conv_1")).unwrap_err(),
            TASK_NOT_BOUND
        );
        assert_eq!(svc.get(&old.id).unwrap().conversation_id, "conv_2");
    }

    #[test]
    fn task_rebind_can_retry_a_failed_save_without_losing_the_target_or_queue() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Once { at: 2_000 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let (run, _cancel) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1_000)
            .unwrap();

        let path = dir.path().join("tasks.json");
        let backup = dir.path().join("tasks-original.json");
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();

        assert!(svc.rebind_targets("conv_1", "conv_2", 1_100).is_err());
        assert_eq!(svc.get(&task.id).unwrap().conversation_id, "conv_1");
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Queued);

        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        assert_eq!(
            svc.rebind_targets("conv_1", "conv_2", 1_100).unwrap(),
            [task.id.clone()]
        );
        assert!(svc
            .rebind_targets("conv_1", "conv_2", 1_100)
            .unwrap()
            .is_empty());
        let reopened = service_in(dir.path());
        let rebound = reopened.get(&task.id).unwrap();
        assert_eq!(rebound.conversation_id, "conv_2");
        assert_eq!(rebound.next_run_at, task.next_run_at);
        assert_eq!(rebound.enabled, task.enabled);
        let runs = reopened.runs(&task.id).unwrap();
        assert_eq!(runs[0].id, run.id);
        assert_eq!(runs[0].skip_kind, Some(TaskSkipKind::Cancelled));
    }

    #[test]
    fn due_task_fires_once_and_advances() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Interval {
                    minutes: 10,
                    anchor_at: None,
                }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        assert_eq!(task.next_run_at, Some(1_600));

        let (fires, missed) = svc.claim_due(1_599);
        assert!(fires.is_empty() && missed.is_empty());

        let (fires, missed) = svc.claim_due(1_610);
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].scheduled_at, 1_600);
        assert!(missed.is_empty());
        assert_eq!(svc.get(&task.id).unwrap().next_run_at, Some(2_200));
        assert!(
            svc.claim_due(1_620).0.is_empty(),
            "the same slot must not fire twice"
        );
    }

    #[test]
    fn long_missed_slot_is_recorded_as_skipped_not_sent() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Once { at: 5_000 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();

        let grace_secs = i64::from(task.missed_run_grace_minutes) * 60;
        let (fires, missed) = svc.claim_due(5_000 + grace_secs + 1);
        assert!(fires.is_empty());
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].status, RunStatus::Skipped);
        assert_eq!(missed[0].skip_kind, Some(TaskSkipKind::Missed));
        let task = svc.get(&task.id).unwrap();
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(task.next_run_at, None);
        assert_eq!(task.last_run_status, Some(RunStatus::Skipped));
        assert_eq!(svc.runs(&task.id).unwrap().len(), 1);
    }

    #[test]
    fn paused_bot_blocks_waiting_automatic_runs_but_allows_manual_send() {
        use crate::bots::types::{BotCreateInput, BotUpdateInput};

        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let bots = crate::bots::Bots::load(dir.path().join("bots")).unwrap();
        let (bot, _) = bots
            .store
            .create_bot(BotCreateInput {
                name: "Scheduler".into(),
                ..Default::default()
            })
            .unwrap();
        let target = Some((&bots, bot.id.as_str()));
        let runs: Vec<_> = [
            RunTrigger::Schedule,
            RunTrigger::Webhook,
            RunTrigger::FileWatch,
            RunTrigger::Manual,
        ]
        .into_iter()
        .map(|trigger| {
            let task = svc
                .save(
                    input(ScheduleRule::Once { at: 2_000 }),
                    TaskSource::User,
                    1_000,
                )
                .unwrap();
            let (run, _) = svc.queue_run(&task, trigger, None, 1_010).unwrap();
            (task, run)
        })
        .collect();
        bots.store
            .update_bot(
                &bot.id,
                BotUpdateInput {
                    paused: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        for (task, run) in runs {
            assert_eq!(
                svc.begin_send(&task, &run.id, target),
                run.trigger == RunTrigger::Manual
            );
        }
    }

    #[test]
    fn paused_task_does_not_fire_and_resumes_from_now() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Interval {
                    minutes: 10,
                    anchor_at: Some(1_600),
                }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        svc.set_enabled(&task.id, false, 1_100).unwrap();
        assert!(svc.claim_due(1_700).0.is_empty());

        let resumed = svc.set_enabled(&task.id, true, 5_000).unwrap();
        assert_eq!(resumed.next_run_at, Some(5_200));
    }

    #[test]
    fn past_one_shot_cannot_be_saved_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        assert!(svc
            .save(
                input(ScheduleRule::Once { at: 500 }),
                TaskSource::User,
                1_000
            )
            .is_err());
    }

    #[test]
    fn edit_keeps_counters_and_restart_interrupts_inflight_runs() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let (run, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1_010)
            .unwrap();
        assert!(svc.begin_send(&task, &run.id, None));
        svc.mark_running(&run.id, 1_011).unwrap();
        let mut edit = input(ScheduleRule::Daily {
            hour: 10,
            minute: 0,
        });
        edit.id = Some(task.id.clone());
        let edited = svc.save(edit, TaskSource::User, 1_020).unwrap();
        assert_eq!(edited.run_count, 1);
        assert_eq!(edited.created_at, 1_000);

        let reloaded = service_in(dir.path());
        assert_eq!(reloaded.list().len(), 1);
        assert_eq!(
            reloaded.runs(&task.id).unwrap()[0].status,
            RunStatus::Interrupted
        );
    }

    #[test]
    fn user_authored_schedules_keep_path_and_cli_prompts() {
        let mut draft = input(ScheduleRule::webhook());
        for prompt in ["/var/log/app.log 里今天有哪些错误？", "请执行 /review"] {
            draft.prompt = prompt.into();
            assert_eq!(validate_input(&draft, 1_000).unwrap().prompt, prompt);
        }
    }

    #[test]
    fn service_only_saves_tasks_bound_to_a_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let mut unresolved = input(ScheduleRule::Daily { hour: 9, minute: 0 });
        unresolved.target = TaskTarget::NewConversation {
            agent_runtime: None,
            provider_id: None,
            model: None,
            project_id: None,
            thinking_level: None,
        };
        assert!(svc.save(unresolved, TaskSource::User, 1_000).is_err());
        assert!(svc.list().is_empty());
    }
    #[test]
    fn failed_schedule_save_must_not_activate_task() {
        let dir = tempfile::tempdir().unwrap();
        let service = service_in(dir.path());
        // A directory at the destination deterministically fails the atomic rename.
        std::fs::create_dir(dir.path().join("tasks.json")).unwrap();
        let result = service.save(
            ScheduledTaskInput {
                id: None,
                name: "failed task".into(),
                prompt: "must not run".into(),
                schedule: ScheduleRule::Interval {
                    minutes: 1,
                    anchor_at: Some(1060),
                },
                target: TaskTarget::Conversation {
                    conversation_id: "conv_test".into(),
                },
                enabled: Some(true),
                missed_run_grace_minutes: None,
                precheck: None,
                provider_id_override: None,
                model_override: None,
                thinking_level_override: None,
                silent_on_no_change: None,
            },
            TaskSource::User,
            1000,
        );
        assert!(result.is_err());
        assert!(
            service.list().is_empty(),
            "failed save left an enabled task in memory: {:?}",
            service.list()
        );
    }

    #[test]
    fn failed_task_edits_leave_committed_state_and_allow_retry() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Once { at: 2000 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let before = serde_json::to_value(svc.list()).unwrap();
        let path = dir.path().join("tasks.json");
        let backup = dir.path().join("committed.json");
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut edit = input(ScheduleRule::Once { at: 3000 });
        edit.id = Some(task.id.clone());
        edit.prompt = "new prompt".into();
        assert!(svc.save(edit.clone(), TaskSource::User, 1100).is_err());
        assert!(svc.set_enabled(&task.id, false, 1100).is_err());
        assert!(svc.delete(&task.id).is_err());
        assert!(svc.claim_due(2000).0.is_empty());
        assert_eq!(serde_json::to_value(svc.list()).unwrap(), before);
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        assert_eq!(
            serde_json::to_value(service_in(dir.path()).list()).unwrap(),
            before
        );
        svc.save(edit, TaskSource::User, 1100).unwrap();
        assert_eq!(
            service_in(dir.path()).get(&task.id).unwrap().prompt,
            "new prompt"
        );
        svc.set_enabled(&task.id, false, 1200).unwrap();
        assert!(!service_in(dir.path()).get(&task.id).unwrap().enabled);
        svc.delete(&task.id).unwrap();
        assert!(service_in(dir.path()).list().is_empty());
    }

    #[test]
    fn old_completion_keeps_the_next_waiter_and_busy_guard() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (first, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
        assert!(svc.begin_send(&task, &first.id, None));
        svc.mark_running(&first.id, 1011).unwrap();
        let (second, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1012)
            .unwrap();
        assert_eq!(svc.snapshot().live_runs.len(), 2);
        svc.finish_run(
            &task,
            &first.id,
            RunStatus::Succeeded,
            None,
            false,
            1013,
            RunFinishDetails::default(),
        )
        .unwrap();
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
        let (duplicate, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1014)
            .unwrap();
        assert!(receiver.is_none());
        assert_eq!(duplicate.status, RunStatus::Skipped);
        assert_eq!(svc.snapshot().live_runs[0].id, second.id);
        assert!(svc.begin_send(&task, &second.id, None));
        assert!(svc.is_scheduled_conversation_busy("conv_1"));
    }

    #[test]
    fn pausing_cancels_waiters_but_preserves_an_admitted_send() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (running, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(svc.begin_send(&task, &running.id, None));
        svc.mark_running(&running.id, 1011).unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1012)
            .unwrap();
        svc.set_enabled(&task.id, false, 1013).unwrap();
        assert!(*receiver.unwrap().borrow());
        assert!(!svc.begin_send(&task, &waiting.id, None));
        assert_eq!(svc.snapshot().live_runs[0].id, running.id);
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Skipped);
        svc.finish_run(
            &task,
            &running.id,
            RunStatus::Succeeded,
            None,
            false,
            1014,
            RunFinishDetails::default(),
        )
        .unwrap();
        assert!(svc.snapshot().live_runs.is_empty());
        assert!(!svc.get(&task.id).unwrap().enabled);
    }

    #[test]
    fn editing_cancels_old_snapshot_even_when_edit_timestamps_match() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1000)
            .unwrap();
        let mut edit = input(task.schedule.clone());
        edit.id = Some(task.id.clone());
        edit.prompt = "new prompt".into();
        edit.target = TaskTarget::Conversation {
            conversation_id: "conv_2".into(),
        };
        let updated = svc.save(edit, TaskSource::User, 1000).unwrap();
        assert!(*receiver.unwrap().borrow());
        assert!(!svc.begin_send(&task, &waiting.id, None));
        assert!(svc
            .queue_run(&task, RunTrigger::Manual, None, 1000)
            .is_err());
        let (new_run, _) = svc
            .queue_run(&updated, RunTrigger::Manual, None, 1000)
            .unwrap();
        assert_eq!(new_run.conversation_id.as_deref(), Some("conv_2"));
        assert!(svc.begin_send(&updated, &new_run.id, None));
        assert!(svc.is_scheduled_conversation_busy("conv_2"));
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
    }

    #[test]
    fn deletion_cancels_waiters_and_late_completion_cannot_recreate_history() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (running, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(svc.begin_send(&task, &running.id, None));
        svc.mark_running(&running.id, 1011).unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1012)
            .unwrap();
        svc.delete(&task.id).unwrap();
        assert!(*receiver.unwrap().borrow());
        assert!(!svc.begin_send(&task, &waiting.id, None));
        assert!(svc.is_scheduled_conversation_busy("conv_1"));
        assert!(svc
            .finish_run(
                &task,
                &running.id,
                RunStatus::Succeeded,
                None,
                false,
                1013,
                RunFinishDetails::default(),
            )
            .is_none());
        svc.record_run(&running);
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
        assert!(svc.snapshot().tasks.is_empty());
        assert!(svc.snapshot().live_runs.is_empty());
        assert!(!dir
            .path()
            .join("runs")
            .join(format!("{}.json", task.id))
            .exists());
    }

    #[test]
    fn failed_pause_or_edit_does_not_cancel_committed_waiter() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        let path = dir.path().join("tasks.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(svc.set_enabled(&task.id, false, 1011).is_err());
        assert!(svc.delete(&task.id).is_err());
        assert!(!*receiver.unwrap().borrow());
        assert!(svc.begin_send(&task, &waiting.id, None));
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Queued);
    }

    #[test]
    fn old_reply_completion_does_not_disable_an_edited_binding() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (run, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(svc.begin_send(&task, &run.id, None));
        svc.mark_running(&run.id, 1011).unwrap();
        svc.end_send(&run.id);
        // The next user turn can mutate schedules before outcome persistence completes.
        assert!(!svc.is_scheduled_conversation_busy("conv_1"));
        let mut edit = input(task.schedule.clone());
        edit.id = Some(task.id.clone());
        edit.target = TaskTarget::Conversation {
            conversation_id: "conv_2".into(),
        };
        svc.save(edit, TaskSource::User, 1012).unwrap();
        svc.finish_run(
            &task,
            &run.id,
            RunStatus::Failed,
            Some("old binding deleted".into()),
            true,
            1013,
            RunFinishDetails::default(),
        )
        .unwrap();
        let latest = svc.get(&task.id).unwrap();
        assert!(latest.enabled);
        assert_eq!(latest.last_error, None);
        assert_eq!(latest.conversation_id, "conv_2");
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Failed);
    }

    #[test]
    fn deleted_binding_failure_cancels_the_next_waiter() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1000,
            )
            .unwrap();
        let (running, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1010)
            .unwrap();
        assert!(svc.begin_send(&task, &running.id, None));
        svc.mark_running(&running.id, 1011).unwrap();
        let (waiting, receiver) = svc
            .queue_run(&task, RunTrigger::Schedule, Some(1012), 1012)
            .unwrap();
        svc.finish_run(
            &task,
            &running.id,
            RunStatus::Failed,
            Some("binding deleted".into()),
            true,
            1013,
            RunFinishDetails::default(),
        )
        .unwrap();
        assert!(*receiver.unwrap().borrow());
        assert!(!svc.begin_send(&task, &waiting.id, None));
        assert!(!svc.get(&task.id).unwrap().enabled);
        assert!(svc.snapshot().live_runs.is_empty());
        assert_eq!(svc.runs(&task.id).unwrap()[0].status, RunStatus::Skipped);
    }

    #[test]
    fn custom_grace_window_catches_up_within_limit_and_folds_repeated_misses() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let mut draft = input(ScheduleRule::Interval {
            minutes: 10,
            anchor_at: Some(2_000),
        });
        draft.missed_run_grace_minutes = Some(60);
        let task = svc.save(draft, TaskSource::User, 1_000).unwrap();
        assert_eq!(task.missed_run_grace_minutes, 60);

        // 45 minutes late is within 60-minute grace -> fires once.
        let (fires, missed) = svc.claim_due(2_000 + 45 * 60);
        assert_eq!(fires.len(), 1);
        assert!(missed.is_empty());

        // Jump far past the next slot twice -> consecutive missed runs fold into one row.
        let next_due = svc.get(&task.id).unwrap().next_run_at.unwrap();
        let (fires, missed1) = svc.claim_due(next_due + 90 * 60);
        assert!(fires.is_empty());
        assert_eq!(missed1.len(), 1);
        assert_eq!(missed1[0].occurrence_count, 1);

        let next_due2 = svc.get(&task.id).unwrap().next_run_at.unwrap();
        let (fires, missed2) = svc.claim_due(next_due2 + 90 * 60);
        assert!(fires.is_empty());
        assert_eq!(missed2.len(), 1);
        assert_eq!(missed2[0].occurrence_count, 2);
        assert_eq!(missed2[0].last_occurrence_at, Some(next_due2));
        assert_eq!(svc.runs(&task.id).unwrap().len(), 1);
    }

    #[test]
    fn legacy_task_json_defaults_grace_to_five_minutes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("tasks.json"),
            r#"[{
              "id": "sched_legacy",
              "name": "旧任务",
              "prompt": "汇报",
              "schedule": {"kind": "once", "at": 5000},
              "conversationId": "conv_1",
              "enabled": true,
              "status": "active",
              "nextRunAt": 5000,
              "lastRunAt": null,
              "runCount": 0,
              "lastError": null,
              "source": "user",
              "createdAt": 1000,
              "updatedAt": 1000
            }]"#,
        )
        .unwrap();
        let svc = service_in(dir.path());
        let task = svc.get("sched_legacy").unwrap();
        assert_eq!(task.missed_run_grace_minutes, 5);
        assert_eq!(task.last_run_status, None);
        assert_eq!(task.precheck, None);
    }

    #[test]
    fn cancel_run_cancels_queued_and_signals_interrupt_for_sending() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let (queued, rx) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1_010)
            .unwrap();
        match svc.prepare_cancel_run(&task.id, &queued.id, 1_011).unwrap() {
            CancelRunAction::Cancelled(run) => {
                assert_eq!(run.status, RunStatus::Skipped);
                assert_eq!(run.skip_kind, Some(TaskSkipKind::Cancelled));
            }
            CancelRunAction::InterruptConversation(_) => panic!("expected direct cancel"),
        }
        assert!(*rx.unwrap().borrow());

        let (running, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, 1_020)
            .unwrap();
        assert!(svc.begin_send(&task, &running.id, None));
        svc.mark_running(&running.id, 1_021).unwrap();
        match svc
            .prepare_cancel_run(&task.id, &running.id, 1_022)
            .unwrap()
        {
            CancelRunAction::InterruptConversation(conv_id) => assert_eq!(conv_id, "conv_1"),
            CancelRunAction::Cancelled(_) => panic!("expected interrupt action"),
        }
    }

    #[test]
    fn usage_summary_and_dashboard_counts_track_completed_and_deleted_runs() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Daily { hour: 9, minute: 0 }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let now = 100_000;
        let (run1, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, now - 1_000)
            .unwrap();
        assert!(svc.begin_send(&task, &run1.id, None));
        svc.mark_running(&run1.id, now - 1_000).unwrap();
        svc.finish_run(
            &task,
            &run1.id,
            RunStatus::Succeeded,
            None,
            false,
            now - 990,
            RunFinishDetails {
                output_snapshot: Some("All green".into()),
                usage: Some(TaskRunUsage {
                    input_tokens: Some(100),
                    output_tokens: Some(50),
                    total_tokens: Some(150),
                    cost_usd: Some(0.012),
                }),
                ..Default::default()
            },
        )
        .unwrap();

        let (run2, _) = svc
            .queue_run(&task, RunTrigger::Manual, None, now - 500)
            .unwrap();
        assert!(svc.begin_send(&task, &run2.id, None));
        svc.mark_running(&run2.id, now - 500).unwrap();
        svc.finish_run(
            &task,
            &run2.id,
            RunStatus::Failed,
            Some("boom".into()),
            false,
            now - 495,
            RunFinishDetails::default(),
        )
        .unwrap();

        let updated = svc.get(&task.id).unwrap();
        assert_eq!(updated.last_run_status, Some(RunStatus::Failed));
        assert_eq!(updated.usage_summary.total_tokens, 150);
        assert_eq!(updated.usage_summary.priced_runs, 1);
        assert!((updated.usage_summary.cost_usd - 0.012).abs() < 1e-9);

        let dash = svc.runs_dashboard(50, now).unwrap();
        assert_eq!(dash.counts.successful_24h, 1);
        assert_eq!(dash.counts.failed_24h, 1);
        assert_eq!(dash.counts.successful_7d, 1);
        assert_eq!(dash.counts.failed_7d, 1);
        assert_eq!(dash.runs.len(), 2);
        assert_eq!(dash.runs[0].run.id, run2.id);

        svc.delete_run(&task.id, &run1.id).unwrap();
        let after_delete = svc.get(&task.id).unwrap();
        assert_eq!(after_delete.usage_summary.total_tokens, 0);
        assert_eq!(after_delete.usage_summary.priced_runs, 0);
    }

    #[test]
    fn consecutive_webhook_filter_skips_fold_into_single_zero_token_row() {
        let dir = tempfile::tempdir().unwrap();
        let svc = service_in(dir.path());
        let task = svc
            .save(
                input(ScheduleRule::Webhook {
                    filters: vec![types::WebhookFilter {
                        source: "body.action".into(),
                        op: types::WebhookFilterOp::Equals,
                        value: "opened".into(),
                    }],
                }),
                TaskSource::User,
                1_000,
            )
            .unwrap();
        let first = svc
            .record_filter_skip(
                &task,
                RunTrigger::Webhook,
                "Webhook 前置过滤未命中（body.action），本次静默跳过".into(),
                1_010,
            )
            .unwrap();
        assert_eq!(first.occurrence_count, 1);
        assert_eq!(first.skip_kind, Some(TaskSkipKind::Filter));

        let second = svc
            .record_filter_skip(
                &task,
                RunTrigger::Webhook,
                "Webhook 前置过滤未命中（body.action），本次静默跳过".into(),
                1_025,
            )
            .unwrap();
        assert_eq!(second.id, first.id);
        assert_eq!(second.occurrence_count, 2);
        assert_eq!(second.last_occurrence_at, Some(1_025));

        let runs = svc.runs(&task.id).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].occurrence_count, 2);
        assert_eq!(svc.get(&task.id).unwrap().run_count, 0);
    }
}
