//! Kivio IM Gateway: single domain owner for all external IM channels bound to Kivio Bots.
//!
//! Architecture:
//! - Global channel registry (`im.sqlite`, 1 Bot <-> N Channels, 1 Channel -> 1 Bot).
//! - Protected local JSON secret isolation (`credentials.rs`) + duplicate-account fingerprint protection.
//! - Five pure-Rust outbound-only adapters (`feishu`, `wecom`, `wechat`, `qq`, `telegram`).
//! - Real-time protocol observer (`observe_protocol`) bridging streaming deltas, tool approvals,
//!   and media artifacts between Kivio's chat engine and every connected IM channel.

pub mod adapters;
pub mod commands;
pub mod credentials;
pub mod format;
pub mod router;
pub mod store;
mod stt;
pub mod t2i;
pub mod types;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::chat::protocol::ChatProtocolEvent;
use crate::state::AppState;

use adapters::{AdapterEvent, ChannelRuntimeContext, ImOutboundClient};
use router::{ImActiveTurns, ImInboundDebouncer, ImInboundUx};
use store::{new_channel_id, normalize_senders, now_secs, ImStore};
use types::{
    ImChannelConfig, ImChannelCreateInput, ImChannelHealth, ImChannelSecrets, ImChannelStatus,
    ImChannelSummary, ImChannelUpdateInput, ImOutboundTarget, ImPlatform, ImPlatformOptions,
    ImSnapshot, ImTestResult,
};

pub const IM_CHANGED_EVENT: &str = "im-changed";

#[derive(Clone)]
struct RunningChannel {
    generation: u64,
    cancel: CancellationToken,
    outbound: Arc<dyn ImOutboundClient>,
}

struct StoppingChannel {
    generation: u64,
    restart: bool,
}

#[derive(Default)]
struct ChannelRuntime {
    running: HashMap<String, RunningChannel>,
    stopping: HashMap<String, StoppingChannel>,
    health: HashMap<String, ImChannelHealth>,
    has_credentials: HashMap<String, bool>,
    shutdown: bool,
}

impl ChannelRuntime {
    fn health_entry(&mut self, channel_id: &str) -> &mut ImChannelHealth {
        self.health
            .entry(channel_id.to_owned())
            .or_insert_with(|| ImChannelHealth::disconnected(channel_id.to_owned()))
    }

    fn stop_channel(&mut self, channel_id: &str, restart: bool, gateway: &ImGateway) {
        if let Some(running) = self.running.remove(channel_id) {
            running.cancel.cancel();
            self.stopping.insert(
                channel_id.to_owned(),
                StoppingChannel {
                    generation: running.generation,
                    restart,
                },
            );
        }
        gateway.debouncer.clear_channel(channel_id);
        gateway.inbound_ux.lock().clear_channel(channel_id);
        if let Some(stopping) = self.stopping.get_mut(channel_id) {
            stopping.restart = restart;
        }
        if let Some(health) = self.health.get_mut(channel_id) {
            health.status = ImChannelStatus::Disconnected;
            health.reconnect_attempt = 0;
        }
    }
}

#[derive(Clone)]
pub(crate) enum QrPendingSession {
    Wechat {
        qrcode_token: String,
        options: ImPlatformOptions,
        expires_at: i64,
    },
    Feishu {
        device_code: String,
        options: ImPlatformOptions,
        expires_at: i64,
    },
    Qq {
        task_id: String,
        key_b64: String,
        expires_at: i64,
    },
}

impl QrPendingSession {
    fn expires_at(&self) -> i64 {
        match self {
            Self::Wechat { expires_at, .. }
            | Self::Feishu { expires_at, .. }
            | Self::Qq { expires_at, .. } => *expires_at,
        }
    }
}

pub struct ImGateway {
    pub store: ImStore,
    pub active_turns: ImActiveTurns,
    debouncer: ImInboundDebouncer,
    inbound_ux: Mutex<ImInboundUx>,
    runtime: Mutex<ChannelRuntime>,
    next_generation: AtomicU64,
    qr_sessions: Mutex<HashMap<String, QrPendingSession>>,
}

impl ImGateway {
    pub fn load(root: PathBuf) -> Result<Self, String> {
        let store = ImStore::open(root)?;
        let has_credentials = store
            .list_channels()?
            .into_iter()
            .map(|channel| {
                (
                    channel.id,
                    !channel.platform.requires_secrets()
                        || credentials::has_secrets(store.root_dir(), &channel.credential_ref),
                )
            })
            .collect();
        Ok(Self {
            store,
            active_turns: ImActiveTurns::default(),
            debouncer: ImInboundDebouncer::default(),
            inbound_ux: Mutex::default(),
            runtime: Mutex::new(ChannelRuntime {
                has_credentials,
                ..Default::default()
            }),
            next_generation: AtomicU64::new(1),
            qr_sessions: Mutex::new(HashMap::new()),
        })
    }

    pub fn emit_changed(&self, app: &AppHandle) {
        let _ = self.publish_snapshot(app);
    }

    fn publish_snapshot(&self, app: &AppHandle) -> Result<ImSnapshot, String> {
        let snapshot = {
            let runtime = self.runtime.lock();
            self.snapshot_locked(app, &runtime)?
        };
        let _ = app.emit(IM_CHANGED_EVENT, &snapshot);
        Ok(snapshot)
    }

    pub fn channel_health(&self, channel_id: &str) -> ImChannelHealth {
        self.runtime
            .lock()
            .health
            .get(channel_id)
            .cloned()
            .unwrap_or_else(|| ImChannelHealth::disconnected(channel_id.to_string()))
    }

    fn running_channel(&self, channel_id: &str) -> Option<RunningChannel> {
        self.runtime.lock().running.get(channel_id).cloned()
    }

    pub fn is_channel_connected(&self, channel_id: &str) -> bool {
        let runtime = self.runtime.lock();
        runtime.running.contains_key(channel_id)
            && runtime
                .health
                .get(channel_id)
                .is_some_and(|health| health.status == ImChannelStatus::Connected)
    }

    pub(super) fn with_generation<T>(
        &self,
        channel_id: &str,
        generation: u64,
        action: impl FnOnce() -> T,
    ) -> Option<T> {
        let runtime = self.runtime.lock();
        let running = runtime.running.get(channel_id)?;
        (running.generation == generation).then(action)
    }

    fn admit_message(
        &self,
        channel_id: &str,
        generation: u64,
        message_id: &str,
    ) -> Option<ImChannelConfig> {
        let mut runtime = self.runtime.lock();
        if runtime.running.get(channel_id)?.generation != generation {
            return None;
        }
        if !self.store.mark_message_seen(channel_id, message_id) {
            return None;
        }
        let channel = self
            .store
            .get_channel(channel_id)
            .ok()
            .flatten()
            .filter(|ch| ch.enabled)?;
        runtime.health_entry(channel_id).last_message_at = Some(now_secs());
        Some(channel)
    }

    pub fn snapshot(&self, app: &AppHandle) -> Result<ImSnapshot, String> {
        self.snapshot_locked(app, &self.runtime.lock())
    }

    fn snapshot_locked(
        &self,
        app: &AppHandle,
        runtime: &ChannelRuntime,
    ) -> Result<ImSnapshot, String> {
        let channels = self.store.list_channels()?;
        let pairings = self.store.list_active_pairings()?;
        let bots_service = crate::bots::try_service(app);
        let mut summaries = Vec::with_capacity(channels.len());
        for config in channels {
            let (bot_name, bot_paused) = bots_service
                .as_ref()
                .and_then(|svc| svc.store.get_bot(&config.bot_id).ok())
                .map(|b| (Some(b.name), b.paused))
                .unwrap_or((None, false));
            let mut health = runtime
                .health
                .get(&config.id)
                .cloned()
                .unwrap_or_else(|| ImChannelHealth::disconnected(config.id.clone()));
            let has_credentials = runtime
                .has_credentials
                .get(&config.id)
                .copied()
                .unwrap_or(false);
            if bot_paused && config.enabled {
                health.status = ImChannelStatus::Paused;
            }
            summaries.push(ImChannelSummary {
                config,
                health,
                has_credentials,
                bot_name,
                bot_paused,
            });
        }
        Ok(ImSnapshot {
            channels: summaries,
            pairings,
        })
    }

    /// Replace the running transport only after its event channel has closed.
    pub fn reconcile_channel(&self, app: &AppHandle, channel_id: &str) {
        self.reconcile_locked(app, channel_id, &mut self.runtime.lock());
        self.emit_changed(app);
    }

    fn reconcile_locked(&self, app: &AppHandle, channel_id: &str, runtime: &mut ChannelRuntime) {
        if runtime.shutdown {
            return;
        }
        runtime.stop_channel(channel_id, true, self);
        let Ok(Some(config)) = self.store.get_channel(channel_id) else {
            runtime.health.remove(channel_id);
            return;
        };
        if !config.enabled {
            return;
        }
        let Some(bot) =
            crate::bots::try_service(app).and_then(|svc| svc.store.get_bot(&config.bot_id).ok())
        else {
            Self::set_health_error(runtime, channel_id, "绑定的 Bot 不存在，已停止连接");
            return;
        };
        if bot.paused {
            let health = runtime.health_entry(channel_id);
            health.status = ImChannelStatus::Paused;
            health.last_error = None;
            return;
        }
        let health = runtime.health_entry(channel_id);
        health.status = ImChannelStatus::Connecting;
        health.last_error = None;
        health.connected_at = None;
        health.bot_username = None;
        if runtime.stopping.contains_key(channel_id) {
            return;
        }

        let secrets = credentials::load_secrets(self.store.root_dir(), &config.credential_ref);
        runtime.has_credentials.insert(
            channel_id.to_owned(),
            !config.platform.requires_secrets()
                || matches!(&secrets, Ok(Some(secrets)) if !secrets.is_empty()),
        );
        let secrets = match secrets {
            Ok(secrets) if !config.platform.requires_secrets() => secrets.unwrap_or_default(),
            Ok(Some(secrets)) if !secrets.is_empty() => secrets,
            Ok(_) => {
                Self::set_health_error(runtime, channel_id, "缺少渠道凭据，请重新填写或扫码登录");
                return;
            }
            Err(err) => {
                Self::set_health_error(runtime, channel_id, &err);
                return;
            }
        };

        let http = app.state::<AppState>().http();
        let inbox_dir = crate::bots::try_service(app)
            .and_then(|svc| svc.store.bot_home_dir_by_id(&config.bot_id).ok())
            .map(|p| p.join("inbox").join("im"))
            .unwrap_or_else(|| self.store.root_dir().join("inbox").join(channel_id));
        let initial_cursor = match config.platform {
            ImPlatform::Wechat => self.store.get_cursor(channel_id, "get_updates_buf"),
            ImPlatform::Telegram => self.store.get_cursor(channel_id, "tg_offset"),
            ImPlatform::Matrix => self
                .store
                .get_cursor(channel_id, "matrix_since")
                .filter(|value| !value.is_empty()),
            ImPlatform::Imessage => self
                .store
                .get_cursor(channel_id, "imessage_rowid")
                .filter(|value| !value.is_empty()),
            _ => None,
        };
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        let ctx = ChannelRuntimeContext {
            config,
            secrets,
            http,
            inbox_dir,
            initial_cursor,
        };
        match adapters::spawn_adapter(ctx, events_tx, cancel.clone()) {
            Ok(outbound) => {
                runtime.running.insert(
                    channel_id.to_owned(),
                    RunningChannel {
                        generation,
                        cancel,
                        outbound,
                    },
                );
                tauri::async_runtime::spawn(Self::pump_adapter_events(
                    app.clone(),
                    channel_id.to_owned(),
                    generation,
                    events_rx,
                ));
            }
            Err(err) => Self::set_health_error(runtime, channel_id, &err),
        }
    }

    async fn pump_adapter_events(
        app: AppHandle,
        channel_id: String,
        generation: u64,
        mut events: mpsc::UnboundedReceiver<AdapterEvent>,
    ) {
        let Some(gateway) = app.try_state::<ImGateway>() else {
            return;
        };
        while let Some(event) = events.recv().await {
            let changed = {
                let mut runtime = gateway.runtime.lock();
                let Some(running) = runtime
                    .running
                    .get(&channel_id)
                    .filter(|running| running.generation == generation)
                else {
                    continue;
                };
                match event {
                    AdapterEvent::Status {
                        status,
                        error,
                        bot_username,
                        reconnect_attempt,
                    } => {
                        let health = runtime.health_entry(&channel_id);
                        health.status = status;
                        health.last_error = error;
                        health.reconnect_attempt = reconnect_attempt;
                        if bot_username.is_some() {
                            health.bot_username = bot_username;
                        }
                        if status == ImChannelStatus::Connected {
                            health.connected_at = Some(now_secs());
                        }
                        true
                    }
                    AdapterEvent::CursorUpdate { key, value } => {
                        gateway.store.set_cursor(&channel_id, &key, &value);
                        false
                    }
                    AdapterEvent::Inbound(inbound) => {
                        let outbound = Arc::clone(&running.outbound);
                        let cancel = running.cancel.clone();
                        drop(runtime);
                        router::handle_inbound(app.clone(), outbound, inbound, generation, cancel);
                        continue;
                    }
                }
            };
            if changed {
                gateway.emit_changed(&app);
            }
        }

        // Only the adapter loop and its in-flight adapter handlers own event senders.
        let changed = {
            let mut runtime = gateway.runtime.lock();
            if runtime
                .stopping
                .get(&channel_id)
                .is_some_and(|old| old.generation == generation)
            {
                let old = runtime
                    .stopping
                    .remove(&channel_id)
                    .expect("matching transport");
                if old.restart {
                    gateway.reconcile_locked(&app, &channel_id, &mut runtime);
                }
                old.restart
            } else if runtime
                .running
                .get(&channel_id)
                .is_some_and(|live| live.generation == generation)
            {
                runtime.stop_channel(&channel_id, false, &gateway);
                runtime.stopping.remove(&channel_id);
                true
            } else {
                false
            }
        };
        if changed {
            gateway.emit_changed(&app);
        }
    }

    fn set_health_error(runtime: &mut ChannelRuntime, channel_id: &str, err: &str) {
        let health = runtime.health_entry(channel_id);
        health.status = ImChannelStatus::Error;
        health.last_error = Some(err.to_owned());
    }

    pub fn create_channel(
        &self,
        app: &AppHandle,
        input: ImChannelCreateInput,
    ) -> Result<ImChannelSummary, String> {
        let bot_id = input.bot_id.trim();
        let bot = crate::bots::service(app).store.get_bot(bot_id)?;
        let display_name = if input.display_name.trim().is_empty() {
            format!("{} · {}", input.platform.display_label(), bot.name)
        } else {
            input.display_name.trim().to_string()
        };
        input.secrets.validate_for(input.platform)?;
        input
            .platform_options
            .validate_options_for(input.platform)?;

        let id = new_channel_id();
        let credential_ref = credentials::new_credential_ref(&id);
        let fingerprint = credentials::compute_identity_fingerprint(
            input.platform,
            &input.secrets,
            &input.platform_options,
        );

        let mut allowed_senders = normalize_senders(&input.allowed_senders);
        // Auto-allowlist the scanned WeChat owner user ID so the owner can chat immediately.
        if input.platform == ImPlatform::Wechat {
            if let Some(owner_uid) = input
                .platform_options
                .wechat_owner_user_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !allowed_senders
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(owner_uid))
                {
                    allowed_senders.push(owner_uid.to_string());
                }
            }
        }

        let mut runtime = self.runtime.lock();
        self.store
            .check_fingerprint_conflict(input.platform, fingerprint.as_deref(), None)?;
        if !input.secrets.is_empty() {
            credentials::save_secrets(self.store.root_dir(), &credential_ref, &input.secrets)?;
        }

        let now = now_secs();
        let config = ImChannelConfig {
            id: id.clone(),
            platform: input.platform,
            bot_id: bot.id,
            display_name,
            enabled: input.enabled,
            credential_ref: credential_ref.clone(),
            identity_fingerprint: fingerprint,
            session_routing: input.session_routing,
            group_policy: input.group_policy,
            allowed_senders,
            require_pairing: input.require_pairing,
            stream_reply: input.stream_reply,
            proactive_push: input.proactive_push,
            proactive_chat_id: input
                .proactive_chat_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            platform_options: input.platform_options,
            created_at: now,
            updated_at: now,
        };

        if let Err(err) = self.store.insert_channel(&config) {
            credentials::delete_secrets(self.store.root_dir(), &credential_ref);
            return Err(err);
        }

        runtime.has_credentials.insert(id.clone(), true);
        self.reconcile_locked(app, &id, &mut runtime);
        drop(runtime);
        self.publish_snapshot(app)?
            .channels
            .into_iter()
            .find(|c| c.config.id == id)
            .ok_or_else(|| "创建渠道后读取快照失败".to_string())
    }

    pub fn update_channel(
        &self,
        app: &AppHandle,
        id: &str,
        patch: ImChannelUpdateInput,
    ) -> Result<ImChannelSummary, String> {
        let mut runtime = self.runtime.lock();
        let existing = self
            .store
            .get_channel(id)?
            .ok_or_else(|| format!("消息渠道不存在: {id}"))?;
        if let Some(target_bot_id) = patch.bot_id.as_deref() {
            crate::bots::service(app)
                .store
                .get_bot(target_bot_id.trim())?;
        }

        let options = patch
            .platform_options
            .as_ref()
            .unwrap_or(&existing.platform_options);
        options.validate_options_for(existing.platform)?;
        let incoming = patch.secrets.as_ref().filter(|secrets| !secrets.is_empty());
        let identity_options_changed = match existing.platform {
            ImPlatform::Onebot | ImPlatform::Mattermost | ImPlatform::Matrix => {
                options.server_url != existing.platform_options.server_url
            }
            ImPlatform::Imessage => {
                options.imessage_db_path != existing.platform_options.imessage_db_path
            }
            _ => false,
        };

        let mut credential_update = None;
        let mut fingerprint = None;
        if incoming.is_some() || identity_options_changed {
            let previous =
                credentials::load_secrets(self.store.root_dir(), &existing.credential_ref)?;
            let next = match incoming {
                Some(incoming) => {
                    let merged = credentials::merge_secrets(previous.clone(), incoming.clone());
                    merged.validate_for(existing.platform)?;
                    merged
                }
                None => previous.clone().unwrap_or_default(),
            };
            let credentials_changed = incoming.is_some() && previous.as_ref() != Some(&next);
            if credentials_changed || identity_options_changed {
                let fp =
                    credentials::compute_identity_fingerprint(existing.platform, &next, options);
                self.store.check_fingerprint_conflict(
                    existing.platform,
                    fp.as_deref(),
                    Some(id),
                )?;
                fingerprint = Some(fp);
            }
            if credentials_changed {
                credentials::save_secrets(self.store.root_dir(), &existing.credential_ref, &next)?;
                credential_update = Some(previous);
            }
        }
        let updated = match self.store.update_channel(id, &patch, fingerprint) {
            Ok(config) => config,
            Err(err) => {
                if let Some(prev) = credential_update {
                    if let Some(prev) = prev {
                        credentials::save_secrets(
                            self.store.root_dir(),
                            &existing.credential_ref,
                            &prev,
                        )
                        .map_err(|restore| format!("{err}；恢复原凭据失败：{restore}"))?;
                    } else {
                        credentials::delete_secrets(
                            self.store.root_dir(),
                            &existing.credential_ref,
                        );
                    }
                }
                return Err(err);
            }
        };
        if credential_update.is_some() {
            runtime.has_credentials.insert(id.to_owned(), true);
            if existing.platform == ImPlatform::Telegram {
                self.store.set_cursor(id, "tg_offset", "");
            }
        }
        if existing.identity_fingerprint != updated.identity_fingerprint {
            match existing.platform {
                ImPlatform::Matrix => self.store.set_cursor(id, "matrix_since", ""),
                ImPlatform::Imessage => self.store.set_cursor(id, "imessage_rowid", ""),
                _ => {}
            }
        }
        if credential_update.is_some()
            || existing.enabled != updated.enabled
            || existing.bot_id != updated.bot_id
            || !existing
                .platform_options
                .transport_options_equal(&updated.platform_options)
        {
            self.reconcile_locked(app, id, &mut runtime);
        }
        drop(runtime);
        self.publish_snapshot(app)?
            .channels
            .into_iter()
            .find(|c| c.config.id == id)
            .ok_or_else(|| "更新渠道后读取快照失败".to_string())
    }

    pub fn delete_channel(&self, app: &AppHandle, id: &str) -> Result<(), String> {
        let mut runtime = self.runtime.lock();
        if let Some(removed) = self.store.delete_channel(id)? {
            credentials::delete_secrets(self.store.root_dir(), &removed.credential_ref);
        }
        runtime.stop_channel(id, false, self);
        runtime.health.remove(id);
        runtime.has_credentials.remove(id);
        drop(runtime);
        self.emit_changed(app);
        Ok(())
    }

    pub async fn test_channel(
        &self,
        app: &AppHandle,
        channel_id: Option<&str>,
        platform: ImPlatform,
        secrets_patch: Option<ImChannelSecrets>,
        options: Option<ImPlatformOptions>,
    ) -> ImTestResult {
        let stored = channel_id.and_then(|id| self.store.get_channel(id).ok().flatten());
        let secrets_patch = secrets_patch.filter(|secrets| !secrets.is_empty());
        let live_single_connection = stored.as_ref().filter(|config| {
            config.platform == platform
                && matches!(platform, ImPlatform::Wecom | ImPlatform::Wechat)
                && self.is_channel_connected(&config.id)
        });
        if let Some(config) = live_single_connection.filter(|_| secrets_patch.is_none()) {
            return self.live_test_result(&config.id);
        }
        let stored_secrets = stored.as_ref().and_then(|config| {
            credentials::load_secrets(self.store.root_dir(), &config.credential_ref)
                .ok()
                .flatten()
        });
        let resolved_secrets = match secrets_patch {
            Some(patch) => credentials::merge_secrets(stored_secrets.clone(), patch),
            None => stored_secrets.clone().unwrap_or_default(),
        };
        if let Some(config) =
            live_single_connection.filter(|_| stored_secrets.as_ref() == Some(&resolved_secrets))
        {
            return self.live_test_result(&config.id);
        }
        let options = options
            .or_else(|| stored.map(|config| config.platform_options))
            .unwrap_or_default();
        let http = app.state::<AppState>().http();
        adapters::test_connection(&http, platform, &resolved_secrets, &options).await
    }

    fn live_test_result(&self, channel_id: &str) -> ImTestResult {
        let health = self.channel_health(channel_id);
        ImTestResult {
            ok: health.status == ImChannelStatus::Connected,
            message: if health.status == ImChannelStatus::Connected {
                "当前渠道已连接".into()
            } else {
                "渠道连接状态已变化，请重试".into()
            },
            bot_username: health.bot_username,
        }
    }

    pub async fn approve_pairing(&self, app: &AppHandle, code: &str) -> Result<ImSnapshot, String> {
        let (req, running) = {
            let runtime = self.runtime.lock();
            let Some(req) = self.store.approve_pairing(code)? else {
                return Err("配对码不存在或已过期".into());
            };
            let running = runtime.running.get(&req.channel_id).cloned();
            (req, running)
        };
        if let Some(running) = running {
            let chat_id = if req.platform == ImPlatform::Dingtalk
                && !req.is_group
                && !req.sender_id.is_empty()
            {
                req.sender_id
            } else {
                req.chat_id
            };
            let target = ImOutboundTarget {
                chat_id,
                thread_id: None,
                is_group: req.is_group,
                reply_to_message_id: None,
                reply_token: req.reply_token,
            };
            let _ = running
                .cancel
                .run_until_cancelled(running.outbound.send_text(
                    &target,
                    "✅ 桌面端已批准你的配对请求，现在可以直接发送消息对话啦！",
                ))
                .await;
        }
        self.publish_snapshot(app)
    }

    pub fn reject_pairing(&self, app: &AppHandle, code: &str) -> Result<ImSnapshot, String> {
        self.store.delete_pairing(code)?;
        self.publish_snapshot(app)
    }

    pub(crate) fn put_qr_session(&self, session_id: String, pending: QrPendingSession) {
        let mut map = self.qr_sessions.lock();
        let now = now_secs();
        map.retain(|_, session| session.expires_at() > now);
        map.insert(session_id, pending);
    }

    pub(crate) fn get_qr_session(&self, session_id: &str) -> Option<QrPendingSession> {
        let mut sessions = self.qr_sessions.lock();
        let now = now_secs();
        sessions.retain(|_, session| session.expires_at() > now);
        sessions.get(session_id).cloned()
    }

    pub(crate) fn remove_qr_session(&self, session_id: &str) {
        self.qr_sessions.lock().remove(session_id);
    }

    pub fn shutdown_all(&self) {
        let mut runtime = self.runtime.lock();
        runtime.shutdown = true;
        for (_, channel) in runtime.running.drain() {
            channel.cancel.cancel();
        }
        self.debouncer.clear();
        *self.inbound_ux.lock() = ImInboundUx::default();
        runtime.stopping.clear();
    }
}

// ===== Cross-Domain Hooks (Called by lib.rs, protocol.rs, bots, scheduled_tasks) =====

pub fn start_all(app: &AppHandle) {
    let Some(gw) = app.try_state::<ImGateway>() else {
        return;
    };
    if let Ok(channels) = gw.store.list_channels() {
        for ch in channels {
            if ch.enabled {
                gw.reconcile_channel(app, &ch.id);
            }
        }
    }
}

pub fn shutdown(app: &AppHandle) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        gw.shutdown_all();
    }
}

pub fn observe_protocol<R: tauri::Runtime>(app: &AppHandle<R>, event: &ChatProtocolEvent) {
    if let Some(gw) = app.try_state::<ImGateway>() {
        gw.active_turns.observe_protocol(event);
    }
}

pub fn on_bot_pause_changed(app: &AppHandle, bot_id: &str) {
    let Some(gw) = app.try_state::<ImGateway>() else {
        return;
    };
    if let Ok(channels) = gw.store.channels_for_bot(bot_id) {
        for ch in channels {
            gw.reconcile_channel(app, &ch.id);
        }
    }
}

pub fn on_bot_deleted(app: &AppHandle, bot_id: &str) {
    let Some(gw) = app.try_state::<ImGateway>() else {
        return;
    };
    let mut runtime = gw.runtime.lock();
    if let Ok(channels) = gw.store.delete_channels_for_bot(bot_id) {
        for ch in channels {
            runtime.stop_channel(&ch.id, false, &gw);
            credentials::delete_secrets(gw.store.root_dir(), &ch.credential_ref);
            runtime.health.remove(&ch.id);
            runtime.has_credentials.remove(&ch.id);
        }
        drop(runtime);
        gw.emit_changed(app);
    }
}

pub fn notify_proactive_for_bot(app: &AppHandle, bot_id: &str, title: &str, body: &str) {
    router::notify_proactive_for_bot(app, bot_id, title, body);
}
