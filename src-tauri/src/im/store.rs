//! SQLite persistence for Kivio's global IM channel registry, thread bindings,
//! bounded deduplication ledger, and stranger pairing requests.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use rand::Rng;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use uuid::Uuid;

use super::types::{
    ImChannelConfig, ImChannelUpdateInput, ImGroupPolicy, ImInboundMessage, ImPairingRequest,
    ImPlatform, ImPlatformOptions, ImSessionRouting, ImThreadBinding,
};

const PAIRING_CAP_PER_CHANNEL: i64 = 32;
const PAIRING_COOLDOWN_SECS: i64 = 300;
const PAIRING_TTL_SECS: i64 = 15 * 60;
const DEDUP_KEEP_PER_CHANNEL: i64 = 4096;
const DEDUP_MAX_AGE_SECS: i64 = 7 * 24 * 3600;
const PAIRING_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

pub struct ImStore {
    root: PathBuf,
    db: Mutex<Connection>,
    dedup_inserts: AtomicU64,
}

impl ImStore {
    pub fn open(root: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&root).map_err(|e| format!("create im root dir: {e}"))?;
        let db_path = root.join("im.sqlite");
        let mut conn =
            Connection::open(&db_path).map_err(|e| format!("open im.sqlite failed: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;",
        )
        .map_err(|e| format!("configure im.sqlite pragmas: {e}"))?;
        init_schema(&mut conn)?;
        Ok(Self {
            root,
            db: Mutex::new(conn),
            dedup_inserts: AtomicU64::new(0),
        })
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn list_channels(&self) -> Result<Vec<ImChannelConfig>, String> {
        let conn = self.db.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, platform, bot_id, display_name, enabled, credential_ref,
                        identity_fingerprint, session_routing, group_policy, allowed_senders_json,
                        require_pairing, stream_reply, proactive_push, proactive_chat_id,
                        platform_options_json, created_at, updated_at
                 FROM im_channels
                 ORDER BY created_at ASC, id ASC",
            )
            .map_err(|e| format!("query im_channels: {e}"))?;
        let rows = stmt
            .query_map([], row_to_channel)
            .map_err(|e| format!("map im_channels: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read im_channel row: {e}"))?);
        }
        Ok(out)
    }

    pub fn get_channel(&self, id: &str) -> Result<Option<ImChannelConfig>, String> {
        read_channel(&self.db.lock(), id)
    }

    pub fn channels_for_bot(&self, bot_id: &str) -> Result<Vec<ImChannelConfig>, String> {
        let all = self.list_channels()?;
        Ok(all.into_iter().filter(|c| c.bot_id == bot_id).collect())
    }

    /// Reject duplicate identity fingerprints across channels so two channels never
    /// connect simultaneously to the same upstream bot account (e.g., WeChat 403 / Feishu steal).
    pub fn check_fingerprint_conflict(
        &self,
        platform: ImPlatform,
        fingerprint: Option<&str>,
        exclude_channel_id: Option<&str>,
    ) -> Result<(), String> {
        check_fingerprint_conflict(&self.db.lock(), platform, fingerprint, exclude_channel_id)
    }

    pub fn insert_channel(&self, channel: &ImChannelConfig) -> Result<(), String> {
        let allowed_json = serde_json::to_string(&channel.allowed_senders)
            .map_err(|e| format!("serialize allowed_senders: {e}"))?;
        let options_json = serde_json::to_string(&channel.platform_options)
            .map_err(|e| format!("serialize platform_options: {e}"))?;
        let mut conn = self.db.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin im_channel insert: {e}"))?;
        check_fingerprint_conflict(
            &tx,
            channel.platform,
            channel.identity_fingerprint.as_deref(),
            None,
        )?;
        tx.execute(
            "INSERT INTO im_channels (
                id, platform, bot_id, display_name, enabled, credential_ref,
                identity_fingerprint, session_routing, group_policy, allowed_senders_json,
                require_pairing, stream_reply, proactive_push, proactive_chat_id,
                platform_options_json, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                channel.id,
                channel.platform.as_str(),
                channel.bot_id,
                channel.display_name,
                i64::from(channel.enabled),
                channel.credential_ref,
                channel.identity_fingerprint,
                channel.session_routing.as_str(),
                channel.group_policy.as_str(),
                allowed_json,
                i64::from(channel.require_pairing),
                i64::from(channel.stream_reply),
                i64::from(channel.proactive_push),
                channel.proactive_chat_id,
                options_json,
                channel.created_at,
                channel.updated_at,
            ],
        )
        .map_err(|e| format!("insert im_channel: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit im_channel insert: {e}"))?;
        Ok(())
    }

    pub fn update_channel(
        &self,
        id: &str,
        patch: &ImChannelUpdateInput,
        next_fingerprint: Option<Option<String>>,
    ) -> Result<ImChannelConfig, String> {
        let mut conn = self.db.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin im_channel update: {e}"))?;
        let mut current = read_channel(&tx, id)?.ok_or_else(|| format!("消息渠道不存在: {id}"))?;
        let previous_bot_id = current.bot_id.clone();
        let wechat_credentials_changed =
            current.platform == ImPlatform::Wechat && next_fingerprint.is_some();
        let wechat_account_changed = wechat_credentials_changed
            && next_fingerprint
                .as_ref()
                .is_some_and(|fingerprint| fingerprint != &current.identity_fingerprint);
        if let Some(bot_id) = patch
            .bot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            current.bot_id = bot_id.to_string();
        }
        if let Some(name) = patch
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            current.display_name = name.to_string();
        }
        if let Some(enabled) = patch.enabled {
            current.enabled = enabled;
        }
        if let Some(fp_opt) = next_fingerprint {
            current.identity_fingerprint = fp_opt;
        }
        if let Some(routing) = patch.session_routing {
            current.session_routing = routing;
        }
        if let Some(group_policy) = patch.group_policy {
            current.group_policy = group_policy;
        }
        if let Some(senders) = &patch.allowed_senders {
            current.allowed_senders = normalize_senders(senders);
        }
        if let Some(req_pairing) = patch.require_pairing {
            current.require_pairing = req_pairing;
        }
        if let Some(stream_reply) = patch.stream_reply {
            current.stream_reply = stream_reply;
        }
        if let Some(proactive_push) = patch.proactive_push {
            current.proactive_push = proactive_push;
        }
        if let Some(chat_opt) = &patch.proactive_chat_id {
            current.proactive_chat_id = chat_opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if let Some(opts) = &patch.platform_options {
            current.platform_options = opts.clone();
        }
        current.updated_at = now_secs();

        check_fingerprint_conflict(
            &tx,
            current.platform,
            current.identity_fingerprint.as_deref(),
            Some(&current.id),
        )?;

        let allowed_json = serde_json::to_string(&current.allowed_senders)
            .map_err(|e| format!("serialize allowed_senders: {e}"))?;
        let options_json = serde_json::to_string(&current.platform_options)
            .map_err(|e| format!("serialize platform_options: {e}"))?;
        tx.execute(
            "UPDATE im_channels SET
                bot_id = ?2,
                display_name = ?3,
                enabled = ?4,
                identity_fingerprint = ?5,
                session_routing = ?6,
                group_policy = ?7,
                allowed_senders_json = ?8,
                require_pairing = ?9,
                stream_reply = ?10,
                proactive_push = ?11,
                proactive_chat_id = ?12,
                platform_options_json = ?13,
                updated_at = ?14
             WHERE id = ?1",
            params![
                current.id,
                current.bot_id,
                current.display_name,
                i64::from(current.enabled),
                current.identity_fingerprint,
                current.session_routing.as_str(),
                current.group_policy.as_str(),
                allowed_json,
                i64::from(current.require_pairing),
                i64::from(current.stream_reply),
                i64::from(current.proactive_push),
                current.proactive_chat_id,
                options_json,
                current.updated_at,
            ],
        )
        .map_err(|e| format!("update im_channel: {e}"))?;
        if current.bot_id != previous_bot_id || wechat_account_changed {
            delete_thread_bindings_for_channel(&tx, id)?;
        }
        if wechat_credentials_changed {
            tx.execute(
                "UPDATE im_thread_bindings SET last_reply_token = NULL WHERE channel_id = ?1",
                params![id],
            )
            .map_err(|e| format!("clear old WeChat reply tokens: {e}"))?;
            tx.execute(
                "DELETE FROM im_cursors WHERE channel_id = ?1 AND key = 'get_updates_buf'",
                params![id],
            )
            .map_err(|e| format!("reset WeChat cursor: {e}"))?;
            tx.execute("DELETE FROM im_pairings WHERE channel_id = ?1", params![id])
                .map_err(|e| format!("clear WeChat pairings: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("commit im_channel update: {e}"))?;
        Ok(current)
    }

    pub fn delete_channel(&self, id: &str) -> Result<Option<ImChannelConfig>, String> {
        let existing = self.get_channel(id)?;
        let conn = self.db.lock();
        conn.execute("DELETE FROM im_channels WHERE id = ?1", params![id])
            .map_err(|e| format!("delete im_channel: {e}"))?;
        Ok(existing)
    }

    pub fn delete_channels_for_bot(&self, bot_id: &str) -> Result<Vec<ImChannelConfig>, String> {
        let channels = self.channels_for_bot(bot_id)?;
        let conn = self.db.lock();
        conn.execute("DELETE FROM im_channels WHERE bot_id = ?1", params![bot_id])
            .map_err(|e| format!("delete bot im_channels: {e}"))?;
        Ok(channels)
    }

    pub fn remove_allowed_sender(&self, channel_id: &str, sender_id: &str) -> Result<(), String> {
        let sender = sender_id.trim();
        edit_allowed_senders(&self.db.lock(), channel_id, |senders| {
            senders.retain(|allowed| !allowed.eq_ignore_ascii_case(sender));
        })
    }

    // ===== Deduplication =====

    /// Returns `true` if this message was newly recorded (should be processed),
    /// `false` if already seen (duplicate retry, must be skipped).
    pub fn mark_message_seen(&self, channel_id: &str, platform_message_id: &str) -> bool {
        let msg_id = platform_message_id.trim();
        if msg_id.is_empty() {
            return true;
        }
        let now = now_secs();
        let conn = self.db.lock();
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO im_dedup (channel_id, platform_message_id, seen_at)
                 VALUES (?1, ?2, ?3)",
                params![channel_id, msg_id, now],
            )
            .unwrap_or(0);
        if inserted == 0 {
            return false;
        }
        if self.dedup_inserts.fetch_add(1, Ordering::Relaxed) % 128 == 127 {
            let _ = conn.execute(
                "DELETE FROM im_dedup WHERE seen_at < ?1",
                params![now - DEDUP_MAX_AGE_SECS],
            );
            let _ = conn.execute(
                "DELETE FROM im_dedup WHERE rowid IN (
                    SELECT rowid FROM (
                        SELECT rowid, row_number() OVER (
                            PARTITION BY channel_id ORDER BY seen_at DESC, rowid DESC
                        ) AS position FROM im_dedup
                    ) WHERE position > ?1
                )",
                params![DEDUP_KEEP_PER_CHANNEL],
            );
        }
        true
    }

    // ===== Thread Bindings & Context Token Persistence =====

    pub fn get_thread_binding(
        &self,
        channel_id: &str,
        external_thread_key: &str,
    ) -> Result<Option<ImThreadBinding>, String> {
        let conn = self.db.lock();
        conn.query_row(
            "SELECT channel_id, external_thread_key, conversation_id, last_chat_id,
                    last_sender_id, last_reply_token, is_group, updated_at
             FROM im_thread_bindings
             WHERE channel_id = ?1 AND external_thread_key = ?2",
            params![channel_id, external_thread_key],
            row_to_thread_binding,
        )
        .optional()
        .map_err(|e| format!("get im_thread_binding: {e}"))
    }

    pub fn upsert_thread_binding(&self, binding: &ImThreadBinding) -> Result<(), String> {
        let conn = self.db.lock();
        conn.execute(
            "INSERT INTO im_thread_bindings (
                channel_id, external_thread_key, conversation_id, last_chat_id,
                last_sender_id, last_reply_token, is_group, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(channel_id, external_thread_key) DO UPDATE SET
                conversation_id = excluded.conversation_id,
                last_chat_id = excluded.last_chat_id,
                last_sender_id = excluded.last_sender_id,
                last_reply_token = CASE
                    WHEN excluded.last_chat_id = im_thread_bindings.last_chat_id
                    THEN COALESCE(excluded.last_reply_token, im_thread_bindings.last_reply_token)
                    ELSE excluded.last_reply_token END,
                is_group = excluded.is_group,
                updated_at = excluded.updated_at",
            params![
                binding.channel_id,
                binding.external_thread_key,
                binding.conversation_id,
                binding.last_chat_id,
                binding.last_sender_id,
                binding.last_reply_token,
                i64::from(binding.is_group),
                binding.updated_at,
            ],
        )
        .map_err(|e| format!("upsert im_thread_binding: {e}"))?;
        Ok(())
    }

    pub fn delete_thread_binding(
        &self,
        channel_id: &str,
        external_thread_key: &str,
    ) -> Result<(), String> {
        let conn = self.db.lock();
        conn.execute(
            "DELETE FROM im_thread_bindings WHERE channel_id = ?1 AND external_thread_key = ?2",
            params![channel_id, external_thread_key],
        )
        .map_err(|e| format!("delete im_thread_binding: {e}"))?;
        Ok(())
    }

    pub fn get_latest_binding_for_chat(
        &self,
        channel_id: &str,
        chat_id: &str,
    ) -> Result<Option<ImThreadBinding>, String> {
        self.latest_binding_for_channel(channel_id, Some(chat_id))
    }

    pub fn latest_binding_for_channel(
        &self,
        channel_id: &str,
        chat_id: Option<&str>,
    ) -> Result<Option<ImThreadBinding>, String> {
        let conn = self.db.lock();
        conn.query_row(
            "SELECT channel_id, external_thread_key, conversation_id, last_chat_id,
                    last_sender_id, last_reply_token, is_group, updated_at
             FROM im_thread_bindings
             WHERE channel_id = ?1 AND (?2 IS NULL OR last_chat_id = ?2)
             ORDER BY updated_at DESC, rowid DESC
             LIMIT 1",
            params![channel_id, chat_id],
            row_to_thread_binding,
        )
        .optional()
        .map_err(|e| format!("latest thread binding: {e}"))
    }

    // ===== Pairing Requests =====

    /// Record current reply context on every request and reserve the notification slot atomically.
    pub fn create_or_reuse_pairing(
        &self,
        msg: &ImInboundMessage,
    ) -> Result<Option<ImPairingRequest>, String> {
        let now = now_secs();
        let mut conn = self.db.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin pairing request: {e}"))?;
        tx.execute(
            "DELETE FROM im_pairings WHERE expires_at <= ?1",
            params![now],
        )
        .map_err(|e| format!("prune expired pairings: {e}"))?;

        let existing = tx
            .query_row(
                "SELECT code, channel_id, platform, sender_id, sender_name, chat_id,
                        sample_text, created_at, expires_at, is_group, reply_token, last_notified_at
                 FROM im_pairings
                 WHERE channel_id = ?1 AND sender_id = ?2
                 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                params![msg.channel_id, msg.sender_id],
                row_to_pairing,
            )
            .optional()
            .map_err(|e| format!("query existing pairing: {e}"))?;
        if existing.is_none() {
            tx.execute(
                "DELETE FROM im_pairings WHERE channel_id = ?1 AND code NOT IN (
                     SELECT code FROM im_pairings WHERE channel_id = ?1
                     ORDER BY created_at DESC, rowid DESC LIMIT ?2
                 )",
                params![msg.channel_id, PAIRING_CAP_PER_CHANNEL - 1],
            )
            .map_err(|e| format!("cap pending pairings: {e}"))?;
        }

        let mut req = if let Some(existing) = existing {
            existing
        } else {
            let code = loop {
                let code = generate_pairing_code();
                let taken = tx
                    .query_row(
                        "SELECT 1 FROM im_pairings WHERE code = ?1",
                        params![code],
                        |_| Ok(()),
                    )
                    .optional()
                    .map_err(|e| format!("check pairing code: {e}"))?;
                if taken.is_none() {
                    break code;
                }
            };
            ImPairingRequest {
                code,
                channel_id: msg.channel_id.clone(),
                platform: msg.platform,
                sender_id: msg.sender_id.clone(),
                sender_name: None,
                chat_id: String::new(),
                sample_text: String::new(),
                created_at: now,
                expires_at: now + PAIRING_TTL_SECS,
                is_group: false,
                reply_token: None,
                last_notified_at: 0,
            }
        };
        let notify =
            req.last_notified_at == 0 || now - req.last_notified_at >= PAIRING_COOLDOWN_SECS;
        if notify {
            req.last_notified_at = now;
        }
        req.sender_name.clone_from(&msg.sender_name);
        if msg.reply_token.is_some() || req.chat_id != msg.chat_id || req.is_group != msg.is_group {
            req.reply_token.clone_from(&msg.reply_token);
        }
        req.chat_id.clone_from(&msg.chat_id);
        req.is_group = msg.is_group;
        req.sample_text = msg.text.trim().chars().take(160).collect();

        tx.execute(
            "INSERT INTO im_pairings (
                code, channel_id, platform, sender_id, sender_name, chat_id,
                sample_text, created_at, expires_at, is_group, reply_token, last_notified_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(code) DO UPDATE SET
                sender_name = excluded.sender_name, chat_id = excluded.chat_id,
                sample_text = excluded.sample_text, is_group = excluded.is_group,
                reply_token = excluded.reply_token, last_notified_at = excluded.last_notified_at",
            params![
                req.code,
                req.channel_id,
                req.platform.as_str(),
                req.sender_id,
                req.sender_name,
                req.chat_id,
                req.sample_text,
                req.created_at,
                req.expires_at,
                req.is_group,
                req.reply_token,
                req.last_notified_at,
            ],
        )
        .map_err(|e| format!("save im_pairing: {e}"))?;
        tx.commit()
            .map_err(|e| format!("commit pairing request: {e}"))?;
        Ok(notify.then_some(req))
    }

    pub fn list_active_pairings(&self) -> Result<Vec<ImPairingRequest>, String> {
        let now = now_secs();
        let conn = self.db.lock();
        let _ = conn.execute(
            "DELETE FROM im_pairings WHERE expires_at <= ?1",
            params![now],
        );
        let mut stmt = conn
            .prepare(
                "SELECT code, channel_id, platform, sender_id, sender_name, chat_id,
                        sample_text, created_at, expires_at, is_group, reply_token, last_notified_at
                 FROM im_pairings
                 WHERE expires_at > ?1
                 ORDER BY created_at DESC",
            )
            .map_err(|e| format!("query im_pairings: {e}"))?;
        let rows = stmt
            .query_map(params![now], row_to_pairing)
            .map_err(|e| format!("map im_pairings: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read pairing row: {e}"))?);
        }
        Ok(out)
    }

    pub fn approve_pairing(&self, code: &str) -> Result<Option<ImPairingRequest>, String> {
        let normalized = code.trim().to_ascii_uppercase();
        let now = now_secs();
        let mut conn = self.db.lock();
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin pairing approval: {e}"))?;
        let found = tx
            .query_row(
                "SELECT code, channel_id, platform, sender_id, sender_name, chat_id,
                        sample_text, created_at, expires_at, is_group, reply_token, last_notified_at
                 FROM im_pairings
                 WHERE code = ?1 AND expires_at > ?2",
                params![normalized, now],
                row_to_pairing,
            )
            .optional()
            .map_err(|e| format!("take pairing: {e}"))?;
        if let Some(req) = &found {
            let sender = req.sender_id.trim();
            if sender.is_empty() {
                return Err("发送者 ID 不能为空".into());
            }
            edit_allowed_senders(&tx, &req.channel_id, |senders| {
                if !senders
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(sender))
                {
                    senders.push(sender.to_owned());
                }
            })?;
            tx.execute(
                "DELETE FROM im_pairings WHERE code = ?1",
                params![normalized],
            )
            .map_err(|e| format!("remove approved pairing: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("commit pairing approval: {e}"))?;
        Ok(found)
    }

    pub fn delete_pairing(&self, code: &str) -> Result<(), String> {
        let normalized = code.trim().to_ascii_uppercase();
        let conn = self.db.lock();
        conn.execute(
            "DELETE FROM im_pairings WHERE code = ?1",
            params![normalized],
        )
        .map_err(|e| format!("delete pairing: {e}"))?;
        Ok(())
    }

    // ===== Cursor KV (e.g., WeChat get_updates_buf) =====

    pub fn get_cursor(&self, channel_id: &str, key: &str) -> Option<String> {
        let conn = self.db.lock();
        conn.query_row(
            "SELECT value FROM im_cursors WHERE channel_id = ?1 AND key = ?2",
            params![channel_id, key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn set_cursor(&self, channel_id: &str, key: &str, value: &str) {
        let conn = self.db.lock();
        let _ = conn.execute(
            "INSERT INTO im_cursors (channel_id, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(channel_id, key) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at",
            params![channel_id, key, value, now_secs()],
        );
    }
}

fn read_channel(conn: &Connection, id: &str) -> Result<Option<ImChannelConfig>, String> {
    conn.query_row(
        "SELECT id, platform, bot_id, display_name, enabled, credential_ref,
                identity_fingerprint, session_routing, group_policy, allowed_senders_json,
                require_pairing, stream_reply, proactive_push, proactive_chat_id,
                platform_options_json, created_at, updated_at
         FROM im_channels
         WHERE id = ?1",
        params![id],
        row_to_channel,
    )
    .optional()
    .map_err(|e| format!("get im_channel {id}: {e}"))
}

fn edit_allowed_senders(
    conn: &Connection,
    channel_id: &str,
    edit: impl FnOnce(&mut Vec<String>),
) -> Result<(), String> {
    let encoded: String = conn
        .query_row(
            "SELECT allowed_senders_json FROM im_channels WHERE id = ?1",
            params![channel_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("read channel allowlist: {e}"))?
        .ok_or_else(|| format!("消息渠道不存在: {channel_id}"))?;
    let mut senders = serde_json::from_str(&encoded).unwrap_or_default();
    edit(&mut senders);
    let encoded =
        serde_json::to_string(&senders).map_err(|e| format!("encode channel allowlist: {e}"))?;
    conn.execute(
        "UPDATE im_channels SET allowed_senders_json = ?2, updated_at = ?3 WHERE id = ?1",
        params![channel_id, encoded, now_secs()],
    )
    .map_err(|e| format!("save channel allowlist: {e}"))?;
    Ok(())
}

fn check_fingerprint_conflict(
    conn: &Connection,
    platform: ImPlatform,
    fingerprint: Option<&str>,
    exclude_channel_id: Option<&str>,
) -> Result<(), String> {
    let Some(fp) = fingerprint.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let conflict: Option<(String, String)> = conn
        .query_row(
            "SELECT id, display_name FROM im_channels
             WHERE platform = ?1 AND identity_fingerprint = ?2
               AND (?3 IS NULL OR id != ?3)
             LIMIT 1",
            params![platform.as_str(), fp, exclude_channel_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("check fingerprint conflict: {e}"))?;
    if let Some((_id, name)) = conflict {
        return Err(format!(
            "该{}机器人账号已绑定到渠道「{}」，请直接编辑或换绑原渠道，避免同账号双连冲突。",
            platform.display_label(),
            name
        ));
    }
    Ok(())
}

fn delete_thread_bindings_for_channel(conn: &Connection, channel_id: &str) -> Result<(), String> {
    conn.execute(
        "DELETE FROM im_thread_bindings WHERE channel_id = ?1",
        params![channel_id],
    )
    .map_err(|e| format!("clear channel thread bindings: {e}"))?;
    Ok(())
}

pub fn new_channel_id() -> String {
    format!("im_{}", Uuid::new_v4().simple())
}

pub fn normalize_senders(senders: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in senders {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
        {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn generate_pairing_code() -> String {
    let mut rng = rand::thread_rng();
    (0..6)
        .map(|_| {
            let idx = rng.gen_range(0..PAIRING_ALPHABET.len());
            PAIRING_ALPHABET[idx] as char
        })
        .collect()
}

fn init_schema(conn: &mut Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS im_channels (
            id                    TEXT PRIMARY KEY,
            platform              TEXT NOT NULL,
            bot_id                TEXT NOT NULL,
            display_name          TEXT NOT NULL,
            enabled               INTEGER NOT NULL DEFAULT 1,
            credential_ref        TEXT NOT NULL,
            identity_fingerprint  TEXT,
            session_routing       TEXT NOT NULL DEFAULT 'smart',
            group_policy          TEXT NOT NULL DEFAULT 'mention_only',
            allowed_senders_json  TEXT NOT NULL DEFAULT '[]',
            require_pairing       INTEGER NOT NULL DEFAULT 1,
            stream_reply          INTEGER NOT NULL DEFAULT 1,
            proactive_push        INTEGER NOT NULL DEFAULT 1,
            proactive_chat_id     TEXT,
            platform_options_json TEXT NOT NULL DEFAULT '{}',
            created_at            INTEGER NOT NULL,
            updated_at            INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_im_channels_bot ON im_channels(bot_id);
         CREATE INDEX IF NOT EXISTS idx_im_channels_fp ON im_channels(platform, identity_fingerprint);

         CREATE TABLE IF NOT EXISTS im_thread_bindings (
            channel_id            TEXT NOT NULL REFERENCES im_channels(id) ON DELETE CASCADE,
            external_thread_key   TEXT NOT NULL,
            conversation_id       TEXT NOT NULL,
            last_chat_id          TEXT NOT NULL,
            last_sender_id        TEXT NOT NULL,
            last_reply_token      TEXT,
            is_group              INTEGER NOT NULL DEFAULT 0,
            updated_at            INTEGER NOT NULL,
            PRIMARY KEY (channel_id, external_thread_key)
         );

         CREATE TABLE IF NOT EXISTS im_dedup (
            channel_id            TEXT NOT NULL REFERENCES im_channels(id) ON DELETE CASCADE,
            platform_message_id   TEXT NOT NULL,
            seen_at               INTEGER NOT NULL,
            PRIMARY KEY (channel_id, platform_message_id)
         );
         CREATE INDEX IF NOT EXISTS idx_im_dedup_seen ON im_dedup(channel_id, seen_at);

         CREATE TABLE IF NOT EXISTS im_pairings (
            code                  TEXT PRIMARY KEY,
            channel_id            TEXT NOT NULL REFERENCES im_channels(id) ON DELETE CASCADE,
            platform              TEXT NOT NULL,
            sender_id             TEXT NOT NULL,
            sender_name           TEXT,
            chat_id               TEXT NOT NULL,
            sample_text           TEXT NOT NULL,
            created_at            INTEGER NOT NULL,
            expires_at            INTEGER NOT NULL,
            is_group              INTEGER NOT NULL DEFAULT 0,
            reply_token           TEXT,
            last_notified_at      INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_im_pairings_channel_sender ON im_pairings(channel_id, sender_id);

         CREATE TABLE IF NOT EXISTS im_cursors (
            channel_id            TEXT NOT NULL REFERENCES im_channels(id) ON DELETE CASCADE,
            key                   TEXT NOT NULL,
            value                 TEXT NOT NULL,
            updated_at            INTEGER NOT NULL,
            PRIMARY KEY (channel_id, key)
         );",
    )
    .map_err(|e| format!("init im.sqlite schema: {e}"))?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| format!("begin im_pairings migration: {e}"))?;
    let columns = {
        let mut info = tx
            .prepare("PRAGMA table_info(im_pairings)")
            .map_err(|e| format!("read im_pairings schema: {e}"))?;
        let columns = info
            .query_map([], |row| row.get::<_, String>(1))
            .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
            .map_err(|e| format!("read im_pairings columns: {e}"))?;
        columns
    };
    for (column, definition) in [
        ("is_group", "INTEGER NOT NULL DEFAULT 0"),
        ("reply_token", "TEXT"),
        ("last_notified_at", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !columns.iter().any(|name| name == column) {
            tx.execute(
                &format!("ALTER TABLE im_pairings ADD COLUMN {column} {definition}"),
                [],
            )
            .map_err(|e| format!("migrate im_pairings.{column}: {e}"))?;
        }
    }
    tx.execute(
        "DELETE FROM im_pairings WHERE expires_at <= ?1",
        params![now_secs()],
    )
    .map_err(|e| format!("prune expired pairings: {e}"))?;
    tx.execute(
        "DELETE FROM im_pairings WHERE rowid IN (
            SELECT rowid FROM (
                SELECT rowid, row_number() OVER (
                    PARTITION BY channel_id ORDER BY created_at DESC, rowid DESC
                ) AS position FROM im_pairings
            ) WHERE position > ?1
        )",
        params![PAIRING_CAP_PER_CHANNEL],
    )
    .map_err(|e| format!("cap existing pairings: {e}"))?;
    if let Err(err) = tx.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_im_channels_fp_unique
         ON im_channels(platform, identity_fingerprint)
         WHERE identity_fingerprint IS NOT NULL AND identity_fingerprint != ''",
        [],
    ) {
        eprintln!("[im/store] skipping unique fingerprint index due to existing rows: {err}");
    }
    tx.commit()
        .map_err(|e| format!("commit im_pairings migration: {e}"))
}

fn row_to_channel(row: &rusqlite::Row<'_>) -> rusqlite::Result<ImChannelConfig> {
    let platform_raw: String = row.get(1)?;
    let platform = ImPlatform::from_db(&platform_raw).unwrap_or(ImPlatform::Feishu);
    let routing_raw: String = row.get(7)?;
    let group_raw: String = row.get(8)?;
    let allowed_raw: String = row.get(9)?;
    let options_raw: String = row.get(14)?;
    let allowed_senders: Vec<String> = serde_json::from_str(&allowed_raw).unwrap_or_default();
    let platform_options: ImPlatformOptions =
        serde_json::from_str(&options_raw).unwrap_or_default();
    Ok(ImChannelConfig {
        id: row.get(0)?,
        platform,
        bot_id: row.get(2)?,
        display_name: row.get(3)?,
        enabled: row.get::<_, i64>(4)? != 0,
        credential_ref: row.get(5)?,
        identity_fingerprint: row.get(6)?,
        session_routing: ImSessionRouting::from_db(&routing_raw),
        group_policy: ImGroupPolicy::from_db(&group_raw),
        allowed_senders,
        require_pairing: row.get::<_, i64>(10)? != 0,
        stream_reply: row.get::<_, i64>(11)? != 0,
        proactive_push: row.get::<_, i64>(12)? != 0,
        proactive_chat_id: row.get(13)?,
        platform_options,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
    })
}

fn row_to_thread_binding(row: &rusqlite::Row<'_>) -> rusqlite::Result<ImThreadBinding> {
    Ok(ImThreadBinding {
        channel_id: row.get(0)?,
        external_thread_key: row.get(1)?,
        conversation_id: row.get(2)?,
        last_chat_id: row.get(3)?,
        last_sender_id: row.get(4)?,
        last_reply_token: row.get(5)?,
        is_group: row.get::<_, i64>(6)? != 0,
        updated_at: row.get(7)?,
    })
}

fn row_to_pairing(row: &rusqlite::Row<'_>) -> rusqlite::Result<ImPairingRequest> {
    let platform_raw: String = row.get(2)?;
    Ok(ImPairingRequest {
        code: row.get(0)?,
        channel_id: row.get(1)?,
        platform: ImPlatform::from_db(&platform_raw).unwrap_or(ImPlatform::Feishu),
        sender_id: row.get(3)?,
        sender_name: row.get(4)?,
        chat_id: row.get(5)?,
        sample_text: row.get(6)?,
        created_at: row.get(7)?,
        expires_at: row.get(8)?,
        is_group: row.get(9)?,
        reply_token: row.get(10)?,
        last_notified_at: row.get(11)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_channel(id: &str, bot_id: &str, fp: &str) -> ImChannelConfig {
        ImChannelConfig {
            id: id.into(),
            platform: ImPlatform::Feishu,
            bot_id: bot_id.into(),
            display_name: format!("飞书 · {id}"),
            enabled: true,
            credential_ref: format!("kivio.im.{id}"),
            identity_fingerprint: Some(fp.into()),
            session_routing: ImSessionRouting::HomeChat,
            group_policy: ImGroupPolicy::MentionOnly,
            allowed_senders: vec!["ou_owner".into()],
            require_pairing: true,
            stream_reply: true,
            proactive_push: true,
            proactive_chat_id: None,
            platform_options: ImPlatformOptions::default(),
            created_at: 100,
            updated_at: 100,
        }
    }

    #[test]
    fn session_routing_survives_reopen_and_legacy_rows_keep_their_routes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let store = ImStore::open(root.clone()).unwrap();
        let mut channel = sample_channel("new", "bot", "new_account");
        channel.session_routing = ImSessionRouting::Smart;
        store.insert_channel(&channel).unwrap();
        for (id, raw) in [
            ("legacy-home", "home_chat"),
            ("legacy-thread", "per_external_thread"),
            ("legacy-unknown", "unknown"),
        ] {
            store
                .insert_channel(&sample_channel(id, "bot", id))
                .unwrap();
            store
                .db
                .lock()
                .execute(
                    "UPDATE im_channels SET session_routing = ?1 WHERE id = ?2",
                    params![raw, id],
                )
                .unwrap();
        }
        let saved: String = store
            .db
            .lock()
            .query_row(
                "SELECT session_routing FROM im_channels WHERE id = 'new'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(saved, "smart");
        drop(store);
        let reopened = ImStore::open(root).unwrap();
        for (id, expected) in [
            ("new", ImSessionRouting::Smart),
            ("legacy-home", ImSessionRouting::HomeChat),
            ("legacy-thread", ImSessionRouting::PerExternalThread),
            ("legacy-unknown", ImSessionRouting::HomeChat),
        ] {
            assert_eq!(
                reopened.get_channel(id).unwrap().unwrap().session_routing,
                expected
            );
        }
    }

    #[test]
    fn store_enforces_fingerprint_uniqueness_and_deduplication() {
        let dir = tempfile::tempdir().unwrap();
        let store = ImStore::open(dir.path().to_path_buf()).unwrap();

        let ch1 = sample_channel("im_1", "bot_a", "feishu:abc123");
        store.insert_channel(&ch1).unwrap();

        // Same bot can attach another platform or distinct account cleanly.
        let mut ch2 = sample_channel("im_2", "bot_a", "telegram:xyz789");
        ch2.platform = ImPlatform::Telegram;
        store.insert_channel(&ch2).unwrap();
        assert_eq!(store.channels_for_bot("bot_a").unwrap().len(), 2);

        // Duplicate upstream account across channels must be rejected.
        let dup = sample_channel("im_3", "bot_b", "feishu:abc123");
        assert!(store.insert_channel(&dup).is_err());

        // Deduplication blocks repeat platform message IDs.
        assert!(store.mark_message_seen("im_1", "om_001"));
        assert!(!store.mark_message_seen("im_1", "om_001"));
        assert!(store.mark_message_seen("im_2", "om_001"));

        for (patch, expected) in [
            (serde_json::json!({"proactiveChatId": "oc_1"}), Some("oc_1")),
            (serde_json::json!({}), Some("oc_1")),
            (serde_json::json!({"proactiveChatId": null}), None),
        ] {
            store
                .update_channel("im_1", &serde_json::from_value(patch).unwrap(), None)
                .unwrap();
            assert_eq!(
                store
                    .get_channel("im_1")
                    .unwrap()
                    .unwrap()
                    .proactive_chat_id
                    .as_deref(),
                expected
            );
        }

        // Thread binding preserves reply_token across restarts.
        store
            .upsert_thread_binding(&ImThreadBinding {
                channel_id: "im_1".into(),
                external_thread_key: "oc_1".into(),
                conversation_id: "conv_topic_1".into(),
                last_chat_id: "oc_1".into(),
                last_sender_id: "ou_owner".into(),
                last_reply_token: Some("ctx_tok_1".into()),
                is_group: false,
                updated_at: 200,
            })
            .unwrap();
        let loaded = store.get_thread_binding("im_1", "oc_1").unwrap().unwrap();
        assert_eq!(loaded.last_reply_token.as_deref(), Some("ctx_tok_1"));
    }
    #[test]
    fn pairing_cooldown_keeps_latest_reply_context_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let store = ImStore::open(root.clone()).unwrap();
        store
            .insert_channel(&sample_channel("im_1", "bot_a", "fp"))
            .unwrap();
        let mut msg = ImInboundMessage {
            channel_id: "im_1".into(),
            platform: ImPlatform::Feishu,
            platform_message_id: "message".into(),
            chat_id: "direct".into(),
            thread_key: "direct".into(),
            thread_id: None,
            is_group: false,
            mentioned_bot: false,
            is_at_all: false,
            sender_id: "guest".into(),
            sender_name: None,
            text: "Hello".into(),
            quoted_text: None,
            quoted_sender: None,
            attachments: vec![],
            pending_attachments: vec![],
            reply_token: Some("first".into()),
            action_payload: None,
        };
        let first = store.create_or_reuse_pairing(&msg).unwrap().unwrap();
        assert_eq!(first.code.len(), 6);
        assert!(store.create_or_reuse_pairing(&msg).unwrap().is_none());
        store
            .db
            .lock()
            .execute(
                "UPDATE im_pairings SET last_notified_at = ?1 WHERE code = ?2",
                params![now_secs() - 300, first.code],
            )
            .unwrap();
        let repeated = store.create_or_reuse_pairing(&msg).unwrap().unwrap();
        assert_eq!(first.code, repeated.code);
        assert_eq!(first.expires_at, repeated.expires_at);

        msg.chat_id = "group".into();
        msg.is_group = true;
        msg.reply_token = Some("latest".into());
        assert!(store.create_or_reuse_pairing(&msg).unwrap().is_none());
        drop(store);
        let store = ImStore::open(root).unwrap();
        let taken = store.approve_pairing(&first.code).unwrap().unwrap();
        assert_eq!(taken.chat_id, "group");
        assert!(taken.is_group);
        assert_eq!(taken.reply_token.as_deref(), Some("latest"));
        assert!(store
            .get_channel("im_1")
            .unwrap()
            .unwrap()
            .allowed_senders
            .contains(&"guest".into()));
        assert!(store.approve_pairing(&first.code).unwrap().is_none());
    }

    #[test]
    fn opens_legacy_pairing_schema_and_preserves_pending_requests() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let store = ImStore::open(root.clone()).unwrap();
        store
            .insert_channel(&sample_channel("im_1", "bot_a", "fp"))
            .unwrap();
        {
            let db = store.db.lock();
            db.execute_batch(
                "ALTER TABLE im_pairings DROP COLUMN is_group;
                 ALTER TABLE im_pairings DROP COLUMN reply_token;
                 ALTER TABLE im_pairings DROP COLUMN last_notified_at;",
            )
            .unwrap();
            db.execute(
                "INSERT INTO im_pairings (code, channel_id, platform, sender_id, chat_id, sample_text, created_at, expires_at)
                 VALUES ('ABC123', 'im_1', 'feishu', 'guest', 'chat', 'Hello', ?1, ?2)",
                params![now_secs(), now_secs() + 300],
            ).unwrap();
        }
        drop(store);
        let store = ImStore::open(root.clone()).unwrap();
        let requests = store.list_active_pairings().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].code, "ABC123");
        assert!(!requests[0].is_group);
        assert!(requests[0].reply_token.is_none());
        drop(store);
        assert!(ImStore::open(root)
            .unwrap()
            .approve_pairing("ABC123")
            .unwrap()
            .is_some());
    }

    #[test]
    fn latest_binding_for_chat_never_borrows_another_chats_reply_token() {
        let dir = tempfile::tempdir().unwrap();
        let store = ImStore::open(dir.path().to_path_buf()).unwrap();
        store
            .insert_channel(&sample_channel("im_1", "bot_a", "fp"))
            .unwrap();
        for (chat_id, updated_at) in [("direct", 1), ("group", 2)] {
            store
                .upsert_thread_binding(&ImThreadBinding {
                    channel_id: "im_1".into(),
                    external_thread_key: chat_id.into(),
                    conversation_id: chat_id.into(),
                    last_chat_id: chat_id.into(),
                    last_sender_id: "owner".into(),
                    last_reply_token: Some(chat_id.into()),
                    is_group: chat_id == "group",
                    updated_at,
                })
                .unwrap();
        }

        assert!(store
            .get_latest_binding_for_chat("im_1", "missing")
            .unwrap()
            .is_none());
        let binding = store
            .get_latest_binding_for_chat("im_1", "direct")
            .unwrap()
            .unwrap();
        assert_eq!(binding.last_reply_token.as_deref(), Some("direct"));
        assert!(!binding.is_group);
        assert_eq!(
            store
                .latest_binding_for_channel("im_1", None)
                .unwrap()
                .unwrap()
                .last_chat_id,
            "group"
        );
    }

    #[test]
    fn unique_fingerprint_index_blocks_duplicate_non_null_fingerprints_and_allows_nulls() {
        let dir = tempfile::tempdir().unwrap();
        let store = ImStore::open(dir.path().to_path_buf()).unwrap();
        store
            .insert_channel(&sample_channel("im_1", "bot_a", "dup_fp"))
            .unwrap();
        // Raw SQL bypass should still be blocked by the partial unique index.
        let db = store.db.lock();
        let raw_dup = db.execute(
            "INSERT INTO im_channels (
                id, platform, bot_id, display_name, enabled, credential_ref,
                identity_fingerprint, created_at, updated_at
             ) VALUES ('im_2', 'feishu', 'bot_a', 'dup', 1, 'ref2', 'dup_fp', 1, 1)",
            [],
        );
        assert!(raw_dup.is_err());
        // Multiple NULL fingerprints remain permitted.
        db.execute(
            "INSERT INTO im_channels (
                id, platform, bot_id, display_name, enabled, credential_ref,
                identity_fingerprint, created_at, updated_at
             ) VALUES ('im_n1', 'feishu', 'bot_a', 'n1', 1, 'refn1', NULL, 1, 1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO im_channels (
                id, platform, bot_id, display_name, enabled, credential_ref,
                identity_fingerprint, created_at, updated_at
             ) VALUES ('im_n2', 'feishu', 'bot_a', 'n2', 1, 'refn2', NULL, 1, 1)",
            [],
        )
        .unwrap();
    }
}
