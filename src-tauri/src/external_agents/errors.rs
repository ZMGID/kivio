//! Error classification for external CLI agents (task 07-20-cli-session-lifecycle, R2 / 缺陷 4).
//!
//! Session runners return raw error strings (RPC errors, handshake timeouts, process-exit
//! messages). Rather than dumping those into the chat bubble verbatim, `classify` buckets them
//! into an actionable category with a Chinese main message and folds the raw detail (original
//! error + exit code + stderr tail) into a collapsible `<details>` block the frontend already
//! renders. See `research/paseo-reference.md` E.1 for the design this mirrors.

use crate::external_agents::{
    registry::get_agent_def,
    types::{AgentAuthRecovery, AgentErrorDetailStrategy, AgentErrorPolicy},
};
use crate::utils::strip_control_chars;

/// Coarse category of an external-agent failure, chosen for the recovery action it implies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalAgentErrorKind {
    /// Host launch settings changed before a prompt could be dispatched.
    Configuration,
    /// Another writer holds the native Codex thread.
    SessionInUse,
    /// Not logged in / token expired (401 / "Authentication required"). Needs user re-login;
    /// never auto-retried (a doomed retry could trigger a login storm).
    Auth,
    /// Daily/account quota or AI credits exhausted; retrying cannot recover it.
    Quota,
    /// The model provider refused the submitted content.
    ContentRefused,
    PermissionDenied,
    ContextOverflow,
    InvalidHistory,
    Overloaded,
    DatabaseLocked,
    RootPermissionMode,
    /// Handshake or turn timed out — usually slow network or an unresponsive CLI.
    Timeout,
    /// The provider's streaming response was interrupted before the turn completed.
    Transport,
    /// The child process exited / hit EOF before completing the turn.
    Exited,
    /// Any other protocol / RPC failure.
    Protocol,
}

/// A raw error mapped to a user-facing bubble message plus a raw detail blob.
#[derive(Debug, Clone)]
pub struct ClassifiedError {
    pub kind: ExternalAgentErrorKind,
    /// Actionable Chinese main text shown as the bubble body.
    pub user_message: String,
    /// Raw diagnostic (original error + exit code + stderr tail), for the collapsible details.
    pub detail: String,
}

impl ClassifiedError {
    /// Render the full chat-bubble markdown: the actionable message on top, the raw diagnostic in
    /// a collapsed `<details>` block (ChatMarkdown renders these). The raw error never becomes the
    /// bubble's main text.
    pub fn render_bubble(&self) -> String {
        let mut out = self.user_message.clone();
        if !self.detail.trim().is_empty() {
            let detail = self.detail.trim();
            let longest_run = detail
                .split(|ch| ch != '`')
                .map(str::len)
                .max()
                .unwrap_or_default();
            let fence = "`".repeat(longest_run.saturating_add(1).max(3));
            out.push_str(&format!(
                "\n\n{fence}kivio-error-details\n{detail}\n{fence}"
            ));
        }
        out
    }
}

const STDERR_DETAIL_CAP: usize = 2000;
pub(super) const ACP_SLASH_NEEDS_HISTORY: &str = "ACP slash requires history recovery";
pub(super) const ACP_COMPACT_NOT_ADVERTISED: &str = "ACP compact command not advertised";
pub(super) const CODEX_TERMINAL_COMMAND_PREFIX: &str = "Codex terminal-only command: ";
pub(super) const ACP_CONTENT_REFUSED_PREFIX: &str = "ACP content refused: ";
pub(super) const DSH_CONTENT_REFUSED_PREFIX: &str = "dsh CONTENT_REFUSED: ";

/// These host-side rejections occur before dispatch. The resident session can serve the next turn.
pub(super) fn command_rejection(raw: &str, name: &str) -> Option<String> {
    if raw == ACP_COMPACT_NOT_ADVERTISED {
        return Some(format!(
            "当前 {name} 会话未公布 /compact，无法从 Kivio 手动压缩。"
        ));
    }
    raw.strip_prefix(CODEX_TERMINAL_COMMAND_PREFIX)
        .map(|command| format!("Codex 的 /{command} 尚未接入 Kivio，请在 Codex 交互式终端中使用。"))
}

fn agent_error_policy(agent_id: &str) -> (&'static str, AgentErrorPolicy) {
    get_agent_def(agent_id)
        .map(|def| (def.name, def.error_policy))
        .unwrap_or(("外部 Agent", AgentErrorPolicy::GENERIC))
}

fn has_http_status(hay: &str, code: &str) -> bool {
    static STATUS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r#"\b(?:http(?:/\d+(?:\.\d+)?)?(?:[ \t_-]*status(?:[_ ]?code)?|[ \t]+error)?"#,
            r#"|status(?:[_ ]?code)?|error|response)[ \t"'\x60:=]+([1-5][0-9]{2})\b"#,
            r#"|\b(401)[ \t]+unauthorized\b|\b(402)[ \t]+payment[ \t]+required\b"#,
            r#"|\b(403)[ \t]+forbidden\b|\b(429)[ \t]+too[ \t]+many[ \t]+requests\b"#,
            r#"|\b(529)[ \t]+(?:server[ \t]*)?overloaded\b"#,
        ))
        .expect("valid HTTP status patterns")
    });
    STATUS.captures_iter(hay).any(|captures| {
        captures
            .iter()
            .skip(1)
            .flatten()
            .any(|status| status.as_str() == code)
    })
}

fn has_rate_limit_error(hay: &str) -> bool {
    has_http_status(hay, "429")
        || has_any(
            hay,
            &[
                "rate limited",
                "rate limit exceeded",
                "too many requests",
                "ratelimitexceeded",
                "provider.rate-limit",
                "provider.rate_limit",
            ],
        )
}

fn has_quota_error(hay: &str) -> bool {
    has_http_status(hay, "402")
        || has_any(
            hay,
            &[
                "provider.quota",
                "billing_error",
                "budget_exhausted",
                "subscription_sharing_usage_limit_exceeded",
                "subscription_sharing_workplace_individual_usage_limit_exceeded",
                "quota exhausted",
                "quota_exhausted",
                "quota exceeded",
                "quota is exhausted",
                "resource_exhausted",
                "individual quota",
                "ai credits balance is too low",
            ],
        )
}

pub(crate) fn is_launch_configuration_error(raw: &str) -> bool {
    [
        "external CLI launch configuration changed",
        "external CLI configuration changed",
        "external CLI configuration is updating",
        "CLI configuration changed before spawn",
        "CLI executable changed before spawn",
    ]
    .iter()
    .any(|prefix| raw.contains(prefix))
}

fn detect_kind(
    raw: &str,
    exit_code: Option<i32>,
    stderr_tail: &str,
    policy: AgentErrorPolicy,
) -> ExternalAgentErrorKind {
    if raw.starts_with(DSH_CONTENT_REFUSED_PREFIX) || raw.starts_with(ACP_CONTENT_REFUSED_PREFIX) {
        return ExternalAgentErrorKind::ContentRefused;
    }
    if is_launch_configuration_error(raw) {
        return ExternalAgentErrorKind::Configuration;
    }
    let hay = format!("{raw}\n{stderr_tail}").to_lowercase();
    if policy.detail == AgentErrorDetailStrategy::CodexAppServer
        && hay
            .lines()
            .any(|line| line.contains("thread ") && line.contains(" already has an active writer"))
    {
        return ExternalAgentErrorKind::SessionInUse;
    }
    if hay.contains("validation_required") {
        ExternalAgentErrorKind::Auth
    } else if has_any(
        &hay,
        &[
            "subscription_sharing_usage_unavailable",
            "subscription_sharing_v2_user_unavailable",
        ],
    ) {
        ExternalAgentErrorKind::Transport
    } else if has_any(
        &hay,
        &[
            "subscription_sharing_usage_limit_exceeded",
            "subscription_sharing_workplace_individual_usage_limit_exceeded",
        ],
    ) {
        ExternalAgentErrorKind::Quota
    } else if has_any(
        &hay,
        &[
            "permission_error",
            "forbidden",
            "oauth_org_not_allowed",
            "chatpass_v2_scope_not_authorized",
            "chatpass_v2_invalid_authorization_context",
            "subscription_sharing_unsupported_capability",
            "subscription_sharing_v2_client_not_enabled",
            "subscription_sharing_v2_route_not_supported",
            "subscription_sharing_v2_user_not_eligible",
        ],
    ) || has_http_status(&hay, "403")
    {
        ExternalAgentErrorKind::PermissionDenied
    } else if hay.contains("--dangerously-skip-permissions") && has_any(&hay, &["root", "sudo"]) {
        ExternalAgentErrorKind::RootPermissionMode
    } else if has_any(
        &hay,
        &[
            "invalid_encrypted_content",
            "invalid `signature` in `thinking` block",
            "thinking.signature: field required",
        ],
    ) {
        ExternalAgentErrorKind::InvalidHistory
    } else if has_any(
        &hay,
        &[
            "prompt_too_long",
            "contextoverflowerror",
            "contextwindowexceeded",
            "上下文窗口",
        ],
    ) {
        ExternalAgentErrorKind::ContextOverflow
    } else if has_any(&hay, &["sqlite_busy", "database is locked"]) {
        ExternalAgentErrorKind::DatabaseLocked
    } else if has_http_status(&hay, "529") || hay.contains("overloaded") {
        ExternalAgentErrorKind::Overloaded
    } else if has_rate_limit_error(&hay) || has_quota_error(&hay) {
        ExternalAgentErrorKind::Quota
    } else if has_api_key_error(&hay)
        || hay.contains("authentication required")
        || hay.contains("authentication expired")
        || hay.contains("authentication failed")
        || hay.contains("unauthorized")
        || hay.contains("not logged in")
        || hay.contains("please log in")
        || hay.contains("please login")
        || hay.contains("login required")
        // claude 在 assistant 帧的 `error` 字段上用的是这两个机器码（不是自然语言），
        // 见 `stream/claude.rs::assistant_error_report`。不认它们的话这类失败会落进
        // Protocol，用户拿不到 `claude /login` 这条可操作提示。
        || hay.contains("authentication_failed")
        || hay.contains("missing credential")
        || hay.contains("missing_credential")
        || has_http_status(&hay, "401")
    {
        ExternalAgentErrorKind::Auth
    } else if hay.contains("stream idle timeout") {
        ExternalAgentErrorKind::Transport
    } else if hay.contains("timeout") || hay.contains("timed out") {
        ExternalAgentErrorKind::Timeout
    } else if hay.contains("stream_read_error")
        || hay.contains("stream read error")
        || hay.contains("stream reading error")
        || hay.contains("stream ended unexpectedly")
        || hay.contains("stream ended before")
        || hay.contains("there was a network issue connecting to the server")
        || hay.contains("reconnecting")
        || hay.contains("responsestreamdisconnected")
        || hay.contains("responsestreamconnectionfailed")
        || hay.contains("forcibly closed by the remote host")
        || hay.contains("connection reset by peer")
        || hay.contains("broken pipe")
        || hay.contains("unexpected eof")
        || hay
            .lines()
            .any(|line| line.contains("request failed:") && line.trim_end().ends_with(": eof"))
    {
        ExternalAgentErrorKind::Transport
    } else if hay.contains("exited")
        || hay.contains("eof")
        || matches!(exit_code, Some(code) if code != 0)
    {
        ExternalAgentErrorKind::Exited
    } else {
        ExternalAgentErrorKind::Protocol
    }
}

fn has_any(hay: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| hay.contains(needle))
}

fn has_api_key_error(hay: &str) -> bool {
    has_any(hay, &["no api key", "invalid_api_key", "invalid api key"])
}

fn extract_validation_url(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let marker = lower.find("validation_required")?;
    let start = lower
        .find("validation_url")
        .and_then(|pos| lower[pos..].find("https://").map(|offset| pos + offset))
        .or_else(|| lower[marker..].find("https://").map(|pos| marker + pos))
        .or_else(|| lower.find("https://"))?;
    let tail = &raw[start..];
    let end = tail
        .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | ']' | '}' | ','))
        .unwrap_or(tail.len());
    let url = tail[..end].trim_end_matches('.');
    (url.len() > "https://".len()).then(|| url.to_string())
}

fn extract_quota_reset_hint(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    if let Some(pos) = lower.find("resets in ") {
        let tail = &raw[pos + "Resets in ".len()..];
        let end = tail
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '.' || ch == 'µ' || ch == 'μ'))
            .unwrap_or(tail.len());
        let duration = tail[..end].trim().trim_end_matches('.');
        if !duration.is_empty() {
            return Some(format!("{duration} 后"));
        }
    }
    if let Some(pos) = lower.find("resets at ") {
        let value = raw[pos + "resets at ".len()..]
            .split(['.', ',', '\n'])
            .next()?
            .trim();
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    for key in ["quotaresettimestamp", "quotaresetdelay", "retrydelay"] {
        if let Some(pos) = lower.find(key) {
            let after = &raw[pos + key.len()..];
            let trimmed = after.trim_start_matches(|ch: char| {
                ch.is_whitespace() || matches!(ch, '"' | '\'' | ':' | '=')
            });
            let end = trimmed
                .find(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ']' | '}' | ')')
                })
                .unwrap_or(trimmed.len());
            let value = trimmed[..end].trim().trim_end_matches('.');
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn summarize_opencode_error(raw: &str) -> String {
    static HTML: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)<!doctype\s+html\b|<html\b|<title\b").expect("valid HTML start")
    });
    static TITLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?is)<title\b[^>]*>\s*([^<]*?)\s*</title>").expect("valid HTML title")
    });
    let raw = raw.replace("<none>", "（无错误详情）");
    if let Some(start) = HTML.find(&raw) {
        let title = TITLE
            .captures(&raw)
            .and_then(|captures| captures.get(1))
            .map(|title| title.as_str().trim())
            .filter(|title| !title.is_empty())
            .unwrap_or("上游返回了 HTML 错误页面");
        let prefix = raw[..start.start()].trim_end();
        return [prefix, title]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    }
    raw
}

fn tail_chars(value: &str, max_chars: usize) -> String {
    let chars: Vec<char> = value.chars().collect();
    let start = chars.len().saturating_sub(max_chars);
    let mut out: String = chars[start..].iter().collect();
    if start > 0 {
        out = format!("…{out}");
    }
    out
}

/// Classify a raw session error into an actionable bubble. `stderr_tail` is the drained stderr
/// tail (may be empty); `agent_id` selects the login hint for `Auth` errors.
pub fn classify(
    raw: &str,
    exit_code: Option<i32>,
    stderr_tail: &str,
    agent_id: &str,
) -> ClassifiedError {
    classify_with_delivery(raw, exit_code, stderr_tail, agent_id, true)
}

/// Same as [`classify`], plus whether the user prompt may have been written to the CLI.
/// When `possibly_sent` is `false` (failed during spawn, handshake, resume, or pre-turn config),
/// the bubble states explicitly that this turn's message was never sent.
pub fn classify_with_delivery(
    raw: &str,
    exit_code: Option<i32>,
    stderr_tail: &str,
    agent_id: &str,
    possibly_sent: bool,
) -> ClassifiedError {
    let (name, policy) = agent_error_policy(agent_id);
    if let Some(user_message) = command_rejection(raw, name) {
        return ClassifiedError {
            kind: ExternalAgentErrorKind::Protocol,
            user_message,
            detail: String::new(),
        };
    }
    if raw == ACP_SLASH_NEEDS_HISTORY {
        return ClassifiedError {
            kind: ExternalAgentErrorKind::Protocol,
            user_message: format!(
                "{name} 无法恢复原生会话。请先发送一条普通消息恢复上下文，再运行命令。"
            ),
            detail: String::new(),
        };
    }
    let raw = strip_control_chars(raw);
    let stderr_tail = strip_control_chars(stderr_tail);
    let (raw, stderr_tail) = if agent_id == "opencode" {
        (
            summarize_opencode_error(&raw),
            summarize_opencode_error(&stderr_tail),
        )
    } else {
        (raw, stderr_tail)
    };
    let kind = detect_kind(&raw, exit_code, &stderr_tail, policy);
    let validation_url =
        extract_validation_url(&raw).or_else(|| extract_validation_url(&stderr_tail));
    let redact = |text: &str| {
        if let Some(url) = validation_url.as_deref() {
            super::spawn::redact_stderr_secrets(&text.replace(url, "[redacted]"))
        } else {
            super::spawn::redact_stderr_secrets(text)
        }
    };
    let raw = redact(&raw);
    let stderr_tail = redact(&stderr_tail);

    let user_message = match kind {
        ExternalAgentErrorKind::SessionInUse => {
            "这条 Codex 对话正被占用。请关闭其他窗口或终端中打开的同一条对话，再回到这里重试。".to_string()
        }
        ExternalAgentErrorKind::Configuration => format!(
            "{name} 的启动配置在连接期间发生变化，本轮消息尚未发送。请等待配置更新完成后重试。"
        ),
        ExternalAgentErrorKind::PermissionDenied => format!(
            "{name} 的请求被拒绝。请检查账号或 API 密钥对当前组织、项目及模型的访问权限。"
        ),
        ExternalAgentErrorKind::ContextOverflow => format!(
            "{name} 的上下文窗口已满。请使用 /compact 压缩对话，或开启新对话。"
        ),
        ExternalAgentErrorKind::InvalidHistory => {
            if has_any(&format!("{raw}\n{stderr_tail}").to_ascii_lowercase(), &["invalid `signature`", "thinking.signature"]) {
                format!("{name} 的历史思考块签名已失效。请开启新对话继续。")
            } else {
                format!("{name} 无法读取原会话的加密历史。请开启新对话继续。")
            }
        }
        ExternalAgentErrorKind::Overloaded => format!("{name} 的上游服务暂时过载，请稍后重试。"),
        ExternalAgentErrorKind::DatabaseLocked => format!("{name} 的数据库暂时被锁定，请稍后重试。"),
        ExternalAgentErrorKind::RootPermissionMode => format!(
            "{name} 不允许以 root 或 sudo 使用 `--dangerously-skip-permissions`。请以普通用户启动 CLI 后重试。"
        ),
        ExternalAgentErrorKind::Auth => {
            let diagnostic = format!("{raw}\n{stderr_tail}").to_ascii_lowercase();
            if let Some(url) = validation_url {
                format!("{name} 需要先完成账号安全验证才能继续，请在浏览器中打开验证链接：{url}")
            } else if diagnostic.contains("validation_required") {
                format!("{name} 需要先完成账号安全验证。请在 CLI 中查看验证方式。")
            } else if has_api_key_error(&diagnostic) {
                format!("{name} 的 API 密钥缺失或无效。请检查 CLI 或提供商配置中的 API 密钥后重试。")
            } else {
                match policy.auth_recovery {
                    AgentAuthRecovery::SettingsApiKey => format!(
                        "{name} 缺少 API 密钥。请到设置 → 本地 CLI 管理 → {name} 填写官方 DeepSeek 密钥后重试。"
                    ),
                    AgentAuthRecovery::LoginCommand(login) => format!(
                        "{name} 未登录或登录凭证已失效。请在终端运行 `{login}` 重新登录，然后重试。"
                    ),
                    AgentAuthRecovery::Generic => {
                        format!("{name} 未登录或登录凭证已失效，请重新登录后重试。")
                    }
                }
            }
        }
        ExternalAgentErrorKind::Timeout => {
            if !possibly_sent {
                format!("{name} 连接或握手超时，本轮消息尚未发出。可能是网络缓慢或 CLI 无响应，请稍后重试。")
            } else {
                format!("{name} 握手或响应超时。可能是网络缓慢或 CLI 无响应，请稍后重试。")
            }
        }
        ExternalAgentErrorKind::Transport => format!(
            "{name} 的模型流式响应中途断开，本轮未完成。通常是模型中转站、上游服务或网络连接暂时异常，请重试。"
        ),
        ExternalAgentErrorKind::Exited => match (possibly_sent, exit_code) {
            (false, Some(code)) => format!(
                "{name} 进程在发送前意外退出（退出码 {code}），本轮消息尚未发出。请确认 CLI 可正常启动后重试。"
            ),
            (false, None) => format!(
                "{name} 进程在发送前意外退出，本轮消息尚未发出。请确认 CLI 可正常启动后重试。"
            ),
            (true, Some(code)) => {
                format!("{name} 进程意外退出（退出码 {code}），请确认 CLI 可正常启动后重试。")
            }
            (true, None) => format!("{name} 进程意外退出，请确认 CLI 可正常启动后重试。"),
        },
        ExternalAgentErrorKind::Quota => {
            if let Some(reset_hint) = extract_quota_reset_hint(&raw).or_else(|| extract_quota_reset_hint(&stderr_tail)) {
                format!("{name} 的请求达到频率、额度或计费限制（预计恢复：{reset_hint}）。请等待额度恢复或检查账号配额与 AI credits 后再试。")
            } else {
                format!(
                    "{name} 的请求达到频率、额度或计费限制。请等待额度恢复或检查账号配额与 AI credits 后再试。"
                )
            }
        }
        ExternalAgentErrorKind::ContentRefused => {
            "模型提供方在内容审核中拒绝了本次请求。请调整消息或附件后再试。".to_string()
        }
        ExternalAgentErrorKind::Protocol => {
            let lower = raw.to_lowercase();
            if policy.detail == AgentErrorDetailStrategy::CodexAppServer
                && (lower.contains("usagelimitexceeded") || lower.contains("sessionbudgetexceeded"))
            {
                format!("{name} 已达到用量上限，请稍后再试或检查配额。")
            } else if policy.detail == AgentErrorDetailStrategy::CodexAppServer
                && lower.contains("responsetoomanyfailedattempts")
            {
                format!("{name} 多次重连仍失败，请稍后重试。")
            } else if policy.detail == AgentErrorDetailStrategy::CodexAppServer
                && lower.contains("toomanydenials")
            {
                // 0.160：auto_review strict 模式下连续拒绝过多，Codex 主动中止本轮。
                format!("{name} 的操作连续被拒绝过多，已停止本轮。请调整权限设置或换个说法再试。")
            } else if policy.detail == AgentErrorDetailStrategy::CodexAppServer
                && lower.contains("flexunavailable")
            {
                // 0.158：flex 服务档当前没有容量。
                format!("{name} 的 Flex 服务档暂时不可用，请稍后重试或切换服务档。")
            } else {
                format!("{name} 通信出错，请重试；若持续失败请检查 CLI 版本与登录状态。")
            }
        }
    };
    let user_message = if !possibly_sent && !user_message.contains("尚未发") {
        format!("本轮消息尚未发出。{user_message}")
    } else {
        user_message
    };

    let mut detail = format!("原始错误：{raw}");
    if let Some(code) = exit_code {
        detail.push_str(&format!("\n退出码：{code}"));
    }
    if !stderr_tail.is_empty() {
        detail.push_str("\nstderr：\n");
        detail.push_str(&tail_chars(&stderr_tail, STDERR_DETAIL_CAP));
    }

    ClassifiedError {
        kind,
        user_message,
        detail,
    }
}

/// Convenience for the retry gate: whether a raw error is an auth failure (never auto-retried).
pub fn is_auth_error(raw: &str, agent_id: &str) -> bool {
    let (_, policy) = agent_error_policy(agent_id);
    let summarized;
    let raw = if agent_id == "opencode" {
        summarized = summarize_opencode_error(raw);
        &summarized
    } else {
        raw
    };
    detect_kind(raw, None, "", policy) == ExternalAgentErrorKind::Auth
}

/// 由代理定义声明的终止类错误不应重试；重复发送同一 prompt 只会继续消耗配额。
pub fn is_non_retryable_error(raw: &str, agent_id: &str) -> bool {
    let (_, policy) = agent_error_policy(agent_id);
    let summarized;
    let raw = if agent_id == "opencode" {
        summarized = summarize_opencode_error(raw);
        &summarized
    } else {
        raw
    };
    let kind = detect_kind(raw, None, "", policy);
    let lower = raw.to_ascii_lowercase();
    let codex = policy.detail == AgentErrorDetailStrategy::CodexAppServer;
    (kind == ExternalAgentErrorKind::Quota
        && (!codex || !has_rate_limit_error(&lower) || has_quota_error(&lower)))
        || matches!(
            kind,
            ExternalAgentErrorKind::Auth
                | ExternalAgentErrorKind::PermissionDenied
                | ExternalAgentErrorKind::ContextOverflow
                | ExternalAgentErrorKind::InvalidHistory
                | ExternalAgentErrorKind::RootPermissionMode
                | ExternalAgentErrorKind::ContentRefused
        )
        || (codex
            && has_any(
                &lower,
                &[
                    "usagelimitexceeded",
                    "sessionbudgetexceeded",
                    "misalignmentpolicyviolation",
                    "badrequest",
                    "responsetoomanyfailedattempts",
                    "toomanydenials",
                ],
            ))
}

/// `thread/resume` 撞上已归档的 rollout（Codex 桌面版 / `codex archive`）：
/// 0.164 原文 `session <id> is archived. Run \`codex unarchive <id>\``。可以先 `thread/unarchive` 再续。
pub fn is_archived_codex_thread_error(raw: &str) -> bool {
    let hay = raw.to_ascii_lowercase();
    hay.contains(" is archived") || hay.contains("codex unarchive")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_slash_errors_show_the_recovery_action_in_the_visible_message() {
        for (agent, raw, action) in [
            (
                "gemini",
                ACP_SLASH_NEEDS_HISTORY,
                "请先发送一条普通消息恢复上下文",
            ),
            ("gemini", ACP_COMPACT_NOT_ADVERTISED, "未公布 /compact"),
            (
                "codex",
                "Codex terminal-only command: goal",
                "请在 Codex 交互式终端中使用",
            ),
        ] {
            let error = classify(raw, None, "", agent);
            assert!(
                error.user_message.contains(action),
                "{}",
                error.user_message
            );
            assert_eq!(error.render_bubble(), error.user_message);
        }
    }

    #[test]
    fn launch_changes_explain_unsent_messages_without_a_login_hint() {
        for raw in [
            "external CLI launch configuration changed; retry",
            "external CLI launch configuration changed (native profile); retry",
            "external CLI configuration is updating; retry",
            "spawn: CLI executable changed before spawn",
        ] {
            let error = classify(raw, None, "", "codex");
            assert!(error.user_message.contains("启动配置"), "{raw}");
            assert!(error.user_message.contains("尚未发送"), "{raw}");
            assert!(!error.user_message.contains("登录"), "{raw}");
            assert!(error.detail.contains(raw));
        }
    }

    #[test]
    fn codex_active_writer_explains_how_to_release_the_conversation() {
        let conflict = "thread t-42 already has an active writer";
        let stderr = format!("\x1b[31mERROR\x1b[0m thread-store conflict: {conflict}");
        for (raw, diagnostic, code) in [
            (
                format!("thread-start: {conflict}\nstderr: {stderr}"),
                "",
                None,
            ),
            ("app-server exited".to_string(), stderr.as_str(), Some(1)),
        ] {
            let error = classify(&raw, code, diagnostic, "codex");
            assert!(
                error.user_message.contains("占用"),
                "{}",
                error.user_message
            );
            assert!(error.user_message.contains("重试"));
            assert!(!error.user_message.contains("登录"));
            assert!(error.detail.contains(conflict));
            assert!(error.detail.contains("ERROR"));
            assert!(!error.detail.contains('\x1b'));
        }
        assert!(
            !classify("thread-store conflict: write failed", None, "", "codex")
                .user_message
                .contains("占用")
        );
        assert!(!classify(conflict, None, "", "pi")
            .user_message
            .contains("占用"));
    }

    #[test]
    fn archived_codex_thread_is_recognized() {
        assert!(is_archived_codex_thread_error(
            "session 019a-thr is archived. Run `codex unarchive 019a-thr`"
        ));
        assert!(!is_archived_codex_thread_error("thread not found: thr_abc"));
    }

    #[test]
    fn antigravity_failures_distinguish_transport_expired_auth_and_quota() {
        let transport = classify("API error (attempt 1): read tcp: wsarecv: An existing connection was forcibly closed by the remote host.", None, "", "antigravity");
        assert_eq!(transport.kind, ExternalAgentErrorKind::Transport);
        assert!(!transport.user_message.contains("登录"));
        let eof = classify(
            r#"API error (attempt 1): request failed: Post "https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse": EOF"#,
            None,
            "",
            "antigravity",
        );
        assert_eq!(eof.kind, ExternalAgentErrorKind::Transport);
        assert!(eof.user_message.contains("流式响应中途断开"));
        assert_eq!(
            classify(
                "Authentication expired. Please log back in.",
                None,
                "",
                "antigravity"
            )
            .kind,
            ExternalAgentErrorKind::Auth
        );
        let quota = classify(
            "Your AI credits balance is too low to continue.",
            Some(3),
            "",
            "antigravity",
        );
        assert!(quota.user_message.contains("额度"));
        assert!(!quota.user_message.contains("进程意外退出"));
    }

    /// claude 的 assistant 帧用机器码而不是自然语言报认证失败——必须也归到 Auth，
    /// 否则用户拿到的是无从下手的 Protocol 提示，而不是 `claude /login`。
    #[test]
    fn classifies_claude_machine_auth_codes_as_auth() {
        let classified = classify("claude 报告错误：authentication_failed", None, "", "claude");
        assert_eq!(classified.kind, ExternalAgentErrorKind::Auth);
        assert!(classified.user_message.contains("claude /login"));
        let denied = classify("claude 报告错误：oauth_org_not_allowed", None, "", "claude");
        assert_eq!(denied.kind, ExternalAgentErrorKind::PermissionDenied);
        assert!(denied.user_message.contains("访问权限"));
        // 计费错误不是认证错误，不得被顺手归进 Auth。
        assert_ne!(
            classify("claude 报告错误：billing_error", None, "", "claude").kind,
            ExternalAgentErrorKind::Auth
        );
    }

    #[test]
    fn classifies_auth_from_rpc_message() {
        let c = classify("Authentication required", None, "", "grok");
        assert_eq!(c.kind, ExternalAgentErrorKind::Auth);
        assert!(c.user_message.contains("grok"));
        assert!(c.user_message.contains("Grok CLI"));
    }

    #[test]
    fn classifies_auth_from_401_or_unauthorized() {
        assert_eq!(
            classify("HTTP 401", None, "", "claude").kind,
            ExternalAgentErrorKind::Auth
        );
        assert_eq!(
            classify("request Unauthorized", None, "", "codex").kind,
            ExternalAgentErrorKind::Auth
        );
        // "401" 必须是独立 token——行号/端口等长数字串不误判为 Auth。
        assert_ne!(
            classify("panic at app.js:4012", None, "", "codex").kind,
            ExternalAgentErrorKind::Auth
        );
        assert_ne!(
            classify("connect refused localhost:40100", None, "", "codex").kind,
            ExternalAgentErrorKind::Auth
        );
        assert_eq!(
            classify("server returned status 401.", None, "", "codex").kind,
            ExternalAgentErrorKind::Auth
        );
    }

    #[test]
    fn classifies_timeout() {
        assert_eq!(
            classify("initialize: ACP handshake timeout", None, "", "opencode").kind,
            ExternalAgentErrorKind::Timeout
        );
        assert_eq!(
            classify("request timed out", None, "", "codex").kind,
            ExternalAgentErrorKind::Timeout
        );
    }

    #[test]
    fn classifies_exited_from_message_or_exit_code() {
        assert_eq!(
            classify("ACP agent exited during handshake", None, "", "grok").kind,
            ExternalAgentErrorKind::Exited
        );
        assert_eq!(
            classify("read output failed", Some(2), "", "kimi").kind,
            ExternalAgentErrorKind::Exited
        );
        assert_eq!(
            classify(
                "codex app-server exited before completion",
                None,
                "",
                "codex"
            )
            .kind,
            ExternalAgentErrorKind::Exited
        );
    }

    #[test]
    fn classifies_protocol_as_fallback() {
        assert_eq!(
            classify("invalid session/new response", None, "", "opencode").kind,
            ExternalAgentErrorKind::Protocol
        );
    }

    #[test]
    fn classifies_dsh_missing_credential_as_auth() {
        for raw in ["missing credential", "MISSING_CREDENTIAL"] {
            let classified = classify(raw, None, "", "dsh");
            assert_eq!(classified.kind, ExternalAgentErrorKind::Auth, "{raw}");
            assert!(classified.user_message.contains("API 密钥"), "{raw}");
            assert!(classified.user_message.contains("本地 CLI 管理"), "{raw}");
            assert!(!classified.user_message.contains("重新登录"), "{raw}");
        }
    }

    #[test]
    fn auth_login_hint_per_agent() {
        assert!(classify("Authentication required", None, "", "claude")
            .user_message
            .contains("claude /login"));
        assert!(classify("Authentication required", None, "", "grok")
            .user_message
            .contains("`grok`"));
        // Unknown agent → generic name, no backtick login command.
        let unknown = classify("Authentication required", None, "", "mystery");
        assert!(unknown.user_message.contains("外部 Agent"));
        assert!(!unknown.user_message.contains('`'));
    }

    #[test]
    fn render_bubble_folds_detail_and_hides_raw_from_main_text() {
        let c = classify(
            "session-new: Authentication required",
            None,
            "boom stderr",
            "grok",
        );
        let bubble = c.render_bubble();
        // Main text is actionable; raw diagnostics use the frontend's safe disclosure block.
        assert!(bubble.starts_with("Grok CLI 未登录"));
        assert!(bubble.contains("```kivio-error-details"));
        assert!(!bubble.contains("<details>"));
        assert!(bubble.contains("session-new: Authentication required"));
        assert!(bubble.contains("boom stderr"));
    }

    #[test]
    fn classifies_stream_read_error_as_transport_even_with_nonzero_exit() {
        let c = classify("stream_read_error", Some(1), "", "pi");
        assert_eq!(c.kind, ExternalAgentErrorKind::Transport);
        assert!(c.user_message.contains("流式响应中途断开"));
        assert!(!c.user_message.contains("进程意外退出"));
        assert_eq!(
            classify("Reconnecting... 50/50", None, "", "codex").kind,
            ExternalAgentErrorKind::Transport
        );
    }

    #[test]
    fn detail_fence_expands_past_embedded_backticks() {
        let c = classify("protocol failed", None, "stderr with ``` inside", "pi");
        let bubble = c.render_bubble();
        assert!(bubble.contains("````kivio-error-details"));
        assert!(bubble.ends_with("````"));
    }

    #[test]
    fn detail_includes_exit_code_and_truncates_stderr() {
        let long = "x".repeat(5000);
        let c = classify("exited", Some(9), &long, "codex");
        assert!(c.detail.contains("退出码：9"));
        // stderr tail capped (+ ellipsis), far below the raw 5000 chars.
        assert!(c.detail.chars().count() < 2200);
        assert!(c.detail.contains('…'));
    }

    #[test]
    fn is_auth_error_matches_classify() {
        assert!(is_auth_error("Authentication required", "grok"));
        assert!(!is_auth_error("ACP handshake timeout", "grok"));
    }

    #[test]
    fn batch_a_cross_cli_errors_have_actionable_recovery_and_retry_policy() {
        use ExternalAgentErrorKind::*;
        for (raw, expected_kind, hint, retryable) in [
            ("529 serverOverloaded", Overloaded, "重试", true),
            (
                "responseTooManyFailedAttempts: HTTP 429. Resets at 2026-12-12T10:30:00+08:00",
                Quota,
                "2026-12-12T10:30:00+08:00",
                false,
            ),
            ("provider.rate-limit", Quota, "频率", false),
            ("402 billing_error", Quota, "计费", false),
            ("chatpass_v2_expired", Protocol, "通信出错", true),
            (
                "subscription_sharing_usage_limit_exceeded",
                Quota,
                "额度",
                false,
            ),
            (
                "subscription_sharing_workplace_individual_usage_limit_exceeded",
                Quota,
                "额度",
                false,
            ),
            (
                "subscription_sharing_usage_unavailable",
                Transport,
                "重试",
                true,
            ),
            (
                "subscription_sharing_v2_user_unavailable",
                Transport,
                "重试",
                true,
            ),
            (
                "chatpass_v2_scope_not_authorized",
                PermissionDenied,
                "访问权限",
                false,
            ),
            (
                "chatpass_v2_invalid_authorization_context",
                PermissionDenied,
                "访问权限",
                false,
            ),
            (
                "subscription_sharing_unsupported_capability",
                PermissionDenied,
                "访问权限",
                false,
            ),
            (
                "subscription_sharing_v2_client_not_enabled",
                PermissionDenied,
                "访问权限",
                false,
            ),
            (
                "subscription_sharing_v2_route_not_supported",
                PermissionDenied,
                "访问权限",
                false,
            ),
            (
                "subscription_sharing_v2_user_not_eligible",
                PermissionDenied,
                "访问权限",
                false,
            ),
            ("ContextOverflowError", ContextOverflow, "/compact", false),
            ("invalid_encrypted_content", InvalidHistory, "新对话", false),
            ("invalid_api_key", Auth, "API 密钥", false),
            (
                "SQLITE_BUSY: database is locked",
                DatabaseLocked,
                "重试",
                true,
            ),
            (
                "--dangerously-skip-permissions cannot be used with root/sudo privileges",
                RootPermissionMode,
                "普通用户",
                false,
            ),
            (
                "403 forbidden: not logged in to this org",
                PermissionDenied,
                "访问权限",
                false,
            ),
        ] {
            let classified = classify(raw, None, "", "opencode");
            assert_eq!(classified.kind, expected_kind, "{raw}");
            assert!(
                classified.user_message.contains(hint),
                "{}",
                classified.user_message
            );
            assert_eq!(!is_non_retryable_error(raw, "opencode"), retryable, "{raw}");
            assert!(!classified.user_message.contains("/login"));
        }
        let error = classify(
            "provider.rate-limit: <none> <!DOCTYPE html><html><TITLE>Rate Limited</TITLE><body>gateway boilerplate</body></html>",
            None, "", "opencode",
        );
        assert!(error.detail.contains("Rate Limited"));
        assert!(error.detail.contains("无错误详情"));
        assert!(!error.detail.contains("gateway boilerplate"));
    }

    #[test]
    fn account_validation_preserves_the_action_url_from_raw_or_stderr() {
        let url = "https://accounts.google.com/oauth/verify?code=example";
        let diagnostic = format!("HTTP 403 Forbidden VALIDATION_REQUIRED {url}");
        for (raw, stderr) in [
            (diagnostic.as_str(), ""),
            ("request failed", diagnostic.as_str()),
        ] {
            let error = classify(raw, None, stderr, "antigravity");
            assert_eq!(error.kind, ExternalAgentErrorKind::Auth);
            assert!(error.user_message.contains(url));
            assert!(!error.detail.contains(url));
        }
    }

    #[test]
    fn http_status_context_excludes_incidental_numbers_and_codex_backoff_can_finish() {
        use ExternalAgentErrorKind::*;
        for raw in [
            "cli.js:403:12",
            "elapsed 429 ms",
            "read 402 bytes",
            "cli.js:529:3",
        ] {
            assert_eq!(classify(raw, None, "", "opencode").kind, Protocol, "{raw}");
        }
        for (raw, kind) in [
            ("statusCode: 403", PermissionDenied),
            ("error 529", Overloaded),
            ("status_code: 429", Quota),
            ("HTTP/1.1 402 Payment Required", Quota),
            ("provider.rate_limit", Quota),
        ] {
            assert_eq!(classify(raw, None, "", "opencode").kind, kind, "{raw}");
        }
        for raw in [
            "HTTP 429",
            "rate limited",
            "subscription_sharing_usage_unavailable",
        ] {
            assert!(!is_non_retryable_error(raw, "codex"), "{raw}");
        }
        let error = classify("request failed: <html><title>Provider unavailable</title><body>HTTP 403 forbidden</body></html>", None, "", "opencode");
        assert_eq!(error.kind, Protocol);
        assert!(!is_non_retryable_error(
            "request failed: <html><body>HTTP 403 forbidden</body></html>",
            "opencode"
        ));
        let error = classify(
            "HTTP 429. RESETS AT 2026-12-12 10:30 UTC. Try again.",
            None,
            "",
            "codex",
        );
        assert!(error.user_message.contains("2026-12-12 10:30 UTC）"));
    }

    #[test]
    fn codex_usage_and_window_errors_are_not_retried() {
        assert!(is_non_retryable_error("UsageLimitExceeded: quota", "codex"));
        assert!(is_non_retryable_error(
            "ContextWindowExceeded: too long",
            "codex"
        ));
        assert!(!is_non_retryable_error(
            "ResponseStreamDisconnected",
            "codex"
        ));
        assert!(is_non_retryable_error(
            "ResponseTooManyFailedAttempts",
            "codex"
        ));
        assert!(!is_non_retryable_error("UsageLimitExceeded", "claude"));
        assert!(classify("UsageLimitExceeded: quota", None, "", "codex")
            .user_message
            .contains("用量上限"));
        assert!(classify("ResponseTooManyFailedAttempts", None, "", "codex")
            .user_message
            .contains("多次重连"));
        assert!(is_non_retryable_error("denied [tooManyDenials]", "codex"));
        assert!(classify("denied [tooManyDenials]", None, "", "codex")
            .user_message
            .contains("连续被拒绝"));
        assert!(classify("no capacity [flexUnavailable]", None, "", "codex")
            .user_message
            .contains("Flex"));
    }

    #[test]
    fn classify_with_delivery_marks_unsent_pre_dispatch_failures() {
        let timeout = classify_with_delivery(
            "session/load: ACP handshake timeout",
            None,
            "",
            "antigravity",
            false,
        );
        assert_eq!(timeout.kind, ExternalAgentErrorKind::Timeout);
        assert!(timeout.user_message.contains("本轮消息尚未发出"));

        let exited = classify_with_delivery("spawn exited", Some(1), "", "codex", false);
        assert_eq!(exited.kind, ExternalAgentErrorKind::Exited);
        assert!(exited.user_message.contains("本轮消息尚未发出"));

        let auth = classify_with_delivery("Authentication required", None, "", "claude", false);
        assert_eq!(auth.kind, ExternalAgentErrorKind::Auth);
        assert!(auth.user_message.contains("本轮消息尚未发出"));
        assert!(auth.user_message.contains("claude /login"));

        let config = classify_with_delivery(
            "external CLI launch configuration changed",
            None,
            "",
            "antigravity",
            false,
        );
        assert_eq!(config.kind, ExternalAgentErrorKind::Configuration);
        assert_eq!(config.user_message.matches("尚未发").count(), 1);
    }
}
