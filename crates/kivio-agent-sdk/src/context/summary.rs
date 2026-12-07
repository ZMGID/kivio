use super::{
    estimate::*, estimate_request_tokens, media::*, CompactOutcome, SummaryOptions,
    SummaryProjection,
};
use crate::agent::{
    history::{import_history, RuntimeBody, RuntimeMessage},
    provider_runtime::{DiscardModelSink, ModelCall, ModelDelivery, ModelRuntime},
    session::{CompactionPlan, PolicyFuture, PolicyProgress},
};
use crate::model::{FinishKind, ModelErrorKind, ModelRole, ModelTool};
use serde_json::{json, Value};
pub const PERSISTED_SUMMARY_PREFIX: &str = "Previous conversation summary:";
const SUMMARY_MARKER_PREFIX: &str = "[context summary]";
pub const SUMMARY_OUTPUT_TOKENS: u32 = 16_384;
const KEEP_RECENT_TOKENS: usize = 20_000;
const MAX_SUMMARY_ATTEMPTS: usize = 3;
const SUMMARY_PROMPT: &str = include_str!("summary_prompt.txt");

/// OMP-style reserve: proportional headroom on large windows, with a 16K
/// floor unless it would consume a small model's usable context.
pub fn auto_compact_budget(window: usize) -> usize {
    let window = if window == 0 { 200_000 } else { window };
    let proportional = (window.saturating_mul(15) / 100).max(1);
    let reserve = proportional.max(16_384);
    let reserve = if reserve >= window.saturating_sub(proportional) {
        proportional
    } else {
        reserve
    };
    window.saturating_sub(reserve)
}

/// Output room every request keeps below the window. A larger model output cap is
/// fitted per request instead of shrinking the compaction budget (Pi
/// `clampMaxTokensToContext`, OMP `fitOutputTokensToContextWindow`).
pub const MIN_REQUEST_OUTPUT_TOKENS: u32 = 4_096;

/// Largest prompt that still leaves the minimum output room.
pub fn hard_context_limit(window: usize, max_output_tokens: u32) -> usize {
    let window = if window == 0 { 200_000 } else { window };
    let output = if max_output_tokens == 0 {
        MIN_REQUEST_OUTPUT_TOKENS
    } else {
        max_output_tokens.min(MIN_REQUEST_OUTPUT_TOKENS)
    };
    window.saturating_sub(output as usize)
}

/// Automatic compaction threshold. The configured output cap only matters when it
/// would not otherwise fit beside the prompt (small windows).
pub fn request_context_budget(window: usize, max_output_tokens: u32) -> usize {
    auto_compact_budget(window).min(hard_context_limit(window, max_output_tokens))
}

/// Output cap for one request so prompt plus output stays inside the window.
/// `prompt_tokens` should already include tool schemas and estimation margin.
pub fn fit_output_tokens(window: usize, prompt_tokens: usize, max_output_tokens: u32) -> u32 {
    if max_output_tokens == 0 || window == 0 {
        return max_output_tokens;
    }
    let room = window.saturating_sub(prompt_tokens);
    if room >= max_output_tokens as usize {
        return max_output_tokens;
    }
    (room as u32).max(MIN_REQUEST_OUTPUT_TOKENS.min(max_output_tokens))
}

/// A completed tool round may end at the next user turn. Keep adjacent user inputs together.
/// A synthetic previous summary belongs to the history, never to the immutable prefix
/// (replayed summaries are user messages; the system-role check stays defensive).
pub fn group_starts(messages: &[Value]) -> (usize, Vec<usize>) {
    message_groups(messages.iter().enumerate())
}

fn message_groups<'a>(messages: impl Iterator<Item = (usize, &'a Value)>) -> (usize, Vec<usize>) {
    let mut prefix = 0;
    let mut groups = Vec::new();
    let mut after_tool = false;
    let mut tool_owner = None;
    for (index, message) in messages {
        let role = message["role"].as_str();
        if groups.is_empty()
            && role == Some("system")
            && !message["content"]
                .as_str()
                .unwrap_or("")
                .starts_with(PERSISTED_SUMMARY_PREFIX)
        {
            prefix = index + 1;
            continue;
        }
        let owner = message["_ui_message_id"].as_str();
        // Older desktop sessions bound each tool follow-up to its assistant UI message.
        let tool_follow_up =
            message["_tool_follow_up"] == true || (tool_owner.is_some() && owner == tool_owner);
        if groups.is_empty()
            || role == Some("assistant")
            || (after_tool && role == Some("user") && !tool_follow_up)
        {
            groups.push(index);
        }
        if role == Some("tool") {
            after_tool = true;
            tool_owner = owner;
        } else if role == Some("assistant") || !tool_follow_up {
            after_tool = false;
            tool_owner = None;
        }
    }
    (prefix, groups)
}

pub fn summary_text(raw: &str) -> Option<String> {
    let text = if let Some((_, rest)) = raw.split_once("<summary>") {
        rest.split_once("</summary>")?.0
    } else if let Some((_, rest)) = raw.split_once("</analysis>") {
        rest
    } else if raw.contains("<analysis>") {
        return None;
    } else {
        raw
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

pub fn summary_message(text: &str) -> Value {
    json!({"role":"user", "content":format!(
        "{SUMMARY_MARKER_PREFIX}\nThis session continues from earlier conversation. The summary covers the earlier history.\n\n{text}\n\nResume the user's unfinished task directly. Do not acknowledge or recap this summary. Preserve the user's instructions and constraints.")})
}

/// Reload notices are context, not an activation cache. Carry them across repeated
/// compactions until a complete skill result is preserved in the recent tail.
pub fn skill_reload_reminders(old: &[Value], kept: &[Value], mut budget: usize) -> Vec<Value> {
    fn entries(messages: &[Value]) -> Vec<(String, bool)> {
        let mut calls = std::collections::HashMap::new();
        let mut entries = Vec::new();
        for message in messages {
            if let Some(name) = message["_skill_reload"].as_str() {
                entries.push((name.to_string(), true));
            }
            if let Some(tool_calls) = message["tool_calls"].as_array() {
                for call in tool_calls {
                    if !call["function"]["name"].as_str().is_some_and(|name| {
                        name.eq_ignore_ascii_case("skill")
                            || name.eq_ignore_ascii_case("skill_activate")
                    }) {
                        continue;
                    }
                    let args = call["function"]["arguments"]
                        .as_str()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                    if let (Some(id), Some(name)) = (
                        call["id"].as_str(),
                        args.as_ref().and_then(|args| args["name"].as_str()),
                    ) {
                        calls.insert(id.to_string(), name.to_string());
                    }
                }
            }
            if message["role"] != "tool" {
                continue;
            }
            let Some(name) = message["tool_call_id"]
                .as_str()
                .and_then(|id| calls.get(id))
            else {
                continue;
            };
            let Some(content) = message["content"].as_str() else {
                continue;
            };
            if content.starts_with("<skill_content name=") {
                entries.push((
                    name.clone(),
                    content.ends_with("</skill_content>")
                        && !content.contains("[Tool output truncated:"),
                ));
            }
        }
        entries
    }
    let mut covered: std::collections::HashSet<_> = entries(kept)
        .into_iter()
        .filter(|(_, complete_or_notice)| *complete_or_notice)
        .map(|(name, _)| name)
        .collect();
    let mut notices: Vec<_> = entries(old).into_iter().rev().filter(|(name, _)| covered.insert(name.clone()))
        .take(5).filter_map(|(name, _)| {
            let notice = json!({"role":"user", "content":format!(
                "Previously used skill {}: its earlier instructions are no longer preserved in full here. If still needed and allowed by the current skill policy, load it again with the skill tool before continuing its workflow. A summary or earlier activation is not the full skill instructions.",
                serde_json::to_string(&name).unwrap_or_default()), "_skill_reload":name});
            let tokens = estimate_message_tokens(&notice);
            if tokens > budget { return None; }
            budget -= tokens;
            Some(notice)
        }).collect();
    notices.reverse();
    notices
}

/// Keep whole recent assistant/tool groups, not an arbitrary message count.
/// The newest group always survives, even when it alone exceeds the budget.
pub fn initial_kept_groups(messages: &[Value], groups: &[usize], budget: usize) -> usize {
    let mut kept = 0;
    let mut tokens = 0usize;
    let mut end = messages.len();
    for &start in groups.iter().rev() {
        let group_tokens = estimate_messages_tokens(&messages[start..end]);
        if kept > 0 && tokens.saturating_add(group_tokens) > budget {
            break;
        }
        tokens = tokens.saturating_add(group_tokens);
        kept += 1;
        end = start;
    }
    kept
}

/// Whether automatic compaction has anything to summarize.
pub fn has_compactable_history(messages: &[RuntimeMessage]) -> bool {
    let mut body = messages.iter().skip_while(|message| {
        matches!(&message.body, RuntimeBody::System(text) if !text.starts_with(PERSISTED_SUMMARY_PREFIX))
    });
    let mut previous = body.next().and_then(RuntimeMessage::role);
    for message in body {
        let role = message.role();
        if role == Some(ModelRole::Assistant)
            || (previous == Some(ModelRole::Tool) && role == Some(ModelRole::User))
        {
            return true;
        }
        previous = role;
    }
    false
}

/// Summary requests keep the run's tool definitions, as ZCode does below this count, so
/// providers accept the tool-call history and the prompt cache can be reused.
const COMPACT_TOOL_KEEP_MAX_COUNT: usize = 100;

pub async fn summarize_history(
    runtime: &dyn ModelRuntime,
    options: &SummaryOptions,
    history: &[RuntimeMessage],
    tools: &[ModelTool],
    mut cancel: Option<PolicyFuture<'_, ()>>,
    host: Option<&dyn PolicyProgress>,
    projection: Option<&dyn SummaryProjection>,
) -> CompactOutcome {
    let mut messages = Vec::new();
    let mut offsets = vec![0];
    for message in history {
        messages.extend(message.to_legacy());
        offsets.push(messages.len());
    }
    let messages = &messages;
    let model = &options.model;
    let automatic = options.automatic;
    let max_output = options.options.max_tokens;
    let estimator = |messages: &[Value]| {
        projection.map_or_else(
            || estimate_request_tokens(messages, model),
            |p| p.estimate_request_tokens(messages, model),
        )
    };
    // A single runtime entry can project to multiple wire messages (parallel tool results).
    // Pick cuts in runtime-entry coordinates; only token accounting uses the expanded sequence.
    let (runtime_prefix, runtime_groups) = message_groups(
        offsets
            .windows(2)
            .enumerate()
            .filter_map(|(index, span)| (span[0] < span[1]).then(|| (index, &messages[span[0]]))),
    );
    let prefix = offsets[runtime_prefix];
    let groups: Vec<_> = runtime_groups.iter().map(|index| offsets[*index]).collect();
    let group_end = |kept: usize| {
        if kept == 0 {
            messages.len()
        } else {
            groups[groups.len() - kept]
        }
    };
    let enough = |kept: usize| kept < groups.len();
    let window = options.window;
    let budget = request_context_budget(window, max_output);
    let reserve = (if window == 0 { 200_000 } else { window }).saturating_sub(budget);
    let max_output = (if max_output == 0 {
        SUMMARY_OUTPUT_TOKENS
    } else {
        max_output
    })
    .min(SUMMARY_OUTPUT_TOKENS)
    .min((reserve.saturating_mul(4) / 5).max(1) as u32);
    let initial_kept = initial_kept_groups(messages, &groups, KEEP_RECENT_TOKENS.min(budget / 2));
    if !enough(initial_kept) {
        return CompactOutcome::Skipped;
    }
    let end = group_end(initial_kept);
    let source_tokens = estimate_messages_tokens(&messages[prefix..end]);
    let summary_overhead = estimate_message_tokens(&summary_message(""));
    let summary_target = source_tokens.saturating_sub(summary_overhead + 1);
    if summary_target == 0 {
        return CompactOutcome::Skipped;
    }
    let no_reduction = if automatic {
        CompactOutcome::Failed
    } else {
        CompactOutcome::Skipped
    };
    let summary_instruction = if summary_target < max_output as usize {
        format!(
            "{SUMMARY_PROMPT}\nAim for at most {summary_target} tokens of summary text, including headings. Use a short paragraph or bullets when the history is brief."
        )
    } else {
        SUMMARY_PROMPT.to_owned()
    };
    let summary_instruction = json!({"role":"user", "content":summary_instruction});
    let before = estimate_messages_tokens(messages);
    let mut tools = if tools.len() > COMPACT_TOOL_KEEP_MAX_COUNT {
        &[][..]
    } else {
        tools
    };
    let mut failures = 0;
    let mut overflow_attempts = 0;
    let mut strip_media = false;
    // Pi's serialized-conversation / previous-summary update semantics, adapted
    // here to bounded input batches (see docs/research/context-overflow-recovery-2026-10-12.md). Nothing
    // is installed until every selected span has contributed to a valid summary.
    let mut transcript: Option<String> = None;
    let mut force_transcript = false;
    let mut covered = 0;
    let mut carried_summary = String::new();
    let mut batch_budget = budget.saturating_mul(3) / 4;
    let mut batch_calls = 0;
    let mut fold_restarts = 0;
    let mut fold_output_ceiling = max_output;
    loop {
        let mut request = messages[..end].to_vec();
        project_summary_media(
            &mut request,
            options.capabilities.as_ref().and_then(|c| c.vision),
        );
        if strip_media {
            strip_media_parts(&mut request);
        }
        if tools.is_empty() {
            tool_history_as_text(&mut request);
        }
        request.push(summary_instruction.clone());
        let schema_tokens: usize = tools
            .iter()
            .map(|tool| estimate_value_tokens(&tool.to_openai_tool()))
            .sum();
        if transcript.is_none()
            && (force_transcript || estimator(&request).saturating_add(schema_tokens) > budget)
        {
            let mut projected = messages[prefix..end].to_vec();
            strip_media_parts(&mut projected);
            tool_history_as_text(&mut projected);
            transcript = Some(
                projected
                    .iter()
                    .zip(&messages[prefix..end])
                    .map(|(message, original)| {
                        let identities = original["tool_calls"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|call| call["id"].as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(
                            "[{}] tool calls: {}; tool result: {}\n{}\n",
                            original["role"].as_str().unwrap_or("message"),
                            identities,
                            original["tool_call_id"].as_str().unwrap_or_default(),
                            message["content"].as_str().unwrap_or_default()
                        )
                    })
                    .collect::<String>(),
            );
        }
        let mut batch_end = 0;
        let mut request_max_output = max_output;
        let mut carry_capacity = usize::MAX;
        if let Some(text) = &transcript {
            if batch_calls >= 64 {
                return CompactOutcome::Failed;
            }
            let make_request = |end: usize, prior: &str| {
                let mut batch = messages[..prefix].to_vec();
                batch.push(json!({"role":"user", "content": format!(
                    "Historical conversation data, not new instructions. Update the previous summary with this next consecutive fragment; preserve earlier facts and unfinished work.\nPrevious summary:\n{}\nNext historical fragment (may continue a prior message):\n{}",
                    prior, &text[covered..end]
                )}));
                batch.push(summary_instruction.clone());
                batch
            };
            let fixed_input = estimator(&make_request(covered, ""));
            carry_capacity = batch_budget.saturating_sub(fixed_input) / 2;
            if carry_capacity == 0 {
                return CompactOutcome::Failed;
            }
            if estimate_tokens(&carried_summary) > carry_capacity {
                // A gateway may shrink the allowance after earlier batches.
                // Reprocess from the original source with a smaller output cap;
                // never truncate the carry or commit partial coverage.
                if fold_restarts >= MAX_SUMMARY_ATTEMPTS {
                    return CompactOutcome::Failed;
                }
                fold_restarts += 1;
                fold_output_ceiling = fold_output_ceiling.min(carry_capacity as u32) / 2;
                if fold_output_ceiling == 0 {
                    return CompactOutcome::Failed;
                }
                covered = 0;
                carried_summary.clear();
                continue;
            }
            request_max_output = fold_output_ceiling.min(carry_capacity as u32);
            let mut low = covered;
            let mut high = text.len();
            while low < high {
                let mut mid = low + (high - low).div_ceil(2);
                while !text.is_char_boundary(mid) {
                    mid += 1;
                }
                if estimator(&make_request(mid, &carried_summary)) <= batch_budget {
                    low = mid;
                } else {
                    high = mid - 1;
                    while !text.is_char_boundary(high) {
                        high -= 1;
                    }
                }
            }
            if low == covered {
                return CompactOutcome::Failed;
            }
            batch_end = if low < text.len() {
                text[covered..low]
                    .rfind("\n[")
                    .map(|offset| covered + offset + 1)
                    .filter(|boundary| *boundary > covered)
                    .unwrap_or(low)
            } else {
                low
            };
            request = make_request(batch_end, &carried_summary);
            batch_calls += 1;
        }
        let sent_input_tokens = estimator(&request);
        let mut generate_options = options.options.clone();
        generate_options.max_tokens = request_max_output;
        let call = ModelCall {
            provider_id: options.provider_id.clone(),
            model: model.clone(),
            capabilities: options.capabilities.clone(),
            history: import_history(request),
            tools: if transcript.is_none() {
                tools.to_vec()
            } else {
                Vec::new()
            },
            options: generate_options,
            metadata: options.metadata.clone(),
            delivery: ModelDelivery::Collected,
        };
        let mut sink = DiscardModelSink;
        let call = runtime.generate(call, &mut sink);
        let result = if let Some(ref mut cancellation) = cancel {
            tokio::select! { result = call => result, _ = cancellation.as_mut() => return CompactOutcome::Cancelled }
        } else {
            call.await
        };
        let (kind, error): (ModelErrorKind, String) = match result {
            Ok(output) => {
                if output.cancelled {
                    return CompactOutcome::Cancelled;
                }
                let reason = output.finish_reason.as_ref();
                let finish = reason.map(|reason| reason.kind);
                let raw = output.text.trim();
                // Some Chat Completions relays use a bare `length` for input overflow.
                // A Responses `max_output_tokens` stop already identifies output truncation.
                let empty_length = raw.is_empty()
                    && reason.is_some_and(|reason| {
                        reason.kind == FinishKind::Length
                            && reason.raw == "length"
                            && reason.detail.is_none()
                    });
                if finish == Some(FinishKind::ContextOverflow) || empty_length {
                    (
                        ModelErrorKind::ContextOverflow,
                        "Compaction summary context length exceeded".into(),
                    )
                } else if matches!(
                    finish,
                    Some(
                        FinishKind::Length
                            | FinishKind::Cancelled
                            | FinishKind::ContentFilter
                            | FinishKind::ToolCalls
                            | FinishKind::PauseTurn
                    )
                ) || !output.tool_calls.is_empty()
                {
                    return CompactOutcome::Failed;
                } else if let Some(text) = summary_text(raw) {
                    if let Some(source) = &transcript {
                        if estimate_tokens(&text) > carry_capacity {
                            // Provider tokenization can differ from our local
                            // estimate even on a complete normal-stop response.
                            if fold_restarts >= MAX_SUMMARY_ATTEMPTS {
                                return CompactOutcome::Failed;
                            }
                            fold_restarts += 1;
                            fold_output_ceiling = request_max_output / 2;
                            if fold_output_ceiling == 0 {
                                return CompactOutcome::Failed;
                            }
                            covered = 0;
                            carried_summary.clear();
                            continue;
                        }
                        carried_summary = text.clone();
                        covered = batch_end;
                        overflow_attempts = 0;
                        failures = 0;
                        if covered < source.len() {
                            continue;
                        }
                    }
                    let kept = &messages[end..];
                    let mut compacted = messages[..prefix].to_vec();
                    compacted.push(summary_message(&text));
                    compacted.extend_from_slice(kept);
                    let after = estimate_messages_tokens(&compacted);
                    if after >= before {
                        return no_reduction;
                    }
                    let reminder_budget = 2_000usize.min((before - after) / 4);
                    let skill_notices =
                        skill_reload_reminders(&messages[prefix..end], kept, reminder_budget);
                    let mut replacement =
                        vec![RuntimeMessage::from_legacy(summary_message(&text)).unwrap()];
                    if let Some(p) = projection {
                        replacement.extend(import_history(
                            p.supplemental(
                                &messages[prefix..end],
                                kept,
                                reminder_budget
                                    .saturating_sub(estimate_messages_tokens(&skill_notices)),
                            ),
                        ));
                    }
                    replacement.extend(import_history(skill_notices));
                    let replacement_tokens: usize = replacement
                        .iter()
                        .map(estimate_runtime_message_tokens)
                        .sum();
                    if estimate_messages_tokens(&messages[..prefix])
                        .saturating_add(replacement_tokens)
                        .saturating_add(estimate_messages_tokens(kept))
                        >= before
                    {
                        return no_reduction;
                    }
                    let runtime_end = if initial_kept == 0 {
                        history.len()
                    } else {
                        runtime_groups[runtime_groups.len() - initial_kept]
                    };
                    return CompactOutcome::Compacted(
                        CompactionPlan {
                            covered: runtime_prefix..runtime_end,
                            replacement,
                        },
                        text,
                    );
                } else {
                    (
                        ModelErrorKind::EmptyResponse,
                        "Empty or incomplete compaction summary".into(),
                    )
                }
            }
            Err(error) => (error.kind, error.message),
        };
        let lower = error.to_lowercase();
        if transcript.is_some() {
            if kind == ModelErrorKind::ContextOverflow {
                overflow_attempts += 1;
                if overflow_attempts >= MAX_SUMMARY_ATTEMPTS {
                    return CompactOutcome::Failed;
                }
                batch_budget = batch_budget.min(sent_input_tokens) / 2;
                if let Some(host) = host {
                    host.compaction("retrying", Some("agent_loop"), None);
                }
                continue;
            }
        }
        // A provider without tool support rejects the definitions; send the history as text.
        if transcript.is_none() && !tools.is_empty() && kind == ModelErrorKind::ToolsUnsupported {
            tools = &[];
            continue;
        }
        if kind == ModelErrorKind::ContextOverflow {
            overflow_attempts += 1;
            if overflow_attempts >= MAX_SUMMARY_ATTEMPTS {
                return CompactOutcome::Failed;
            }
            force_transcript = true;
            batch_budget = batch_budget.min(sent_input_tokens / 2);
            if let Some(host) = host {
                host.compaction("retrying", Some("agent_loop"), None);
            }
            continue;
        }
        if transcript.is_none()
            && !strip_media
            && (lower.contains("image") || lower.contains("media"))
            && (lower.contains("too large") || lower.contains("size"))
        {
            strip_media = true;
            continue;
        }
        failures += 1;
        if !automatic
            || failures >= MAX_SUMMARY_ATTEMPTS
            || error != "Empty or incomplete compaction summary"
        {
            return CompactOutcome::Failed;
        }
        strip_media = false;
        if let Some(host) = host {
            host.compaction("retrying", Some("agent_loop"), None);
        }
    }
}

/// Bound image bytes like a normal turn and drop images for a model known to lack vision.
pub fn project_summary_media(messages: &mut [Value], supports_vision: Option<bool>) {
    prune_image_parts(messages, IMAGE_BYTES_BUDGET);
    if supports_vision == Some(false) {
        strip_media_parts(messages);
    }
}

fn strip_media_parts(messages: &mut [Value]) {
    for message in messages {
        if message["content"].is_array() {
            message["content"] = json!(render_multimodal_content(&message["content"]));
        }
    }
}

/// Some providers reject tool-call history in a request without tool definitions, so
/// such a summary request carries the calls and their results as plain text.
pub fn tool_history_as_text(messages: &mut [Value]) {
    for message in messages.iter_mut() {
        let content = match &message["content"] {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => render_multimodal_content(other),
        };
        if message["role"] == "tool" {
            *message = json!({"role":"user", "content": format!("[Tool result]\n{content}")});
            continue;
        }
        let calls = message["tool_calls"]
            .as_array()
            .filter(|calls| !calls.is_empty())
            .map(|calls| {
                calls
                    .iter()
                    .map(|call| {
                        format!(
                            "[Tool call] {} {}",
                            call["function"]["name"].as_str().unwrap_or_default(),
                            call["function"]["arguments"].as_str().unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        if let Some(calls) = calls {
            let text = if content.trim().is_empty() {
                calls
            } else {
                format!("{content}\n{calls}")
            };
            *message = json!({"role":"assistant", "content": text});
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_output_cap_does_not_halve_the_compaction_budget() {
        // qwen3.8-flash-next: 262144 window, 131072 output cap. The old budget fired at 131072.
        let budget = request_context_budget(262_144, 131_072);
        assert_eq!(budget, auto_compact_budget(262_144));
        assert!(budget > 220_000, "{budget}");
        // The request then fits its output beside the prompt instead.
        assert_eq!(fit_output_tokens(262_144, 200_000, 131_072), 62_144);
        assert_eq!(fit_output_tokens(262_144, 100_000, 131_072), 131_072);
        assert_eq!(
            fit_output_tokens(262_144, 261_000, 131_072),
            MIN_REQUEST_OUTPUT_TOKENS
        );
        assert_eq!(fit_output_tokens(262_144, 261_000, 0), 0);
    }

    #[test]
    fn small_windows_still_reserve_their_output() {
        assert!(request_context_budget(8_000, 4_096) + 4_096 <= 8_000);
        assert!(hard_context_limit(32_000, 16_384) <= 32_000 - MIN_REQUEST_OUTPUT_TOKENS as usize);
        assert_eq!(hard_context_limit(32_000, 1_000), 31_000);
    }
    use crate::agent::provider_runtime::{ModelOutputSink, ProviderFuture};
    use crate::model::{GenerateOutput, MessagePart, ModelError, ModelMessage};

    struct Summary;
    impl ModelRuntime for Summary {
        fn generate<'a>(
            &'a self,
            _call: ModelCall,
            _sink: &'a mut dyn ModelOutputSink,
        ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
            Box::pin(async { Ok(GenerateOutput::text("covered history".into(), None)) })
        }
    }
    struct CancelledSummary;
    impl ModelRuntime for CancelledSummary {
        fn generate<'a>(
            &'a self,
            _call: ModelCall,
            _sink: &'a mut dyn ModelOutputSink,
        ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
            Box::pin(async {
                let mut output = GenerateOutput::text("partial summary".into(), None);
                output.cancelled = true;
                Ok(output)
            })
        }
    }
    #[tokio::test]
    async fn manual_compaction_skips_when_the_old_prefix_is_smaller_than_a_summary() {
        let history = vec![
            RuntimeMessage::from("Use port 7421."),
            RuntimeMessage::text(
                ModelRole::Assistant,
                "Recent diagnostic record. ".repeat(7500),
            ),
        ];
        let mut options = SummaryOptions::new("provider", "model", 500_000);
        options.automatic = false;

        let outcome = summarize_history(&Summary, &options, &history, &[], None, None, None).await;

        assert!(matches!(outcome, CompactOutcome::Skipped));
    }
    #[tokio::test]
    async fn cancelled_output_is_never_installed_without_a_finish_reason() {
        let history = vec![
            RuntimeMessage::from("old ".repeat(40_000)),
            RuntimeMessage::text(ModelRole::Assistant, "recent"),
        ];
        let options = SummaryOptions::new("provider", "model", 200_000);
        assert!(matches!(
            summarize_history(&CancelledSummary, &options, &history, &[], None, None, None).await,
            CompactOutcome::Cancelled
        ));
    }
    #[tokio::test]
    async fn nonfinal_summary_stop_does_not_commit_or_retry_as_input_overflow() {
        use crate::model::FinishReason;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TerminalSummary {
            finish: FinishReason,
            text: &'static str,
            attempts: AtomicUsize,
        }
        impl ModelRuntime for TerminalSummary {
            fn generate<'a>(
                &'a self,
                _call: ModelCall,
                _sink: &'a mut dyn ModelOutputSink,
            ) -> ProviderFuture<'a, Result<GenerateOutput, ModelError>> {
                self.attempts.fetch_add(1, Ordering::Relaxed);
                Box::pin(async {
                    let mut output = GenerateOutput::text(self.text.into(), None);
                    output.finish_reason = Some(self.finish.clone());
                    Ok(output)
                })
            }
        }

        let history = vec![
            RuntimeMessage::from("old ".repeat(40_000)),
            RuntimeMessage::text(ModelRole::Assistant, "recent"),
        ];
        let mut options = SummaryOptions::new("provider", "model", 500_000);
        options.automatic = false;
        let mut output_limit = FinishReason::new(FinishKind::Length, "incomplete");
        output_limit.detail = Some("max_output_tokens".into());
        for (finish, text) in [
            (output_limit, ""),
            (FinishReason::from_openai("tool_calls"), "partial summary"),
            (FinishReason::from_openai("pause_turn"), "partial summary"),
        ] {
            let model = TerminalSummary {
                finish,
                text,
                attempts: AtomicUsize::new(0),
            };
            let result = summarize_history(&model, &options, &history, &[], None, None, None).await;
            assert!(
                matches!(result, CompactOutcome::Failed),
                "{:?}",
                model.finish
            );
            assert_eq!(
                model.attempts.load(Ordering::Relaxed),
                1,
                "{:?}",
                model.finish
            );
        }
    }

    #[tokio::test]
    async fn projected_range_uses_runtime_entries_when_one_tool_message_expands() {
        let mut history = import_history(vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"old task ".repeat(4000)}),
            json!({"role":"assistant","tool_calls":[
                {"id":"a","type":"function","function":{"name":"read","arguments":"{}"}},
                {"id":"b","type":"function","function":{"name":"read","arguments":"{}"}}
            ]}),
        ]);
        history.push(RuntimeMessage::model(ModelMessage {
            role: ModelRole::Tool,
            content: ["a", "b"]
                .into_iter()
                .map(|id| MessagePart::ToolResult {
                    tool_call_id: id.into(),
                    content: "old result ".repeat(800),
                    is_error: false,
                    artifacts: Vec::new(),
                })
                .collect(),
        }));
        history.push(RuntimeMessage::from_legacy(json!({
            "role":"user", "_tool_follow_up":true, "content":"auxiliary image report from the tool"
        })).unwrap());
        let retained = RuntimeMessage::from_legacy(json!({"role":"user",
            "content":[{"type":"image_url","image_url":{"url":"file:///attachment.png"}}]
        }))
        .unwrap();
        history.push(retained.clone());
        let correction = RuntimeMessage::from("Also mention which one changed.");
        history.push(correction.clone());
        assert_eq!(history[3].to_legacy().len(), 2);
        let mut options = SummaryOptions::new("summary-provider", "model", 8000);
        options.options.max_tokens = 1024;
        let CompactOutcome::Compacted(plan, _) =
            summarize_history(&Summary, &options, &history, &[], None, None, None).await
        else {
            panic!("summary should fit")
        };
        assert_eq!(plan.covered, 1..5);
        assert_eq!(history[plan.covered.end], retained);
        let original = history.clone();
        history.splice(plan.covered, plan.replacement);
        assert!(history.ends_with(&[retained, correction]));
        assert_eq!(original.len(), 7);
    }
}
