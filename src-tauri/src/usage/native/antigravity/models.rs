use regex::Regex;
use std::sync::LazyLock;

fn known_model(id: u32) -> Option<&'static str> {
    Some(match id {
        246 => "gemini-2.5-pro",
        312 => "gemini-2.5-flash",
        313 | 329 => "gemini-2.5-flash-thinking",
        330 => "gemini-2.5-flash-lite",
        281 | 282 => "claude-sonnet-4",
        290 | 291 => "claude-opus-4",
        333 | 334 => "claude-sonnet-4-5",
        340 | 341 => "claude-haiku-4-5",
        342 => "gpt-oss-120b-medium",
        1026 => "claude-opus-4-6",
        1035 => "claude-sonnet-4-6",
        1016 | 1036 | 1037 => "gemini-3.1-pro",
        1018 | 1084 | 1047 => "gemini-3-flash-preview",
        1020 => "gemini-3.5-flash-medium",
        1021 => "gemini-3.1-flash-image",
        1050 => "gemini-3.1-flash-lite",
        1071 => "gemini-3.6-flash-high",
        1072 => "gemini-3.6-flash-medium",
        1073 => "gemini-3.6-flash-low",
        1132 | 1133 => "gemini-3.5-flash-high",
        1187 => "gemini-3.5-flash-extra-low",
        1196 | 1266 => "gemini-3.6-flash",
        1298 => "gemini-3.7-flash-high",
        1299 => "gemini-3.7-flash-medium",
        1300 => "gemini-3.7-flash-low",
        1301 => "gemini-3.7-flash-tiered",
        1318 => "gemini-3.8-flash-high",
        1319 => "gemini-3.8-flash-medium",
        1320 => "gemini-3.8-flash-low",
        1322 => "gemini-3.8-flash-tiered",
        1402 => "claude-opus-5-5",
        1417 | 1418 | 1419 => "gemini-4-argon",
        1427 | 1437 => "gemini-4-carbon",
        1525..=1527 => "gemini-4-hydrogen",
        1532 | 1533 => "gemini-4-neon",
        1537 => "gemini-pro-orchestrator-neon",
        1667 => "gemini-pro-orchestrator",
        1669 => "gemini-4-hydrogen-orchestrator",
        1681 => "gemini-pro-orchestrator-argon",
        _ => return None,
    })
}

fn normalize(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    let name = lower
        .replace(" (", "-")
        .trim_end_matches(')')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-");
    if name.starts_with("claude-") {
        static VERSION_FIRST: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^claude-(\d+(?:\.\d+)?)-(sonnet|opus|haiku)").unwrap());
        VERSION_FIRST
            .replace(&name, "claude-$2-$1")
            .replace('.', "-")
    } else {
        name
    }
}

pub(super) fn concrete(name: &str) -> bool {
    static MODEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(gemini-\d|claude-(sonnet|opus|haiku)-\d|gpt-)").unwrap());
    MODEL.is_match(name)
        && !matches!(
            name,
            "gemini-3-flash-agent"
                | "gemini-3-flash-a"
                | "gemini-3-flash-b"
                | "gemini-3-flash-agent-a"
                | "gemini-3-flash-agent-b"
        )
}

pub(super) fn name(display: &str, route: &str) -> String {
    let names = [normalize(display), normalize(route)];
    names
        .iter()
        .find(|n| concrete(n))
        .or_else(|| {
            names
                .iter()
                .find(|n| !n.is_empty() && !n.starts_with("model_") && !n.starts_with("model-"))
        })
        .cloned()
        .unwrap_or_default()
}

pub(super) fn resolve<'a>(
    id: u32,
    explicit: &'a str,
    learned: Option<&'a Option<String>>,
) -> (u8, String) {
    if concrete(explicit) {
        return (4, explicit.to_owned());
    }
    if let Some(Some(name)) = learned {
        return (3, name.clone());
    }
    if learned.is_none() {
        if let Some(name) = known_model(id) {
            return (2, name.into());
        }
    }
    if !explicit.is_empty() {
        return (1, explicit.into());
    }
    (
        0,
        if id == 0 {
            "antigravity-unknown".into()
        } else {
            format!("antigravity-model-{id}")
        },
    )
}
