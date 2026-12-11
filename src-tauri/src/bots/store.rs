use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use parking_lot::{Mutex, RwLock};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use super::templates::find_template;
use super::types::{
    Bot, BotAvatar, BotConnectorSlot, BotCreateInput, BotExclusiveSkill, BotHomeDocument,
    BotPageSummary, BotRuntimeSelection, BotSummary, BotTemplate, BotTidyUpConfig, BotUpdateInput,
    BotsSnapshot,
};

#[path = "direct_store.rs"]
pub(crate) mod direct;

const DEFAULT_MEMORY_MD: &str =
    "# Memory\n\n一行一条事实（带 YYYY-MM-DD 日期），最新在前；长篇专题笔记放入 memory/<topic>.md。\n";

#[derive(Clone)]
struct CachedHomeFile {
    mtime_ns: u128,
    len: u64,
    signature: String,
    content: String,
    summary: Option<String>,
}

#[derive(Default)]
struct BotHotCache {
    bots_in_order: Vec<Bot>,
    by_id: HashMap<String, usize>,
    files: HashMap<(String, &'static str), CachedHomeFile>,
    verified_owners: HashMap<String, (u128, String)>,
    exclusive_skills: HashMap<String, (String, Vec<BotExclusiveSkill>)>,
}

impl BotHotCache {
    fn rebuild_from(&mut self, bots: Vec<Bot>) {
        let valid_ids: HashSet<&str> = bots.iter().map(|b| b.id.as_str()).collect();
        self.files
            .retain(|(id, _), _| valid_ids.contains(id.as_str()));
        self.verified_owners
            .retain(|id, _| valid_ids.contains(id.as_str()));
        self.exclusive_skills
            .retain(|id, _| valid_ids.contains(id.as_str()));
        self.by_id = bots
            .iter()
            .enumerate()
            .map(|(idx, bot)| (bot.id.clone(), idx))
            .collect();
        self.bots_in_order = bots;
    }

    fn get(&self, bot_id: &str) -> Option<Bot> {
        self.by_id
            .get(bot_id)
            .and_then(|&idx| self.bots_in_order.get(idx))
            .cloned()
    }
}

pub struct BotStore {
    root: PathBuf,
    db: Mutex<Connection>,
    cache: RwLock<BotHotCache>,
    managed_files_lock: Mutex<()>,
}

impl BotStore {
    pub fn open(root: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&root).map_err(|e| format!("create bots root dir: {e}"))?;
        let db_path = root.join("bots.sqlite");
        let mut conn =
            Connection::open(&db_path).map_err(|e| format!("open bots.sqlite failed: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -16000;",
        )
        .map_err(|e| format!("configure bots.sqlite pragmas: {e}"))?;
        init_schema(&conn)?;
        super::peer::recover_automation_handoff_replies(&mut conn)?;

        let bots = load_all_bots_from_conn(&conn)?;
        let mut hot = BotHotCache::default();
        hot.rebuild_from(bots);

        let store = Self {
            root,
            db: Mutex::new(conn),
            cache: RwLock::new(hot),
            managed_files_lock: Mutex::new(()),
        };
        // Ensure managed files exist for every registered bot without blocking on errors.
        for bot in store.list_bots() {
            let home = store.bot_home_dir(&bot);
            if home.exists() {
                let _ = sync_managed_home_files(&home, &bot);
            }
        }
        Ok(store)
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub(crate) fn with_conn<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut guard = self.db.lock();
        f(&mut guard)
    }

    pub fn bot_home_dir(&self, bot: &Bot) -> PathBuf {
        self.root.join(&bot.slug)
    }

    fn retired_home(&self, bot_id: &str) -> PathBuf {
        self.root.join(format!(
            ".deleting-{}",
            hex_prefix(&Sha256::digest(bot_id.as_bytes()), 32)
        ))
    }

    pub(super) fn has_retired_home(&self, bot_id: &str) -> bool {
        self.retired_home(bot_id).symlink_metadata().is_ok()
    }

    pub fn bot_home_dir_by_id(&self, bot_id: &str) -> Result<PathBuf, String> {
        let bot = self.get_bot(bot_id)?;
        Ok(self.bot_home_dir(&bot))
    }

    /// O(1) lock-light lookup used on every conversation turn / working-directory check.
    pub fn get_bot(&self, bot_id: &str) -> Result<Bot, String> {
        let trimmed = bot_id.trim();
        if trimmed.is_empty() {
            return Err("Bot ID 不能为空".to_string());
        }
        self.cache
            .read()
            .get(trimmed)
            .ok_or_else(|| format!("Bot 不存在: {trimmed}"))
    }

    pub fn find_bot_by_name_or_id(&self, target: &str) -> Option<Bot> {
        let needle = target.trim().trim_start_matches('@').trim();
        if needle.is_empty() {
            return None;
        }
        let cache = self.cache.read();
        if let Some(bot) = cache.get(needle) {
            return Some(bot);
        }
        cache
            .bots_in_order
            .iter()
            .find(|bot| {
                bot.name.eq_ignore_ascii_case(needle) || bot.slug.eq_ignore_ascii_case(needle)
            })
            .cloned()
    }

    pub fn has_any_bots(&self) -> bool {
        !self.cache.read().bots_in_order.is_empty()
    }

    pub fn list_bots(&self) -> Vec<Bot> {
        self.cache.read().bots_in_order.clone()
    }

    /// Batch snapshot for Sidebar & RightDock: single grouped SQL query + mtime-cached SOUL summaries.
    pub fn snapshot(&self) -> Result<BotsSnapshot, String> {
        let bots = self.list_bots();
        if bots.is_empty() {
            return Ok(BotsSnapshot { bots: Vec::new() });
        }

        let item_stats = self.with_conn(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT owner_bot_id,
                            SUM(CASE WHEN status = 'needs_you' THEN 1 ELSE 0 END) AS needs_you_cnt,
                            SUM(CASE WHEN status = 'working' THEN 1 ELSE 0 END) AS working_cnt,
                            SUM(CASE WHEN status = 'waiting' THEN 1 ELSE 0 END) AS waiting_cnt,
                            COALESCE(MAX(last_event_id), 0) AS max_event_id
                     FROM bot_items
                     GROUP BY owner_bot_id",
                )
                .map_err(|e| format!("prepare bot item summary query: {e}"))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?.max(0) as usize,
                        row.get::<_, i64>(2)?.max(0) as usize,
                        row.get::<_, i64>(3)?.max(0) as usize,
                        row.get::<_, i64>(4)?,
                    ))
                })
                .map_err(|e| format!("query bot item summary: {e}"))?;
            let mut map = HashMap::new();
            for row in rows {
                let (owner_id, needs_you, working, waiting, max_ev) =
                    row.map_err(|e| format!("read bot item summary row: {e}"))?;
                map.insert(owner_id, (needs_you, working, waiting, max_ev));
            }
            Ok(map)
        })?;

        let mut summaries = Vec::with_capacity(bots.len());
        for bot in bots {
            let home_path = self.bot_home_dir(&bot);
            let skills_path = home_path.join("skills");
            let (_, exclusive_skills, _) = self.read_exclusive_skills_cached(&bot);
            let soul_entry = self
                .read_cached_entry(&bot, "SOUL.md", || default_blank_soul(&bot.name))
                .ok();
            let soul_summary = soul_entry.as_ref().and_then(|e| e.summary.clone());
            let soul_signature = soul_entry
                .as_ref()
                .map(|e| e.signature.clone())
                .unwrap_or_default();
            let memory_signature = self
                .read_cached_entry(&bot, "MEMORY.md", || DEFAULT_MEMORY_MD.to_string())
                .ok()
                .map(|e| e.signature)
                .unwrap_or_default();
            let (needs_you_count, working_count, waiting_count, max_event_id) =
                item_stats.get(&bot.id).copied().unwrap_or((0, 0, 0, 0));
            let unseen_item_activity = max_event_id > bot.items_seen_event_id;
            summaries.push(BotSummary {
                home_path: home_path.to_string_lossy().into_owned(),
                skills_path: skills_path.to_string_lossy().into_owned(),
                exclusive_skills,
                soul_summary,
                soul_signature,
                memory_signature,
                items_last_event_id: max_event_id,
                needs_you_count,
                working_count,
                waiting_count,
                unseen_item_activity,
                bot,
            });
        }
        Ok(BotsSnapshot { bots: summaries })
    }

    /// Returns `(fingerprint, skills, changed_from_previous_cache)` using O(1) directory mtime/len stats,
    /// re-reading `SKILL.md` files and re-syncing `AGENTS.md` only when `<home>/skills/*/SKILL.md` changed.
    pub fn read_exclusive_skills_cached(
        &self,
        bot: &Bot,
    ) -> (String, Vec<BotExclusiveSkill>, bool) {
        let home_dir = self.bot_home_dir(bot);
        let paths = list_home_skill_paths(&home_dir);
        let mut hasher = Sha256::new();
        for (id, md_path) in &paths {
            let (mtime_ns, len) = fs::symlink_metadata(md_path)
                .ok()
                .filter(|meta| meta.is_file())
                .map(|meta| {
                    let ns = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    (ns, meta.len())
                })
                .unwrap_or((0, 0));
            hasher.update(id.as_bytes());
            hasher.update(b":");
            hasher.update(mtime_ns.to_le_bytes());
            hasher.update(len.to_le_bytes());
            hasher.update(b"\n");
        }
        let fingerprint = hex_prefix(&hasher.finalize(), 12);

        let had_previous = {
            let cache = self.cache.read();
            if let Some((cached_fp, cached_skills)) = cache.exclusive_skills.get(&bot.id) {
                if cached_fp == &fingerprint {
                    return (fingerprint, cached_skills.clone(), false);
                }
                true
            } else {
                false
            }
        };

        let parsed = parse_home_exclusive_skills(&paths);
        self.cache
            .write()
            .exclusive_skills
            .insert(bot.id.clone(), (fingerprint.clone(), parsed.clone()));
        if had_previous && home_dir.exists() {
            let _ = self.sync_managed_home_files_latest(&bot.id);
        }
        (fingerprint, parsed, had_previous)
    }

    fn sync_managed_home_files_latest(&self, bot_id: &str) -> Result<(), String> {
        let _guard = self.managed_files_lock.lock();
        let latest = self.get_bot(bot_id)?;
        let home_dir = self.bot_home_dir(&latest);
        if home_dir.exists() {
            sync_managed_home_files(&home_dir, &latest)?;
        }
        Ok(())
    }

    pub fn validate_new_bot_name(&self, raw: &str) -> Result<String, String> {
        let name = normalize_bot_name(raw)?;
        let existing = self.list_bots();
        ensure_unique_bot_name(&existing, &name, None)?;
        Ok(name)
    }

    pub fn create_bot(&self, input: BotCreateInput) -> Result<(Bot, Option<BotTemplate>), String> {
        let name = normalize_bot_name(&input.name)?;
        let template = input.template_id.as_deref().and_then(find_template);
        if let Some(requested_id) = input
            .template_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if template.is_none() {
                return Err(format!("未知的 Bot 模板: {requested_id}"));
            }
        }

        let now = now_secs();
        let bot_id = format!("bot_{}", Uuid::new_v4());
        let requested_avatar = input.avatar;
        let requested_color = input
            .color
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let runtime = input.runtime.unwrap_or_default();
        let inherit_global_l1 = input.inherit_global_l1.unwrap_or(true);
        let knowledge_base_ids =
            normalize_knowledge_base_ids(input.knowledge_base_ids.as_deref().unwrap_or(&[]));

        // Step 1: Reserve unique name, atomically claim an exclusive home directory, and insert inside DB lock
        // so concurrent `create_bot` calls can never collide or delete another Bot's directory on rollback.
        let (bot, home_dir) = self.with_conn(|conn| {
            let existing = load_all_bots_from_conn(conn)?;
            ensure_unique_bot_name(&existing, &name, None)?;
            let (avatar, color) = pick_distinct_bot_look(
                &existing,
                requested_avatar,
                requested_color.as_deref(),
                template.as_ref(),
            );
            let mut slug = allocate_unique_slug(&self.root, &existing, &name, template.as_ref());
            let mut claimed_dir = None;
            for attempt in 0..32 {
                let candidate_dir = self.root.join(&slug);
                match fs::create_dir(&candidate_dir) {
                    Ok(()) => {
                        claimed_dir = Some(candidate_dir);
                        break;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        slug = format!(
                            "{}-{}",
                            slugify_bot_name(&name),
                            &Uuid::new_v4().simple().to_string()[..6]
                        );
                        if attempt == 31 {
                            return Err("无法分配唯一的 Bot 家目录".to_string());
                        }
                    }
                    Err(err) => return Err(format!("创建 Bot 家目录失败: {err}")),
                }
            }
            let home_dir = claimed_dir.ok_or_else(|| "无法分配唯一的 Bot 家目录".to_string())?;
            // ADR-0004: newly created bots go to the very top of the manual order.
            let min_order = existing.iter().map(|b| b.sort_order).min().unwrap_or(1);
            let bot = Bot {
                tool_policy: Default::default(),
                id: bot_id.clone(),
                slug,
                name: name.clone(),
                avatar,
                color,
                home_conversation_id: None,
                runtime,
                inherit_global_l1,
                knowledge_base_ids,
                paused: false,
                first_run: true,
                template_id: template.as_ref().map(|t| t.id.clone()),
                tidy_up: BotTidyUpConfig::default(),
                items_stale_days: 5,
                items_seen_event_id: 0,
                connector: None,
                sort_order: min_order - 1,
                created_at: now,
                updated_at: now,
            };
            if let Err(err) = initialize_bot_home_directory(
                &home_dir,
                &bot,
                input.purpose.as_deref(),
                template.as_ref(),
                input.selected_skills.as_deref(),
            ) {
                let _ = fs::remove_dir_all(&home_dir);
                return Err(err);
            }
            if let Err(err) = insert_bot_row(conn, &bot) {
                if verify_home_ownership_strict(&home_dir, &bot.id).is_ok() {
                    let _ = fs::remove_dir_all(&home_dir);
                }
                return Err(err);
            }
            let all = load_all_bots_from_conn(conn)?;
            self.cache.write().rebuild_from(all);
            Ok((bot, home_dir))
        })?;
        let _ = home_dir;

        Ok((bot, template))
    }

    pub fn set_home_conversation_id(
        &self,
        bot_id: &str,
        conversation_id: &str,
    ) -> Result<Bot, String> {
        let now = now_secs();
        self.with_conn(|conn| {
            let affected = conn
                .execute(
                    "UPDATE bots SET home_conversation_id = ?1, updated_at = ?2 WHERE id = ?3",
                    params![conversation_id, now, bot_id],
                )
                .map_err(|e| format!("update home_conversation_id: {e}"))?;
            if affected == 0 {
                return Err(format!("Bot 不存在: {bot_id}"));
            }
            let all = load_all_bots_from_conn(conn)?;
            self.cache.write().rebuild_from(all);
            Ok(())
        })?;
        self.get_bot(bot_id)
    }

    pub fn end_first_run(&self, bot_id: &str) -> Result<bool, String> {
        let now = now_secs();
        self.with_conn(|conn| {
            let affected = conn
                .execute(
                    "UPDATE bots SET first_run = 0, updated_at = ?1 WHERE id = ?2 AND first_run != 0",
                    params![now, bot_id],
                )
                .map_err(|e| format!("end_first_run failed: {e}"))?;
            if affected > 0 {
                let all = load_all_bots_from_conn(conn)?;
                self.cache.write().rebuild_from(all);
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    pub fn mark_items_seen(&self, bot_id: &str, seen_event_id: Option<i64>) -> Result<(), String> {
        self.with_conn(|conn| {
            let target_seen = match seen_event_id {
                Some(id) => id,
                None => conn
                    .query_row(
                        "SELECT COALESCE(MAX(last_event_id), 0) FROM bot_items WHERE owner_bot_id = ?1",
                        params![bot_id],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap_or(0),
            };
            conn.execute(
                "UPDATE bots SET items_seen_event_id = MAX(items_seen_event_id, ?1) WHERE id = ?2",
                params![target_seen, bot_id],
            )
            .map_err(|e| format!("mark_items_seen failed: {e}"))?;
            let all = load_all_bots_from_conn(conn)?;
            self.cache.write().rebuild_from(all);
            Ok(())
        })
    }

    pub fn update_bot(&self, bot_id: &str, patch: BotUpdateInput) -> Result<Bot, String> {
        self.update_bot_with_topics(bot_id, patch, &[])
    }

    pub(super) fn update_bot_with_topics(
        &self,
        bot_id: &str,
        patch: BotUpdateInput,
        runtime_topics: &[String],
    ) -> Result<Bot, String> {
        let updated = self.with_conn(|conn| {
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            let all = load_all_bots_from_conn(&tx)?;
            let mut bot = all
                .iter()
                .find(|b| b.id == bot_id)
                .cloned()
                .ok_or_else(|| format!("Bot 不存在: {bot_id}"))?;

            if let Some(raw_name) = patch.name.as_deref() {
                let next_name = normalize_bot_name(raw_name)?;
                ensure_unique_bot_name(&all, &next_name, Some(bot_id))?;
                bot.name = next_name;
            }
            if let Some(avatar) = patch.avatar {
                bot.avatar = avatar;
            }
            if let Some(color) = patch
                .color
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                bot.color = color.to_string();
            }
            if let Some(runtime) = patch.runtime {
                bot.runtime = runtime;
                let mut record = tx.prepare_cached(
                    "INSERT OR IGNORE INTO bot_pending_runtime (bot_id, conversation_id) VALUES (?1, ?2)"
                ).map_err(|e| e.to_string())?;
                for id in runtime_topics {
                    record.execute(params![bot_id, id]).map_err(|e| e.to_string())?;
                }
            }
            if let Some(inherit_l1) = patch.inherit_global_l1 {
                bot.inherit_global_l1 = inherit_l1;
            }
            if let Some(ref kb_ids) = patch.knowledge_base_ids {
                bot.knowledge_base_ids = normalize_knowledge_base_ids(kb_ids);
            }
            if let Some(paused) = patch.paused {
                bot.paused = paused;
            }
            if let Some(tidy_up) = patch.tidy_up {
                bot.tidy_up = tidy_up;
            }
            if let Some(stale_days) = patch.items_stale_days {
                bot.items_stale_days = stale_days.min(90);
            }
            if let Some(policy) = patch.tool_policy {
                if !matches!(policy.approval_policy.as_str(), "inherit" | "auto" | "readonly_auto_sensitive_confirm" | "always_confirm") {
                    return Err("无效的 Bot 工具审批策略".into());
                }
                bot.tool_policy = policy;
            }
            if let Some(connector_opt) = patch.connector {
                bot.connector = connector_opt;
            }
            bot.updated_at = now_secs();

            update_bot_row(&tx, &bot)?;
            tx.commit().map_err(|e| e.to_string())?;
            let refreshed = load_all_bots_from_conn(conn)?;
            self.cache.write().rebuild_from(refreshed);
            Ok(bot)
        })?;

        self.sync_managed_home_files_latest(&updated.id)?;
        Ok(updated)
    }

    pub(crate) fn allow_tool(&self, bot_id: &str, signature: String) -> Result<bool, String> {
        self.with_conn(|conn| {
            let mut bot = self.get_bot(bot_id)?;
            if bot.tool_policy.allowed_tools.contains(&signature) {
                return Ok(false);
            }
            bot.tool_policy.allowed_tools.push(signature);
            bot.updated_at = now_secs();
            update_bot_row(conn, &bot)?;
            self.cache
                .write()
                .rebuild_from(load_all_bots_from_conn(conn)?);
            Ok(true)
        })
    }

    pub(super) fn pending_runtime_owner(
        &self,
        conversation_id: &str,
    ) -> Result<Option<String>, String> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT bot_id FROM bot_pending_runtime WHERE conversation_id = ?1",
                [conversation_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())
        })
    }

    pub(super) fn finish_runtime_sync(
        &self,
        bot_id: &str,
        conversation_id: &str,
    ) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM bot_pending_runtime WHERE bot_id = ?1 AND conversation_id = ?2",
                params![bot_id, conversation_id],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        })
    }

    /// ADR-0004 manual ordering: unmentioned newly created bots stay at the front in their
    /// relative order; recognized `ordered_ids` follow in exact caller order; unknown IDs ignored.
    pub fn reorder_bots(&self, ordered_ids: &[String]) -> Result<Vec<Bot>, String> {
        self.with_conn(|conn| {
            let current = load_all_bots_from_conn(conn)?;
            if current.is_empty() {
                return Ok(Vec::new());
            }
            let by_id: HashMap<&str, &Bot> = current.iter().map(|b| (b.id.as_str(), b)).collect();
            let mut mentioned = HashSet::new();
            let mut explicit = Vec::with_capacity(ordered_ids.len());
            for id in ordered_ids {
                let trimmed = id.trim();
                if by_id.contains_key(trimmed) && mentioned.insert(trimmed.to_string()) {
                    explicit.push(trimmed.to_string());
                }
            }
            let mut final_ids: Vec<String> = current
                .iter()
                .filter(|b| !mentioned.contains(&b.id))
                .map(|b| b.id.clone())
                .collect();
            final_ids.extend(explicit);

            let tx = conn
                .transaction()
                .map_err(|e| format!("begin reorder_bots tx: {e}"))?;
            {
                let mut stmt = tx
                    .prepare_cached("UPDATE bots SET sort_order = ?1 WHERE id = ?2")
                    .map_err(|e| format!("prepare reorder_bots: {e}"))?;
                for (idx, id) in final_ids.iter().enumerate() {
                    stmt.execute(params![idx as i64, id])
                        .map_err(|e| format!("execute reorder_bots: {e}"))?;
                }
            }
            tx.commit()
                .map_err(|e| format!("commit reorder_bots: {e}"))?;

            let refreshed = load_all_bots_from_conn(conn)?;
            self.cache.write().rebuild_from(refreshed.clone());
            Ok(refreshed)
        })
    }

    pub(super) fn stage_home_deletion(&self, bot_id: &str) -> Result<(), String> {
        let bot = self.get_bot(bot_id)?;
        if !is_safe_slug(&bot.slug) {
            return Err(format!("非法 Bot 目录标识: {}", bot.slug));
        }
        self.with_conn(|_| {
            retire_owned_home(&self.bot_home_dir(&bot), &self.retired_home(bot_id), bot_id)
        })
    }

    pub fn delete_bot(&self, bot_id: &str) -> Result<Bot, String> {
        let bot = self.get_bot(bot_id)?;
        if !is_safe_slug(&bot.slug) {
            return Err(format!("非法 Bot 目录标识: {}", bot.slug));
        }
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM bots WHERE id = ?1", params![bot_id])
                .map_err(|e| format!("delete bot row: {e}"))?;
            let retired = self.retired_home(bot_id);
            retire_owned_home(&self.bot_home_dir(&bot), &retired, bot_id)?;
            remove_retired_home(&retired, bot_id)?;
            tx.commit().map_err(|e| e.to_string())?;
            let refreshed = load_all_bots_from_conn(conn)?;
            self.cache.write().rebuild_from(refreshed);
            Ok(())
        })?;
        Ok(bot)
    }

    pub(crate) fn list_pages(&self, bot_id: &str) -> Result<Vec<BotPageSummary>, String> {
        self.with_conn(|conn| {
            let bot = self.get_bot(bot_id)?;
            let mut stmt = conn
                .prepare_cached(&format!(
                    "{PAGE_SELECT} WHERE bot_id = ?1 ORDER BY updated_at DESC, slug"
                ))
                .map_err(page_db_error)?;
            let rows = stmt
                .query_map([&bot.id], read_page_row)
                .map_err(page_db_error)?;
            rows.collect::<Result<_, _>>().map_err(page_db_error)
        })
    }

    pub(crate) fn save_page(
        &self,
        bot_id: &str,
        slug: &str,
        title: &str,
        height: u32,
        conversation_id: &str,
        html: &str,
    ) -> Result<BotPageSummary, String> {
        validate_page_slug(slug)?;
        self.with_conn(|conn| {
            let bot = self.get_bot(bot_id)?;
            let path = self.page_path(&bot, slug, true)?;
            let previous = read_page_file(&path)?;
            let tx = conn.transaction().map_err(page_db_error)?;
            let updated_at = now_secs();
            tx.execute(
                "INSERT INTO bot_pages (id, bot_id, slug, title, height, source_conversation_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (bot_id, slug) DO UPDATE SET title = excluded.title,
                    height = excluded.height, source_conversation_id = excluded.source_conversation_id,
                    updated_at = excluded.updated_at, revision = bot_pages.revision + 1",
                params![format!("page:{}", Uuid::new_v4()), bot.id, slug, title, height, conversation_id, updated_at],
            ).map_err(page_db_error)?;
            let page = find_page(&tx, &bot.id, slug)?;
            write_page_file(&path, html)?;
            if let Err(error) = tx.commit() {
                return Err(page_commit_error(error, &path, previous));
            }
            Ok(page)
        })
    }

    pub(crate) fn read_page(
        &self,
        bot_id: &str,
        page_id: &str,
    ) -> Result<(BotPageSummary, String), String> {
        self.with_conn(|conn| {
            let bot = self.get_bot(bot_id)?;
            let page = find_page(conn, &bot.id, page_id)?;
            let path = self.page_path(&bot, &page.slug, false)?;
            let html = read_page_file(&path)?.ok_or("常驻看板 HTML 文件不存在")?;
            Ok((page, html))
        })
    }

    pub(crate) fn delete_page(&self, bot_id: &str, page_id: &str) -> Result<(), String> {
        self.with_conn(|conn| {
            let bot = self.get_bot(bot_id)?;
            let tx = conn.transaction().map_err(page_db_error)?;
            let page = find_page(&tx, &bot.id, page_id)?;
            let path = self.page_path(&bot, &page.slug, false)?;
            let previous = read_page_file(&path)?;
            tx.execute("DELETE FROM bot_pages WHERE id = ?1", [&page.id])
                .map_err(page_db_error)?;
            if previous.is_some() {
                fs::remove_file(&path).map_err(|err| format!("删除常驻看板文件失败：{err}"))?;
            }
            tx.commit()
                .map_err(|error| page_commit_error(error, &path, previous))
        })
    }

    fn page_path(&self, bot: &Bot, slug: &str, create: bool) -> Result<PathBuf, String> {
        validate_page_slug(slug)?;
        if !is_safe_slug(&bot.slug) {
            return Err("非法 Bot 家目录标识".into());
        }
        let home = self.bot_home_dir(bot);
        if !home.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err("Bot 家目录不存在或不安全".into());
        }
        verify_home_ownership_strict(&home, &bot.id)?;
        let pages = home.join("pages");
        if create {
            match fs::create_dir(&pages) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(format!("创建常驻看板目录失败：{err}")),
            }
        }
        match pages.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Err(err) if !create && err.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err("常驻看板目录不安全".into()),
        }
        Ok(pages.join(format!("{slug}.html")))
    }

    // ===== Fast mtime-cached Home Document Reads & CAS Writes =====

    pub fn read_soul_document(&self, bot_id: &str) -> Result<BotHomeDocument, String> {
        let bot = self.get_bot(bot_id)?;
        self.read_home_doc_cached(&bot, "SOUL.md", || default_blank_soul(&bot.name))
    }

    pub fn read_memory_document(&self, bot_id: &str) -> Result<BotHomeDocument, String> {
        let bot = self.get_bot(bot_id)?;
        self.read_home_doc_cached(&bot, "MEMORY.md", || DEFAULT_MEMORY_MD.to_string())
    }

    pub fn read_soul_summary_cached(&self, bot: &Bot) -> Option<String> {
        self.read_cached_entry(bot, "SOUL.md", || default_blank_soul(&bot.name))
            .ok()
            .and_then(|entry| entry.summary)
    }

    fn read_home_doc_cached(
        &self,
        bot: &Bot,
        file_name: &'static str,
        fallback: impl FnOnce() -> String,
    ) -> Result<BotHomeDocument, String> {
        let entry = self.read_cached_entry(bot, file_name, fallback)?;
        let line_count = count_effective_lines(&entry.content);
        Ok(BotHomeDocument {
            content: entry.content,
            signature: entry.signature,
            line_count,
        })
    }

    fn verify_home_ownership_cached(
        &self,
        home: &Path,
        expected_bot_id: &str,
    ) -> Result<(), String> {
        let lock_file = home.join("bot.json");
        let Ok(meta) = fs::metadata(&lock_file) else {
            return Ok(());
        };
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        if let Some((cached_mtime, cached_owner)) =
            self.cache.read().verified_owners.get(expected_bot_id)
        {
            if *cached_mtime == mtime_ns && cached_owner == expected_bot_id {
                return Ok(());
            }
        }
        verify_home_ownership(home, expected_bot_id)?;
        self.cache.write().verified_owners.insert(
            expected_bot_id.to_string(),
            (mtime_ns, expected_bot_id.to_string()),
        );
        Ok(())
    }

    fn read_cached_entry(
        &self,
        bot: &Bot,
        file_name: &'static str,
        fallback: impl FnOnce() -> String,
    ) -> Result<CachedHomeFile, String> {
        let home = self.bot_home_dir(bot);
        self.verify_home_ownership_cached(&home, &bot.id)?;
        let path = home.join(file_name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!("拒绝读取符号链接 {file_name}"));
                }
                Some(meta)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(format!("读取 {file_name} 元数据失败: {err}")),
        };
        let (mtime_ns, len) = meta
            .as_ref()
            .map(|m| {
                let ns = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                (ns, m.len())
            })
            .unwrap_or((0, 0));

        let key = (bot.id.clone(), file_name);
        if meta.is_some() {
            if let Some(hit) = self.cache.read().files.get(&key) {
                if hit.mtime_ns == mtime_ns && hit.len == len {
                    return Ok(hit.clone());
                }
            }
        }

        let content = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => fallback(),
            Err(err) => return Err(format!("读取 {file_name} 失败: {err}")),
        };
        let signature = compute_text_signature(&content);
        let summary = if file_name == "SOUL.md" {
            extract_soul_summary(&content, &bot.name)
        } else {
            None
        };
        let cached = CachedHomeFile {
            mtime_ns,
            len,
            signature,
            content,
            summary,
        };
        if meta.is_some() {
            self.cache.write().files.insert(key, cached.clone());
        }
        Ok(cached)
    }

    pub fn invalidate_file_cache(&self, bot_id: &str, file_name: &'static str) {
        self.cache
            .write()
            .files
            .remove(&(bot_id.to_string(), file_name));
    }

    /// CAS write for `SOUL.md` or `MEMORY.md` with disk conflict detection.
    pub fn write_home_doc_cas(
        &self,
        bot_id: &str,
        file_name: &'static str,
        next_content: &str,
        expected_signature: Option<&str>,
    ) -> Result<BotHomeDocument, String> {
        if file_name != "SOUL.md" && file_name != "MEMORY.md" {
            return Err(format!("不允许直接写入受管文件: {file_name}"));
        }
        let bot = self.get_bot(bot_id)?;
        let home = self.bot_home_dir(&bot);
        verify_home_ownership(&home, &bot.id)?;
        fs::create_dir_all(&home).map_err(|e| format!("create home dir: {e}"))?;
        let path = home.join(file_name);

        if let Some(expected) = expected_signature.map(str::trim).filter(|s| !s.is_empty()) {
            let current = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    if file_name == "SOUL.md" {
                        default_blank_soul(&bot.name)
                    } else {
                        DEFAULT_MEMORY_MD.to_string()
                    }
                }
                Err(err) => return Err(format!("读取磁盘当前 {file_name} 失败: {err}")),
            };
            let actual_sig = compute_text_signature(&current);
            if actual_sig != expected {
                return Err(format!(
                    "disk_conflict: {file_name} 已被后台或外部修改，请刷新后再保存"
                ));
            }
        }

        let normalized = ensure_trailing_newline(next_content);
        atomic_write_text(&path, &normalized)?;
        self.invalidate_file_cache(bot_id, file_name);
        if file_name == "SOUL.md" {
            self.read_soul_document(bot_id)
        } else {
            self.read_memory_document(bot_id)
        }
    }
}

// ===== Pure Helpers, Schema & File Initialization =====

const PAGE_SELECT: &str = "SELECT id, bot_id, slug, title, height, revision,
    source_conversation_id, updated_at FROM bot_pages";

pub(crate) fn validate_page_slug(slug: &str) -> Result<(), String> {
    let mut bytes = slug.bytes();
    if slug.len() <= 64
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
    {
        Ok(())
    } else {
        Err("page_id must match ^[a-z0-9][a-z0-9_-]{0,63}$".into())
    }
}

fn find_page(conn: &Connection, bot_id: &str, page_id: &str) -> Result<BotPageSummary, String> {
    conn.query_row(
        &format!("{PAGE_SELECT} WHERE bot_id = ?1 AND (slug = ?2 OR id = ?2)"),
        [bot_id, page_id],
        read_page_row,
    )
    .optional()
    .map_err(page_db_error)?
    .ok_or_else(|| "Bot 常驻看板不存在".into())
}

fn read_page_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BotPageSummary> {
    Ok(BotPageSummary {
        id: row.get(0)?,
        bot_id: row.get(1)?,
        slug: row.get(2)?,
        title: row.get(3)?,
        height: row.get(4)?,
        revision: row.get(5)?,
        source_conversation_id: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

fn page_db_error(err: rusqlite::Error) -> String {
    format!("访问 Bot 常驻看板记录失败：{err}")
}

fn read_page_file(path: &Path) -> Result<Option<String>, String> {
    use std::io::Read;

    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err("常驻看板文件不安全".into()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("检查常驻看板文件失败：{err}")),
    }
    let file = options
        .open(path)
        .map_err(|err| format!("打开常驻看板失败：{err}"))?;
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return Err("常驻看板文件不安全".into());
    }
    let mut html = String::new();
    let limit = crate::html_render::MAX_PAGE_BYTES;
    file.take(limit as u64 + 1)
        .read_to_string(&mut html)
        .map_err(|err| format!("读取常驻看板失败：{err}"))?;
    if html.len() > limit {
        return Err("常驻看板 HTML 超出大小限制".into());
    }
    Ok(Some(html))
}

fn write_page_file(path: &Path, html: &str) -> Result<(), String> {
    let mut staged = tempfile::NamedTempFile::new_in(path.parent().expect("page directory"))
        .map_err(|err| format!("创建常驻看板临时文件失败：{err}"))?;
    staged
        .write_all(html.as_bytes())
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|err| format!("写入常驻看板失败：{err}"))?;
    staged
        .persist(path)
        .map_err(|err| format!("保存常驻看板失败：{err}"))?;
    Ok(())
}

fn page_commit_error(err: rusqlite::Error, path: &Path, previous: Option<String>) -> String {
    let rollback = match previous {
        Some(html) => write_page_file(path, &html),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.to_string()),
        },
    };
    match rollback {
        Ok(()) => page_db_error(err),
        Err(restore_error) => format!(
            "{}，恢复常驻看板文件失败：{restore_error}",
            page_db_error(err)
        ),
    }
}

pub fn compute_text_signature(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    hex_prefix(&digest, 16)
}

pub(crate) fn hex_prefix(bytes: &[u8], byte_len: usize) -> String {
    let mut out = String::with_capacity(byte_len * 2);
    for &b in bytes.iter().take(byte_len) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn default_blank_soul(bot_name: &str) -> String {
    format!("# {bot_name}\n\n在这里描述 {bot_name}：它负责做什么、怎么沟通、以及绝不能做什么。\n")
}

pub fn build_initial_soul(
    bot_name: &str,
    purpose: Option<&str>,
    template: Option<&BotTemplate>,
) -> String {
    let custom_purpose = purpose.map(str::trim).filter(|s| !s.is_empty());
    if let Some(tpl) = template {
        let lead = custom_purpose.unwrap_or(tpl.purpose.as_str());
        return format!(
            "# {bot_name}\n\n{lead}\n\n## 工作方式\n\n- 关注：{}\n- 负责：{}\n- 汇报：{}\n\n## 边界与禁忌\n\n- 未经主人确认，不擅自修改外部仓库主分支或对外发送内容；先核实并汇报。\n",
            tpl.watches.trim(),
            tpl.does.trim(),
            tpl.reports.trim(),
        );
    }
    if let Some(lead) = custom_purpose {
        return format!(
            "# {bot_name}\n\n{lead}\n\n## 边界与禁忌\n\n- 未经主人确认，不擅自修改外部仓库主分支或对外发送内容；先核实并汇报。\n"
        );
    }
    default_blank_soul(bot_name)
}

/// Extracts the first non-heading paragraph of `SOUL.md` (<= 140 chars),
/// strictly skipping blank-creation placeholder lines (both Chinese and English).
pub fn extract_soul_summary(soul_markdown: &str, bot_name: &str) -> Option<String> {
    let normalized = soul_markdown.replace("\r\n", "\n");
    for block in normalized.split("\n\n") {
        let joined = block
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if joined.is_empty() || joined.starts_with('#') || joined.starts_with("<!--") {
            continue;
        }
        if is_placeholder_soul_paragraph(&joined, bot_name) {
            return None;
        }
        let truncated: String = joined.chars().take(140).collect();
        return Some(truncated);
    }
    None
}

fn is_placeholder_soul_paragraph(paragraph: &str, bot_name: &str) -> bool {
    let zh_exact = format!("在这里描述 {bot_name}：它负责做什么、怎么沟通、以及绝不能做什么。");
    if paragraph == zh_exact {
        return true;
    }
    if paragraph.starts_with("在这里描述 ")
        && paragraph.ends_with("：它负责做什么、怎么沟通、以及绝不能做什么。")
    {
        return true;
    }
    if paragraph.starts_with("Describe ")
        && paragraph.ends_with(" here: what it is for, how it talks, and what it must never do.")
    {
        return true;
    }
    false
}

fn count_effective_lines(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .count()
}

fn ensure_trailing_newline(text: &str) -> String {
    if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    }
}

pub fn normalize_bot_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Bot 名称不能为空".to_string());
    }
    let name: String = trimmed.chars().take(64).collect();
    if name.chars().any(|c| c.is_control()) {
        return Err("Bot 名称不能包含控制字符".to_string());
    }
    Ok(name)
}

fn ensure_unique_bot_name(
    existing: &[Bot],
    candidate: &str,
    ignore_bot_id: Option<&str>,
) -> Result<(), String> {
    let conflict = existing
        .iter()
        .any(|b| ignore_bot_id != Some(b.id.as_str()) && b.name.eq_ignore_ascii_case(candidate));
    if conflict {
        Err(format!("已存在同名 Bot「{candidate}」"))
    } else {
        Ok(())
    }
}

const BOT_MASCOT_PRESETS: &[(&str, &str)] = &[
    ("seahorse", "#1d6bf0"),
    ("sunbird", "#e07b18"),
    ("otter", "#1d8f65"),
    ("owl", "#6d48e5"),
    ("fox", "#d94e34"),
    ("beaver", "#475e7b"),
    ("penguin", "#c43c72"),
    ("dolphin", "#14849b"),
    ("sprout", "#3d8b40"),
    ("bunny", "#8b4be0"),
    ("onigiri", "#2b4c7e"),
    ("drop", "#0f7490"),
    ("crown", "#b86214"),
    ("bolt", "#d46b08"),
    ("ghost", "#554971"),
    ("heart", "#d63b64"),
    ("ufo", "#2855c7"),
    ("horns", "#b93829"),
    ("sleepy", "#526b76"),
    ("clover", "#0d8a72"),
];

const BOT_COLOR_PALETTE: &[&str] = &[
    "#1d6bf0", "#2855c7", "#0f7490", "#0d8a72", "#1d8f65", "#3d8b40", "#e07b18", "#d94e34",
    "#c43c72", "#6d48e5", "#475e7b",
];

fn bot_appearance_key(avatar: &BotAvatar, color: &str) -> String {
    let ink = color.trim().to_ascii_lowercase();
    match avatar {
        BotAvatar::Image { data_url } => format!("image:{data_url}"),
        BotAvatar::Emoji { emoji } => format!("emoji:{emoji}:{ink}"),
        BotAvatar::Mascot { id } => {
            let known = BOT_MASCOT_PRESETS.iter().any(|(preset, _)| *preset == id);
            let shape = if known { id.as_str() } else { "seahorse" };
            format!("mascot:{shape}:{ink}")
        }
    }
}

fn pick_distinct_bot_look(
    existing: &[Bot],
    requested_avatar: Option<BotAvatar>,
    requested_color: Option<&str>,
    template: Option<&BotTemplate>,
) -> (BotAvatar, String) {
    if let Some(avatar) = requested_avatar {
        let color = requested_color
            .map(str::to_string)
            .or_else(|| template.map(|tpl| tpl.color.clone()))
            .unwrap_or_else(|| "#1d6bf0".to_string());
        return (avatar, color);
    }
    let occupied: std::collections::HashSet<String> = existing
        .iter()
        .map(|b| bot_appearance_key(&b.avatar, &b.color))
        .collect();
    if let Some(tpl) = template {
        let preferred_avatar = BotAvatar::Mascot {
            id: tpl.mascot.clone(),
        };
        let preferred_color = requested_color
            .map(str::to_string)
            .unwrap_or_else(|| tpl.color.clone());
        if !occupied.contains(&bot_appearance_key(&preferred_avatar, &preferred_color)) {
            return (preferred_avatar, preferred_color);
        }
    } else if let Some(color) = requested_color {
        let preferred_avatar = BotAvatar::default();
        if !occupied.contains(&bot_appearance_key(&preferred_avatar, color)) {
            return (preferred_avatar, color.to_string());
        }
    }
    for round in 0usize..64 {
        for (mascot_id, default_color) in BOT_MASCOT_PRESETS {
            let color = if round == 0 {
                (*default_color).to_string()
            } else if let Some(palette_color) = BOT_COLOR_PALETTE.get(round - 1) {
                (*palette_color).to_string()
            } else {
                format!("#{:06x}", (round * 0x9e3779) & 0xff_ffff)
            };
            let candidate = BotAvatar::Mascot {
                id: (*mascot_id).to_string(),
            };
            if !occupied.contains(&bot_appearance_key(&candidate, &color)) {
                return (candidate, color);
            }
        }
    }
    (BotAvatar::default(), "#1d6bf0".to_string())
}

pub fn slugify_bot_name(raw: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.nfkd() {
        if unicode_normalization::char::is_combining_mark(ch) {
            continue;
        }
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            slug.push(lower);
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 40 {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        return "bot".to_string();
    }
    if is_windows_reserved_slug(&slug) {
        format!("{slug}-bot")
    } else {
        slug
    }
}

fn is_windows_reserved_slug(slug: &str) -> bool {
    matches!(
        slug,
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

fn allocate_unique_slug(
    root: &Path,
    existing: &[Bot],
    name: &str,
    template: Option<&BotTemplate>,
) -> String {
    let base_from_name = slugify_bot_name(name);
    let base = if base_from_name == "bot" {
        template
            .map(|tpl| slugify_bot_name(&tpl.id))
            .unwrap_or(base_from_name)
    } else {
        base_from_name
    };
    let taken: HashSet<&str> = existing.iter().map(|b| b.slug.as_str()).collect();
    if !taken.contains(base.as_str()) && !root.join(&base).exists() {
        return base;
    }
    for n in 2..10_000 {
        let candidate = format!("{base}-{n}");
        if !taken.contains(candidate.as_str()) && !root.join(&candidate).exists() {
            return candidate;
        }
    }
    format!("bot-{}", &Uuid::new_v4().simple().to_string()[..8])
}

pub fn is_safe_slug(slug: &str) -> bool {
    if slug.is_empty() || slug.len() > 64 || is_windows_reserved_slug(slug) {
        return false;
    }
    if slug.starts_with('-') || slug.ends_with('-') || slug.contains("--") {
        return false;
    }
    slug.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn retire_owned_home(home: &Path, retired: &Path, bot_id: &str) -> Result<(), String> {
    match fs::symlink_metadata(home) {
        Ok(meta) if meta.is_dir() => {
            verify_home_ownership_strict(home, bot_id)?;
            if retired.symlink_metadata().is_ok() {
                return Err("Bot 家目录和待清理目录同时存在，无法继续删除".into());
            }
            fs::rename(home, retired).map_err(|e| format!("无法移出 Bot 家目录: {e}"))?;
        }
        Ok(_) => return Err("Bot 家目录不是独立目录，无法删除".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("读取 Bot 家目录失败: {e}")),
    }
    Ok(())
}

fn remove_retired_home(retired: &Path, bot_id: &str) -> Result<(), String> {
    match retired.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err("Bot 待清理目录不是独立目录，无法删除".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("读取 Bot 待清理目录失败: {e}")),
    }

    let marker = retired.join("bot.json");
    let remove = || -> std::io::Result<()> {
        for entry in fs::read_dir(retired)? {
            let entry = entry?;
            if entry.file_name() == "bot.json" {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        fs::remove_file(&marker)?;
        fs::remove_dir(retired)
    };
    let result = match marker.symlink_metadata() {
        Ok(_) => {
            verify_home_ownership_strict(retired, bot_id)?;
            remove()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::remove_dir(retired),
        Err(e) => Err(e),
    };
    result.map_err(|e| format!("删除 Bot 待清理目录失败，可重试: {e}"))
}

pub fn verify_home_ownership_strict(home_dir: &Path, expected_bot_id: &str) -> Result<(), String> {
    let lock_file = home_dir.join("bot.json");
    if !fs::symlink_metadata(&lock_file).is_ok_and(|meta| meta.is_file()) {
        return Err(
            "bot_folder_not_owned: 家目录缺少所有权锁文件 bot.json，拒绝执行破坏性操作".to_string(),
        );
    }
    check_owner_id(&lock_file, expected_bot_id)
}

pub fn verify_home_ownership(home_dir: &Path, expected_bot_id: &str) -> Result<(), String> {
    let lock_file = home_dir.join("bot.json");
    if !lock_file.exists() {
        return Ok(());
    }
    check_owner_id(&lock_file, expected_bot_id)
}

fn check_owner_id(lock_file: &Path, expected_bot_id: &str) -> Result<(), String> {
    let raw = fs::read_to_string(lock_file).map_err(|e| format!("读取 bot.json 失败: {e}"))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("解析 bot.json 失败: {e}"))?;
    if parsed.get("id").and_then(serde_json::Value::as_str) != Some(expected_bot_id) {
        return Err(format!(
            "bot_folder_not_owned: 家目录所有权与当前 Bot {expected_bot_id} 不一致"
        ));
    }
    Ok(())
}

pub(crate) fn atomic_write_text(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create parent dir: {e}"))?;
    }
    let tmp_name = format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("botfile"),
        Uuid::new_v4().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);
    {
        let mut file = fs::File::create(&tmp_path).map_err(|e| format!("create temp file: {e}"))?;
        file.write_all(content.as_bytes())
            .map_err(|e| format!("write temp file: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("fsync temp file: {e}"))?;
    }
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("atomic rename {:?} failed: {e}", path)
    })
}

pub fn list_home_skill_paths(home_dir: &Path) -> Vec<(String, PathBuf)> {
    let skills_root = home_dir.join("skills");
    let Ok(entries) = fs::read_dir(&skills_root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().trim().to_string();
        if id.is_empty() {
            continue;
        }
        let md = entry.path().join("SKILL.md");
        if fs::symlink_metadata(&md).is_ok_and(|m| m.is_file()) {
            found.push((id, md));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

pub(crate) fn normalize_knowledge_base_ids(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            continue;
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
            if out.len() >= 64 {
                break;
            }
        }
    }
    out
}

fn truncate_skill_desc(raw: &str, max_chars: usize) -> String {
    let clean: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = clean.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn parse_one_exclusive_skill(id: &str, md_path: &Path) -> BotExclusiveSkill {
    let path_str = md_path.to_string_lossy().into_owned();
    let raw = fs::read_to_string(md_path).unwrap_or_default();
    if let Ok(detail) =
        crate::skills::parse_skill_markdown(&raw, "project", Some(path_str.clone()), Vec::new())
    {
        let name = if detail.meta.name.trim().is_empty() {
            id.to_string()
        } else {
            detail.meta.name.trim().to_string()
        };
        let description = truncate_skill_desc(&detail.meta.description, 140);
        return BotExclusiveSkill {
            id: id.to_string(),
            name,
            description,
            path: path_str,
        };
    }
    let fallback_desc = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#') && *line != "---")
        .map(|line| truncate_skill_desc(line, 140))
        .unwrap_or_default();
    BotExclusiveSkill {
        id: id.to_string(),
        name: id.to_string(),
        description: fallback_desc,
        path: path_str,
    }
}

pub fn parse_home_exclusive_skills(paths: &[(String, PathBuf)]) -> Vec<BotExclusiveSkill> {
    paths
        .iter()
        .map(|(id, path)| parse_one_exclusive_skill(id, path))
        .collect()
}

pub fn list_home_exclusive_skills(home_dir: &Path) -> Vec<BotExclusiveSkill> {
    let paths = list_home_skill_paths(home_dir);
    parse_home_exclusive_skills(&paths)
}

fn build_managed_agents_md(home_dir: &Path, bot: &Bot) -> String {
    let skill_items = list_home_exclusive_skills(home_dir);
    let skills_bullet = if skill_items.is_empty() {
        "- `skills/<skill-id>/SKILL.md` 是你的专属技能目录（仅你独享，日常按需读取）：`SOUL.md` 保持精炼只写核心定位与边界红线，可反复复用的专项工作流、长步骤 SOP 或配套脚本请沉淀为 `skills/<skill-id>/SKILL.md`（顶部带 `name` 与一句话触发 `description` 的 YAML frontmatter）。\n".to_string()
    } else {
        let refs: Vec<String> = skill_items
            .iter()
            .map(|s| {
                if s.description.is_empty() {
                    format!("`skills/{}/SKILL.md`", s.id)
                } else {
                    format!("`skills/{}/SKILL.md`（{}）", s.id, s.description)
                }
            })
            .collect();
        format!(
            "- 家目录 `skills/` 已配备你的专属技能（{}）：遇到对应任务时先读取该 `SKILL.md` 按步骤执行；新增可复用长流程 SOP 也请沉淀到 `skills/<skill-id>/SKILL.md`，避免堆进 `SOUL.md`。\n",
            refs.join("；")
        )
    };
    let kb_bullet = if bot.knowledge_base_ids.is_empty() {
        String::new()
    } else {
        let ids: Vec<String> = bot
            .knowledge_base_ids
            .iter()
            .map(|id| format!("`{id}`"))
            .collect();
        format!(
            "- 已为你挂载专属知识库（{}）：回答相关问题时优先调用知识库检索工具（内置 `knowledge_search` 或 `Kivio-server` 的 `kivio_knowledge_search`），并原样保留 `[kb:…]` 引用标记。\n",
            ids.join("、")
        )
    };
    format!(
        "# {name}\n\n\
         你是 {name}，运行在 Kivio 中的常驻全能数字员工，当前目录是你的专属家目录。\n\n\
         - `SOUL.md` 定义你的职责、工作方式以及边界与禁忌；除非主人明确要求调整（或处于首轮建档引导），不要随意改写。\n\
         - `MEMORY.md` 是你的常驻长期记忆：每行一条带 `YYYY-MM-DD` 日期的关键事实，最新在前；长篇专题细节放入 `memory/<topic>.md`。\n\
         - **文件归属边界（家目录 · 项目 · 临时工作空间）**：属于你自身跨任务长期复用的参考资料、持续积累的资料库、自用脚本与模板统一放在家目录内（如 `references/` 或自建子目录）；收到位于通用临时工作空间（如 `~/Kivio/workspace`）或临时目录且需长期复用的参考材料时，先拷入家目录再引用，严禁在 `SOUL.md`、`MEMORY.md` 或定时任务中依赖通用临时工作空间路径。具体业务项目的源码与项目文档留在原项目目录（不搬回家目录）；一次性查看的外部草稿或临时测试产物原地处理/用完即清，不往家目录囤积。\n\
         {skills_bullet}\
         {kb_bullet}\
         - 删除或替换 `MEMORY.md` 中的旧行时，必须先调用 `bot_memory_forget` 登记要移除的原句；未经登记直接删除的行会在回合结束时被自动还原。严禁把任何密钥、Token 或密码写入记忆。\n\n\
         *(本文件与 `CLAUDE.md`、`bot.json` 由 Kivio 自动维护，手动编辑会被覆盖。)*\n",
        name = bot.name
    )
}

fn sync_managed_home_files(home_dir: &Path, bot: &Bot) -> Result<(), String> {
    verify_home_ownership(home_dir, &bot.id)?;
    fs::create_dir_all(home_dir.join("memory")).map_err(|e| format!("create memory dir: {e}"))?;
    fs::create_dir_all(home_dir.join("skills")).map_err(|e| format!("create skills dir: {e}"))?;
    fs::create_dir_all(home_dir.join("references"))
        .map_err(|e| format!("create references dir: {e}"))?;
    let bot_json = serde_json::to_string_pretty(&serde_json::json!({
        "id": bot.id,
        "name": bot.name,
        "slug": bot.slug,
    }))
    .map_err(|e| format!("serialize bot.json: {e}"))?;
    atomic_write_text(&home_dir.join("bot.json"), &format!("{bot_json}\n"))?;
    atomic_write_text(
        &home_dir.join("AGENTS.md"),
        &build_managed_agents_md(home_dir, bot),
    )?;
    atomic_write_text(&home_dir.join("CLAUDE.md"), "@AGENTS.md\n")?;
    Ok(())
}

fn initialize_bot_home_directory(
    home_dir: &Path,
    bot: &Bot,
    purpose: Option<&str>,
    template: Option<&BotTemplate>,
    selected_skills: Option<&[String]>,
) -> Result<(), String> {
    verify_home_ownership(home_dir, &bot.id)?;
    fs::create_dir_all(home_dir.join("memory"))
        .map_err(|e| format!("create bot home memory dir: {e}"))?;
    fs::create_dir_all(home_dir.join("inbox"))
        .map_err(|e| format!("create bot home inbox dir: {e}"))?;
    sync_managed_home_files(home_dir, bot)?;

    let soul_path = home_dir.join("SOUL.md");
    if !soul_path.exists() {
        let initial_soul = build_initial_soul(&bot.name, purpose, template);
        atomic_write_text(&soul_path, &initial_soul)?;
    }

    let memory_path = home_dir.join("MEMORY.md");
    if !memory_path.exists() {
        atomic_write_text(&memory_path, DEFAULT_MEMORY_MD)?;
    }

    if let Some(tpl) = template {
        let skill_allow: Option<HashSet<&str>> =
            selected_skills.map(|ids| ids.iter().map(String::as_str).collect());
        for skill in &tpl.skills {
            let keep = skill_allow
                .as_ref()
                .map(|set| set.contains(skill.id.as_str()))
                .unwrap_or(true);
            if keep {
                let skill_file = home_dir.join("skills").join(&skill.id).join("SKILL.md");
                atomic_write_text(&skill_file, &ensure_trailing_newline(skill.markdown))?;
            }
        }
        let setup_note = serde_json::to_string_pretty(&serde_json::json!({
            "templateId": tpl.id,
            "templateName": tpl.name,
            "firstChatGuide": tpl.first_chat,
            "defaultOffSchedules": tpl.schedules.iter().map(|s| &s.name).collect::<Vec<_>>(),
        }))
        .map_err(|e| format!("serialize setup.json: {e}"))?;
        atomic_write_text(&home_dir.join("setup.json"), &format!("{setup_note}\n"))?;
        sync_managed_home_files(home_dir, bot)?;
    }

    Ok(())
}

fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS bot_meta (
            key   TEXT PRIMARY KEY,
            value INTEGER NOT NULL
        );
        INSERT OR IGNORE INTO bot_meta (key, value) VALUES ('next_item_number', 1);

        CREATE TABLE IF NOT EXISTS bots (
            id                    TEXT PRIMARY KEY,
            slug                  TEXT NOT NULL UNIQUE,
            name                  TEXT NOT NULL,
            avatar_json           TEXT NOT NULL,
            color                 TEXT NOT NULL,
            home_conversation_id  TEXT,
            runtime_json          TEXT NOT NULL,
            inherit_global_l1     INTEGER NOT NULL DEFAULT 1,
            knowledge_base_ids_json TEXT NOT NULL DEFAULT '[]',
            paused                INTEGER NOT NULL DEFAULT 0,
            first_run             INTEGER NOT NULL DEFAULT 1,
            template_id           TEXT,
            tidy_up_json          TEXT NOT NULL,
            items_stale_days      INTEGER NOT NULL DEFAULT 5,
            items_seen_event_id   INTEGER NOT NULL DEFAULT 0,
            connector_json        TEXT,
            tool_policy_json      TEXT,
            sort_order            INTEGER NOT NULL DEFAULT 0,
            created_at            INTEGER NOT NULL,
            updated_at            INTEGER NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_bots_name_nocase
            ON bots(name COLLATE NOCASE);

        CREATE TABLE IF NOT EXISTS bot_pages (
            id TEXT PRIMARY KEY,
            bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
            slug TEXT NOT NULL,
            title TEXT NOT NULL,
            height INTEGER NOT NULL,
            revision INTEGER NOT NULL DEFAULT 1,
            source_conversation_id TEXT,
            updated_at INTEGER NOT NULL,
            UNIQUE(bot_id, slug)
        );

        CREATE TABLE IF NOT EXISTS bot_pending_runtime (
            bot_id           TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
            conversation_id  TEXT PRIMARY KEY
        );

        CREATE TABLE IF NOT EXISTS bot_items (
            uid              TEXT PRIMARY KEY,
            number           INTEGER NOT NULL UNIQUE,
            owner_bot_id     TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
            conversation_id  TEXT NOT NULL,
            title            TEXT NOT NULL,
            description      TEXT NOT NULL DEFAULT '',
            done_means       TEXT NOT NULL DEFAULT '',
            status           TEXT NOT NULL CHECK(status IN ('planned','working','waiting','needs_you','done','canceled')),
            question_json    TEXT,
            wait_summary     TEXT,
            close_note       TEXT,
            snoozed_until    INTEGER,
            version          INTEGER NOT NULL DEFAULT 1,
            last_event_id    INTEGER NOT NULL DEFAULT 0,
            last_activity_at INTEGER NOT NULL,
            created_at       INTEGER NOT NULL,
            updated_at       INTEGER NOT NULL,
            closed_at        INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_bot_items_owner_status
            ON bot_items(owner_bot_id, status, last_activity_at DESC);

        CREATE TABLE IF NOT EXISTS bot_item_events (
            id               INTEGER PRIMARY KEY AUTOINCREMENT,
            item_uid         TEXT NOT NULL REFERENCES bot_items(uid) ON DELETE CASCADE,
            action_group_id  INTEGER NOT NULL,
            kind             TEXT NOT NULL CHECK(kind IN ('made','edited','status','commented','linked','snoozed','unsnoozed','wait_ended')),
            actor_json       TEXT NOT NULL,
            data_json        TEXT NOT NULL,
            mail_state       TEXT NOT NULL CHECK(mail_state IN ('none','owed','sent')),
            created_at       INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_bot_item_events_item
            ON bot_item_events(item_uid, id DESC);
        CREATE INDEX IF NOT EXISTS idx_bot_item_events_owed
            ON bot_item_events(action_group_id) WHERE mail_state = 'owed';

        CREATE TABLE IF NOT EXISTS bot_item_links (
            item_uid         TEXT NOT NULL REFERENCES bot_items(uid) ON DELETE CASCADE,
            kind             TEXT NOT NULL CHECK(kind IN ('delegation','schedule','automation','url','file')),
            ref              TEXT NOT NULL,
            label            TEXT,
            added_event_id   INTEGER NOT NULL,
            PRIMARY KEY (item_uid, kind, ref)
        );
        CREATE INDEX IF NOT EXISTS idx_bot_item_links_kind_ref
            ON bot_item_links(kind, ref);

        CREATE TABLE IF NOT EXISTS bot_requests (
            message_id       TEXT PRIMARY KEY,
            root_key         TEXT NOT NULL,
            from_bot_id      TEXT REFERENCES bots(id) ON DELETE SET NULL,
            to_bot_id        TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
            purpose          TEXT NOT NULL CHECK(purpose IN ('question','handoff','status')),
            depth            INTEGER NOT NULL,
            send_key         TEXT,
            awaiting         INTEGER NOT NULL DEFAULT 0,
            outcome          TEXT CHECK(outcome IN ('answered','delivered','dropped')),
            created_at       INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_bot_requests_pair
            ON bot_requests(from_bot_id, to_bot_id, created_at DESC);

        CREATE VIEW IF NOT EXISTS bot_work_requests AS
            SELECT * FROM bot_requests WHERE from_bot_id IS NULL AND root_key GLOB 'work_request_*';

        CREATE TABLE IF NOT EXISTS bot_peer_mail (
            message_id           TEXT PRIMARY KEY,
            request_id           TEXT NOT NULL REFERENCES bot_requests(message_id) ON DELETE CASCADE,
            source_conversation  TEXT NOT NULL,
            target_conversation  TEXT NOT NULL,
            kind                 TEXT NOT NULL CHECK(kind IN ('request','accepted','progress','needs_input','completed','failed')),
            body                 TEXT NOT NULL,
            delivery             TEXT NOT NULL DEFAULT 'pending' CHECK(delivery IN ('pending','queued','running','delivered','failed')),
            error                TEXT,
            attempts             INTEGER NOT NULL DEFAULT 0,
            next_attempt_at      INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_bot_peer_mail_request ON bot_peer_mail(request_id);
        CREATE INDEX IF NOT EXISTS idx_bot_peer_mail_pending
            ON bot_peer_mail(next_attempt_at) WHERE delivery IN ('pending','queued','running');

        CREATE TABLE IF NOT EXISTS bot_memory_history (
            id               TEXT PRIMARY KEY,
            bot_id           TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
            actor_kind       TEXT NOT NULL CHECK(actor_kind IN ('owner','chat_added','chat_kept','bot_forget','tidy_up','undo')),
            actor_detail     TEXT,
            added_json       TEXT NOT NULL,
            removed_json     TEXT NOT NULL,
            undoable         INTEGER NOT NULL DEFAULT 1,
            undone_by        TEXT,
            created_at       INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_bot_memory_history_bot
            ON bot_memory_history(bot_id, created_at DESC);",
    )
    .map_err(|e| format!("initialize bots.sqlite schema: {e}"))?;

    for (column, migration) in [
        (
            "knowledge_base_ids_json",
            "ALTER TABLE bots ADD COLUMN knowledge_base_ids_json TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "tool_policy_json",
            "ALTER TABLE bots ADD COLUMN tool_policy_json TEXT",
        ),
    ] {
        let found: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('bots') WHERE name = ?1)",
                [column],
                |row| row.get(0),
            )
            .map_err(|e| format!("inspect bots schema: {e}"))?;
        if !found {
            conn.execute(migration, [])
                .map_err(|e| format!("migrate bots {column} column: {e}"))?;
        }
    }

    let links_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'bot_item_links'",
            [],
            |r| r.get(0),
        )
        .ok();
    if let Some(sql) = links_sql {
        if !sql.contains("'automation'") {
            conn.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE bot_item_links_v2 (
                     item_uid         TEXT NOT NULL REFERENCES bot_items(uid) ON DELETE CASCADE,
                     kind             TEXT NOT NULL CHECK(kind IN ('delegation','schedule','automation','url','file')),
                     ref              TEXT NOT NULL,
                     label            TEXT,
                     added_event_id   INTEGER NOT NULL,
                     PRIMARY KEY (item_uid, kind, ref)
                 );
                 INSERT INTO bot_item_links_v2 (item_uid, kind, ref, label, added_event_id)
                     SELECT item_uid, kind, ref, label, added_event_id FROM bot_item_links;
                 DROP TABLE bot_item_links;
                 ALTER TABLE bot_item_links_v2 RENAME TO bot_item_links;
                 CREATE INDEX IF NOT EXISTS idx_bot_item_links_kind_ref
                     ON bot_item_links(kind, ref);
                 COMMIT;",
            )
            .map_err(|e| format!("migrate bot_item_links for automation kind: {e}"))?;
        }
    }
    direct::init_schema(conn)
}

fn insert_bot_row(conn: &Connection, bot: &Bot) -> Result<(), String> {
    let avatar_json =
        serde_json::to_string(&bot.avatar).map_err(|e| format!("serialize avatar: {e}"))?;
    let runtime_json =
        serde_json::to_string(&bot.runtime).map_err(|e| format!("serialize runtime: {e}"))?;
    let tidy_up_json =
        serde_json::to_string(&bot.tidy_up).map_err(|e| format!("serialize tidy_up: {e}"))?;
    let connector_json = bot
        .connector
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| format!("serialize connector: {e}"))?;
    let kb_ids_json = serde_json::to_string(&bot.knowledge_base_ids)
        .map_err(|e| format!("serialize knowledge_base_ids: {e}"))?;

    conn.execute(
        "INSERT INTO bots (
            id, slug, name, avatar_json, color, home_conversation_id, runtime_json,
            inherit_global_l1, knowledge_base_ids_json, paused, first_run, template_id, tidy_up_json,
            items_stale_days, items_seen_event_id, connector_json, sort_order,
            created_at, updated_at, tool_policy_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
        params![
            bot.id,
            bot.slug,
            bot.name,
            avatar_json,
            bot.color,
            bot.home_conversation_id,
            runtime_json,
            i64::from(bot.inherit_global_l1),
            kb_ids_json,
            i64::from(bot.paused),
            i64::from(bot.first_run),
            bot.template_id,
            tidy_up_json,
            i64::from(bot.items_stale_days),
            bot.items_seen_event_id,
            connector_json,
            bot.sort_order,
            bot.created_at,
            bot.updated_at,
            serde_json::to_string(&bot.tool_policy).map_err(|e| e.to_string())?,
        ],
    )
    .map_err(|e| format!("insert bot row: {e}"))?;
    Ok(())
}

fn update_bot_row(conn: &Connection, bot: &Bot) -> Result<(), String> {
    let avatar_json =
        serde_json::to_string(&bot.avatar).map_err(|e| format!("serialize avatar: {e}"))?;
    let runtime_json =
        serde_json::to_string(&bot.runtime).map_err(|e| format!("serialize runtime: {e}"))?;
    let tidy_up_json =
        serde_json::to_string(&bot.tidy_up).map_err(|e| format!("serialize tidy_up: {e}"))?;
    let connector_json = bot
        .connector
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| format!("serialize connector: {e}"))?;
    let kb_ids_json = serde_json::to_string(&bot.knowledge_base_ids)
        .map_err(|e| format!("serialize knowledge_base_ids: {e}"))?;

    conn.execute(
        "UPDATE bots SET
            name = ?1,
            avatar_json = ?2,
            color = ?3,
            home_conversation_id = ?4,
            runtime_json = ?5,
            inherit_global_l1 = ?6,
            knowledge_base_ids_json = ?7,
            paused = ?8,
            first_run = ?9,
            tidy_up_json = ?10,
            items_stale_days = ?11,
            items_seen_event_id = ?12,
            connector_json = ?13,
            updated_at = ?14,
            tool_policy_json = ?15
         WHERE id = ?16",
        params![
            bot.name,
            avatar_json,
            bot.color,
            bot.home_conversation_id,
            runtime_json,
            i64::from(bot.inherit_global_l1),
            kb_ids_json,
            i64::from(bot.paused),
            i64::from(bot.first_run),
            tidy_up_json,
            i64::from(bot.items_stale_days),
            bot.items_seen_event_id,
            connector_json,
            bot.updated_at,
            serde_json::to_string(&bot.tool_policy).map_err(|e| e.to_string())?,
            bot.id,
        ],
    )
    .map_err(|e| format!("update bot row: {e}"))?;
    Ok(())
}

fn load_all_bots_from_conn(conn: &Connection) -> Result<Vec<Bot>, String> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, slug, name, avatar_json, color, home_conversation_id, runtime_json,
                    inherit_global_l1, paused, first_run, template_id, tidy_up_json,
                    items_stale_days, items_seen_event_id, connector_json, sort_order,
                    created_at, updated_at, knowledge_base_ids_json, tool_policy_json
             FROM bots
             ORDER BY sort_order ASC, created_at DESC",
        )
        .map_err(|e| format!("prepare load_all_bots: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            let avatar_raw: String = row.get(3)?;
            let runtime_raw: String = row.get(6)?;
            let tidy_raw: String = row.get(11)?;
            let connector_raw: Option<String> = row.get(14)?;
            let kb_ids_raw: Option<String> = row.get(18).ok();

            let avatar: BotAvatar = serde_json::from_str(&avatar_raw).unwrap_or_default();
            let runtime: BotRuntimeSelection =
                serde_json::from_str(&runtime_raw).unwrap_or_default();
            let tidy_up: BotTidyUpConfig = serde_json::from_str(&tidy_raw).unwrap_or_default();
            let connector: Option<BotConnectorSlot> = connector_raw
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok());
            let knowledge_base_ids: Vec<String> = kb_ids_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .map(|ids| normalize_knowledge_base_ids(&ids))
                .unwrap_or_default();

            let raw_slug: String = row.get(1)?;
            let slug = if is_safe_slug(&raw_slug) {
                raw_slug
            } else {
                slugify_bot_name(&raw_slug)
            };

            Ok(Bot {
                id: row.get(0)?,
                slug,
                name: row.get(2)?,
                avatar,
                color: row.get(4)?,
                home_conversation_id: row.get(5)?,
                runtime,
                inherit_global_l1: row.get::<_, i64>(7)? != 0,
                knowledge_base_ids,
                paused: row.get::<_, i64>(8)? != 0,
                first_run: row.get::<_, i64>(9)? != 0,
                template_id: row.get(10)?,
                tidy_up,
                items_stale_days: row.get::<_, i64>(12)?.max(0) as u32,
                items_seen_event_id: row.get(13)?,
                connector,
                tool_policy: row
                    .get::<_, Option<String>>(19)?
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default(),
                sort_order: row.get(15)?,
                created_at: row.get(16)?,
                updated_at: row.get(17)?,
            })
        })
        .map_err(|e| format!("query load_all_bots: {e}"))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| format!("decode bot row: {e}"))?);
    }
    Ok(out)
}

pub(crate) fn allocate_next_item_number(tx: &rusqlite::Transaction<'_>) -> Result<i64, String> {
    // Restored or older databases may have item numbers beyond the saved counter.
    // Keep the high-water mark even when the Bot owning the last item was deleted.
    tx.query_row(
        "INSERT INTO bot_meta (key, value)
         VALUES ('next_item_number', (SELECT COALESCE(MAX(number), 0) + 2 FROM bot_items))
         ON CONFLICT(key) DO UPDATE SET value = MAX(bot_meta.value + 1, excluded.value)
         RETURNING value - 1",
        [],
        |row| row.get(0),
    )
    .map_err(|e| format!("allocate item number: {e}"))
}

pub(crate) fn now_secs() -> i64 {
    chrono::Local::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_pages_are_bot_scoped_versioned_and_cascade_on_delete() {
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().into()).unwrap();
        let make_bot = |name: &str| {
            store
                .create_bot(BotCreateInput {
                    name: name.into(),
                    ..Default::default()
                })
                .unwrap()
                .0
        };
        let bot = make_bot("Publisher");
        let other = make_bot("Other Publisher");
        let path = store.bot_home_dir(&bot).join("pages/overview.html");
        let page = store
            .save_page(&bot.id, "overview", "Overview", 420, "conv-1", "<p>v1</p>")
            .unwrap();
        assert_eq!(page.revision, 1);
        let updated = store
            .save_page(
                &bot.id,
                "overview",
                "Daily overview",
                520,
                "conv-2",
                "<p>v2</p>",
            )
            .unwrap();
        assert_eq!(updated.id, page.id);
        assert_eq!(fs::read_to_string(&path).unwrap(), "<p>v2</p>");
        assert_eq!(
            serde_json::to_value(&updated).unwrap(),
            json!({
                "id": page.id, "botId": bot.id, "slug": "overview", "title": "Daily overview",
                "height": 520, "revision": 2, "sourceConversationId": "conv-2",
                "updatedAt": updated.updated_at,
            })
        );
        assert!(store.read_page(&other.id, &page.id).is_err());
        assert!(store.delete_page(&other.id, &page.id).is_err());
        for slug in [
            "",
            "../escape",
            "deep/path",
            "a\\escape",
            "Upper",
            " leading",
            "a.html",
            "_a",
            &"a".repeat(65),
        ] {
            assert!(
                store
                    .save_page(&bot.id, slug, "Rejected", 420, "conv-1", "outside")
                    .is_err(),
                "{slug:?}"
            );
        }
        assert!(!path
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("escape.html")
            .exists());
        drop(store);
        let reopened = BotStore::open(dir.path().into()).unwrap();
        assert_eq!(reopened.list_pages(&bot.id).unwrap(), [updated.clone()]);
        assert_eq!(
            reopened.read_page(&bot.id, &page.id).unwrap(),
            (updated, "<p>v2</p>".into())
        );
        reopened.delete_page(&bot.id, "overview").unwrap();
        assert!(!path.exists());
        assert!(reopened.list_pages(&bot.id).unwrap().is_empty());
        reopened
            .save_page(&bot.id, "daily", "Daily", 420, "conv-1", "<p>daily</p>")
            .unwrap();
        reopened.delete_bot(&bot.id).unwrap();
        reopened
            .with_conn(|conn| {
                let count: i64 = conn
                    .query_row(
                        "SELECT count(*) FROM bot_pages WHERE bot_id = ?1",
                        [&bot.id],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(count, 0);
                Ok(())
            })
            .unwrap();
        assert!(!path.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[test]
    fn named_pages_reject_symlink_directories_and_foreign_homes() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().join("bots")).unwrap();
        let (bot, _) = store
            .create_bot(BotCreateInput {
                name: "Publisher".into(),
                ..Default::default()
            })
            .unwrap();
        let home = store.bot_home_dir(&bot);
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("overview.html"), "<p>outside</p>").unwrap();
        store
            .save_page(&bot.id, "overview", "Safe", 420, "conv", "<p>safe</p>")
            .unwrap();
        fs::remove_dir_all(home.join("pages")).unwrap();
        symlink(&outside, home.join("pages")).unwrap();
        assert!(store
            .save_page(&bot.id, "overview", "Unsafe", 420, "conv", "<p>bad</p>")
            .is_err());
        assert!(store.read_page(&bot.id, "overview").is_err());
        assert!(store.delete_page(&bot.id, "overview").is_err());
        assert_eq!(
            fs::read_to_string(outside.join("overview.html")).unwrap(),
            "<p>outside</p>"
        );
        fs::remove_file(home.join("pages")).unwrap();
        fs::write(home.join("bot.json"), r#"{"id":"another-bot"}"#).unwrap();
        assert!(store
            .save_page(
                &bot.id,
                "overview",
                "Wrong owner",
                420,
                "conv",
                "<p>bad</p>"
            )
            .is_err());
        assert!(!home.join("pages").exists());
    }

    #[test]
    fn bot_runtime_switch_keeps_unapplied_topics_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().into()).unwrap();
        let (bot, _) = store
            .create_bot(BotCreateInput {
                name: "Runtime test".into(),
                ..Default::default()
            })
            .unwrap();
        let topics = ["home".into(), "busy".into()];
        for model in ["first", "latest"] {
            store
                .update_bot_with_topics(
                    &bot.id,
                    BotUpdateInput {
                        runtime: Some(BotRuntimeSelection {
                            follow_default: false,
                            model: Some(model.into()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    &topics,
                )
                .unwrap();
        }
        store.finish_runtime_sync(&bot.id, "home").unwrap();
        drop(store);

        let store = BotStore::open(dir.path().into()).unwrap();
        assert_eq!(
            store.pending_runtime_owner("busy").unwrap(),
            Some(bot.id.clone())
        );
        assert!(store.pending_runtime_owner("home").unwrap().is_none());
        assert_eq!(
            store.get_bot(&bot.id).unwrap().runtime.model.as_deref(),
            Some("latest")
        );
    }

    #[test]
    fn three_soul_presets_and_placeholder_filtering_work_exact() {
        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().to_path_buf()).unwrap();

        // 1. Blank creation (no template, no purpose) -> placeholder SOUL.md, soul_summary == None
        let (blank, _) = store
            .create_bot(BotCreateInput {
                name: "空白员工".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(blank.first_run);
        assert!(blank.inherit_global_l1);
        assert_eq!(store.read_soul_summary_cached(&blank), None);
        let blank_soul = store.read_soul_document(&blank.id).unwrap();
        assert!(blank_soul.content.contains("在这里描述 空白员工："));

        // 2. Non-template with custom purpose -> structured SOUL.md, soul_summary extracted
        let (custom, _) = store
            .create_bot(BotCreateInput {
                name: "电商客服小助".into(),
                purpose: Some("负责整理每日售后退换货清单并核对物流异常。".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            store.read_soul_summary_cached(&custom).as_deref(),
            Some("负责整理每日售后退换货清单并核对物流异常。")
        );
        let custom_soul = store.read_soul_document(&custom.id).unwrap();
        assert!(custom_soul.content.contains("## 边界与禁忌"));

        // 3. Template creation -> copies selected SKILL.md + writes setup.json + structured SOUL.md
        let (templated, tpl) = store
            .create_bot(BotCreateInput {
                name: "PR 审查官".into(),
                template_id: Some("code-review".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(tpl.is_some());
        let tpl_home = store.bot_home_dir(&templated);
        assert!(tpl_home
            .join("skills/pr-review-checklist/SKILL.md")
            .is_file());
        assert!(tpl_home.join("setup.json").is_file());
        assert!(tpl_home.join("AGENTS.md").is_file());
        assert!(tpl_home.join("CLAUDE.md").is_file());
        assert!(store.read_soul_summary_cached(&templated).is_some());

        // 4. ADR-0004 manual ordering: newly created is at index 0; reorder preserves unmentioned new ones at front
        let list = store.list_bots();
        assert_eq!(list[0].id, templated.id);
        assert_eq!(list[1].id, custom.id);
        assert_eq!(list[2].id, blank.id);

        let reordered = store
            .reorder_bots(&[blank.id.clone(), templated.id.clone()])
            .unwrap();
        // `custom` was omitted -> stays at front, followed by `blank`, then `templated`
        assert_eq!(reordered[0].id, custom.id);
        assert_eq!(reordered[1].id, blank.id);
        assert_eq!(reordered[2].id, templated.id);

        // 5. CAS conflict check on SOUL.md
        let old_sig = blank_soul.signature.clone();
        let updated_doc = store
            .write_home_doc_cas(
                &blank.id,
                "SOUL.md",
                "# 空白员工\n\n专门帮主人盯每日账单。\n",
                Some(&old_sig),
            )
            .unwrap();
        assert_eq!(
            store.read_soul_summary_cached(&blank).as_deref(),
            Some("专门帮主人盯每日账单。")
        );
        // Stale signature must reject overwrite
        let stale_err = store
            .write_home_doc_cas(
                &blank.id,
                "SOUL.md",
                "# 空白员工\n\n覆盖失败\n",
                Some(&old_sig),
            )
            .unwrap_err();
        assert!(stale_err.contains("disk_conflict"));
        assert_ne!(updated_doc.signature, old_sig);
    }

    #[test]
    fn windows_reserved_slugs_and_ownership_guard_are_enforced() {
        assert_eq!(slugify_bot_name("CON"), "con-bot");
        assert_eq!(slugify_bot_name("Aux"), "aux-bot");
        assert_eq!(slugify_bot_name("PR Reviewer #1!"), "pr-reviewer-1");

        let dir = tempfile::tempdir().unwrap();
        let store = BotStore::open(dir.path().to_path_buf()).unwrap();
        let (bot, _) = store
            .create_bot(BotCreateInput {
                name: "GuardBot".into(),
                ..Default::default()
            })
            .unwrap();
        let home = store.bot_home_dir(&bot);
        let marker = fs::read(home.join("bot.json")).unwrap();
        let output = home.join("outputs/nested");
        fs::create_dir_all(&output).unwrap();
        fs::write(output.join("report.txt"), "work").unwrap();
        // Tamper bot.json owner id -> ownership check must block read/write/delete
        fs::write(
            home.join("bot.json"),
            r#"{"id":"bot_someone_else","name":"Hijacked","slug":"guardbot"}"#,
        )
        .unwrap();
        let err = store.read_soul_document(&bot.id).unwrap_err();
        assert!(err.contains("bot_folder_not_owned"));
        for invalid in [r#"{"id":"another"}"#, "{}"] {
            fs::write(home.join("bot.json"), invalid).unwrap();
            assert!(store
                .delete_bot(&bot.id)
                .unwrap_err()
                .contains("bot_folder_not_owned"));
            assert!(store.get_bot(&bot.id).is_ok());
            assert!(output.join("report.txt").is_file());
        }
        fs::write(home.join("bot.json"), marker).unwrap();
        store.delete_bot(&bot.id).unwrap();
        assert!(!home.exists());
        assert!(store.get_bot(&bot.id).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn home_deletion_preserves_files_on_failed_rename_and_can_resume_after_reopen() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("bots");
        let store = BotStore::open(root.clone()).unwrap();
        let (bot, _) = store
            .create_bot(BotCreateInput {
                name: "Retry".into(),
                ..Default::default()
            })
            .unwrap();
        let home = store.bot_home_dir(&bot);
        fs::write(home.join("output.txt"), "keep on failure").unwrap();

        if unsafe { libc::geteuid() } != 0 {
            fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
            let deletion = store.delete_bot(&bot.id);
            fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(deletion.unwrap_err().contains("无法移出 Bot 家目录"));
            assert_eq!(
                fs::read_to_string(home.join("output.txt")).unwrap(),
                "keep on failure"
            );
            assert!(home.join("bot.json").is_file());
        }

        store.stage_home_deletion(&bot.id).unwrap();
        assert!(!home.exists());
        assert!(store.has_retired_home(&bot.id));
        drop(store);

        let reopened = BotStore::open(root).unwrap();
        reopened.delete_bot(&bot.id).unwrap();
        assert!(reopened.get_bot(&bot.id).is_err());
        assert!(!reopened.has_retired_home(&bot.id));
    }

    #[test]
    fn bot_knowledge_bases_persist_normalize_sync_agents_md_and_migrate_legacy_db() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("bots");
        fs::create_dir_all(&root).unwrap();

        // Simulate legacy bots.sqlite created before `knowledge_base_ids_json` existed.
        {
            let conn = Connection::open(root.join("bots.sqlite")).unwrap();
            conn.execute_batch(
                "CREATE TABLE bots (
                    id                    TEXT PRIMARY KEY,
                    slug                  TEXT NOT NULL UNIQUE,
                    name                  TEXT NOT NULL,
                    avatar_json           TEXT NOT NULL,
                    color                 TEXT NOT NULL,
                    home_conversation_id  TEXT,
                    runtime_json          TEXT NOT NULL,
                    inherit_global_l1     INTEGER NOT NULL DEFAULT 1,
                    paused                INTEGER NOT NULL DEFAULT 0,
                    first_run             INTEGER NOT NULL DEFAULT 1,
                    template_id           TEXT,
                    tidy_up_json          TEXT NOT NULL,
                    items_stale_days      INTEGER NOT NULL DEFAULT 5,
                    items_seen_event_id   INTEGER NOT NULL DEFAULT 0,
                    connector_json        TEXT,
                    sort_order            INTEGER NOT NULL DEFAULT 0,
                    created_at            INTEGER NOT NULL,
                    updated_at            INTEGER NOT NULL
                );
                INSERT INTO bots VALUES (
                    'bot_legacy', 'legacy', '旧版员工', '{\"kind\":\"mascot\",\"id\":\"seahorse\"}',
                    '#1d6bf0', NULL, '{\"followDefault\":true,\"agentRuntime\":{\"kind\":\"builtin\"}}',
                    1, 0, 0, NULL, '{\"enabled\":true,\"every\":\"night\"}', 5, 0, NULL, 0, 1, 1
                );",
            )
            .unwrap();
        }

        let store = BotStore::open(root.clone()).unwrap();
        let legacy = store.get_bot("bot_legacy").unwrap();
        assert!(legacy.knowledge_base_ids.is_empty());
        assert_eq!(
            legacy.tool_policy,
            crate::bots::types::BotToolPolicy::default()
        );

        let (bot, _) = store
            .create_bot(BotCreateInput {
                name: "知识顾问".into(),
                knowledge_base_ids: Some(vec![
                    " kb_docs ".into(),
                    "kb_faq".into(),
                    "kb_docs".into(),
                    "   ".into(),
                ]),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(bot.knowledge_base_ids, vec!["kb_docs", "kb_faq"]);

        let home = store.bot_home_dir(&bot);
        assert!(home.join("skills").is_dir());
        assert!(home.join("references").is_dir());
        let agents_md = fs::read_to_string(home.join("AGENTS.md")).unwrap();
        assert!(agents_md.contains("skills/<skill-id>/SKILL.md"));
        assert!(agents_md.contains("references/"));
        assert!(agents_md.contains("`kb_docs`、`kb_faq`"));
        assert!(agents_md.contains("kivio_knowledge_search"));

        // Prime cache with 0 exclusive skills, then drop a new SKILL.md into <home>/skills/ and verify
        // snapshot() parses frontmatter description AND automatically refreshes managed AGENTS.md!
        let snap0 = store.snapshot().unwrap();
        let sum0 = snap0.bots.iter().find(|s| s.bot.id == bot.id).unwrap();
        assert!(sum0.exclusive_skills.is_empty());

        let new_skill_md = home.join("skills/landing-audit/SKILL.md");
        atomic_write_text(
            &new_skill_md,
            "---\nname: landing-audit\ndescription: 审查品牌落地页的视觉字阶、对比度与动效节奏\n---\n\n# Steps\n1. Check contrast.\n",
        )
        .unwrap();
        let snap1 = store.snapshot().unwrap();
        let sum1 = snap1.bots.iter().find(|s| s.bot.id == bot.id).unwrap();
        assert_eq!(sum1.exclusive_skills.len(), 1);
        assert_eq!(sum1.exclusive_skills[0].id, "landing-audit");
        assert_eq!(
            sum1.exclusive_skills[0].description,
            "审查品牌落地页的视觉字阶、对比度与动效节奏"
        );
        let refreshed_agents_md = fs::read_to_string(home.join("AGENTS.md")).unwrap();
        assert!(refreshed_agents_md.contains("skills/landing-audit/SKILL.md"));
        assert!(refreshed_agents_md.contains("审查品牌落地页的视觉字阶、对比度与动效节奏"));

        let updated = store
            .update_bot(
                &bot.id,
                BotUpdateInput {
                    knowledge_base_ids: Some(vec!["kb_ops".into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.knowledge_base_ids, vec!["kb_ops"]);
        let updated_agents_md = fs::read_to_string(home.join("AGENTS.md")).unwrap();
        assert!(updated_agents_md.contains("`kb_ops`"));
        assert!(!updated_agents_md.contains("`kb_docs`"));

        drop(store);
        let reopened = BotStore::open(root).unwrap();
        assert_eq!(
            reopened.get_bot(&bot.id).unwrap().knowledge_base_ids,
            vec!["kb_ops"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn bot_tool_policy_updates_and_approved_signatures_survive_reopen() {
        let root = tempfile::tempdir().unwrap();
        let store = BotStore::open(root.path().to_path_buf()).unwrap();
        let create = |name: &str| {
            store
                .create_bot(BotCreateInput {
                    name: name.into(),
                    ..Default::default()
                })
                .unwrap()
                .0
        };
        let owner = create("操作者");
        let peer = create("旁观者");
        let policy = crate::bots::types::BotToolPolicy {
            approval_policy: "always_confirm".into(),
            gate_irreversible_actions: false,
            allowed_tools: vec!["native:write".into()],
        };
        store
            .update_bot(
                &owner.id,
                BotUpdateInput {
                    tool_policy: Some(policy.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        let signature = "mcp:service:edit_draft";
        assert!(store.allow_tool(&owner.id, signature.into()).unwrap());
        assert!(!store.allow_tool(&owner.id, signature.into()).unwrap());
        drop(store);
        let reopened = BotStore::open(root.path().to_path_buf()).unwrap();
        let actual = reopened.get_bot(&owner.id).unwrap().tool_policy;
        assert_eq!(actual.approval_policy, policy.approval_policy);
        assert!(!actual.gate_irreversible_actions);
        assert_eq!(actual.allowed_tools, vec!["native:write", signature]);
        assert!(reopened
            .get_bot(&peer.id)
            .unwrap()
            .tool_policy
            .allowed_tools
            .is_empty());
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::json!({
                "approvalPolicy":"always_confirm", "gateIrreversibleActions":false,
                "allowedTools":["native:write",signature]
            })
        );
    }

    #[test]
    fn bot_home_files_and_exclusive_skills_reject_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside_secret = dir.path().join("outside-secret.txt");
        fs::write(&outside_secret, "TOP_SECRET_DATA").unwrap();

        let store = BotStore::open(dir.path().join("bots")).unwrap();
        let (bot, _) = store
            .create_bot(BotCreateInput {
                name: "SymlinkGuard".into(),
                ..Default::default()
            })
            .unwrap();
        let home = store.bot_home_dir(&bot);

        // Symlinked SKILL.md must be ignored by `list_home_skill_paths`.
        let skill_dir = home.join("skills/evil-link");
        fs::create_dir_all(&skill_dir).unwrap();
        symlink(&outside_secret, skill_dir.join("SKILL.md")).unwrap();
        assert!(list_home_skill_paths(&home).is_empty());

        // Symlinked SOUL.md / MEMORY.md must be rejected by `read_cached_entry`.
        let memory_path = home.join("MEMORY.md");
        let _ = fs::remove_file(&memory_path);
        symlink(&outside_secret, &memory_path).unwrap();
        store.invalidate_file_cache(&bot.id, "MEMORY.md");
        assert!(store.read_memory_document(&bot.id).is_err());
    }
}
