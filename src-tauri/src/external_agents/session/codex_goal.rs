use serde::Deserialize;
use serde_json::Value;

// Codex enforces the limit in Unicode scalar values.
pub(super) const MAX_OBJECTIVE_CHARS: usize = 4_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GoalCommand<'a> {
    Show,
    Set(&'a str),
    Pause,
    Resume,
    Clear,
}

impl<'a> GoalCommand<'a> {
    pub(super) fn parse(prompt: &'a str) -> Option<Self> {
        let prompt = prompt.trim();
        let (command, argument) = prompt
            .split_once(char::is_whitespace)
            .unwrap_or((prompt, ""));
        if !command.eq_ignore_ascii_case("/goal") {
            return None;
        }
        let argument = argument.trim();
        Some(
            if argument.is_empty() || argument.eq_ignore_ascii_case("edit") {
                Self::Show
            } else if argument.eq_ignore_ascii_case("pause") {
                Self::Pause
            } else if argument.eq_ignore_ascii_case("resume") {
                Self::Resume
            } else if argument.eq_ignore_ascii_case("clear") {
                Self::Clear
            } else {
                Self::Set(argument)
            },
        )
    }

    pub(super) fn interrupts_turn(self, goal_running: bool) -> bool {
        match self {
            Self::Show => false,
            Self::Pause | Self::Clear => goal_running,
            Self::Resume => true,
            Self::Set(objective) => objective.chars().count() <= MAX_OBJECTIVE_CHARS,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum GoalStatus {
    Active,
    Paused,
    Blocked,
    UsageLimited,
    BudgetLimited,
    Complete,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Goal {
    pub(super) objective: String,
    status: GoalStatus,
    tokens_used: i64,
    token_budget: Option<i64>,
    time_used_seconds: i64,
}

impl Goal {
    pub(super) fn is_active(&self) -> bool {
        self.status == GoalStatus::Active
    }

    pub(super) fn is_complete(&self) -> bool {
        self.status == GoalStatus::Complete
    }

    pub(super) fn display_status(&self) -> &'static str {
        match self.status {
            GoalStatus::Active => "进行中",
            GoalStatus::Paused => "已暂停",
            GoalStatus::Blocked => "受阻",
            GoalStatus::UsageLimited => "已达用量上限",
            GoalStatus::BudgetLimited => "已达目标预算",
            GoalStatus::Complete => "已完成",
        }
    }

    pub(super) fn summary(&self) -> String {
        let usage = match self.token_budget {
            Some(budget) => format!("{} / {budget}", self.tokens_used),
            None => self.tokens_used.to_string(),
        };
        format!(
            "目标（{}）\n{}\n\n已用 {usage} tokens · 耗时 {} 秒",
            self.display_status(),
            self.objective,
            self.time_used_seconds
        )
    }
}

pub(super) fn decode_goal(result: &Value) -> Result<Option<Goal>, String> {
    let object = result.as_object().ok_or("Codex 目标响应格式错误")?;
    match object.get("goal") {
        None | Some(Value::Null) => Ok(None),
        Some(goal) => Goal::deserialize(goal)
            .map(Some)
            .map_err(|error| format!("Codex 目标响应格式错误：{error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::GoalCommand;

    #[test]
    fn only_standalone_command_words_control_the_goal() {
        for (input, expected) in [
            (" /GOAL\tEdIt ", Some(GoalCommand::Show)),
            ("/goal\nPAUSE", Some(GoalCommand::Pause)),
            (
                "/goal pause deployment\nthen check",
                Some(GoalCommand::Set("pause deployment\nthen check")),
            ),
            ("/goal/file", None),
            ("explain /goal", None),
        ] {
            assert_eq!(GoalCommand::parse(input), expected, "{input}");
        }
    }
}
