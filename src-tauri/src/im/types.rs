//! Unified domain types for Kivio's multi-platform IM Gateway (1 Bot <-> N IM Channels).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ImPlatform {
    Feishu,
    Wecom,
    Wechat,
    Qq,
    Telegram,
    Dingtalk,
    Discord,
    Slack,
    Onebot,
    Kook,
    Mattermost,
    Matrix,
    Imessage,
}

impl ImPlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feishu => "feishu",
            Self::Wecom => "wecom",
            Self::Wechat => "wechat",
            Self::Qq => "qq",
            Self::Telegram => "telegram",
            Self::Dingtalk => "dingtalk",
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Onebot => "onebot",
            Self::Kook => "kook",
            Self::Mattermost => "mattermost",
            Self::Matrix => "matrix",
            Self::Imessage => "imessage",
        }
    }

    pub fn from_db(raw: &str) -> Option<Self> {
        match raw {
            "feishu" => Some(Self::Feishu),
            "wecom" => Some(Self::Wecom),
            "wechat" => Some(Self::Wechat),
            "qq" => Some(Self::Qq),
            "telegram" => Some(Self::Telegram),
            "dingtalk" => Some(Self::Dingtalk),
            "discord" => Some(Self::Discord),
            "slack" => Some(Self::Slack),
            "onebot" => Some(Self::Onebot),
            "kook" => Some(Self::Kook),
            "mattermost" => Some(Self::Mattermost),
            "matrix" => Some(Self::Matrix),
            "imessage" => Some(Self::Imessage),
            _ => None,
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Self::Feishu => "飞书 / Lark",
            Self::Wecom => "企业微信",
            Self::Wechat => "微信（个人）",
            Self::Qq => "QQ 机器人",
            Self::Telegram => "Telegram",
            Self::Dingtalk => "钉钉机器人",
            Self::Discord => "Discord",
            Self::Slack => "Slack",
            Self::Onebot => "QQ 个人号 (OneBot)",
            Self::Kook => "KOOK (开黑啦)",
            Self::Mattermost => "Mattermost",
            Self::Matrix => "Matrix",
            Self::Imessage => "iMessage (macOS)",
        }
    }

    pub fn max_text_chars(self) -> usize {
        match self {
            Self::Telegram => 3900,
            Self::Feishu | Self::Dingtalk => 4000,
            Self::Wecom | Self::Slack | Self::Kook | Self::Mattermost | Self::Matrix => 3800,
            Self::Wechat | Self::Onebot | Self::Imessage => 2000,
            Self::Qq => 1900,
            Self::Discord => 1950,
        }
    }

    pub fn supports_streaming(self) -> bool {
        matches!(
            self,
            Self::Feishu | Self::Wecom | Self::Telegram | Self::Qq | Self::Slack
        )
    }

    pub fn requires_secrets(self) -> bool {
        !matches!(self, Self::Onebot | Self::Imessage)
    }

    pub fn supports_proactive_push(self) -> bool {
        matches!(
            self,
            Self::Feishu
                | Self::Wecom
                | Self::Telegram
                | Self::Wechat
                | Self::Dingtalk
                | Self::Discord
                | Self::Slack
                | Self::Onebot
                | Self::Kook
                | Self::Mattermost
                | Self::Matrix
                | Self::Imessage
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImSessionRouting {
    HomeChat,
    PerExternalThread,
    #[default]
    Smart,
}

impl ImSessionRouting {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::HomeChat => "home_chat",
            Self::PerExternalThread => "per_external_thread",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "smart" => Self::Smart,
            "per_external_thread" => Self::PerExternalThread,
            _ => Self::HomeChat,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImGroupPolicy {
    #[default]
    MentionOnly,
    AllMessages,
    Disabled,
}

impl ImGroupPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MentionOnly => "mention_only",
            Self::AllMessages => "all_messages",
            Self::Disabled => "disabled",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "all_messages" => Self::AllMessages,
            "disabled" => Self::Disabled,
            _ => Self::MentionOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImT2iMode {
    #[default]
    Auto,
    Always,
    Off,
}

impl ImT2iMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Off => "off",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImPlatformOptions {
    /// Feishu region: `"feishu"` (China, default) or `"lark"` (Global).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feishu_domain: Option<String>,
    /// QQ Bot sandbox toggle (`https://sandbox.api.sgroup.qq.com`).
    #[serde(default)]
    pub qq_sandbox: bool,
    /// WeChat iLink regional base URL returned after QR login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wechat_base_url: Option<String>,
    /// WeChat iLink bot account ID returned after QR login (non-secret identifier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wechat_bot_id: Option<String>,
    /// WeChat iLink owner user ID returned after QR login (automatically allowlisted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wechat_owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversational_style: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segmented_reply: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debounce_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qq_markdown: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_ack_emoji: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_tool_status: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realtime_segmenting: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_trailing_period: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2i_mode: Option<ImT2iMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t2i_word_threshold: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_context_window: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_at_all: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_per_min: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_senders: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imessage_db_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imessage_service: Option<String>,
}

impl ImPlatformOptions {
    pub fn validate_options_for(&self, platform: ImPlatform) -> Result<(), String> {
        let (schemes, error) = match platform {
            ImPlatform::Onebot => (["ws", "wss"], "请填写有效的 OneBot 地址（ws:// 或 wss://）"),
            ImPlatform::Mattermost | ImPlatform::Matrix => (
                ["http", "https"],
                "请填写有效的服务器地址（http:// 或 https://）",
            ),
            _ => return Ok(()),
        };
        let valid = self
            .server_url
            .as_deref()
            .map(str::trim)
            .is_some_and(|raw| {
                schemes.iter().any(|scheme| {
                    raw.strip_prefix(scheme)
                        .is_some_and(|rest| rest.starts_with("://"))
                }) && reqwest::Url::parse(raw).is_ok_and(|url| {
                    url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.fragment().is_none()
                })
            });
        if valid {
            Ok(())
        } else {
            Err(error.into())
        }
    }

    pub fn effective_conversational_style(&self) -> bool {
        self.conversational_style.unwrap_or(true)
    }

    pub fn effective_segmented_reply(&self, platform: ImPlatform) -> bool {
        self.segmented_reply
            .unwrap_or(platform == ImPlatform::Wechat)
    }

    pub fn effective_debounce_ms(&self) -> u64 {
        self.debounce_ms.unwrap_or(1500).min(5000)
    }

    pub fn effective_qq_markdown(&self) -> bool {
        self.qq_markdown.unwrap_or(true)
    }

    pub fn effective_pre_ack_emoji(&self) -> bool {
        self.pre_ack_emoji.unwrap_or(true)
    }

    pub fn effective_show_tool_status(&self) -> bool {
        self.show_tool_status.unwrap_or(true)
    }

    pub fn effective_realtime_segmenting(&self) -> bool {
        self.realtime_segmenting.unwrap_or(true)
    }

    pub fn effective_strip_trailing_period(&self, platform: ImPlatform) -> bool {
        self.strip_trailing_period.unwrap_or(matches!(
            platform,
            ImPlatform::Wechat | ImPlatform::Qq | ImPlatform::Onebot | ImPlatform::Imessage
        ))
    }

    pub fn effective_t2i_mode(&self) -> ImT2iMode {
        self.t2i_mode.unwrap_or_default()
    }

    pub fn effective_t2i_word_threshold(&self) -> usize {
        self.t2i_word_threshold.unwrap_or(320).clamp(80, 4000)
    }

    pub fn effective_group_context_window(&self) -> usize {
        self.group_context_window.unwrap_or(15).min(50)
    }

    pub fn effective_wake_prefix(&self) -> Option<&str> {
        self.wake_prefix
            .as_deref()
            .map(str::trim)
            .filter(|prefix| !prefix.is_empty())
    }

    pub fn effective_ignore_at_all(&self) -> bool {
        self.ignore_at_all.unwrap_or(true)
    }

    pub fn effective_rate_limit_per_min(&self) -> u32 {
        self.rate_limit_per_min.unwrap_or(20).min(300)
    }

    pub fn effective_stt_enabled(&self) -> bool {
        self.stt_enabled.unwrap_or(true)
    }

    pub fn effective_stt_model(&self) -> &str {
        self.stt_model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .unwrap_or("whisper-1")
    }

    pub fn transport_options_equal(&self, other: &Self) -> bool {
        self.feishu_domain == other.feishu_domain
            && self.qq_sandbox == other.qq_sandbox
            && self.wechat_base_url == other.wechat_base_url
            && self.wechat_bot_id == other.wechat_bot_id
            && self.wechat_owner_user_id == other.wechat_owner_user_id
            && self.qq_markdown == other.qq_markdown
            && self.server_url == other.server_url
            && self.imessage_db_path == other.imessage_db_path
            && self.imessage_service == other.imessage_service
    }

    pub fn feishu_api_base(&self) -> &'static str {
        if self
            .feishu_domain
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case("lark"))
        {
            "https://open.larksuite.com"
        } else {
            "https://open.feishu.cn"
        }
    }

    pub fn feishu_accounts_base(&self) -> &'static str {
        if self
            .feishu_domain
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case("lark"))
        {
            "https://accounts.larksuite.com"
        } else {
            "https://accounts.feishu.cn"
        }
    }

    pub fn qq_api_base(&self) -> &'static str {
        if self.qq_sandbox {
            "https://sandbox.api.sgroup.qq.com"
        } else {
            "https://api.sgroup.qq.com"
        }
    }

    pub fn wechat_api_base(&self) -> &str {
        self.wechat_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("https://ilinkai.weixin.qq.com")
    }
}

/// Persisted channel configuration (NO raw secrets).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImChannelConfig {
    pub id: String,
    pub platform: ImPlatform,
    pub bot_id: String,
    pub display_name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub credential_ref: String,
    /// Deterministic non-reversible hash of platform identity (AppID / BotID / Token)
    /// used to block duplicate connections to the same upstream bot account.
    #[serde(default)]
    pub identity_fingerprint: Option<String>,
    #[serde(default)]
    pub session_routing: ImSessionRouting,
    #[serde(default)]
    pub group_policy: ImGroupPolicy,
    #[serde(default)]
    pub allowed_senders: Vec<String>,
    #[serde(default = "default_true")]
    pub require_pairing: bool,
    #[serde(default = "default_true")]
    pub stream_reply: bool,
    #[serde(default = "default_true")]
    pub proactive_push: bool,
    /// Default target chat/user ID for proactive notifications (scheduled tasks / NeedsYou items).
    #[serde(default)]
    pub proactive_chat_id: Option<String>,
    #[serde(default)]
    pub platform_options: ImPlatformOptions,
    pub created_at: i64,
    pub updated_at: i64,
}

impl ImChannelConfig {
    pub(super) fn supports_markdown(&self) -> bool {
        match self.platform {
            ImPlatform::Wechat | ImPlatform::Onebot | ImPlatform::Imessage => false,
            ImPlatform::Qq => self.platform_options.effective_qq_markdown(),
            _ => true,
        }
    }

    pub(super) fn should_stream(&self, is_group: bool) -> bool {
        self.stream_reply
            && self.platform.supports_streaming()
            && self.supports_markdown()
            && !(self.platform == ImPlatform::Qq && is_group)
    }
}

fn default_true() -> bool {
    true
}

/// Raw credentials stored strictly in local private files under `<im_root>/credentials/`
/// (never persisted to SQLite or returned to frontend).
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImChannelSecrets {
    /// Platform Bot Token, or optional OneBot access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_token: Option<String>,
    /// Slack app-level token for Socket Mode (`xapp-...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_token: Option<String>,
    /// Feishu AppID or QQ AppID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// Feishu AppSecret or QQ AppSecret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_secret: Option<String>,
    /// WeCom AI Bot `bot_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    /// WeCom AI Bot `secret`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// WeChat iLink `bot_token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wechat_bot_token: Option<String>,
    /// WeChat iLink `ilink_bot_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wechat_ilink_bot_id: Option<String>,
}

impl std::fmt::Debug for ImChannelSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact = |value: &Option<String>| {
            if value.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                "<redacted>"
            } else {
                "<empty>"
            }
        };
        f.debug_struct("ImChannelSecrets")
            .field("bot_token", &redact(&self.bot_token))
            .field("app_token", &redact(&self.app_token))
            .field("app_id", &redact(&self.app_id))
            .field("app_secret", &redact(&self.app_secret))
            .field("bot_id", &redact(&self.bot_id))
            .field("secret", &redact(&self.secret))
            .field("wechat_bot_token", &redact(&self.wechat_bot_token))
            .field("wechat_ilink_bot_id", &redact(&self.wechat_ilink_bot_id))
            .finish()
    }
}

impl ImChannelSecrets {
    pub fn is_empty(&self) -> bool {
        self.bot_token.as_deref().unwrap_or("").trim().is_empty()
            && self.app_token.as_deref().unwrap_or("").trim().is_empty()
            && self.app_id.as_deref().unwrap_or("").trim().is_empty()
            && self.app_secret.as_deref().unwrap_or("").trim().is_empty()
            && self.bot_id.as_deref().unwrap_or("").trim().is_empty()
            && self.secret.as_deref().unwrap_or("").trim().is_empty()
            && self
                .wechat_ilink_bot_id
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            && self
                .wechat_bot_token
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
    }

    pub fn validate_for(&self, platform: ImPlatform) -> Result<(), String> {
        let non_empty = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.trim().is_empty());
        match platform {
            ImPlatform::Telegram => {
                if !non_empty(&self.bot_token) {
                    return Err("请填写 Telegram Bot Token".into());
                }
            }
            ImPlatform::Feishu => {
                if !non_empty(&self.app_id) || !non_empty(&self.app_secret) {
                    return Err("请填写飞书 App ID 与 App Secret（或使用一键扫码创建）".into());
                }
            }
            ImPlatform::Wecom => {
                if !non_empty(&self.bot_id) || !non_empty(&self.secret) {
                    return Err("请填写企业微信智能机器人的 Bot ID 与 Secret".into());
                }
            }
            ImPlatform::Wechat => {
                if !non_empty(&self.wechat_bot_token) {
                    return Err("请先通过手机微信扫码完成登录授权".into());
                }
            }
            ImPlatform::Qq => {
                if !non_empty(&self.app_id) || !non_empty(&self.app_secret) {
                    return Err("请填写 QQ 开放平台 App ID 与 App Secret".into());
                }
            }
            ImPlatform::Dingtalk => {
                if !non_empty(&self.app_id) || !non_empty(&self.app_secret) {
                    return Err("请填写钉钉 Client ID 与 Client Secret".into());
                }
            }
            ImPlatform::Discord => {
                if !non_empty(&self.bot_token) {
                    return Err("请填写 Discord Bot Token".into());
                }
            }
            ImPlatform::Slack => {
                let has_prefix = |value: &Option<String>, prefix: &str| {
                    value
                        .as_deref()
                        .map(str::trim)
                        .and_then(|token| token.strip_prefix(prefix))
                        .is_some_and(|suffix| !suffix.is_empty())
                };
                if !has_prefix(&self.bot_token, "xoxb-") || !has_prefix(&self.app_token, "xapp-") {
                    return Err("请填写 Slack Bot Token（xoxb-）与 App Token（xapp-）".into());
                }
            }
            ImPlatform::Kook | ImPlatform::Mattermost | ImPlatform::Matrix => {
                if !non_empty(&self.bot_token) {
                    return Err(format!("请填写 {} Bot Token", platform.display_label()));
                }
            }
            ImPlatform::Onebot => {}
            ImPlatform::Imessage => {
                #[cfg(not(target_os = "macos"))]
                return Err("iMessage 渠道仅支持在 macOS 上运行".into());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImChannelStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    Paused,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImChannelHealth {
    pub channel_id: String,
    pub status: ImChannelStatus,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub connected_at: Option<i64>,
    #[serde(default)]
    pub last_message_at: Option<i64>,
    #[serde(default)]
    pub reconnect_attempt: u32,
    #[serde(default)]
    pub bot_username: Option<String>,
}

impl ImChannelHealth {
    pub fn disconnected(channel_id: String) -> Self {
        Self {
            channel_id,
            status: ImChannelStatus::Disconnected,
            last_error: None,
            connected_at: None,
            last_message_at: None,
            reconnect_attempt: 0,
            bot_username: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImChannelSummary {
    #[serde(flatten)]
    pub config: ImChannelConfig,
    pub health: ImChannelHealth,
    pub has_credentials: bool,
    #[serde(default)]
    pub bot_name: Option<String>,
    #[serde(default)]
    pub bot_paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImPairingRequest {
    pub code: String,
    pub channel_id: String,
    pub platform: ImPlatform,
    pub sender_id: String,
    #[serde(default)]
    pub sender_name: Option<String>,
    pub chat_id: String,
    pub sample_text: String,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub is_group: bool,
    #[serde(skip)]
    pub reply_token: Option<String>,
    #[serde(skip)]
    pub last_notified_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImSnapshot {
    pub channels: Vec<ImChannelSummary>,
    pub pairings: Vec<ImPairingRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImChannelCreateInput {
    pub platform: ImPlatform,
    pub bot_id: String,
    pub display_name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub secrets: ImChannelSecrets,
    #[serde(default)]
    pub session_routing: ImSessionRouting,
    #[serde(default)]
    pub group_policy: ImGroupPolicy,
    #[serde(default)]
    pub allowed_senders: Vec<String>,
    #[serde(default = "default_true")]
    pub require_pairing: bool,
    #[serde(default = "default_true")]
    pub stream_reply: bool,
    #[serde(default = "default_true")]
    pub proactive_push: bool,
    #[serde(default)]
    pub proactive_chat_id: Option<String>,
    #[serde(default)]
    pub platform_options: ImPlatformOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImChannelUpdateInput {
    #[serde(default)]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// When `Some`, merges or replaces stored local channel credentials.
    #[serde(default)]
    pub secrets: Option<ImChannelSecrets>,
    #[serde(default)]
    pub session_routing: Option<ImSessionRouting>,
    #[serde(default)]
    pub group_policy: Option<ImGroupPolicy>,
    #[serde(default)]
    pub allowed_senders: Option<Vec<String>>,
    #[serde(default)]
    pub require_pairing: Option<bool>,
    #[serde(default)]
    pub stream_reply: Option<bool>,
    #[serde(default)]
    pub proactive_push: Option<bool>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub proactive_chat_id: Option<Option<String>>,
    #[serde(default)]
    pub platform_options: Option<ImPlatformOptions>,
}

fn deserialize_double_option<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(
        Option::<String>::deserialize(deserializer)?.filter(|value| !value.trim().is_empty()),
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImTestResult {
    pub ok: bool,
    pub message: String,
    #[serde(default)]
    pub bot_username: Option<String>,
}

/// QR login / registration state returned to frontend modal (WeChat iLink & Feishu registration).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImQrStartResult {
    pub session_id: String,
    pub qr_url: String,
    pub qr_svg: String,
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImQrPollResult {
    /// `"pending"` | `"scanned"` | `"confirmed"` | `"expired"` | `"error"`
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
    /// Populated when `status == "confirmed"` so the UI can directly create/update the channel.
    #[serde(default)]
    pub secrets: Option<ImChannelSecrets>,
    #[serde(default)]
    pub platform_options: Option<ImPlatformOptions>,
    #[serde(default)]
    pub suggested_name: Option<String>,
}

// ===== Runtime Messaging Envelope =====

#[derive(Debug, Clone)]
pub struct ImInboundAttachment {
    pub file_name: String,
    pub local_path: String,
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ImPendingAttachment {
    pub file_name: String,
    pub mime_type: Option<String>,
    pub url_or_key: String,
    pub aes_key: Option<String>,
    pub kind: String,
    pub extra: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct ImInboundMessage {
    pub channel_id: String,
    pub platform: ImPlatform,
    /// Platform-unique message ID used for deduplication & reply quoting.
    pub platform_message_id: String,
    /// Chat/group/user conversation identifier on the platform.
    pub chat_id: String,
    /// Stable thread key (for routing `PerExternalThread`).
    pub thread_key: String,
    /// Platform topic ID used for outbound replies inside the chat.
    pub thread_id: Option<String>,
    pub is_group: bool,
    pub mentioned_bot: bool,
    pub is_at_all: bool,
    pub quoted_text: Option<String>,
    pub quoted_sender: Option<String>,
    pub sender_id: String,
    pub sender_name: Option<String>,
    pub text: String,
    pub attachments: Vec<ImInboundAttachment>,
    pub pending_attachments: Vec<ImPendingAttachment>,
    /// Platform-specific reply token:
    /// - WeChat iLink: `context_token`
    /// - WeCom WSS: `headers.req_id`
    /// - QQ Bot v2: inbound `msg_id`
    /// - Feishu / Telegram: inbound `message_id`
    /// - DingTalk: short-lived session webhook (memory only)
    pub reply_token: Option<String>,
    /// Optional callback/button action payload (Telegram `callback_query` / Feishu card action).
    pub action_payload: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ImOutboundTarget {
    pub chat_id: String,
    pub thread_id: Option<String>,
    pub is_group: bool,
    pub reply_to_message_id: Option<String>,
    pub reply_token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ImApprovalAction {
    pub label: String,
    pub payload: String,
}

#[derive(Debug, Clone)]
pub struct ImThreadBinding {
    pub channel_id: String,
    pub external_thread_key: String,
    pub conversation_id: String,
    pub last_chat_id: String,
    pub last_sender_id: String,
    pub last_reply_token: Option<String>,
    pub is_group: bool,
    pub updated_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dingtalk_and_discord_use_their_existing_credential_fields() {
        for (platform, wire) in [
            (ImPlatform::Dingtalk, "dingtalk"),
            (ImPlatform::Discord, "discord"),
        ] {
            assert_eq!(platform.as_str(), wire);
            assert_eq!(ImPlatform::from_db(wire), Some(platform));
            assert_eq!(serde_json::to_value(platform).unwrap(), json!(wire));
            assert!(ImChannelSecrets::default().validate_for(platform).is_err());
        }
        let mut secrets = ImChannelSecrets {
            app_id: Some("app-key".into()),
            app_secret: Some("  ".into()),
            ..Default::default()
        };
        assert!(secrets.validate_for(ImPlatform::Dingtalk).is_err());
        secrets.app_secret = Some("app-secret".into());
        assert!(secrets.validate_for(ImPlatform::Dingtalk).is_ok());
        assert!(secrets.validate_for(ImPlatform::Discord).is_err());
        secrets.app_id = None;
        secrets.bot_token = Some("   ".into());
        assert!(secrets.validate_for(ImPlatform::Discord).is_err());
        secrets.bot_token = Some("bot-token".into());
        assert!(secrets.validate_for(ImPlatform::Discord).is_ok());
        assert!(secrets.validate_for(ImPlatform::Dingtalk).is_err());
    }

    #[test]
    fn wave4_platforms_deserialize_and_enforce_required_credentials() {
        use ImPlatform::*;
        let optional = ImChannelSecrets::default();
        let mut secrets = ImChannelSecrets {
            app_token: Some(" xapp-application ".into()),
            ..Default::default()
        };
        assert!(!secrets.is_empty());
        assert!(secrets.validate_for(Slack).is_err());
        secrets.bot_token = Some("xoxb-bot".into());
        assert!(secrets.validate_for(Slack).is_ok());
        assert_eq!(
            serde_json::to_value(&secrets).unwrap()["appToken"],
            " xapp-application "
        );
        secrets.app_token = Some("xoxb-wrong".into());
        assert!(secrets.validate_for(Slack).is_err());

        for (platform, wire) in [
            (Slack, "slack"),
            (Onebot, "onebot"),
            (Kook, "kook"),
            (Mattermost, "mattermost"),
            (Matrix, "matrix"),
            (Imessage, "imessage"),
        ] {
            assert_eq!(ImPlatform::from_db(wire), Some(platform));
            assert_eq!(
                serde_json::from_value::<ImPlatform>(json!(wire)).unwrap(),
                platform
            );
            assert_eq!(serde_json::to_value(platform).unwrap(), json!(wire));
            assert_eq!(
                platform.requires_secrets(),
                !matches!(platform, Onebot | Imessage)
            );
            if platform.requires_secrets() {
                assert!(optional.validate_for(platform).is_err());
            }
        }
        for platform in [Kook, Mattermost, Matrix, Onebot] {
            assert!(secrets.validate_for(platform).is_ok());
        }
        assert!(optional.validate_for(Onebot).is_ok());
        assert_eq!(
            optional.validate_for(Imessage).is_ok(),
            cfg!(target_os = "macos")
        );
    }

    #[test]
    fn wave4_server_options_validate_protocol_and_change_transport() {
        use ImPlatform::*;
        for (platform, accepted, rejected) in [
            (
                Onebot,
                ["ws://127.0.0.1:3001", " wss://bridge.test/onebot "],
                "https://bridge.test",
            ),
            (
                Mattermost,
                ["http://chat.test", "https://chat.test/"],
                "wss://chat.test",
            ),
            (
                Matrix,
                ["http://matrix.test", "https://matrix.test/"],
                "ftp://matrix.test",
            ),
        ] {
            let defaults = ImPlatformOptions::default();
            assert!(defaults.validate_options_for(platform).is_err());
            for raw in accepted {
                let options: ImPlatformOptions =
                    serde_json::from_value(json!({"serverUrl": raw})).unwrap();
                assert!(options.validate_options_for(platform).is_ok());
                assert!(!options.transport_options_equal(&defaults));
            }
            for raw in [
                " ",
                rejected,
                "ws://",
                "https://",
                "wss://token@bridge.test",
            ] {
                let options = ImPlatformOptions {
                    server_url: Some(raw.into()),
                    ..Default::default()
                };
                assert!(options.validate_options_for(platform).is_err());
            }
        }
        for input in [
            json!({"imessageDbPath":"/tmp/chat.db"}),
            json!({"imessageService":"SMS"}),
        ] {
            let options: ImPlatformOptions = serde_json::from_value(input).unwrap();
            assert!(options.validate_options_for(Imessage).is_ok());
            assert!(!options.transport_options_equal(&ImPlatformOptions::default()));
        }
        for platform in [Onebot, Imessage] {
            assert!(ImPlatformOptions::default().effective_strip_trailing_period(platform));
        }
    }

    #[test]
    fn stt_wire_options_default_to_enabled_and_change_without_reconnecting() {
        let defaults: ImPlatformOptions = serde_json::from_value(json!({})).unwrap();
        assert!(defaults.effective_stt_enabled());
        assert_eq!(defaults.effective_stt_model(), "whisper-1");
        let encoded = serde_json::to_value(&defaults).unwrap();
        assert!(encoded.get("sttEnabled").is_none() && encoded.get("sttModel").is_none());

        let customized: ImPlatformOptions = serde_json::from_value(json!({
            "sttEnabled": false, "sttModel": "  whisper-large-v3  "
        }))
        .unwrap();
        assert!(!customized.effective_stt_enabled());
        assert_eq!(customized.effective_stt_model(), "whisper-large-v3");
        assert!(defaults.transport_options_equal(&customized));
        let encoded = serde_json::to_value(customized).unwrap();
        assert_eq!(encoded["sttEnabled"], false);
        assert_eq!(encoded["sttModel"], "  whisper-large-v3  ");
        let blank: ImPlatformOptions = serde_json::from_value(json!({"sttModel": " "})).unwrap();
        assert_eq!(blank.effective_stt_model(), "whisper-1");
    }

    #[test]
    fn session_routing_defaults_to_smart_and_keeps_existing_wire_values() {
        let input: ImChannelCreateInput = serde_json::from_value(json!({
            "platform": "wechat", "botId": "bot", "displayName": "Chat"
        }))
        .unwrap();
        assert_eq!(input.session_routing, ImSessionRouting::Smart);
        for (routing, wire) in [
            (ImSessionRouting::Smart, "smart"),
            (ImSessionRouting::HomeChat, "home_chat"),
            (ImSessionRouting::PerExternalThread, "per_external_thread"),
        ] {
            assert_eq!(serde_json::to_value(routing).unwrap(), json!(wire));
            assert_eq!(
                serde_json::from_value::<ImSessionRouting>(json!(wire)).unwrap(),
                routing
            );
        }
    }

    #[test]
    fn conversational_options_are_optional_and_debounce_is_bounded() {
        let legacy: ImPlatformOptions = serde_json::from_value(json!({})).unwrap();
        assert_eq!(
            serde_json::to_value(&legacy).unwrap(),
            json!({"qqSandbox": false})
        );
        assert!(legacy.effective_conversational_style());
        assert!(legacy.effective_segmented_reply(ImPlatform::Wechat));
        assert!(!legacy.effective_segmented_reply(ImPlatform::Telegram));
        assert!(legacy.effective_qq_markdown());
        assert_eq!(legacy.effective_debounce_ms(), 1500);

        let explicit: ImPlatformOptions = serde_json::from_value(json!({
            "conversationalStyle": false, "segmentedReply": true, "debounceMs": 9000,
            "qqMarkdown": false
        }))
        .unwrap();
        assert!(!explicit.effective_conversational_style());
        assert!(explicit.effective_segmented_reply(ImPlatform::Telegram));
        assert!(!explicit.effective_qq_markdown());
        assert_eq!(explicit.effective_debounce_ms(), 5000);
        let disabled = ImPlatformOptions {
            debounce_ms: Some(0),
            segmented_reply: Some(false),
            ..legacy
        };
        assert_eq!(disabled.effective_debounce_ms(), 0);
        assert!(!disabled.effective_segmented_reply(ImPlatform::Wechat));
    }

    #[test]
    fn stage_one_options_keep_legacy_defaults_and_bound_explicit_preferences() {
        let defaults: ImPlatformOptions = serde_json::from_value(json!({})).unwrap();
        assert!(defaults.effective_pre_ack_emoji());
        assert!(defaults.effective_show_tool_status());
        assert!(defaults.effective_realtime_segmenting());
        assert!(defaults.effective_strip_trailing_period(ImPlatform::Wechat));
        assert!(defaults.effective_strip_trailing_period(ImPlatform::Qq));
        assert!(!defaults.effective_strip_trailing_period(ImPlatform::Telegram));
        assert_eq!(defaults.effective_t2i_mode(), ImT2iMode::Auto);
        assert_eq!(defaults.effective_t2i_word_threshold(), 320);
        assert_eq!(defaults.effective_group_context_window(), 15);
        assert!(defaults.effective_ignore_at_all());
        assert_eq!(defaults.effective_rate_limit_per_min(), 20);
        assert_eq!(defaults.effective_wake_prefix(), None);

        let config: ImPlatformOptions = serde_json::from_value(json!({
            "preAckEmoji": false, "showToolStatus": false, "realtimeSegmenting": false,
            "stripTrailingPeriod": false, "t2iMode": "always", "t2iWordThreshold": 10,
            "groupContextWindow": 51, "wakePrefix": "  小K ", "ignoreAtAll": false,
            "rateLimitPerMin": 301, "blockedSenders": ["sender"]
        }))
        .unwrap();
        assert!(!config.effective_pre_ack_emoji());
        assert!(!config.effective_show_tool_status());
        assert!(!config.effective_realtime_segmenting());
        assert!(!config.effective_strip_trailing_period(ImPlatform::Wechat));
        assert_eq!(config.effective_t2i_mode(), ImT2iMode::Always);
        assert_eq!(config.effective_t2i_word_threshold(), 80);
        assert_eq!(config.effective_group_context_window(), 50);
        assert_eq!(config.effective_wake_prefix(), Some("小K"));
        assert!(!config.effective_ignore_at_all());
        assert_eq!(config.effective_rate_limit_per_min(), 300);
        let encoded = serde_json::to_value(&config).unwrap();
        assert_eq!(encoded["t2iMode"], "always");
        assert_eq!(encoded["blockedSenders"], json!(["sender"]));
        assert_eq!(serde_json::to_value(ImT2iMode::Off).unwrap(), "off");
        assert!(defaults.transport_options_equal(&config));
    }

    #[test]
    fn only_transport_options_require_reconnection() {
        let base = ImPlatformOptions::default();
        let ux = ImPlatformOptions {
            conversational_style: Some(false),
            segmented_reply: Some(true),
            debounce_ms: Some(0),
            ..base.clone()
        };
        assert!(base.transport_options_equal(&ux));
        for patch in [
            json!({"qqSandbox": true}),
            json!({"feishuDomain": "lark"}),
            json!({"qqMarkdown": false}),
            json!({"wechatBaseUrl": "https://example.test"}),
            json!({"wechatBotId": "bot"}),
            json!({"wechatOwnerUserId": "owner"}),
        ] {
            let updated = serde_json::from_value::<ImPlatformOptions>(patch).unwrap();
            assert!(!base.transport_options_equal(&updated));
        }
    }

    #[test]
    fn proactive_chat_patch_distinguishes_omitted_clear_and_set() {
        for (input, expected) in [
            (json!({}), None),
            (json!({"proactiveChatId": null}), Some(None)),
            (json!({"proactiveChatId": ""}), Some(None)),
            (
                json!({"proactiveChatId": "chat_123"}),
                Some(Some("chat_123".into())),
            ),
        ] {
            let patch: ImChannelUpdateInput = serde_json::from_value(input).unwrap();
            assert_eq!(patch.proactive_chat_id, expected);
        }
        assert!(serde_json::to_value(ImChannelUpdateInput::default())
            .unwrap()
            .get("proactiveChatId")
            .is_none());
    }

    #[test]
    fn channel_secrets_debug_redacts_all_secret_values() {
        let secrets = ImChannelSecrets {
            bot_token: Some("bot-token-raw".into()),
            app_token: Some("xapp-token-raw".into()),
            app_id: Some("app-id-raw".into()),
            app_secret: Some("app-secret-raw".into()),
            bot_id: Some("bot-id-raw".into()),
            secret: Some("wecom-secret-raw".into()),
            wechat_bot_token: Some("wechat-token-raw".into()),
            wechat_ilink_bot_id: Some("wechat-bot-raw".into()),
        };
        let formatted = format!("{secrets:?}");
        for raw in [
            "bot-token-raw",
            "xapp-token-raw",
            "app-id-raw",
            "app-secret-raw",
            "bot-id-raw",
            "wecom-secret-raw",
            "wechat-token-raw",
            "wechat-bot-raw",
        ] {
            assert!(!formatted.contains(raw), "leaked {raw} in {formatted}");
        }
        assert!(formatted.contains("<redacted>"));
    }
}
