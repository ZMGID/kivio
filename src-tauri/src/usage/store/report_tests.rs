use super::*;
use serde_json::{json, to_value};

const CLI: usize = 0;
const ANTHROPIC: usize = 1;
const OPENAI: usize = 2;
const MISSING: usize = 3;
const FAILED: usize = 4;
const EXPIRED: usize = 5;

fn local(day: u32, hour: u32, minute: u32) -> chrono::DateTime<Local> {
    Local
        .with_ymd_and_hms(2026, 11, day, hour, minute, 0)
        .unwrap()
}

fn record(id: &str, day: u32, hour: u32, minute: u32, overrides: serde_json::Value) -> UsageRecord {
    let timestamp = local(day, hour, minute).timestamp();
    let mut value = json!({
        "id": id, "createdAt": timestamp, "completedAt": timestamp, "durationMs": 8,
        "source": "chat", "operation": "plain", "providerId": "a", "providerName": "Alpha",
        "model": "model_2%", "apiFormat": "openai_chat", "status": "success",
        "usageSource": "provider_reported", "inputTokens": 1000, "outputTokens": 100,
        "cachedInputTokens": 800, "cacheCreationInputTokens": 50,
        "costUsd": 0.125, "costSource": "estimated", "conversationId": "shared",
    });
    value
        .as_object_mut()
        .unwrap()
        .extend(overrides.as_object().unwrap().clone());
    serde_json::from_value(value).unwrap()
}

// Hand-accounted contributions in the same order as the records below.
// Tokens: total, effective input, output, cache read, cache creation, reasoning.
const TOKENS: [[u64; 6]; 6] = [
    [71, 30, 41, 10, 5, 3],
    [1950, 1850, 100, 800, 50, 17],
    [1139, 1000, 100, 800, 50, 4],
    [0; 6],
    [1100, 1000, 100, 800, 50, 0],
    [1100, 1000, 100, 800, 50, 6],
];
const COST: [Option<f64>; 6] = [Some(0.375), Some(0.125), Some(0.0), None, Some(0.25), None];
const DURATION: [Option<f64>; 6] = [
    None,
    Some(8.0),
    Some(4.0),
    Some(2.0),
    Some(10.0),
    Some(16.0),
];
const SESSION: [Option<&str>; 6] = [
    Some("cli"),
    Some("shared"),
    Some("shared"),
    None,
    Some("other"),
    Some("expired"),
];

fn expected_totals(rows: &[usize]) -> UsageSummary {
    let tokens = |column: usize| rows.iter().map(|&row| TOKENS[row][column]).sum();
    let failed = rows
        .iter()
        .filter(|&&row| matches!(row, FAILED | EXPIRED))
        .count() as u64;
    let missing = rows
        .iter()
        .filter(|&&row| matches!(row, MISSING | EXPIRED))
        .count() as u64;
    let durations: Vec<_> = rows.iter().filter_map(|&row| DURATION[row]).collect();
    UsageSummary {
        session_count: rows
            .iter()
            .filter_map(|&row| SESSION[row])
            .collect::<std::collections::BTreeSet<_>>()
            .len() as u64,
        unpriced_requests: rows.iter().filter(|&&row| COST[row].is_none()).count() as u64,
        total_requests: rows.len() as u64,
        successful_requests: rows.len() as u64 - failed,
        failed_requests: failed,
        missing_usage_requests: missing,
        provider_reported_requests: rows.len() as u64 - missing,
        total_tokens: tokens(0),
        input_tokens: tokens(1),
        output_tokens: tokens(2),
        cached_input_tokens: tokens(3),
        cache_creation_input_tokens: tokens(4),
        reasoning_tokens: tokens(5),
        total_cost_usd: rows.iter().filter_map(|&row| COST[row]).sum(),
        average_duration_ms: (!durations.is_empty())
            .then(|| durations.iter().sum::<f64>() / durations.len() as f64),
    }
}

fn intersection(partition: &[usize], selected: &[usize]) -> Vec<usize> {
    partition
        .iter()
        .copied()
        .filter(|row| selected.contains(row))
        .collect()
}

struct Group {
    id: &'static str,
    provider: &'static str,
    model: Option<&'static str>,
    rows: &'static [usize],
}

// Membership and newest-first order are explicit even where names/models overlap.
const PROVIDERS: &[Group] = &[
    Group {
        id: "a",
        provider: "a",
        model: None,
        rows: &[ANTHROPIC, OPENAI, FAILED],
    },
    Group {
        id: "b",
        provider: "b",
        model: None,
        rows: &[CLI, MISSING, EXPIRED],
    },
];
const MODELS: &[Group] = &[
    Group {
        id: "a::modelX2Z",
        provider: "a",
        model: Some("modelX2Z"),
        rows: &[FAILED],
    },
    Group {
        id: "a::model_2%",
        provider: "a",
        model: Some("model_2%"),
        rows: &[ANTHROPIC, OPENAI],
    },
    Group {
        id: "b::model_2%",
        provider: "b",
        model: Some("model_2%"),
        rows: &[CLI, MISSING, EXPIRED],
    },
];

fn expected_groups(
    groups: &[Group],
    selected: &[usize],
    records: &[UsageRecord],
) -> Vec<UsageGroupStats> {
    groups
        .iter()
        .filter_map(|group| {
            let rows = intersection(group.rows, selected);
            let newest = &records[*rows.first()?];
            let totals = expected_totals(&rows);
            Some(UsageGroupStats {
                id: group.id.into(),
                label: group.model.unwrap_or(&newest.provider_name).into(),
                provider_id: Some(group.provider.into()),
                provider_name: Some(newest.provider_name.clone()),
                model: group.model.map(str::to_owned),
                last_used_at: Some(newest.created_at),
                session_count: totals.session_count,
                unpriced_requests: totals.unpriced_requests,
                request_count: totals.total_requests,
                success_count: totals.successful_requests,
                total_tokens: totals.total_tokens,
                input_tokens: totals.input_tokens,
                output_tokens: totals.output_tokens,
                cached_input_tokens: totals.cached_input_tokens,
                cache_creation_input_tokens: totals.cache_creation_input_tokens,
                cost_usd: totals.total_cost_usd,
                average_duration_ms: totals.average_duration_ms,
            })
        })
        .collect()
}

type Bucket = (&'static str, &'static str, &'static [usize]);
const HOURLY: &[Bucket] = &[
    ("2026-11-24 00", "00:00", &[MISSING]),
    ("2026-11-24 01", "01:00", &[]),
    ("2026-11-24 02", "02:00", &[CLI, ANTHROPIC, OPENAI]),
];
const DAILY: &[Bucket] = &[
    ("2026-11-16", "11/16", &[EXPIRED]),
    ("2026-11-18", "11/18", &[]),
    ("2026-11-19", "11/19", &[]),
    ("2026-11-20", "11/20", &[]),
    ("2026-11-21", "11/21", &[]),
    ("2026-11-22", "11/22", &[]),
    ("2026-11-23", "11/23", &[FAILED]),
    ("2026-11-24", "11/24", &[CLI, ANTHROPIC, OPENAI, MISSING]),
];

fn expected_bucket(bucket: &Bucket, selected: &[usize]) -> UsageTrendPoint {
    let (date, label, members) = *bucket;
    let rows = intersection(members, selected);
    let totals = expected_totals(&rows);
    let sources = PROVIDERS
        .iter()
        .filter_map(|group| {
            let members = intersection(group.rows, &rows);
            if members.is_empty() {
                return None;
            }
            let totals = expected_totals(&members);
            Some(UsageTrendSource {
                provider_id: group.provider.into(),
                requests: totals.total_requests,
                total_tokens: totals.total_tokens,
                cost_usd: totals.total_cost_usd,
            })
        })
        .collect();
    UsageTrendPoint {
        date: date.into(),
        label: label.into(),
        sources,
        requests: totals.total_requests,
        total_tokens: totals.total_tokens,
        input_tokens: totals.input_tokens,
        output_tokens: totals.output_tokens,
        cached_input_tokens: totals.cached_input_tokens,
        cache_creation_input_tokens: totals.cache_creation_input_tokens,
        cost_usd: totals.total_cost_usd,
    }
}

#[test]
fn sqlite_reports_match_explicit_accounting_and_filters() {
    let records = [
        record(
            "cli",
            24,
            2,
            7,
            json!({
                "providerId": "b", "providerName": "Beta", "source": "cli", "durationMs": 99,
                "inputTokens": 30, "outputTokens": 41, "cachedInputTokens": 10,
                "cacheCreationInputTokens": 5, "reasoningTokens": 3, "costUsd": 0.375, "conversationId": "cli",
            }),
        ),
        record(
            "anthropic",
            24,
            2,
            5,
            json!({
                "apiFormat": "anthropic_messages", "totalTokens": 1100, "reasoningTokens": 17,
            }),
        ),
        record(
            "openai",
            24,
            2,
            1,
            json!({
                "durationMs": 4, "totalTokens": 1139, "reasoningTokens": 4, "costUsd": 0.0,
            }),
        ),
        record(
            "missing",
            24,
            0,
            0,
            json!({
                "providerId": "b", "providerName": "Beta", "durationMs": 2, "usageSource": "missing",
                "inputTokens": null, "outputTokens": null, "cachedInputTokens": null,
                "cacheCreationInputTokens": null, "costUsd": null, "conversationId": null,
            }),
        ),
        record(
            "failed",
            23,
            23,
            0,
            json!({
                "providerName": "Northern", "source": "knowledge_base", "model": "modelX2Z",
                "durationMs": 10, "status": "error", "costUsd": 0.25, "conversationId": "other",
            }),
        ),
        record(
            "expired",
            16,
            12,
            0,
            json!({
                "providerId": "b", "providerName": "Beta", "source": "knowledge_base", "durationMs": 16,
                "status": "error", "usageSource": "missing", "reasoningTokens": 6,
                "costUsd": null, "conversationId": "expired",
            }),
        ),
    ];
    let dir = tempfile::tempdir().unwrap();
    let ledger = UsageLedger::default();
    for row in &records {
        ledger.append(dir.path(), row).unwrap();
    }

    let cases: &[(&str, serde_json::Value, &[usize])] = &[
        (
            "all",
            json!({"range": "all"}),
            &[CLI, ANTHROPIC, OPENAI, MISSING, FAILED, EXPIRED],
        ),
        (
            "today",
            json!({"range": "today"}),
            &[CLI, ANTHROPIC, OPENAI, MISSING],
        ),
        (
            "chat",
            json!({"source": " chat "}),
            &[ANTHROPIC, OPENAI, MISSING],
        ),
        ("missing", json!({"status": "missing_usage"}), &[MISSING]),
        ("error", json!({"status": "error"}), &[FAILED]),
        (
            "literal search",
            json!({"providerSearch": " A ", "modelSearch": "_2%"}),
            &[CLI, ANTHROPIC, OPENAI, MISSING],
        ),
        (
            "exact provider and model",
            json!({"providerSearch": " ALPHA ", "modelSearch": "_2%"}),
            &[ANTHROPIC, OPENAI],
        ),
        ("empty results", json!({"modelSearch": "absent"}), &[]),
    ];
    for (case, query, selected) in cases {
        let query: UsageStatsQuery = serde_json::from_value(query.clone()).unwrap();
        let actual = ledger
            .with_stats_reader(dir.path(), |reader| reader.stats(query, local(24, 2, 30)))
            .unwrap();
        let expected_ids: Vec<_> = selected
            .iter()
            .map(|&row| records[row].id.as_str())
            .collect();
        let actual_ids: Vec<_> = actual.logs.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(actual_ids, expected_ids, "{case}: logs");
        assert_eq!(actual.total_logs, selected.len(), "{case}: total logs");
        assert_eq!(
            to_value(&actual.summary).unwrap(),
            to_value(expected_totals(selected)).unwrap(),
            "{case}: summary"
        );

        for (name, mut groups, membership) in [
            ("providers", actual.provider_stats, PROVIDERS),
            ("models", actual.model_stats, MODELS),
        ] {
            groups.sort_by(|a, b| a.id.cmp(&b.id));
            assert_eq!(
                to_value(groups).unwrap(),
                to_value(expected_groups(membership, selected, &records)).unwrap(),
                "{case}: {name}"
            );
        }

        let expected: Vec<_> = match *case {
            "today" => HOURLY.iter().collect(),
            "all" => DAILY
                .iter()
                .filter(|(_, _, rows)| !rows.is_empty())
                .collect(),
            _ => DAILY[1..].iter().collect(),
        };
        let expected: Vec<_> = expected
            .into_iter()
            .map(|bucket| expected_bucket(bucket, selected))
            .collect();
        assert_eq!(
            to_value(actual.trend).unwrap(),
            to_value(expected).unwrap(),
            "{case}: trend"
        );
    }
}

#[test]
fn missing_usage_matches_accounting_source_independently_of_request_status() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = UsageLedger::default();
    for (id, status, source) in [
        ("reported-success", "success", "provider_reported"),
        ("reported-error", "error", "provider_reported"),
        ("missing-success", "success", "missing"),
        ("missing-error", "error", "missing"),
    ] {
        let record = record(
            id,
            24,
            2,
            1,
            json!({ "status": status, "usageSource": source }),
        );
        ledger.append(dir.path(), &record).unwrap();
    }

    for (status, expected_ids, successful, missing) in [
        ("missing_usage", ["missing-error", "missing-success"], 1, 2),
        ("error", ["missing-error", "reported-error"], 0, 1),
    ] {
        let query = UsageStatsQuery {
            range: "7d".into(),
            status: Some(status.into()),
            ..Default::default()
        };
        let report = ledger
            .with_stats_reader(dir.path(), |reader| reader.stats(query, local(24, 2, 30)))
            .unwrap();
        let mut ids: Vec<_> = report
            .logs
            .iter()
            .map(|record| record.id.as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, expected_ids, "{status}");
        assert_eq!(report.total_logs, 2, "{status}");
        assert_eq!(report.summary.total_requests, 2, "{status}");
        assert_eq!(report.summary.successful_requests, successful, "{status}");
        assert_eq!(report.summary.failed_requests, 2 - successful, "{status}");
        assert_eq!(report.summary.missing_usage_requests, missing, "{status}");
        assert_eq!(
            report.summary.provider_reported_requests,
            2 - missing,
            "{status}"
        );
    }
}

#[test]
fn effective_input_and_total_disambiguate_by_api_format() {
    let ledger = UsageLedger::default();
    for (format, total, expected_input, expected_total) in [
        ("anthropic_messages", 1100, 1850, 1950),
        ("openai_chat", 1139, 1000, 1139),
    ] {
        let dir = tempfile::tempdir().unwrap();
        // Both report 1000 input, 100 output, 800 cache reads and 50 cache writes.
        // Anthropic input excludes caches, while OpenAI input already includes them.
        let record = record(
            format,
            24,
            2,
            1,
            json!({ "apiFormat": format, "totalTokens": total }),
        );
        ledger.append(dir.path(), &record).unwrap();
        let report = ledger
            .stats(
                dir.path(),
                UsageStatsQuery {
                    range: "all".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(report.summary.input_tokens, expected_input, "{format}");
        assert_eq!(report.summary.total_tokens, expected_total, "{format}");
    }
}
