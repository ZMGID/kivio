use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
};

use super::agent::SteeringMessage;
use super::context_measure::LiveContextMeasurement;
use super::types::ContextUsageSegment;

/// Process-local ownership for Chat run coordination.
///
/// The composition root deliberately exposes behavior, not these indexes.  In
/// particular, a conversation can own several generations/reply slots at once;
/// ending one run must never retire its siblings.
#[derive(Default)]
pub(crate) struct ChatRuntimeState {
    resources: super::resources::ResourceSessions,
    next_generation: AtomicU64,
    runs: Mutex<ChatRunIndexes>,
    generation_effects: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    /// Signalled whenever a conversation's last reply slot is retired, so a
    /// queued send can retry its atomic reservation instead of polling.
    reply_idle: tokio::sync::Notify,
    /// Generation ownership still rejects late writes; this only wakes I/O waits.
    generation_retired: tokio::sync::Notify,
    steering_arrived: tokio::sync::Notify,
    popout_create_lock: tokio::sync::Mutex<()>,
    conversation_create_lock: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct ChatRunIndexes {
    active_generations: HashMap<String, HashMap<u64, tokio_util::sync::CancellationToken>>,
    active_replies: HashMap<String, HashMap<String, Option<u64>>>,
    send_reservations: HashMap<String, (String, bool)>,
    pending_steering: HashMap<String, Vec<SteeringMessage>>,
    pending_follow_up: HashMap<String, Vec<SteeringMessage>>,
    pending_goal_user_queue: HashSet<String>,
    auto_compact_failures: HashMap<String, u32>,
    context_measurements: HashMap<String, LiveContextMeasurement>,
}

impl ChatRuntimeState {
    pub(crate) fn has_running_chats(&self) -> bool {
        let indexes = self.indexes();
        indexes
            .active_generations
            .values()
            .any(|runs| !runs.is_empty())
            || indexes.active_replies.values().any(|runs| !runs.is_empty())
    }
    pub(crate) async fn skill_registry(
        &self,
        app: &tauri::AppHandle,
        conversation_id: &str,
        scan_paths: &[String],
        cwd: Option<&std::path::Path>,
        reload: bool,
    ) -> Result<std::sync::Arc<crate::skills::SkillRegistry>, String> {
        Ok(self
            .resource_catalog(app, conversation_id, scan_paths, cwd, reload)
            .await?
            .skills
            .clone())
    }

    pub(crate) async fn resource_catalog(
        &self,
        app: &tauri::AppHandle,
        conversation_id: &str,
        scan_paths: &[String],
        cwd: Option<&std::path::Path>,
        reload: bool,
    ) -> Result<std::sync::Arc<super::resources::Catalog>, String> {
        let app = app.clone();
        let paths = scan_paths.to_vec();
        let cwd = cwd.map(std::path::Path::to_path_buf);
        let id = conversation_id.to_owned();
        self.resources
            .load(conversation_id, reload, move || {
                super::resources::Catalog::discover(&app, &id, &paths, cwd.as_deref())
            })
            .await
    }

    pub(crate) fn invalidate_resources(&self) {
        self.resources.invalidate();
    }

    pub(crate) fn begin_generation(&self, conversation_id: &str) -> u64 {
        let generation = self.next_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.indexes()
            .active_generations
            .entry(conversation_id.to_string())
            .or_default()
            .insert(generation, tokio_util::sync::CancellationToken::new());
        generation
    }

    /// Admit a reply only while its send reservation has not been cancelled.
    pub(crate) fn begin_reply_generation(&self, conversation_id: &str) -> Option<u64> {
        let mut indexes = self.indexes();
        if indexes
            .send_reservations
            .get(conversation_id)
            .is_some_and(|(_, cancelled)| *cancelled)
        {
            return None;
        }
        let generation = self.next_generation.fetch_add(1, Ordering::SeqCst) + 1;
        indexes
            .active_generations
            .entry(conversation_id.to_string())
            .or_default()
            .insert(generation, tokio_util::sync::CancellationToken::new());
        Some(generation)
    }

    pub(crate) fn cancel_conversation(&self, conversation_id: &str) {
        self.cancel_reserved_turn(conversation_id, None);
    }

    pub(crate) fn cancel_reserved_turn(
        &self,
        conversation_id: &str,
        reservation: Option<&str>,
    ) -> bool {
        let gate = self.generation_effect_gate(conversation_id);
        let _effect = gate.lock().unwrap_or_else(|error| error.into_inner());
        let mut indexes = self.indexes();
        if reservation.is_some_and(|id| {
            !indexes
                .send_reservations
                .get(conversation_id)
                .is_some_and(|(active, _)| active == id)
        }) {
            return false;
        }
        if let Some((_, cancelled)) = indexes.send_reservations.get_mut(conversation_id) {
            *cancelled = true;
        }
        cancel_generations(&mut indexes, conversation_id);
        indexes.pending_steering.remove(conversation_id);
        indexes.pending_follow_up.remove(conversation_id);
        self.generation_retired.notify_waiters();
        true
    }

    pub(crate) fn while_generation_active<T>(
        &self,
        conversation_id: &str,
        generation: u64,
        operation: impl FnOnce() -> T,
    ) -> Option<T> {
        let gate = self.generation_effect_gate(conversation_id);
        let _effect = gate.lock().unwrap_or_else(|error| error.into_inner());
        if !self.is_generation_active(conversation_id, generation) {
            return None;
        }
        Some(operation())
    }

    pub(crate) fn generation_cancellation(
        &self,
        conversation_id: &str,
        generation: u64,
    ) -> Option<tokio_util::sync::CancellationToken> {
        self.indexes()
            .active_generations
            .get(conversation_id)?
            .get(&generation)
            .cloned()
    }

    pub(crate) fn end_generation(&self, conversation_id: &str, generation: u64) {
        let gate = self.generation_effect_gate(conversation_id);
        let _effect = gate.lock().unwrap_or_else(|error| error.into_inner());
        let mut indexes = self.indexes();
        retire_generation(&mut indexes, conversation_id, generation);
        self.generation_retired.notify_waiters();
    }

    /// A run-bound stop keeps sibling arms and outer reply/send guards intact.
    pub(crate) fn cancel_generation(&self, conversation_id: &str, generation: u64) -> bool {
        let gate = self.generation_effect_gate(conversation_id);
        let _effect = gate.lock().unwrap_or_else(|error| error.into_inner());
        let mut indexes = self.indexes();
        if !is_generation_active(&indexes, conversation_id, generation) {
            return false;
        }
        retire_generation(&mut indexes, conversation_id, generation);
        self.generation_retired.notify_waiters();
        true
    }

    /// Reply slot and generation are retired as one operation. Releasing the
    /// reply slot first would let a new send begin between two independent
    /// locks, leaving old pending input attached to the new run.
    pub(crate) fn finish_reply_generation(
        &self,
        conversation_id: &str,
        run_id: &str,
        generation: u64,
    ) {
        let gate = self.generation_effect_gate(conversation_id);
        let _effect = gate.lock().unwrap_or_else(|error| error.into_inner());
        {
            let mut indexes = self.indexes();
            retire_generation(&mut indexes, conversation_id, generation);
            self.generation_retired.notify_waiters();
            retire_reply(&mut indexes, conversation_id, run_id);
        }
        self.reply_idle.notify_waiters();
    }

    pub(crate) fn is_generation_active(&self, conversation_id: &str, generation: u64) -> bool {
        is_generation_active(&self.indexes(), conversation_id, generation)
    }

    pub(crate) fn has_active_generation(&self, conversation_id: &str) -> bool {
        self.indexes()
            .active_generations
            .get(conversation_id)
            .is_some_and(|active| !active.is_empty())
    }

    /// 此刻仍在进行的各次生成。用来只等「现在这几轮」结束，不被之后新开的轮次拖住。
    pub(crate) fn active_generation_ids(&self, conversation_id: &str) -> Vec<u64> {
        self.indexes()
            .active_generations
            .get(conversation_id)
            .map(|active| active.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Subscribe before checking ownership so retirement cannot fall between
    /// the check and the wait. Other generations waking us remain active.
    pub(crate) async fn wait_for_generation_inactive(
        &self,
        conversation_id: &str,
        generation: u64,
    ) {
        loop {
            let notified = self.generation_retired.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.is_generation_active(conversation_id, generation) {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn push_steering(&self, conversation_id: &str, message: SteeringMessage) -> bool {
        let mut indexes = self.indexes();
        if !has_active_generation(&indexes, conversation_id) {
            return false;
        }
        indexes
            .pending_steering
            .entry(conversation_id.to_string())
            .or_default()
            .push(message);
        drop(indexes);
        self.steering_arrived.notify_waiters();
        true
    }

    pub(crate) async fn wait_for_steering(&self, conversation_id: &str) {
        loop {
            let notified = self.steering_arrived.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self
                .indexes()
                .pending_steering
                .get(conversation_id)
                .is_some_and(|messages| !messages.is_empty())
            {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn push_steering_for_generation(
        &self,
        conversation_id: &str,
        generation: u64,
        message: SteeringMessage,
    ) -> bool {
        let mut indexes = self.indexes();
        if !is_generation_active(&indexes, conversation_id, generation) {
            return false;
        }
        indexes
            .pending_steering
            .entry(conversation_id.to_owned())
            .or_default()
            .push(message);
        drop(indexes);
        self.steering_arrived.notify_waiters();
        true
    }

    pub(crate) fn take_steering_for_generation(
        &self,
        conversation_id: &str,
        generation: u64,
    ) -> Vec<SteeringMessage> {
        let mut indexes = self.indexes();
        if !is_generation_active(&indexes, conversation_id, generation) {
            return Vec::new();
        }
        indexes
            .pending_steering
            .remove(conversation_id)
            .unwrap_or_default()
    }

    pub(crate) fn push_follow_up(&self, conversation_id: &str, message: SteeringMessage) -> bool {
        let mut indexes = self.indexes();
        if !has_active_generation(&indexes, conversation_id) {
            return false;
        }
        indexes
            .pending_follow_up
            .entry(conversation_id.to_string())
            .or_default()
            .push(message);
        true
    }

    pub(crate) fn push_follow_up_for_generation(
        &self,
        conversation_id: &str,
        generation: u64,
        message: SteeringMessage,
    ) -> bool {
        let mut indexes = self.indexes();
        if !is_generation_active(&indexes, conversation_id, generation) {
            return false;
        }
        indexes
            .pending_follow_up
            .entry(conversation_id.to_owned())
            .or_default()
            .push(message);
        true
    }

    pub(crate) fn take_follow_up_for_generation(
        &self,
        conversation_id: &str,
        generation: u64,
    ) -> Vec<SteeringMessage> {
        let mut indexes = self.indexes();
        if !is_generation_active(&indexes, conversation_id, generation) {
            return Vec::new();
        }
        indexes
            .pending_follow_up
            .remove(conversation_id)
            .unwrap_or_default()
    }

    pub(crate) fn has_pending_input(&self, conversation_id: &str) -> bool {
        let indexes = self.indexes();
        indexes
            .pending_steering
            .get(conversation_id)
            .is_some_and(|messages| !messages.is_empty())
            || indexes
                .pending_follow_up
                .get(conversation_id)
                .is_some_and(|messages| !messages.is_empty())
    }

    pub(crate) fn set_goal_user_queue_pending(&self, conversation_id: &str, pending: bool) {
        let mut indexes = self.indexes();
        if pending {
            indexes
                .pending_goal_user_queue
                .insert(conversation_id.to_string());
        } else {
            indexes.pending_goal_user_queue.remove(conversation_id);
        }
    }

    pub(crate) fn has_goal_user_queue_pending(&self, conversation_id: &str) -> bool {
        self.indexes()
            .pending_goal_user_queue
            .contains(conversation_id)
    }

    pub(crate) fn forget_conversation(&self, conversation_id: &str) {
        self.resources.forget(conversation_id);
        let gate = self.generation_effect_gate(conversation_id);
        let _effect = gate.lock().unwrap_or_else(|error| error.into_inner());
        {
            let mut indexes = self.indexes();
            cancel_generations(&mut indexes, conversation_id);
            indexes.active_replies.remove(conversation_id);
            indexes.send_reservations.remove(conversation_id);
            indexes.pending_steering.remove(conversation_id);
            indexes.pending_follow_up.remove(conversation_id);
            indexes.pending_goal_user_queue.remove(conversation_id);
            indexes.auto_compact_failures.remove(conversation_id);
            indexes.context_measurements.remove(conversation_id);
            self.generation_retired.notify_waiters();
        }
        self.reply_idle.notify_waiters();
    }

    pub(crate) fn context_measurement(
        &self,
        conversation_id: &str,
    ) -> Option<LiveContextMeasurement> {
        self.indexes()
            .context_measurements
            .get(conversation_id)
            .cloned()
    }

    /// Raise the stored floor to the persisted snapshot. Never lowers a newer in-memory report.
    /// An empty slot copies the disk measurement so a refresh cannot hide a valid report.
    pub(crate) fn seed_context_measurement(
        &self,
        conversation_id: &str,
        lifecycle_id: u64,
        seq: u64,
        stored: Option<&crate::chat::types::ContextRequestMeasurement>,
    ) {
        let mut indexes = self.indexes();
        let slot = indexes
            .context_measurements
            .entry(conversation_id.to_string())
            .or_default();
        if lifecycle_id > slot.lifecycle_id {
            *slot = Default::default();
            slot.lifecycle_id = lifecycle_id;
        }
        if slot.request_id.is_empty() && slot.seq <= seq {
            slot.seq = seq;
            slot.lifecycle_id = lifecycle_id;
            if let Some(stored) =
                stored.filter(|stored| stored.lifecycle_id == lifecycle_id && stored.seq == seq)
            {
                slot.provider_id = stored.provider_id.clone();
                slot.model = stored.model.clone();
                slot.reported_tokens = stored.reported_tokens;
                slot.segments = stored.segments.clone();
                slot.categories_published = true;
            }
        }
    }

    pub(crate) fn bind_prepared_context(
        &self,
        conversation_id: &str,
        request_id: &str,
        message_id: &str,
        provider_id: &str,
        model: &str,
        segments: &[ContextUsageSegment],
        run_cache: Option<(u64, u64)>,
    ) -> LiveContextMeasurement {
        let mut indexes = self.indexes();
        let slot = indexes
            .context_measurements
            .entry(conversation_id.to_string())
            .or_default();
        let previous = slot.stored();
        slot.last_reported = (previous.reported_tokens.is_some()
            && previous.provider_id == provider_id
            && previous.model == model)
            .then_some(previous);
        slot.seq = slot.seq.saturating_add(1);
        slot.request_id = request_id.to_string();
        slot.message_id = message_id.to_string();
        slot.provider_id = provider_id.to_string();
        slot.model = model.to_string();
        slot.segments = segments.to_vec();
        // Never attach an earlier request's report to newly measured material.
        slot.reported_tokens = None;
        slot.categories_published = false;
        slot.report_received = false;
        slot.run_cache = run_cache;
        slot.clone()
    }

    /// Apply a provider report only to the request currently bound. A late report
    /// after invalidation or a newer bind is ignored. Categories ride the first
    /// report of the request; later deltas only move the token count.
    pub(crate) fn report_context_tokens(
        &self,
        conversation_id: &str,
        run_id: &str,
        tokens: u64,
    ) -> Option<(LiveContextMeasurement, bool)> {
        let mut indexes = self.indexes();
        let slot = indexes.context_measurements.get_mut(conversation_id)?;
        if slot.request_id != run_id || run_id.is_empty() {
            return None;
        }
        slot.seq = slot.seq.saturating_add(1);
        slot.reported_tokens = Some(tokens);
        slot.last_reported = None;
        slot.report_received = true;
        let include_segments = !slot.categories_published;
        slot.categories_published = true;
        Some((slot.clone(), include_segments))
    }

    /// Publish unknown only if this lifecycle has never received a valid report.
    /// A request without usage otherwise leaves the last coherent report visible.
    pub(crate) fn finish_unreported_context(
        &self,
        conversation_id: &str,
        run_id: &str,
    ) -> Option<LiveContextMeasurement> {
        let mut indexes = self.indexes();
        let slot = indexes.context_measurements.get_mut(conversation_id)?;
        if slot.request_id != run_id
            || run_id.is_empty()
            || slot.report_received
            || slot.stored().reported_tokens.is_some()
        {
            return None;
        }
        slot.seq = slot.seq.saturating_add(1);
        slot.reported_tokens = None;
        Some(slot.clone())
    }

    pub(crate) fn note_context_run_cache(
        &self,
        conversation_id: &str,
        run_id: &str,
        run_cache: Option<(u64, u64)>,
    ) {
        let mut indexes = self.indexes();
        if let Some(slot) = indexes.context_measurements.get_mut(conversation_id) {
            if !run_id.is_empty() && slot.request_id == run_id {
                slot.run_cache = run_cache;
            }
        }
    }

    pub(crate) fn invalidate_context_display(
        &self,
        conversation_id: &str,
    ) -> LiveContextMeasurement {
        let mut indexes = self.indexes();
        let slot = indexes
            .context_measurements
            .entry(conversation_id.to_string())
            .or_default();
        slot.lifecycle_id = slot.lifecycle_id.saturating_add(1);
        slot.seq = slot.seq.saturating_add(1);
        slot.reported_tokens = None;
        slot.segments.clear();
        slot.last_reported = None;
        slot.request_id.clear();
        slot.message_id.clear();
        slot.run_cache = None;
        slot.clone()
    }

    /// Consecutive automatic compaction failures, kept for the life of the process like
    /// ZCode's per-session circuit breaker.
    pub(crate) fn auto_compact_failures(&self, conversation_id: &str) -> u32 {
        self.indexes()
            .auto_compact_failures
            .get(conversation_id)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn set_auto_compact_failures(&self, conversation_id: &str, failures: u32) {
        let mut indexes = self.indexes();
        if failures == 0 {
            indexes.auto_compact_failures.remove(conversation_id);
        } else {
            indexes
                .auto_compact_failures
                .insert(conversation_id.to_string(), failures);
        }
    }

    #[cfg(test)]
    pub(crate) fn try_begin_reply(&self, conversation_id: &str, run_id: &str) -> bool {
        self.try_register_reply(conversation_id, run_id, None)
    }

    pub(crate) fn try_register_reply(
        &self,
        conversation_id: &str,
        run_id: &str,
        generation: Option<u64>,
    ) -> bool {
        use std::collections::hash_map::Entry;
        let mut indexes = self.indexes();
        if generation
            .is_some_and(|generation| !is_generation_active(&indexes, conversation_id, generation))
        {
            return false;
        }
        let runs = indexes
            .active_replies
            .entry(conversation_id.to_owned())
            .or_default();
        if let Entry::Vacant(slot) = runs.entry(run_id.to_owned()) {
            slot.insert(generation);
            return true;
        }
        false
    }

    pub(crate) fn cancel_run(&self, conversation_id: &str, run_id: &str) -> bool {
        self.reply_generation(conversation_id, run_id)
            .is_some_and(|generation| self.cancel_generation(conversation_id, generation))
    }

    pub(crate) fn reply_generation(&self, conversation_id: &str, run_id: &str) -> Option<u64> {
        self.indexes()
            .active_replies
            .get(conversation_id)
            .and_then(|runs| runs.get(run_id))
            .copied()
            .flatten()
    }

    pub(crate) fn try_reserve_send(&self, conversation_id: &str, run_id: &str) -> bool {
        let mut indexes = self.indexes();
        let runs = indexes
            .active_replies
            .entry(conversation_id.to_string())
            .or_default();
        if !runs.is_empty() {
            return false;
        }
        runs.insert(run_id.to_string(), None);
        indexes
            .send_reservations
            .insert(conversation_id.to_string(), (run_id.to_string(), false));
        true
    }

    pub(crate) fn has_active_reply(&self, conversation_id: &str) -> bool {
        self.indexes()
            .active_replies
            .get(conversation_id)
            .is_some_and(|runs| !runs.is_empty())
    }

    pub(crate) fn active_reply_ids(&self, conversation_id: &str) -> Vec<String> {
        self.indexes()
            .active_replies
            .get(conversation_id)
            .map(|runs| runs.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub(crate) async fn wait_for_replies(&self, conversation_id: &str, ids: &[String]) {
        loop {
            let changed = self.reply_idle.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !self
                .indexes()
                .active_replies
                .get(conversation_id)
                .is_some_and(|runs| ids.iter().any(|id| runs.contains_key(id)))
            {
                return;
            }
            changed.await;
        }
    }

    pub(crate) fn end_reply(&self, conversation_id: &str, run_id: &str) {
        {
            let mut indexes = self.indexes();
            retire_reply(&mut indexes, conversation_id, run_id);
        }
        self.reply_idle.notify_waiters();
    }

    /// Waits until the conversation has no reply at all, then takes the same
    /// atomic send reservation as `try_reserve_send`. Waiters re-check after
    /// every idle signal, so a user send that wins the race simply queues this
    /// one behind it again.
    pub(crate) async fn reserve_send_when_idle<T>(
        &self,
        mut try_reserve: impl FnMut() -> Option<T>,
    ) -> T {
        loop {
            let notified = self.reply_idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(reservation) = try_reserve() {
                return reservation;
            }
            notified.await;
        }
    }

    pub(crate) async fn lock_popout_creation(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.popout_create_lock.lock().await
    }

    pub(crate) async fn lock_conversation_creation(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.conversation_create_lock.lock().await
    }

    // A generation's external effect and its retirement have one ordering per
    // conversation. The process-wide index never stays locked during that effect.
    fn generation_effect_gate(&self, conversation_id: &str) -> Arc<Mutex<()>> {
        let mut gates = self
            .generation_effects
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        gates.retain(|_, gate| gate.strong_count() > 0);
        if let Some(gate) = gates.get(conversation_id).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(Mutex::new(()));
        gates.insert(conversation_id.to_owned(), Arc::downgrade(&gate));
        gate
    }

    fn indexes(&self) -> std::sync::MutexGuard<'_, ChatRunIndexes> {
        self.runs.lock().unwrap_or_else(|error| error.into_inner())
    }
}

fn has_active_generation(indexes: &ChatRunIndexes, conversation_id: &str) -> bool {
    indexes
        .active_generations
        .get(conversation_id)
        .is_some_and(|active| !active.is_empty())
}

fn is_generation_active(indexes: &ChatRunIndexes, conversation_id: &str, generation: u64) -> bool {
    indexes
        .active_generations
        .get(conversation_id)
        .is_some_and(|active| active.contains_key(&generation))
}

/// Desktop conversation inputs remain shared across deliberate sibling answer arms.
pub(crate) struct ChatRunControl {
    runtime: std::sync::Arc<ChatRuntimeState>,
    conversation_id: String,
    generation: u64,
}

impl ChatRunControl {
    pub(crate) fn new(
        runtime: &std::sync::Arc<ChatRuntimeState>,
        conversation_id: &str,
        generation: u64,
    ) -> Self {
        Self {
            runtime: runtime.clone(),
            conversation_id: conversation_id.into(),
            generation,
        }
    }
}

impl super::agent::control::AgentRunControl for ChatRunControl {
    fn active(&self) -> bool {
        self.runtime
            .is_generation_active(&self.conversation_id, self.generation)
    }

    fn stop(&self) -> super::agent::control::StopAdmission {
        use super::agent::control::StopAdmission;
        if self
            .runtime
            .cancel_generation(&self.conversation_id, self.generation)
        {
            StopAdmission::Requested
        } else {
            StopAdmission::Inactive
        }
    }

    fn submit(
        &self,
        kind: super::agent::events::InputKind,
        message: SteeringMessage,
    ) -> super::agent::control::InputAdmission {
        use super::agent::{control::InputAdmission, events::InputKind};
        let accepted = match kind {
            InputKind::Steer => self.runtime.push_steering_for_generation(
                &self.conversation_id,
                self.generation,
                message,
            ),
            InputKind::FollowUp => self.runtime.push_follow_up_for_generation(
                &self.conversation_id,
                self.generation,
                message,
            ),
        };
        if accepted {
            InputAdmission::Accepted
        } else {
            InputAdmission::Inactive
        }
    }

    fn take(&self, kind: super::agent::events::InputKind) -> Vec<SteeringMessage> {
        match kind {
            super::agent::events::InputKind::Steer => self
                .runtime
                .take_steering_for_generation(&self.conversation_id, self.generation),
            super::agent::events::InputKind::FollowUp => self
                .runtime
                .take_follow_up_for_generation(&self.conversation_id, self.generation),
        }
    }

    fn wait_inactive(&self) -> super::agent::AgentHostFuture<'_, ()> {
        Box::pin(
            self.runtime
                .wait_for_generation_inactive(&self.conversation_id, self.generation),
        )
    }
}

fn cancel_generations(indexes: &mut ChatRunIndexes, conversation_id: &str) {
    if let Some(active) = indexes.active_generations.remove(conversation_id) {
        for token in active.into_values() {
            token.cancel();
        }
    }
}

fn retire_generation(indexes: &mut ChatRunIndexes, conversation_id: &str, generation: u64) {
    if let Some(active) = indexes.active_generations.get_mut(conversation_id) {
        if let Some(token) = active.remove(&generation) {
            token.cancel();
        }
        if active.is_empty() {
            indexes.active_generations.remove(conversation_id);
            indexes.pending_steering.remove(conversation_id);
            indexes.pending_follow_up.remove(conversation_id);
        }
    }
}

/// Returns true when this retired the conversation's last reply slot.
fn retire_reply(indexes: &mut ChatRunIndexes, conversation_id: &str, run_id: &str) -> bool {
    if indexes
        .send_reservations
        .get(conversation_id)
        .is_some_and(|(id, _)| id == run_id)
    {
        indexes.send_reservations.remove(conversation_id);
    }
    if let Some(runs) = indexes.active_replies.get_mut(conversation_id) {
        if runs.remove(run_id).is_none() {
            return false;
        }
        if runs.is_empty() {
            indexes.active_replies.remove(conversation_id);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_id_interrupt_stops_only_its_own_live_generation() {
        let runtime = ChatRuntimeState::default();
        let first = runtime.begin_generation("thread");
        let sibling = runtime.begin_generation("thread");
        assert!(runtime.try_register_reply("thread", "first", Some(first)));
        assert!(runtime.try_register_reply("thread", "sibling", Some(sibling)));
        assert!(!runtime.cancel_run("other", "first"));
        assert!(runtime.cancel_run("thread", "first"));
        assert!(!runtime.cancel_run("thread", "first"));
        assert!(runtime.is_generation_active("thread", sibling));
        assert!(!runtime.try_register_reply("thread", "late", Some(first)));
    }

    #[test]
    fn late_task_cancel_cannot_stop_the_next_send_reservation() {
        let runtime = ChatRuntimeState::default();
        assert!(runtime.try_reserve_send("thread", "old"));
        runtime.end_reply("thread", "old");
        assert!(runtime.try_reserve_send("thread", "new"));
        let generation = runtime.begin_reply_generation("thread").unwrap();
        assert!(!runtime.cancel_reserved_turn("thread", Some("old")));
        assert!(runtime.is_generation_active("thread", generation));
        assert!(runtime.cancel_reserved_turn("thread", Some("new")));
        assert!(!runtime.is_generation_active("thread", generation));
        assert!(runtime.begin_reply_generation("thread").is_none());
    }

    #[tokio::test]
    async fn bound_stop_preserves_sibling_mailbox_and_send_admission_until_guards_release() {
        let runtime = ChatRuntimeState::default();
        assert!(runtime.try_reserve_send("conversation", "send"));
        let first = runtime.begin_reply_generation("conversation").unwrap();
        let sibling = runtime.begin_reply_generation("conversation").unwrap();
        assert!(runtime.try_begin_reply("conversation", "first"));
        assert!(runtime.try_begin_reply("conversation", "sibling"));
        let message = SteeringMessage::new("shared".into(), "shared input").unwrap();
        assert!(runtime.push_steering_for_generation("conversation", first, message.clone()));
        assert!(runtime.push_follow_up_for_generation("conversation", first, message.clone()));
        let waiting = runtime.wait_for_generation_inactive("conversation", first);
        tokio::pin!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());

        assert!(runtime.cancel_generation("conversation", first));

        assert!(futures::poll!(waiting.as_mut()).is_ready());
        assert!(runtime.is_generation_active("conversation", sibling));
        assert!(runtime
            .take_steering_for_generation("conversation", first)
            .is_empty());
        assert!(runtime
            .take_follow_up_for_generation("conversation", first)
            .is_empty());
        assert_eq!(
            runtime.take_steering_for_generation("conversation", sibling),
            vec![message.clone()]
        );
        assert_eq!(
            runtime.take_follow_up_for_generation("conversation", sibling),
            vec![message]
        );
        assert!(!runtime.try_reserve_send("conversation", "next"));
        runtime.finish_reply_generation("conversation", "first", first);
        assert!(!runtime.try_reserve_send("conversation", "next"));
        runtime.finish_reply_generation("conversation", "sibling", sibling);
        assert!(!runtime.try_reserve_send("conversation", "next"));
        runtime.end_reply("conversation", "send");
        assert!(runtime.try_reserve_send("conversation", "next"));
    }

    #[test]
    fn stale_generation_cannot_write_drain_or_stop_a_replacement_mailbox() {
        let runtime = ChatRuntimeState::default();
        let old = runtime.begin_generation("conversation");
        let message = SteeringMessage::new("input".into(), "input").unwrap();
        assert!(runtime.push_steering_for_generation("conversation", old, message.clone()));
        assert!(runtime.push_follow_up_for_generation("conversation", old, message.clone()));
        assert!(runtime.cancel_generation("conversation", old));
        let current = runtime.begin_generation("conversation");
        assert!(!runtime.has_pending_input("conversation"));
        assert!(runtime.push_steering_for_generation("conversation", current, message.clone()));
        assert!(runtime.push_follow_up_for_generation("conversation", current, message.clone()));

        assert!(!runtime.push_steering_for_generation("conversation", old, message.clone()));
        assert!(!runtime.push_follow_up_for_generation("conversation", old, message.clone()));
        assert!(runtime
            .take_steering_for_generation("conversation", old)
            .is_empty());
        assert!(runtime
            .take_follow_up_for_generation("conversation", old)
            .is_empty());
        assert!(!runtime.cancel_generation("conversation", old));

        assert!(runtime.is_generation_active("conversation", current));
        assert_eq!(
            runtime.take_steering_for_generation("conversation", current),
            vec![message.clone()]
        );
        assert_eq!(
            runtime.take_follow_up_for_generation("conversation", current),
            vec![message]
        );
    }

    #[tokio::test]
    async fn stopped_sdk_handle_cannot_reach_replacement_input() {
        use crate::chat::agent::control::{AgentRunHandle, InputAdmission, StopAdmission};
        use crate::chat::agent::events::AgentRunIdentity;
        let runtime = std::sync::Arc::new(ChatRuntimeState::default());
        let old_generation = runtime.begin_generation("conversation");
        let old_cancellation = runtime
            .generation_cancellation("conversation", old_generation)
            .unwrap();
        let old_control = ChatRunControl::new(&runtime, "conversation", old_generation);
        let identity = |generation| AgentRunIdentity {
            conversation_id: "conversation",
            run_id: "run",
            message_id: "message",
            generation,
        };
        let old = AgentRunHandle::new(identity(old_generation), std::sync::Arc::new(old_control));
        let message = |id: &str| SteeringMessage::new(id.into(), id).unwrap();
        assert_eq!(old.steer(message("old")), InputAdmission::Accepted);
        assert_eq!(old.follow_up(message("old")), InputAdmission::Accepted);
        let waiting = old.wait_inactive();
        tokio::pin!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        assert_eq!(old.stop(), StopAdmission::Requested);
        assert!(old_cancellation.is_cancelled());
        assert!(futures::poll!(waiting.as_mut()).is_ready());
        let generation = runtime.begin_generation("conversation");
        let current_cancellation = runtime
            .generation_cancellation("conversation", generation)
            .unwrap();
        let current_control = ChatRunControl::new(&runtime, "conversation", generation);
        let current =
            AgentRunHandle::new(identity(generation), std::sync::Arc::new(current_control));
        assert!(current.take_steering().is_empty());
        assert!(current.take_follow_up().is_empty());
        assert_eq!(current.steer(message("new")), InputAdmission::Accepted);
        assert_eq!(current.follow_up(message("new")), InputAdmission::Accepted);
        assert_eq!(old.stop(), StopAdmission::Inactive);
        assert_eq!(old.steer(message("late")), InputAdmission::Inactive);
        assert_eq!(old.follow_up(message("late")), InputAdmission::Inactive);
        assert!(old.take_steering().is_empty());
        assert!(old.take_follow_up().is_empty());
        assert_eq!(current.take_steering(), vec![message("new")]);
        assert_eq!(current.take_follow_up(), vec![message("new")]);
        assert!(current.active());
        assert!(!current_cancellation.is_cancelled());
    }

    #[tokio::test]
    async fn stopped_generation_cannot_deliver_a_previously_reserved_prompt() {
        let runtime = ChatRuntimeState::default();
        let generation = runtime.begin_generation("conversation");
        let (control, mut peer) = tokio::sync::mpsc::channel(1);
        let permit = control.reserve().await.unwrap();
        runtime.cancel_conversation("conversation");
        assert!(runtime
            .while_generation_active("conversation", generation, || permit.send("stale prompt"))
            .is_none());
        assert!(peer.try_recv().is_err());

        let next = runtime.begin_generation("conversation");
        let permit = control.reserve().await.unwrap();
        assert!(runtime
            .while_generation_active("conversation", next, || permit.send("new prompt"))
            .is_some());
        assert_eq!(peer.recv().await, Some("new prompt"));
    }

    #[test]
    fn one_conversations_active_effect_does_not_delay_stopping_another() {
        use std::sync::mpsc;
        use std::time::Duration;

        let runtime = ChatRuntimeState::default();
        let a = runtime.begin_generation("a");
        let b = runtime.begin_generation("b");
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (stopped_tx, stopped_rx) = mpsc::channel();
        std::thread::scope(|threads| {
            let runtime = &runtime;
            threads.spawn(move || {
                runtime.while_generation_active("a", a, || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                });
            });
            entered_rx.recv().unwrap();
            threads.spawn(move || {
                stopped_tx.send(runtime.cancel_generation("b", b)).unwrap();
            });
            let stopped = stopped_rx.recv_timeout(Duration::from_secs(2));
            release_tx.send(()).unwrap();
            assert_eq!(stopped, Ok(true));
        });
        assert!(runtime.is_generation_active("a", a));
        assert!(!runtime.is_generation_active("b", b));
    }

    #[tokio::test]
    async fn generation_waiters_wake_on_every_retirement_and_keep_siblings_active() {
        for retirement in ["end", "finish", "cancel", "forget"] {
            let runtime = ChatRuntimeState::default();
            let generation = runtime.begin_generation("a");
            let other = runtime.begin_generation("b");
            let actor_cancellation = runtime.generation_cancellation("a", generation).unwrap();
            let sibling_cancellation = runtime.generation_cancellation("b", other).unwrap();
            let done = runtime.wait_for_generation_inactive("a", generation);
            let sibling = runtime.wait_for_generation_inactive("b", other);
            tokio::pin!(done, sibling);
            assert!(futures::poll!(done.as_mut()).is_pending());
            assert!(futures::poll!(sibling.as_mut()).is_pending());
            match retirement {
                "end" => runtime.end_generation("a", generation),
                "finish" => runtime.finish_reply_generation("a", "run", generation),
                "cancel" => runtime.cancel_conversation("a"),
                "forget" => runtime.forget_conversation("a"),
                _ => unreachable!(),
            }
            assert!(actor_cancellation.is_cancelled(), "{retirement}");
            assert!(!sibling_cancellation.is_cancelled(), "{retirement}");
            assert!(futures::poll!(done.as_mut()).is_ready(), "{retirement}");
            assert!(
                futures::poll!(sibling.as_mut()).is_pending(),
                "{retirement}"
            );
        }
    }

    #[test]
    fn parallel_runs_end_independently_and_cancel_is_conversation_scoped() {
        let runtime = ChatRuntimeState::default();
        let first = runtime.begin_generation("a");
        let sibling = runtime.begin_generation("a");
        let other = runtime.begin_generation("b");

        runtime.end_generation("a", first);
        assert!(!runtime.is_generation_active("a", first));
        assert!(runtime.is_generation_active("a", sibling));
        assert!(runtime.is_generation_active("b", other));

        runtime.cancel_conversation("a");
        assert!(!runtime.is_generation_active("a", sibling));
        assert!(runtime.is_generation_active("b", other));
    }

    #[test]
    fn reply_slots_are_per_run_but_send_reservation_is_per_conversation() {
        let runtime = ChatRuntimeState::default();
        assert!(runtime.try_begin_reply("a", "run-1"));
        assert!(runtime.try_begin_reply("a", "run-2"));
        assert!(!runtime.try_begin_reply("a", "run-1"));
        assert!(!runtime.try_reserve_send("a", "send"));

        runtime.end_reply("a", "run-1");
        assert!(runtime.has_active_reply("a"));
        runtime.end_reply("a", "run-2");
        assert!(runtime.try_reserve_send("a", "send"));
    }

    #[tokio::test]
    async fn queued_send_waits_for_every_reply_then_reserves() {
        let runtime = std::sync::Arc::new(ChatRuntimeState::default());
        assert!(runtime.try_begin_reply("a", "run-1"));
        assert!(runtime.try_begin_reply("a", "run-2"));

        let waiter = tokio::spawn({
            let runtime = runtime.clone();
            async move {
                runtime
                    .reserve_send_when_idle(|| {
                        runtime.try_reserve_send("a", "queued").then_some(())
                    })
                    .await
            }
        });
        tokio::task::yield_now().await;
        runtime.end_reply("a", "run-1");
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "one reply is still running");

        runtime.end_reply("a", "run-2");
        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("idle signal must wake the queued send")
            .unwrap();
        assert!(
            !runtime.try_reserve_send("a", "user"),
            "queued send now owns the conversation"
        );
        runtime.end_reply("a", "queued");
        assert!(runtime.try_reserve_send("a", "user"));
    }

    #[test]
    fn forget_clears_only_one_conversation_runtime() {
        let runtime = ChatRuntimeState::default();
        let a = runtime.begin_generation("a");
        let b = runtime.begin_generation("b");
        assert!(runtime.try_begin_reply("a", "run-a"));
        runtime.set_goal_user_queue_pending("a", true);
        runtime.set_auto_compact_failures("a", 3);
        runtime.set_auto_compact_failures("b", 2);

        runtime.forget_conversation("a");

        assert!(!runtime.is_generation_active("a", a));
        assert!(!runtime.has_active_reply("a"));
        assert!(!runtime.has_goal_user_queue_pending("a"));
        assert_eq!(runtime.auto_compact_failures("a"), 0);
        assert!(runtime.is_generation_active("b", b));
        assert_eq!(runtime.auto_compact_failures("b"), 2);
        runtime.set_auto_compact_failures("b", 0);
        assert_eq!(runtime.auto_compact_failures("b"), 0);
    }

    #[test]
    fn cancelled_mailbox_input_cannot_leak_into_next_run() {
        let runtime = ChatRuntimeState::default();
        let old = runtime.begin_generation("conversation");
        assert!(runtime.push_steering(
            "conversation",
            SteeringMessage {
                id: "old".into(),
                text: "old".into(),
            },
        ));
        runtime.cancel_conversation("conversation");
        assert!(!runtime.is_generation_active("conversation", old));
        assert!(!runtime.has_pending_input("conversation"));
        assert!(!runtime.push_steering(
            "conversation",
            SteeringMessage {
                id: "late".into(),
                text: "late".into(),
            },
        ));
        runtime.begin_generation("conversation");
        assert!(!runtime.has_pending_input("conversation"));
    }

    #[tokio::test]
    async fn steering_wakes_waiters_without_consuming_or_confusing_follow_up() {
        let runtime = ChatRuntimeState::default();
        let generation = runtime.begin_generation("conversation");
        let waiting = runtime.wait_for_steering("conversation");
        tokio::pin!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        assert!(runtime.push_follow_up(
            "conversation",
            SteeringMessage {
                id: "follow".into(),
                text: "later".into()
            }
        ));
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        assert!(runtime.push_steering(
            "conversation",
            SteeringMessage {
                id: "steer".into(),
                text: "now".into()
            }
        ));
        waiting.await;
        assert_eq!(
            runtime.take_steering_for_generation("conversation", generation)[0].id,
            "steer"
        );
        assert_eq!(
            runtime.take_follow_up_for_generation("conversation", generation)[0].id,
            "follow"
        );
    }

    #[test]
    fn last_run_finish_clears_pending_but_sibling_finish_preserves_it() {
        let runtime = ChatRuntimeState::default();
        let first = runtime.begin_generation("conversation");
        let sibling = runtime.begin_generation("conversation");
        assert!(runtime.push_follow_up(
            "conversation",
            SteeringMessage {
                id: "pending".into(),
                text: "continue".into(),
            },
        ));
        runtime.end_generation("conversation", first);
        assert!(runtime.has_pending_input("conversation"));
        runtime.end_generation("conversation", sibling);
        assert!(!runtime.has_pending_input("conversation"));
    }

    #[test]
    fn finishing_reply_retires_generation_and_slot_atomically() {
        let runtime = ChatRuntimeState::default();
        let generation = runtime.begin_generation("conversation");
        assert!(runtime.try_begin_reply("conversation", "run"));
        assert!(runtime.push_steering(
            "conversation",
            SteeringMessage {
                id: "old".into(),
                text: "old".into(),
            },
        ));

        runtime.finish_reply_generation("conversation", "run", generation);

        assert!(!runtime.is_generation_active("conversation", generation));
        assert!(!runtime.has_active_reply("conversation"));
        assert!(!runtime.has_pending_input("conversation"));
        assert!(runtime.try_reserve_send("conversation", "next"));
    }

    #[test]
    fn late_cache_report_cannot_overwrite_new_branch_request() {
        let runtime = ChatRuntimeState::default();
        runtime.bind_prepared_context(
            "conversation",
            "old",
            "first",
            "openai",
            "gpt-4o",
            &[],
            Some((100, 90)),
        );
        runtime.invalidate_context_display("conversation");
        runtime.bind_prepared_context(
            "conversation",
            "new",
            "second",
            "openai",
            "gpt-4o",
            &[],
            Some((100, 10)),
        );
        // This callback belongs to the old run, which has already lost ownership.
        runtime.note_context_run_cache("conversation", "old", Some((100, 90)));
        let (reported, _) = runtime
            .report_context_tokens("conversation", "new", 7_100)
            .unwrap();
        assert_eq!(reported.run_cache, Some((100, 10)));
        runtime.note_context_run_cache("conversation", "new", Some((200, 30)));
        let (reported, _) = runtime
            .report_context_tokens("conversation", "new", 8_000)
            .unwrap();
        assert_eq!(reported.run_cache, Some((200, 30)));
    }
}
