//! Global monotonic `application_sequence`, 3-Tier `ShellStream` cursor catch-up
//! (`events` <= 1000 & <= 8 MiB -> `changes` <= 50 dirty aggregates -> `snapshot`),
//! trimmed `ShellSnapshot` (active/pinned/unread + newest 25 settled per group +
//! active subagent chains with wakeup ancestor backfill), and durable SQLite
//! `command_receipts` idempotency store.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use ts_rs::TS;

use super::storage::{ensure_private_dir, kivio_link_dir};

pub const SHELL_DB_FILE: &str = "shell_state.sqlite";
pub const SHELL_RESUME_MAX_GAP: u64 = 1_000;
pub const SHELL_REPLAY_PAYLOAD_BUDGET_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_CHANGED_AGGREGATES: usize = 50;
pub const NEWEST_SETTLED_PER_GROUP: usize = 25;
const MAX_STORED_EVENTS: u64 = 5_000;
const MAX_STORED_RECEIPTS: usize = 10_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ShellAggregateKind {
    Conversation,
    Project,
    Set,
    Bot,
}

impl ShellAggregateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Project => "project",
            Self::Set => "set",
            Self::Bot => "bot",
        }
    }

    pub fn from_str(raw: &str) -> Option<Self> {
        match raw {
            "conversation" | "thread" => Some(Self::Conversation),
            "project" => Some(Self::Project),
            "set" => Some(Self::Set),
            "bot" => Some(Self::Bot),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ShellStoredEvent {
    pub sequence: u64,
    pub aggregate_kind: ShellAggregateKind,
    pub aggregate_id: String,
    pub event_type: String,
    #[ts(type = "unknown")]
    pub payload: Value,
    #[serde(default)]
    pub is_subagent_transcript: bool,
    #[serde(default)]
    pub is_subagent_created: bool,
    #[serde(default)]
    pub acknowledges_command: bool,
    pub created_at: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ShellAggregateChange {
    pub aggregate_kind: ShellAggregateKind,
    pub aggregate_id: String,
    pub event_type: String,
    pub sequence: u64,
    #[serde(default)]
    pub subagent_sequence: u64,
    #[serde(default)]
    pub acknowledged_sequence: u64,
    #[serde(default)]
    pub subagent_created_sequence: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ShellResolvedChangeRow {
    pub aggregate_kind: ShellAggregateKind,
    pub aggregate_id: String,
    pub sequence: u64,
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "unknown")]
    pub row: Option<Value>,
    #[serde(default)]
    pub acknowledges_command: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ShellChangesSlice {
    pub through_sequence: u64,
    pub changes: Vec<ShellAggregateChange>,
}

/// Bounded ring map tracking the last `MAX_CHANGED_AGGREGATES` (50) dirty aggregates.
pub struct ShellChangeLog {
    max_changes: usize,
    entries: VecDeque<(String, ShellAggregateChange)>,
    head: Option<u64>,
    covered_after: u64,
}

impl ShellChangeLog {
    pub fn new(max_changes: usize) -> Self {
        Self {
            max_changes: max_changes.max(1),
            entries: VecDeque::new(),
            head: None,
            covered_after: u64::MAX,
        }
    }

    pub fn head(&self) -> Option<u64> {
        self.head
    }

    pub fn covered_after(&self) -> u64 {
        self.covered_after
    }

    pub fn record(&mut self, event: &ShellStoredEvent) {
        match self.head {
            None => {
                self.covered_after = event.sequence.saturating_sub(1);
            }
            Some(prev_head) if event.sequence != prev_head + 1 => {
                self.covered_after = self
                    .covered_after
                    .max(event.sequence.saturating_sub(1))
                    .max(prev_head);
                if event.sequence <= prev_head {
                    return;
                }
            }
            Some(_) => {}
        }
        self.head = Some(event.sequence);

        let key = format!("{}:{}", event.aggregate_kind.as_str(), event.aggregate_id);
        let prev = if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos).map(|(_, entry)| entry)
        } else {
            None
        };

        let next = ShellAggregateChange {
            aggregate_kind: event.aggregate_kind,
            aggregate_id: event.aggregate_id.clone(),
            event_type: event.event_type.clone(),
            sequence: event.sequence,
            subagent_sequence: if event.is_subagent_transcript {
                prev.as_ref().map_or(0, |p| p.subagent_sequence)
            } else {
                event.sequence
            },
            acknowledged_sequence: if event.acknowledges_command {
                event.sequence
            } else {
                prev.as_ref().map_or(0, |p| p.acknowledged_sequence)
            },
            subagent_created_sequence: if event.is_subagent_created {
                event.sequence
            } else {
                prev.as_ref().map_or(0, |p| p.subagent_created_sequence)
            },
        };
        self.entries.push_back((key, next));

        if self.entries.len() > self.max_changes {
            if let Some((_, oldest)) = self.entries.pop_front() {
                self.covered_after = self.covered_after.max(oldest.sequence);
            }
        }
    }

    pub fn changes_after(&self, after_sequence: u64) -> Option<ShellChangesSlice> {
        let head = self.head?;
        if after_sequence < self.covered_after || after_sequence > head {
            return None;
        }
        let changes = self
            .entries
            .iter()
            .filter_map(|(_, entry)| (entry.sequence > after_sequence).then(|| entry.clone()))
            .collect();
        Some(ShellChangesSlice {
            through_sequence: head,
            changes,
        })
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ShellConversationRow {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub set_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parent_conversation_id: Option<String>,
    #[serde(default)]
    pub is_subagent: bool,
    #[serde(default)]
    pub is_running: bool,
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default)]
    pub unread: bool,
    pub updated_at: i64,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "unknown")]
    pub extra: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct OlderSettledGroupCount {
    pub group_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub set_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub bot_id: Option<String>,
    pub count: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct OlderSettledSummary {
    pub before_updated_at: i64,
    pub as_of_sequence: u64,
    pub counts: Vec<OlderSettledGroupCount>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct ShellSnapshot {
    pub snapshot_sequence: u64,
    #[ts(type = "unknown[]")]
    pub projects: Vec<Value>,
    #[ts(type = "unknown[]")]
    pub sets: Vec<Value>,
    #[ts(type = "unknown[]")]
    pub bots: Vec<Value>,
    pub threads: Vec<ShellConversationRow>,
    #[serde(default)]
    pub archived_threads: Vec<ShellConversationRow>,
    pub older_settled: OlderSettledSummary,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "mode",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PlannedShellResume {
    Events {
        sequence: u64,
        through_sequence: u64,
        items: Vec<ShellStoredEvent>,
    },
    Changes {
        sequence: u64,
        through_sequence: u64,
        changes: Vec<ShellAggregateChange>,
    },
    Snapshot {
        sequence: u64,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum CommandReceiptStatus {
    Accepted,
    Rejected,
}

impl CommandReceiptStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }

    fn from_str(raw: &str) -> Self {
        if raw == "rejected" {
            Self::Rejected
        } else {
            Self::Accepted
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct CommandReceipt {
    pub command_id: String,
    pub aggregate_kind: String,
    pub aggregate_id: String,
    pub command_type: String,
    pub accepted_at: i64,
    pub result_sequence: u64,
    pub status: CommandReceiptStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub response_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
}

fn group_key_for(row: &ShellConversationRow) -> String {
    if let Some(pid) = row.project_id.as_deref().filter(|s| !s.is_empty()) {
        format!("project:{pid}")
    } else if let Some(sid) = row.set_id.as_deref().filter(|s| !s.is_empty()) {
        format!("set:{sid}")
    } else if let Some(bid) = row.bot_id.as_deref().filter(|s| !s.is_empty()) {
        format!("bot:{bid}")
    } else {
        "ungrouped".into()
    }
}

/// Computes the set of active subagents and ALL their ancestor IDs (both intermediate
/// subagents and top-level root conversations) so sidebar trees never contain broken chains.
pub fn active_subagent_and_ancestor_ids(rows: &[ShellConversationRow]) -> HashSet<String> {
    let by_id: HashMap<&str, &ShellConversationRow> =
        rows.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut kept = HashSet::new();
    for row in rows {
        if !row.is_subagent || !row.is_running {
            continue;
        }
        let mut cursor = Some(row);
        let mut visited = 0usize;
        while let Some(curr) = cursor {
            if visited > 64 {
                break;
            }
            visited += 1;
            kept.insert(curr.id.clone());
            cursor = curr
                .parent_conversation_id
                .as_deref()
                .and_then(|pid| by_id.get(pid).copied());
        }
    }
    kept
}

/// Given a woken subagent ID and full conversation list, returns any ancestor rows
/// (root-first order) that were previously omitted when idle, so a subscriber receives
/// ancestor backfill before the woken child delta!
pub fn wakeup_ancestor_backfill(
    woken_id: &str,
    all_rows: &[ShellConversationRow],
    known_client_ids: &HashSet<String>,
) -> Vec<ShellConversationRow> {
    let by_id: HashMap<&str, &ShellConversationRow> =
        all_rows.iter().map(|r| (r.id.as_str(), r)).collect();
    let Some(start) = by_id.get(woken_id).copied() else {
        return Vec::new();
    };
    let mut chain = Vec::new();
    let mut cursor = start
        .parent_conversation_id
        .as_deref()
        .and_then(|pid| by_id.get(pid).copied());
    let mut depth = 0usize;
    while let Some(curr) = cursor {
        if depth > 64 {
            break;
        }
        depth += 1;
        if !known_client_ids.contains(&curr.id) {
            chain.push((*curr).clone());
        }
        cursor = curr
            .parent_conversation_id
            .as_deref()
            .and_then(|pid| by_id.get(pid).copied());
    }
    chain.reverse();
    chain
}

/// Trims a full list of conversations into a compact `ShellSnapshot`:
/// 1. Omits idle subagent conversations while keeping all active subagents + full ancestor chains.
/// 2. Keeps all active (`is_running`), pinned (`is_pinned`), unread (`unread`), and ancestor threads.
/// 3. Keeps the newest `NEWEST_SETTLED_PER_GROUP` (25) settled conversations per group and folds
///    older settled conversations into `older_settled.counts`.
pub fn build_trimmed_shell_snapshot(
    snapshot_sequence: u64,
    projects: Vec<Value>,
    sets: Vec<Value>,
    bots: Vec<Value>,
    all_threads: Vec<ShellConversationRow>,
    omit_idle_subagents: bool,
    omit_older_settled: bool,
) -> ShellSnapshot {
    let kept_chain_ids = active_subagent_and_ancestor_ids(&all_threads);

    let after_subagent_trim: Vec<ShellConversationRow> = if omit_idle_subagents {
        all_threads
            .into_iter()
            .filter(|row| !row.is_subagent || kept_chain_ids.contains(&row.id))
            .collect()
    } else {
        all_threads
    };

    if !omit_older_settled {
        return ShellSnapshot {
            snapshot_sequence,
            projects,
            sets,
            bots,
            threads: after_subagent_trim,
            archived_threads: Vec::new(),
            older_settled: OlderSettledSummary {
                before_updated_at: 0,
                as_of_sequence: snapshot_sequence,
                counts: Vec::new(),
            },
        };
    }

    // Group settled non-pinned, non-unread, non-running, non-ancestor top-level threads per group
    let mut settled_by_group: BTreeMap<String, Vec<&ShellConversationRow>> = BTreeMap::new();
    for row in &after_subagent_trim {
        let always_keep = row.is_running
            || row.is_pinned
            || row.unread
            || row.is_subagent
            || kept_chain_ids.contains(&row.id);
        if !always_keep {
            settled_by_group
                .entry(group_key_for(row))
                .or_default()
                .push(row);
        }
    }

    let mut kept_settled_ids = HashSet::new();
    let mut counts = Vec::new();
    let mut global_oldest_kept_ts = i64::MAX;

    for (gkey, mut group_rows) in settled_by_group {
        group_rows.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        let keep_slice = group_rows.len().min(NEWEST_SETTLED_PER_GROUP);
        for item in &group_rows[..keep_slice] {
            kept_settled_ids.insert(item.id.clone());
            global_oldest_kept_ts = global_oldest_kept_ts.min(item.updated_at);
        }
        let omitted = group_rows.len().saturating_sub(keep_slice);
        if omitted > 0 {
            let sample = group_rows[0];
            counts.push(OlderSettledGroupCount {
                group_key: gkey,
                project_id: sample.project_id.clone(),
                set_id: sample.set_id.clone(),
                bot_id: sample.bot_id.clone(),
                count: omitted,
            });
        }
    }

    let threads: Vec<ShellConversationRow> = after_subagent_trim
        .into_iter()
        .filter(|row| {
            row.is_running
                || row.is_pinned
                || row.unread
                || row.is_subagent
                || kept_chain_ids.contains(&row.id)
                || kept_settled_ids.contains(&row.id)
        })
        .collect();

    ShellSnapshot {
        snapshot_sequence,
        projects,
        sets,
        bots,
        threads,
        archived_threads: Vec::new(),
        older_settled: OlderSettledSummary {
            before_updated_at: if global_oldest_kept_ts == i64::MAX {
                0
            } else {
                global_oldest_kept_ts
            },
            as_of_sequence: snapshot_sequence,
            counts,
        },
    }
}

struct ShellDbInner {
    conn: Connection,
    change_log: ShellChangeLog,
    pruned_through_sequence: u64,
    latest_sequence: u64,
}

/// Durable SQLite WAL + in-memory `ShellChangeLog` + live broadcast hub for `ShellStream`
/// and `CommandReceipt` idempotency.
pub struct ShellStateStore {
    #[allow(dead_code)]
    db_path: PathBuf,
    inner: Mutex<ShellDbInner>,
    live_tx: broadcast::Sender<Arc<ShellStoredEvent>>,
}

impl ShellStateStore {
    pub fn open(app_data_dir: &Path) -> Result<Self, String> {
        let dir = kivio_link_dir(app_data_dir);
        ensure_private_dir(&dir)?;
        let db_path = dir.join(SHELL_DB_FILE);
        let conn =
            Connection::open(&db_path).map_err(|e| format!("open shell_state.sqlite: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600));
        }
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 2000;
             CREATE TABLE IF NOT EXISTS shell_meta (
                 key TEXT PRIMARY KEY,
                 int_value INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS shell_events (
                 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                 aggregate_kind TEXT NOT NULL,
                 aggregate_id TEXT NOT NULL,
                 event_type TEXT NOT NULL,
                 payload_json TEXT NOT NULL,
                 payload_bytes INTEGER NOT NULL,
                 is_subagent_transcript INTEGER NOT NULL DEFAULT 0,
                 is_subagent_created INTEGER NOT NULL DEFAULT 0,
                 acknowledges_command INTEGER NOT NULL DEFAULT 0,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS command_receipts (
                 command_id TEXT PRIMARY KEY,
                 aggregate_kind TEXT NOT NULL,
                 aggregate_id TEXT NOT NULL,
                 command_type TEXT NOT NULL,
                 accepted_at_ms INTEGER NOT NULL,
                 result_sequence INTEGER NOT NULL,
                 status TEXT NOT NULL,
                 response_json TEXT,
                 error TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_command_receipts_accepted_at
                 ON command_receipts(accepted_at_ms);",
        )
        .map_err(|e| format!("initialize shell_state.sqlite schema: {e}"))?;

        let pruned_through_sequence: u64 = conn
            .query_row(
                "SELECT int_value FROM shell_meta WHERE key = 'pruned_through_sequence'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(|e| format!("read pruned_through_sequence: {e}"))?
            .unwrap_or(0)
            .max(0) as u64;

        let latest_sequence: u64 = conn
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM shell_events",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|e| format!("read latest shell sequence: {e}"))?
            .max(0) as u64;

        // Hydrate in-memory ShellChangeLog from recent stored events so Tier 2 works across restarts.
        let mut change_log = ShellChangeLog::new(MAX_CHANGED_AGGREGATES);
        let hydrate_from = latest_sequence.saturating_sub(2_000);
        {
            let mut stmt = conn
                .prepare(
                    "SELECT sequence, aggregate_kind, aggregate_id, event_type, payload_json,
                            is_subagent_transcript, is_subagent_created, acknowledges_command, created_at_ms
                     FROM shell_events
                     WHERE sequence > ?1
                     ORDER BY sequence ASC",
                )
                .map_err(|e| format!("prepare hydrate shell_events: {e}"))?;
            let rows = stmt
                .query_map(params![hydrate_from as i64], decode_event_row)
                .map_err(|e| format!("hydrate shell_events: {e}"))?;
            for ev in rows.flatten() {
                change_log.record(&ev);
            }
        }

        let (live_tx, _) = broadcast::channel(512);
        Ok(Self {
            db_path,
            inner: Mutex::new(ShellDbInner {
                conn,
                change_log,
                pruned_through_sequence,
                latest_sequence,
            }),
            live_tx,
        })
    }

    pub fn latest_sequence(&self) -> u64 {
        self.inner.lock().latest_sequence
    }

    pub fn subscribe_live(&self) -> broadcast::Receiver<Arc<ShellStoredEvent>> {
        self.live_tx.subscribe()
    }

    /// Appends an application event, advancing the global monotonic `application_sequence`,
    /// recording into `ShellChangeLog`, and broadcasting to live subscribers.
    pub fn record_event(
        &self,
        aggregate_kind: ShellAggregateKind,
        aggregate_id: &str,
        event_type: &str,
        payload: Value,
        is_subagent_transcript: bool,
        is_subagent_created: bool,
        acknowledges_command: bool,
    ) -> Result<ShellStoredEvent, String> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let payload_json =
            serde_json::to_string(&payload).map_err(|e| format!("encode shell payload: {e}"))?;
        let payload_bytes = payload_json.len();

        let event = {
            let mut guard = self.inner.lock();
            guard
                .conn
                .execute(
                    "INSERT INTO shell_events (
                        aggregate_kind, aggregate_id, event_type, payload_json, payload_bytes,
                        is_subagent_transcript, is_subagent_created, acknowledges_command, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        aggregate_kind.as_str(),
                        aggregate_id,
                        event_type,
                        payload_json,
                        payload_bytes as i64,
                        i32::from(is_subagent_transcript),
                        i32::from(is_subagent_created),
                        i32::from(acknowledges_command),
                        now_ms,
                    ],
                )
                .map_err(|e| format!("insert shell_event: {e}"))?;
            let seq = guard.conn.last_insert_rowid().max(1) as u64;
            guard.latest_sequence = seq;

            let stored = ShellStoredEvent {
                sequence: seq,
                aggregate_kind,
                aggregate_id: aggregate_id.to_owned(),
                event_type: event_type.to_owned(),
                payload,
                is_subagent_transcript,
                is_subagent_created,
                acknowledges_command,
                created_at: now_ms,
            };
            guard.change_log.record(&stored);

            if seq > MAX_STORED_EVENTS && seq % 256 == 0 {
                let prune_to = seq - MAX_STORED_EVENTS;
                let _ = guard.conn.execute(
                    "DELETE FROM shell_events WHERE sequence <= ?1",
                    params![prune_to as i64],
                );
                let _ = guard.conn.execute(
                    "INSERT INTO shell_meta(key, int_value) VALUES('pruned_through_sequence', ?1)
                     ON CONFLICT(key) DO UPDATE SET int_value = excluded.int_value",
                    params![prune_to as i64],
                );
                guard.pruned_through_sequence = guard.pruned_through_sequence.max(prune_to);
            }
            stored
        };

        if self.live_tx.receiver_count() > 0 {
            let _ = self.live_tx.send(Arc::new(event.clone()));
        }
        Ok(event)
    }

    /// 3-tier `planShellResume`:
    /// 1. `Events` when `gap <= 1000`, `after >= pruned_through_sequence`, and `bytes <= 8 MiB`.
    /// 2. `Changes` when `ShellChangeLog` covers `(after..=head]` (`<= 50` dirty aggregates).
    /// 3. `Snapshot` otherwise.
    pub fn plan_shell_resume(&self, after_sequence: u64) -> Result<PlannedShellResume, String> {
        let guard = self.inner.lock();
        let head = guard.latest_sequence;
        if after_sequence == head {
            return Ok(PlannedShellResume::Events {
                sequence: head,
                through_sequence: head,
                items: Vec::new(),
            });
        }
        if after_sequence > head {
            return Ok(PlannedShellResume::Snapshot { sequence: head });
        }

        let gap = head - after_sequence;
        if gap <= SHELL_RESUME_MAX_GAP && after_sequence >= guard.pruned_through_sequence {
            let total_bytes: i64 = guard
                .conn
                .query_row(
                    "SELECT COALESCE(SUM(payload_bytes), 0)
                     FROM shell_events
                     WHERE sequence > ?1 AND sequence <= ?2",
                    params![after_sequence as i64, head as i64],
                    |row| row.get(0),
                )
                .map_err(|e| format!("sum shell replay bytes: {e}"))?;

            if (total_bytes.max(0) as usize) <= SHELL_REPLAY_PAYLOAD_BUDGET_BYTES {
                let mut stmt = guard
                    .conn
                    .prepare(
                        "SELECT sequence, aggregate_kind, aggregate_id, event_type, payload_json,
                                is_subagent_transcript, is_subagent_created, acknowledges_command, created_at_ms
                         FROM shell_events
                         WHERE sequence > ?1 AND sequence <= ?2
                         ORDER BY sequence ASC",
                    )
                    .map_err(|e| format!("prepare shell replay events: {e}"))?;
                let rows = stmt
                    .query_map(
                        params![after_sequence as i64, head as i64],
                        decode_event_row,
                    )
                    .map_err(|e| format!("read shell replay events: {e}"))?;
                let mut items = Vec::new();
                for r in rows {
                    items.push(r.map_err(|e| format!("decode shell event: {e}"))?);
                }
                return Ok(PlannedShellResume::Events {
                    sequence: head,
                    through_sequence: head,
                    items,
                });
            }
        }

        if let Some(slice) = guard.change_log.changes_after(after_sequence) {
            if slice.through_sequence >= head {
                return Ok(PlannedShellResume::Changes {
                    sequence: head,
                    through_sequence: slice.through_sequence,
                    changes: slice.changes,
                });
            }
        }

        Ok(PlannedShellResume::Snapshot { sequence: head })
    }

    pub fn get_command_receipt(&self, command_id: &str) -> Result<Option<CommandReceipt>, String> {
        let trimmed = command_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let guard = self.inner.lock();
        guard
            .conn
            .query_row(
                "SELECT command_id, aggregate_kind, aggregate_id, command_type, accepted_at_ms,
                        result_sequence, status, response_json, error
                 FROM command_receipts
                 WHERE command_id = ?1",
                params![trimmed],
                |row| {
                    Ok(CommandReceipt {
                        command_id: row.get(0)?,
                        aggregate_kind: row.get(1)?,
                        aggregate_id: row.get(2)?,
                        command_type: row.get(3)?,
                        accepted_at: row.get(4)?,
                        result_sequence: row.get::<_, i64>(5)?.max(0) as u64,
                        status: CommandReceiptStatus::from_str(&row.get::<_, String>(6)?),
                        response_json: row.get(7)?,
                        error: row.get(8)?,
                    })
                },
            )
            .optional()
            .map_err(|e| format!("query command_receipt {trimmed}: {e}"))
    }

    /// Atomically records a durable `CommandReceipt` (and optional shell event in the same SQLite transaction!).
    pub fn record_command_outcome(
        &self,
        command_id: &str,
        aggregate_kind: ShellAggregateKind,
        aggregate_id: &str,
        command_type: &str,
        status: CommandReceiptStatus,
        response_json: Option<&str>,
        error: Option<&str>,
        emit_shell_event: bool,
    ) -> Result<CommandReceipt, String> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut guard = self.inner.lock();
        let tx = guard
            .conn
            .unchecked_transaction()
            .map_err(|e| format!("begin command_receipt tx: {e}"))?;

        let mut emitted_event = None;
        let result_sequence = if emit_shell_event && status == CommandReceiptStatus::Accepted {
            let is_delete = command_type.contains("delete") || command_type.contains("remove");
            let payload = if is_delete {
                json!({
                    "id": aggregate_id,
                    "commandType": command_type,
                    "aggregateId": aggregate_id,
                    "deleted": true,
                })
            } else {
                json!({
                    "id": aggregate_id,
                    "commandType": command_type,
                    "aggregateId": aggregate_id,
                })
            };
            let payload_json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
            let payload_bytes = payload_json.len();
            tx.execute(
                "INSERT INTO shell_events (
                    aggregate_kind, aggregate_id, event_type, payload_json, payload_bytes,
                    is_subagent_transcript, is_subagent_created, acknowledges_command, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 1, ?6)",
                params![
                    aggregate_kind.as_str(),
                    aggregate_id,
                    command_type,
                    payload_json,
                    payload_bytes as i64,
                    now_ms,
                ],
            )
            .map_err(|e| format!("insert command shell_event: {e}"))?;
            let seq = tx.last_insert_rowid().max(1) as u64;
            emitted_event = Some(ShellStoredEvent {
                sequence: seq,
                aggregate_kind,
                aggregate_id: aggregate_id.to_owned(),
                event_type: command_type.to_owned(),
                payload,
                is_subagent_transcript: false,
                is_subagent_created: false,
                acknowledges_command: true,
                created_at: now_ms,
            });
            seq
        } else {
            guard.latest_sequence
        };

        tx.execute(
            "INSERT INTO command_receipts (
                command_id, aggregate_kind, aggregate_id, command_type, accepted_at_ms,
                result_sequence, status, response_json, error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(command_id) DO UPDATE SET
                result_sequence = excluded.result_sequence,
                status = excluded.status,
                response_json = excluded.response_json,
                error = excluded.error",
            params![
                command_id.trim(),
                aggregate_kind.as_str(),
                aggregate_id,
                command_type,
                now_ms,
                result_sequence as i64,
                status.as_str(),
                response_json,
                error,
            ],
        )
        .map_err(|e| format!("upsert command_receipt: {e}"))?;

        let count: i64 = tx
            .query_row("SELECT COUNT(*) FROM command_receipts", [], |r| r.get(0))
            .unwrap_or(0);
        if (count as usize) > MAX_STORED_RECEIPTS + 256 {
            let excess = (count as usize) - MAX_STORED_RECEIPTS;
            let _ = tx.execute(
                "DELETE FROM command_receipts WHERE command_id IN (
                    SELECT command_id FROM command_receipts ORDER BY accepted_at_ms ASC LIMIT ?1
                 )",
                params![excess as i64],
            );
        }

        tx.commit()
            .map_err(|e| format!("commit command_receipt tx: {e}"))?;

        if let Some(ev) = emitted_event {
            guard.latest_sequence = ev.sequence;
            guard.change_log.record(&ev);
            drop(guard);
            if self.live_tx.receiver_count() > 0 {
                let _ = self.live_tx.send(Arc::new(ev));
            }
        } else {
            drop(guard);
        }

        Ok(CommandReceipt {
            command_id: command_id.trim().to_owned(),
            aggregate_kind: aggregate_kind.as_str().to_owned(),
            aggregate_id: aggregate_id.to_owned(),
            command_type: command_type.to_owned(),
            accepted_at: now_ms,
            result_sequence,
            status,
            response_json: response_json.map(str::to_owned),
            error: error.map(str::to_owned),
        })
    }
}

fn decode_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ShellStoredEvent> {
    let kind_raw: String = row.get(1)?;
    let payload_raw: String = row.get(4)?;
    Ok(ShellStoredEvent {
        sequence: row.get::<_, i64>(0)?.max(0) as u64,
        aggregate_kind: ShellAggregateKind::from_str(&kind_raw)
            .unwrap_or(ShellAggregateKind::Conversation),
        aggregate_id: row.get(2)?,
        event_type: row.get(3)?,
        payload: serde_json::from_str(&payload_raw).unwrap_or(Value::Null),
        is_subagent_transcript: row.get::<_, i32>(5)? != 0,
        is_subagent_created: row.get::<_, i32>(6)? != 0,
        acknowledges_command: row.get::<_, i32>(7)? != 0,
        created_at: row.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_tier_plan_shell_resume_transitions_from_events_to_changes_to_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let store = ShellStateStore::open(dir.path()).unwrap();

        // Tier 1: small gap (<=1000 & <=8MiB) -> Events
        for i in 1..=10 {
            store
                .record_event(
                    ShellAggregateKind::Conversation,
                    &format!("conv_{i}"),
                    "thread.updated",
                    json!({"step": i}),
                    false,
                    false,
                    false,
                )
                .unwrap();
        }
        match store.plan_shell_resume(5).unwrap() {
            PlannedShellResume::Events {
                through_sequence,
                items,
                ..
            } => {
                assert_eq!(through_sequence, 10);
                assert_eq!(items.len(), 5);
                assert_eq!(items[0].sequence, 6);
            }
            other => panic!("expected Tier 1 Events, got {other:?}"),
        }

        // Tier 2: >1000 events touching only 20 distinct aggregates (<=50 in ShellChangeLog) -> Changes!
        let cursor_before_burst = store.latest_sequence();
        for i in 0..1050 {
            let agg_id = format!("hot_conv_{}", i % 20);
            store
                .record_event(
                    ShellAggregateKind::Conversation,
                    &agg_id,
                    "thread.updated",
                    json!({"n": i}),
                    false,
                    false,
                    i == 500,
                )
                .unwrap();
        }
        match store.plan_shell_resume(cursor_before_burst).unwrap() {
            PlannedShellResume::Changes {
                through_sequence,
                changes,
                ..
            } => {
                assert_eq!(through_sequence, store.latest_sequence());
                assert_eq!(changes.len(), 20);
                assert!(changes
                    .iter()
                    .any(|c| c.acknowledged_sequence > cursor_before_burst));
            }
            other => panic!("expected Tier 2 Changes, got {other:?}"),
        }

        // Tier 3: >1000 events AND >50 distinct aggregates evicted from ShellChangeLog -> Snapshot!
        let cursor_before_flood = store.latest_sequence();
        for i in 0..1050 {
            store
                .record_event(
                    ShellAggregateKind::Conversation,
                    &format!("flood_conv_{i}"),
                    "thread.created",
                    json!({}),
                    false,
                    false,
                    false,
                )
                .unwrap();
        }
        assert!(matches!(
            store.plan_shell_resume(cursor_before_flood).unwrap(),
            PlannedShellResume::Snapshot { .. }
        ));

        // Tier 2 also triggers when gap <= 1000 but payload exceeds 8 MiB!
        let cursor_before_heavy = store.latest_sequence();
        let big_chunk = "x".repeat(3 * 1024 * 1024);
        for i in 0..3 {
            store
                .record_event(
                    ShellAggregateKind::Conversation,
                    "heavy_conv",
                    "thread.updated",
                    json!({"blob": big_chunk, "i": i}),
                    false,
                    false,
                    false,
                )
                .unwrap();
        }
        match store.plan_shell_resume(cursor_before_heavy).unwrap() {
            PlannedShellResume::Changes { changes, .. } => {
                assert_eq!(changes.len(), 1);
                assert_eq!(changes[0].aggregate_id, "heavy_conv");
            }
            other => panic!("expected Tier 2 Changes on >8MiB payload, got {other:?}"),
        }
    }

    #[test]
    fn trimmed_snapshot_keeps_25_settled_active_subagent_chains_and_backfills_wakeup_ancestors() {
        let mut rows = Vec::new();
        // 30 settled conversations in project p1 -> keeps newest 25, folds 5 into olderSettled!
        for i in 1..=30 {
            rows.push(ShellConversationRow {
                id: format!("settled_{i}"),
                title: format!("Settled {i}"),
                project_id: Some("p1".into()),
                set_id: None,
                bot_id: None,
                parent_conversation_id: None,
                is_subagent: false,
                is_running: false,
                is_pinned: false,
                unread: false,
                updated_at: i * 1000,
                created_at: i * 1000,
                model: None,
                provider_id: None,
                extra: None,
            });
        }
        // Old pinned thread (updated_at = 100) MUST still be kept!
        rows.push(ShellConversationRow {
            id: "old_pinned".into(),
            title: "Pinned".into(),
            project_id: Some("p1".into()),
            set_id: None,
            bot_id: None,
            parent_conversation_id: None,
            is_subagent: false,
            is_running: false,
            is_pinned: true,
            unread: false,
            updated_at: 100,
            created_at: 100,
            model: None,
            provider_id: None,
            extra: None,
        });
        // Dormant subagent chain: root_old (updated_at = 50) -> sub_mid (idle) -> sub_leaf (idle)
        rows.push(ShellConversationRow {
            id: "root_old".into(),
            title: "Old Root".into(),
            project_id: Some("p1".into()),
            set_id: None,
            bot_id: None,
            parent_conversation_id: None,
            is_subagent: false,
            is_running: false,
            is_pinned: false,
            unread: false,
            updated_at: 50,
            created_at: 50,
            model: None,
            provider_id: None,
            extra: None,
        });
        rows.push(ShellConversationRow {
            id: "sub_mid".into(),
            title: "Mid Subagent".into(),
            project_id: Some("p1".into()),
            set_id: None,
            bot_id: None,
            parent_conversation_id: Some("root_old".into()),
            is_subagent: true,
            is_running: false,
            is_pinned: false,
            unread: false,
            updated_at: 60,
            created_at: 60,
            model: None,
            provider_id: None,
            extra: None,
        });
        rows.push(ShellConversationRow {
            id: "sub_leaf".into(),
            title: "Leaf Subagent".into(),
            project_id: Some("p1".into()),
            set_id: None,
            bot_id: None,
            parent_conversation_id: Some("sub_mid".into()),
            is_subagent: true,
            is_running: false,
            is_pinned: false,
            unread: false,
            updated_at: 70,
            created_at: 70,
            model: None,
            provider_id: None,
            extra: None,
        });

        let snap =
            build_trimmed_shell_snapshot(42, vec![], vec![], vec![], rows.clone(), true, true);
        let kept_ids: HashSet<String> = snap.threads.iter().map(|t| t.id.clone()).collect();
        assert!(kept_ids.contains("old_pinned"));
        assert!(kept_ids.contains("settled_30"));
        assert!(kept_ids.contains("settled_6"));
        assert!(!kept_ids.contains("settled_5"));
        assert!(!kept_ids.contains("sub_mid"));
        assert!(!kept_ids.contains("sub_leaf"));
        assert!(!kept_ids.contains("root_old"));
        // 5 settled_1..5 + root_old = 6 older settled in p1!
        assert_eq!(snap.older_settled.counts[0].count, 6);

        // Now `sub_leaf` wakes up! `wakeup_ancestor_backfill` returns `[root_old, sub_mid]` in root-first order!
        let backfill = wakeup_ancestor_backfill("sub_leaf", &rows, &kept_ids);
        let backfill_ids: Vec<&str> = backfill.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(backfill_ids, vec!["root_old", "sub_mid"]);
    }

    #[test]
    fn command_receipts_persist_across_reopen_and_deduplicate_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = ShellStateStore::open(dir.path()).unwrap();
            assert!(store.get_command_receipt("cmd-uuid-1").unwrap().is_none());
            let receipt = store
                .record_command_outcome(
                    "cmd-uuid-1",
                    ShellAggregateKind::Conversation,
                    "conv-99",
                    "chat_create_conversation",
                    CommandReceiptStatus::Accepted,
                    Some(r#"{"id":"conv-99"}"#),
                    None,
                    true,
                )
                .unwrap();
            assert!(receipt.result_sequence >= 1);
        }
        // Reopen fresh SQLite handle -> receipt and sequence survive!
        let reopened = ShellStateStore::open(dir.path()).unwrap();
        let loaded = reopened
            .get_command_receipt("cmd-uuid-1")
            .unwrap()
            .expect("durable receipt");
        assert_eq!(loaded.aggregate_id, "conv-99");
        assert_eq!(loaded.status, CommandReceiptStatus::Accepted);
        assert_eq!(loaded.response_json.as_deref(), Some(r#"{"id":"conv-99"}"#));
        assert_eq!(reopened.latest_sequence(), loaded.result_sequence);
    }
}
