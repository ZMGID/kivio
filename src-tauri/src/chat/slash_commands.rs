//! Token boundaries shared by native skill activation and external CLI dispatch.
use super::types::AgentRuntimeKind;
use std::ops::Range;

fn cjk_script(c: char) -> bool {
    matches!(
        c,
        '\u{3400}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{3040}'..='\u{30ff}'
            | '\u{ac00}'..='\u{d7af}'
    )
}

fn boundary(c: char) -> bool {
    c.is_whitespace()
        || cjk_script(c)
        || matches!(
            c,
            '，' | '。' | '！' | '？' | '；' | '：' | '（' | '）' | '【' | '】'
        )
}

fn peer_envelope_closing_tag(rest: &str) -> Option<&'static str> {
    for (open, close) in [
        ("<peer_bot_message", "</peer_bot_message>"),
        ("<peer_bot_reply", "</peer_bot_reply>"),
        ("<delegated_task_result", "</delegated_task_result>"),
    ] {
        if rest.starts_with(open)
            && rest[open.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace() || c == '>')
        {
            return Some(close);
        }
    }
    None
}

pub(crate) fn command_ranges(content: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let bytes = content.as_bytes();
    let mut fence = 0;
    let mut i = 0;
    while i < bytes.len() {
        if fence == 0 {
            if let Some(close) = peer_envelope_closing_tag(&content[i..]) {
                match content[i..].find(close) {
                    Some(offset) => i += offset + close.len(),
                    None => break,
                }
                continue;
            }
        }
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let count = i - start;
            if fence == 0 {
                fence = count;
            } else if fence == count {
                fence = 0;
            }
            continue;
        }
        let c = content[i..].chars().next().unwrap();
        let previous = content[..i].chars().next_back();
        if fence != 0 || c != '/' || previous.is_some_and(|c| !boundary(c)) {
            i += c.len_utf8();
            continue;
        }
        let start = i;
        i += 1;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b':' | b'-'))
        {
            i += 1;
        }
        if i == start + 1
            || bytes
                .get(i)
                .is_some_and(|b| matches!(b, b'/' | b'.' | b'\\'))
        {
            continue;
        }
        // Prose pairs such as `线程/Agent` or `接口/API` glue CJK to a capitalized Latin term.
        if previous.is_some_and(cjk_script) && bytes[start + 1].is_ascii_uppercase() {
            continue;
        }
        let line_prefix = content[..start]
            .rsplit('\n')
            .next()
            .unwrap_or_default()
            .trim_start();
        if line_prefix.starts_with('>')
            || line_prefix.starts_with("[工作会话协同请求 · ")
            || line_prefix.starts_with("[工作会话咨询回执 · ")
            || line_prefix.starts_with("[Kivio: the agent in thread ")
        {
            continue;
        }
        ranges.push(start..i);
    }
    ranges
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum BuiltinGoalCommand {
    Empty,
    Start(String),
}

pub(super) fn builtin_goal_command(
    runtime: AgentRuntimeKind,
    content: &str,
) -> Option<BuiltinGoalCommand> {
    // A CLI can advertise commands with the same name and owns their semantics.
    if runtime != AgentRuntimeKind::Builtin {
        return None;
    }
    let range = command_ranges(content)
        .into_iter()
        .find(|range| content[range.clone()].eq_ignore_ascii_case("/goal"))?;
    let objective = format!("{}{}", &content[..range.start], &content[range.end..]);
    let objective = objective.trim();
    Some(if objective.is_empty() {
        BuiltinGoalCommand::Empty
    } else {
        BuiltinGoalCommand::Start(objective.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inline_commands_preserve_utf8_offsets_and_ignore_literals() {
        let text = "请用/review 检查 /plugin:foo\n/plan args";
        assert_eq!(
            command_ranges(text)
                .iter()
                .map(|r| &text[r.clone()])
                .collect::<Vec<_>>(),
            ["/review", "/plugin:foo", "/plan"]
        );
        for text in [
            "https://host/review",
            "C:/review",
            "/review/file",
            "`/review`",
            "```\n/review\n```",
            "> /review",
            "是线程/Agent 运行层与接口/API",
            "[工作会话协同请求 · 来自对话「联调」(conv: `c1`) · 类型：handoff · 主题：排查 /tmp 路径]\n说明\n\n<peer_bot_message from=\"联调\">\n请核对线程/Agent 运行层与 /review 输出\n</peer_bot_message>",
            "[工作会话咨询回执 · 来自「小D」(id: `b1`) · 类型：completed]\n说明\n\n<peer_bot_reply from=\"小D\">\n已输出到 /Desktop 目录并完成输入/output 对比\n</peer_bot_reply>",
        ] {
            assert!(command_ranges(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn goal_can_be_inserted_in_the_middle_without_losing_surrounding_task() {
        let parse = |text| builtin_goal_command(AgentRuntimeKind::Builtin, text);
        assert_eq!(
            parse("请完成/goal 这个任务"),
            Some(BuiltinGoalCommand::Start("请完成 这个任务".into()))
        );
        assert_eq!(
            parse("/goal existing task"),
            Some(BuiltinGoalCommand::Start("existing task".into()))
        );
        assert_eq!(parse(" /GOAL "), Some(BuiltinGoalCommand::Empty));
        assert_eq!(parse("`/goal` examples"), None);
    }

    #[test]
    fn external_and_chat_messages_do_not_enter_builtin_goal_handling() {
        for runtime in [AgentRuntimeKind::External, AgentRuntimeKind::Chat] {
            for text in [
                "/goal",
                "/goal pause",
                "/goal inspect",
                "请完成/goal 这个任务",
            ] {
                assert_eq!(
                    builtin_goal_command(runtime, text),
                    None,
                    "{runtime:?}: {text}"
                );
            }
        }
    }
}
