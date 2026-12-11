use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::types::AgentRuntimeConfig;
use crate::scheduled_tasks::types::{ScheduleRule, TaskPrecheck};

pub const BOT_KICKOFF_PREFIX: &str = "[Kivio Bot: first-run setup]";

pub fn is_bot_kickoff_message(content: &str) -> bool {
    content.trim_start().starts_with(BOT_KICKOFF_PREFIX)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BotAvatar {
    Mascot {
        id: String,
    },
    Emoji {
        emoji: String,
    },
    Image {
        #[serde(rename = "dataUrl")]
        data_url: String,
    },
}

impl Default for BotAvatar {
    fn default() -> Self {
        Self::Mascot {
            id: "seahorse".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotRuntimeSelection {
    /// None = follow global chat default runtime/model; Some = pinned runtime for this Bot.
    #[serde(default)]
    pub follow_default: bool,
    #[serde(default)]
    pub agent_runtime: AgentRuntimeConfig,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub thinking_level: Option<String>,
}

impl Default for BotRuntimeSelection {
    fn default() -> Self {
        Self {
            follow_default: true,
            agent_runtime: AgentRuntimeConfig::default(),
            provider_id: None,
            model: None,
            thinking_level: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TidyUpFrequency {
    Night,
    Week,
}

impl Default for TidyUpFrequency {
    fn default() -> Self {
        Self::Night
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BotTidyUpConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub every: TidyUpFrequency,
    #[serde(default)]
    pub last_run_at: Option<i64>,
    #[serde(default)]
    pub through_at: Option<i64>,
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default)]
    pub last_error: Option<String>,
}

impl Default for BotTidyUpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            every: TidyUpFrequency::Night,
            last_run_at: None,
            through_at: None,
            consecutive_failures: 0,
            last_error: None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_stale_days() -> u32 {
    5
}

/// Single-connector slot per Bot (1 Bot <-> at most 1 external IM connector instance).
/// Secrets are never stored here or in the Bot home folder; only `credential_ref` is kept.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BotConnectorKind {
    Feishu,
    Wechat,
    Telegram,
    Slack,
    Discord,
    WebhookCustom,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BotConnectorSessionRouting {
    HomeChat,
    PerExternalThread,
}

impl Default for BotConnectorSessionRouting {
    fn default() -> Self {
        Self::HomeChat
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorSlot {
    pub kind: BotConnectorKind,
    #[serde(default)]
    pub enabled: bool,
    pub display_name: String,
    /// Reference to a credential in the local private JSON credentials directory.
    #[serde(default)]
    pub credential_ref: Option<String>,
    #[serde(default)]
    pub session_routing: BotConnectorSessionRouting,
    #[serde(default)]
    pub allowed_senders: Vec<String>,
    #[serde(default = "default_true")]
    pub require_approval_for_unknown: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BotToolPolicy {
    #[serde(default = "default_bot_approval_policy")]
    pub approval_policy: String,
    #[serde(default = "default_true")]
    pub gate_irreversible_actions: bool,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
}

fn default_bot_approval_policy() -> String {
    "inherit".into()
}

impl Default for BotToolPolicy {
    fn default() -> Self {
        Self {
            approval_policy: default_bot_approval_policy(),
            gate_irreversible_actions: true,
            allowed_tools: Vec::new(),
        }
    }
}

impl BotToolPolicy {
    pub(crate) fn effective_approval<'a>(&'a self, global: &'a str) -> &'a str {
        match self.approval_policy.as_str() {
            "auto" | "readonly_auto_sensitive_confirm" | "always_confirm" => &self.approval_policy,
            _ => global,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bot {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub avatar: BotAvatar,
    pub color: String,
    pub home_conversation_id: Option<String>,
    pub runtime: BotRuntimeSelection,
    #[serde(default = "default_true")]
    pub inherit_global_l1: bool,
    #[serde(default)]
    pub knowledge_base_ids: Vec<String>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default = "default_true")]
    pub first_run: bool,
    #[serde(default)]
    pub template_id: Option<String>,
    #[serde(default)]
    pub tidy_up: BotTidyUpConfig,
    #[serde(default = "default_stale_days")]
    pub items_stale_days: u32,
    #[serde(default)]
    pub items_seen_event_id: i64,
    #[serde(default)]
    pub connector: Option<BotConnectorSlot>,
    #[serde(default)]
    pub tool_policy: BotToolPolicy,
    #[serde(default)]
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BotExclusiveSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub path: String,
}

/// Enriched snapshot entry delivered to Sidebar and RightDock in one O(1) batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSummary {
    #[serde(flatten)]
    pub bot: Bot,
    pub home_path: String,
    pub skills_path: String,
    #[serde(default)]
    pub exclusive_skills: Vec<BotExclusiveSkill>,
    pub soul_summary: Option<String>,
    pub soul_signature: String,
    pub memory_signature: String,
    pub items_last_event_id: i64,
    pub needs_you_count: usize,
    pub working_count: usize,
    pub waiting_count: usize,
    pub unseen_item_activity: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotsSnapshot {
    pub bots: Vec<BotSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedBotKnowledgeBase {
    pub id: String,
    pub name: String,
    pub doc_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BotCreateInput {
    pub name: String,
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub avatar: Option<BotAvatar>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub runtime: Option<BotRuntimeSelection>,
    #[serde(default)]
    pub inherit_global_l1: Option<bool>,
    #[serde(default)]
    pub knowledge_base_ids: Option<Vec<String>>,
    #[serde(default)]
    pub template_id: Option<String>,
    /// Selected skill IDs when instantiating from a template (defaults to all template skills).
    #[serde(default)]
    pub selected_skills: Option<Vec<String>>,
    /// Whether to create the template's default-off scheduled tasks. Defaults to true.
    #[serde(default)]
    pub include_schedules: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BotUpdateInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar: Option<BotAvatar>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub runtime: Option<BotRuntimeSelection>,
    #[serde(default)]
    pub inherit_global_l1: Option<bool>,
    #[serde(default)]
    pub knowledge_base_ids: Option<Vec<String>>,
    #[serde(default)]
    pub paused: Option<bool>,
    #[serde(default)]
    pub tidy_up: Option<BotTidyUpConfig>,
    #[serde(default)]
    pub items_stale_days: Option<u32>,
    /// `Some(Some(slot))` sets connector, `Some(None)` clears connector, `None` leaves unchanged.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub connector: Option<Option<BotConnectorSlot>>,
    #[serde(default)]
    pub tool_policy: Option<BotToolPolicy>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BotTemplateCategory {
    Daily,
    Coding,
    Content,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTemplateSkill {
    pub id: String,
    pub name: String,
    pub line: String,
    #[serde(skip)]
    pub markdown: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTemplateSchedule {
    pub id: String,
    pub name: String,
    pub when_label: String,
    pub what_label: String,
    pub schedule: ScheduleRule,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precheck: Option<TaskPrecheck>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotTemplate {
    pub id: String,
    pub category: BotTemplateCategory,
    pub name: String,
    pub line: String,
    pub purpose: String,
    pub watches: String,
    pub does: String,
    pub reports: String,
    pub first_chat: String,
    pub mascot: String,
    pub color: String,
    pub examples: Vec<String>,
    pub skills: Vec<BotTemplateSkill>,
    pub schedules: Vec<BotTemplateSchedule>,
}

// ===== Items (Board & State Machine) =====

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BotItemStatus {
    Planned,
    Working,
    Waiting,
    NeedsYou,
    Done,
    Canceled,
}

impl BotItemStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::NeedsYou => "needs_you",
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }

    pub fn from_db(raw: &str) -> Option<Self> {
        match raw {
            "planned" => Some(Self::Planned),
            "working" => Some(Self::Working),
            "waiting" => Some(Self::Waiting),
            "needs_you" => Some(Self::NeedsYou),
            "done" => Some(Self::Done),
            "canceled" => Some(Self::Canceled),
            _ => None,
        }
    }

    pub fn is_open(self) -> bool {
        !matches!(self, Self::Done | Self::Canceled)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BotItemAsk {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub multi: bool,
    #[serde(default)]
    pub recommended: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BotItemQuestion {
    #[serde(default)]
    pub comment: Option<String>,
    pub asks: Vec<BotItemAsk>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BotItemLinkKind {
    Delegation,
    Schedule,
    Automation,
    Url,
    File,
}

impl BotItemLinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delegation => "delegation",
            Self::Schedule => "schedule",
            Self::Automation => "automation",
            Self::Url => "url",
            Self::File => "file",
        }
    }

    pub fn from_db(raw: &str) -> Option<Self> {
        match raw {
            "delegation" => Some(Self::Delegation),
            "schedule" => Some(Self::Schedule),
            "automation" => Some(Self::Automation),
            "url" => Some(Self::Url),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BotItemLink {
    pub kind: BotItemLinkKind,
    #[serde(rename = "ref")]
    pub target_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_conversation_id: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    pub added_event_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItem {
    pub uid: String,
    pub number: i64,
    pub owner_bot_id: String,
    pub conversation_id: String,
    pub title: String,
    pub description: String,
    pub done_means: String,
    pub status: BotItemStatus,
    #[serde(default)]
    pub question: Option<BotItemQuestion>,
    #[serde(default)]
    pub wait_summary: Option<String>,
    #[serde(default)]
    pub close_note: Option<String>,
    #[serde(default)]
    pub snoozed_until: Option<i64>,
    pub version: i64,
    pub last_event_id: i64,
    pub last_activity_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub closed_at: Option<i64>,
    #[serde(default)]
    pub links: Vec<BotItemLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemEvent {
    pub id: i64,
    pub item_uid: String,
    pub action_group_id: i64,
    pub kind: String,
    pub actor: Value,
    pub data: Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotItemDetail {
    pub item: BotItem,
    pub events: Vec<BotItemEvent>,
}

// ===== Soul & Memory File Editing + Undo History =====

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotHomeDocument {
    pub content: String,
    pub signature: String,
    pub line_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryLineDiff {
    pub line: String,
    #[serde(default)]
    pub after: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotMemoryHistoryEntry {
    pub id: String,
    pub bot_id: String,
    pub actor_kind: String,
    #[serde(default)]
    pub actor_detail: Option<String>,
    pub added: Vec<MemoryLineDiff>,
    pub removed: Vec<MemoryLineDiff>,
    pub undoable: bool,
    #[serde(default)]
    pub undone_by: Option<String>,
    pub created_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bot_update_connector_distinguishes_omitted_null_and_value() {
        let omitted: BotUpdateInput = serde_json::from_value(json!({ "name": "A" })).unwrap();
        assert!(omitted.connector.is_none());

        let cleared: BotUpdateInput = serde_json::from_value(json!({ "connector": null })).unwrap();
        assert_eq!(cleared.connector, Some(None));

        let assigned: BotUpdateInput = serde_json::from_value(json!({
            "connector": {
                "kind": "feishu",
                "enabled": true,
                "displayName": "Feishu",
                "sessionRouting": "home_chat",
                "allowedSenders": [],
                "requireApprovalForUnknown": true
            }
        }))
        .unwrap();
        assert!(matches!(assigned.connector, Some(Some(_))));
    }

    #[test]
    fn bot_item_link_kind_round_trips_automation() {
        assert_eq!(BotItemLinkKind::Automation.as_str(), "automation");
        assert_eq!(
            BotItemLinkKind::from_db("automation"),
            Some(BotItemLinkKind::Automation)
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotPageSummary {
    pub id: String,
    pub bot_id: String,
    pub slug: String,
    pub title: String,
    pub height: u32,
    pub revision: i64,
    pub source_conversation_id: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotPagePreview {
    pub id: String,
    pub url: String,
    pub slug: String,
    pub title: String,
    pub height: u32,
    pub revision: i64,
    pub updated_at: i64,
}
