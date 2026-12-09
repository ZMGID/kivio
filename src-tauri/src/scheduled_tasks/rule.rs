//! Next-fire computation. Pure functions over unix seconds; calendar rules use
//! the machine's local time zone. A civil time deleted by a DST spring-forward
//! is skipped; the next real weekday, month-day, or leap day is returned.

use std::str::FromStr;

use chrono::{DateTime, Datelike, Duration, Local, LocalResult, NaiveTime, TimeZone};
use croner::Cron;

use super::types::{
    ScheduleRule, WebhookFilter, WebhookFilterOp, MAX_FILE_WATCH_DEBOUNCE_SECS,
    MAX_FILE_WATCH_PATTERNS, MAX_WEBHOOK_FILTERS,
};

pub const MAX_INTERVAL_MINUTES: u32 = 525_600;

pub fn validate_webhook_filter_source(raw: &str) -> Result<(), String> {
    let source = raw.trim();
    if source.is_empty() {
        return Err("请填写过滤字段（如 body.action 或 headers.x-github-event）".into());
    }
    if source == "body" {
        return Ok(());
    }
    if let Some(rest) = source.strip_prefix("body.") {
        if !rest.trim().is_empty() && !rest.split('.').any(|seg| seg.trim().is_empty()) {
            return Ok(());
        }
    } else if let Some(rest) = source.strip_prefix("headers.") {
        if !rest.trim().is_empty() {
            return Ok(());
        }
    } else if let Some(rest) = source.strip_prefix("query.") {
        if !rest.trim().is_empty() {
            return Ok(());
        }
    }
    Err(format!(
        "过滤字段「{source}」无效，请使用 body、body.<路径>、headers.<名称> 或 query.<名称>"
    ))
}

fn validate_webhook_filters(filters: &[WebhookFilter]) -> Result<(), String> {
    if filters.len() > MAX_WEBHOOK_FILTERS {
        return Err(format!("Webhook 过滤条件最多支持 {MAX_WEBHOOK_FILTERS} 条"));
    }
    for filter in filters {
        validate_webhook_filter_source(&filter.source)?;
        if matches!(
            filter.op,
            WebhookFilterOp::Contains | WebhookFilterOp::StartsWith
        ) && filter.value.is_empty()
        {
            return Err("包含或前缀匹配的过滤值不能为空".into());
        }
    }
    Ok(())
}

pub fn validate(rule: &ScheduleRule) -> Result<(), String> {
    match rule {
        ScheduleRule::Once { .. } => Ok(()),
        ScheduleRule::Webhook { filters } => validate_webhook_filters(filters),
        ScheduleRule::FileWatch {
            path,
            patterns,
            debounce_seconds,
            ..
        } => {
            if path.trim().is_empty() {
                return Err("请填写要监听的文件或目录路径".into());
            }
            if !(1..=MAX_FILE_WATCH_DEBOUNCE_SECS).contains(debounce_seconds) {
                return Err(format!(
                    "防抖等待时间须为 1 到 {MAX_FILE_WATCH_DEBOUNCE_SECS} 秒"
                ));
            }
            if patterns.len() > MAX_FILE_WATCH_PATTERNS {
                return Err(format!(
                    "文件匹配规则最多支持 {MAX_FILE_WATCH_PATTERNS} 条"
                ));
            }
            if patterns.iter().any(|p| p.trim().is_empty()) {
                return Err("文件匹配规则不能为空字符串".into());
            }
            Ok(())
        }
        ScheduleRule::Interval { minutes, .. } => {
            if (1..=MAX_INTERVAL_MINUTES).contains(minutes) {
                Ok(())
            } else {
                Err(format!("间隔须为 1 到 {MAX_INTERVAL_MINUTES} 分钟"))
            }
        }
        ScheduleRule::Daily { hour, minute } => validate_time(*hour, *minute),
        ScheduleRule::Weekly {
            weekdays,
            hour,
            minute,
        } => {
            if weekdays.is_empty() {
                return Err("每周至少选择一天".into());
            }
            if weekdays.iter().any(|day| *day > 6) {
                return Err("星期取值须为 0（周日）到 6（周六）".into());
            }
            validate_time(*hour, *minute)
        }
        ScheduleRule::Monthly { days, hour, minute } => {
            if days.is_empty() {
                return Err("每月至少选择一天".into());
            }
            if days.iter().any(|day| !(1..=31).contains(day)) {
                return Err("日期须在 1 到 31 之间".into());
            }
            validate_time(*hour, *minute)
        }
        ScheduleRule::Yearly {
            month,
            day,
            hour,
            minute,
        } => {
            if chrono::NaiveDate::from_ymd_opt(2024, u32::from(*month), u32::from(*day)).is_none() {
                return Err("日期无效".into());
            }
            validate_time(*hour, *minute)
        }
        ScheduleRule::Cron { expr } => parse_cron(expr).map(|_| ()),
    }
}

/// First fire time strictly after `after`, or None when the rule is exhausted.
pub fn next_after(rule: &ScheduleRule, after: i64) -> Result<Option<i64>, String> {
    next_after_in(rule, after, &Local)
}

fn next_after_in<Tz: TimeZone>(
    rule: &ScheduleRule,
    after: i64,
    zone: &Tz,
) -> Result<Option<i64>, String> {
    validate(rule)?;
    Ok(match rule {
        ScheduleRule::Once { at } => (*at > after).then_some(*at),
        ScheduleRule::Webhook { .. } | ScheduleRule::FileWatch { .. } => None,
        ScheduleRule::Interval { minutes, anchor_at } => {
            let step = i64::from(*minutes) * 60;
            let anchor = anchor_at.unwrap_or(after + step);
            if anchor > after {
                Some(anchor)
            } else {
                Some(anchor + ((after - anchor) / step + 1) * step)
            }
        }
        ScheduleRule::Daily { hour, minute } => {
            next_calendar(after, *hour, *minute, 8, zone, |_| true)
        }
        ScheduleRule::Weekly {
            weekdays,
            hour,
            minute,
        } => next_calendar(after, *hour, *minute, 8, zone, |date| {
            let day = date.weekday().num_days_from_sunday() as u8;
            weekdays.contains(&day)
        }),
        // Jan 31 → Mar 31 is the longest gap between two months that have a given day.
        ScheduleRule::Monthly { days, hour, minute } => {
            next_calendar(after, *hour, *minute, 64, zone, |date| {
                days.contains(&(date.day() as u8))
            })
        }
        // Feb 29 can be eight years away across a non-leap century.
        ScheduleRule::Yearly {
            month,
            day,
            hour,
            minute,
        } => next_calendar(after, *hour, *minute, 366 * 8 + 2, zone, |date| {
            date.month() == u32::from(*month) && date.day() == u32::from(*day)
        }),
        ScheduleRule::Cron { expr } => {
            let cron = parse_cron(expr)?;
            let start = in_zone(zone, after)?;
            cron.find_next_occurrence(&start, false)
                .ok()
                .map(|next| next.timestamp())
        }
    })
}

/// Up to `count` upcoming fire times after `after`.
pub fn preview(rule: &ScheduleRule, after: i64, count: usize) -> Result<Vec<i64>, String> {
    let mut times = Vec::with_capacity(count);
    let mut cursor = after;
    while times.len() < count {
        let Some(next) = next_after(rule, cursor)? else {
            break;
        };
        times.push(next);
        cursor = next;
    }
    Ok(times)
}

fn validate_time(hour: u8, minute: u8) -> Result<(), String> {
    if hour > 23 || minute > 59 {
        return Err("时间须在 00:00 到 23:59 之间".into());
    }
    Ok(())
}

fn parse_cron(expr: &str) -> Result<Cron, String> {
    let expr = expr.trim();
    if expr.split_whitespace().count() != 5 {
        return Err("Cron 表达式须为 5 段：分 时 日 月 周".into());
    }
    Cron::from_str(expr).map_err(|err| format!("Cron 表达式无效：{err}"))
}

fn in_zone<Tz: TimeZone>(zone: &Tz, timestamp: i64) -> Result<DateTime<Tz>, String> {
    zone.timestamp_opt(timestamp, 0)
        .single()
        .ok_or_else(|| "时间超出范围".to_string())
}

fn next_calendar<Tz: TimeZone>(
    after: i64,
    hour: u8,
    minute: u8,
    horizon_days: i64,
    zone: &Tz,
    day_matches: impl Fn(chrono::NaiveDate) -> bool,
) -> Option<i64> {
    let start = in_zone(zone, after).ok()?.date_naive();
    let time = NaiveTime::from_hms_opt(u32::from(hour), u32::from(minute), 0)?;
    // `horizon_days` spans the rule's longest calendar gap. A DST spring-forward
    // can delete that gap's civil time; one extra gap still reaches the next
    // real weekday, month-day, or leap day. Months without the day stay skipped.
    let mut limit = horizon_days;
    let mut crossed_gap = false;
    let mut offset = 0i64;
    while offset < limit {
        let date = start + Duration::days(offset);
        offset += 1;
        if !day_matches(date) {
            continue;
        }
        let candidate = match zone.from_local_datetime(&date.and_time(time)) {
            LocalResult::Single(value) => value,
            // Fall back repeats the civil time; keep the earlier instant.
            LocalResult::Ambiguous(earlier, _) => earlier,
            LocalResult::None => {
                if !crossed_gap {
                    crossed_gap = true;
                    limit = limit.saturating_add(horizon_days);
                }
                continue;
            }
        };
        let timestamp = candidate.timestamp();
        if timestamp > after {
            return Some(timestamp);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        Local
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .single()
            .unwrap()
            .timestamp()
    }

    #[test]
    fn once_fires_only_while_in_the_future() {
        let rule = ScheduleRule::Once { at: 1_000 };
        assert_eq!(next_after(&rule, 999).unwrap(), Some(1_000));
        assert_eq!(next_after(&rule, 1_000).unwrap(), None);
    }

    #[test]
    fn interval_stays_on_anchor_grid_after_late_wakeups() {
        let rule = ScheduleRule::Interval {
            minutes: 30,
            anchor_at: Some(10_000),
        };
        assert_eq!(next_after(&rule, 5_000).unwrap(), Some(10_000));
        assert_eq!(next_after(&rule, 10_000).unwrap(), Some(11_800));
        // Woke up 50 minutes late: next slot is on the grid, not now + 30 min.
        assert_eq!(next_after(&rule, 13_000).unwrap(), Some(13_600));
    }

    #[test]
    fn daily_rolls_to_tomorrow_once_today_passed() {
        let rule = ScheduleRule::Daily { hour: 9, minute: 0 };
        assert_eq!(
            next_after(&rule, at(2026, 3, 10, 8, 59)).unwrap(),
            Some(at(2026, 3, 10, 9, 0))
        );
        assert_eq!(
            next_after(&rule, at(2026, 3, 10, 9, 0)).unwrap(),
            Some(at(2026, 3, 11, 9, 0))
        );
    }

    #[test]
    fn weekly_picks_next_selected_weekday() {
        // 2026-03-13 is a Friday; next Monday/Wednesday slot is 2026-03-16.
        let rule = ScheduleRule::Weekly {
            weekdays: vec![1, 3],
            hour: 8,
            minute: 30,
        };
        assert_eq!(
            next_after(&rule, at(2026, 3, 13, 12, 0)).unwrap(),
            Some(at(2026, 3, 16, 8, 30))
        );
    }

    #[test]
    fn cron_uses_local_time_and_is_strictly_after() {
        let rule = ScheduleRule::Cron {
            expr: "0 9 * * 1-5".into(),
        };
        // Saturday 09:00 → Monday 09:00.
        assert_eq!(
            next_after(&rule, at(2026, 3, 14, 9, 0)).unwrap(),
            Some(at(2026, 3, 16, 9, 0))
        );
    }

    #[test]
    fn invalid_rules_are_rejected_with_reason() {
        assert!(validate(&ScheduleRule::Cron {
            expr: "* * *".into()
        })
        .is_err());
        assert!(validate(&ScheduleRule::Cron {
            expr: "0 0 9 * * *".into()
        })
        .is_err());
        assert!(validate(&ScheduleRule::Cron {
            expr: "61 * * * *".into()
        })
        .is_err());
        assert!(validate(&ScheduleRule::Weekly {
            weekdays: vec![],
            hour: 9,
            minute: 0
        })
        .is_err());
        assert!(validate(&ScheduleRule::Daily {
            hour: 24,
            minute: 0
        })
        .is_err());
        assert!(validate(&ScheduleRule::Interval {
            minutes: 0,
            anchor_at: None
        })
        .is_err());
        assert!(validate(&ScheduleRule::Monthly {
            days: vec![32],
            hour: 9,
            minute: 0
        })
        .is_err());
        assert!(validate(&ScheduleRule::Yearly {
            month: 2,
            day: 30,
            hour: 9,
            minute: 0
        })
        .is_err());
    }

    #[test]
    fn monthly_skips_months_without_the_day() {
        let rule = ScheduleRule::Monthly {
            days: vec![31],
            hour: 9,
            minute: 0,
        };
        // After Jan 31 the next 31st is March 31 (February and April have none).
        assert_eq!(
            next_after(&rule, at(2026, 1, 31, 10, 0)).unwrap(),
            Some(at(2026, 3, 31, 9, 0))
        );
    }

    #[test]
    fn yearly_leap_day_waits_for_a_leap_year() {
        let rule = ScheduleRule::Yearly {
            month: 2,
            day: 29,
            hour: 8,
            minute: 0,
        };
        assert_eq!(
            next_after(&rule, at(2026, 3, 1, 0, 0)).unwrap(),
            Some(at(2028, 2, 29, 8, 0))
        );
    }

    #[test]
    fn preview_stops_when_rule_is_exhausted() {
        let rule = ScheduleRule::Once { at: 2_000 };
        assert_eq!(preview(&rule, 0, 5).unwrap(), vec![2_000]);
    }

    fn civil<Tz: TimeZone>(zone: &Tz, y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        zone.with_ymd_and_hms(y, mo, d, h, mi, 0)
            .single()
            .unwrap_or_else(|| {
                panic!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02} is not a single civil time")
            })
            .timestamp()
    }

    #[test]
    fn weekly_sunday_0230_skips_new_york_spring_forward() {
        // 2026-03-08 02:30 does not exist in America/New_York (02:00 jumps to 03:00).
        // The next Sunday 02:30 is 2026-03-15, outside the 8-day horizon.
        use chrono_tz::America::New_York;
        let rule = ScheduleRule::Weekly {
            weekdays: vec![0],
            hour: 2,
            minute: 30,
        };
        assert_eq!(
            next_after_in(&rule, civil(&New_York, 2026, 3, 1, 2, 30), &New_York).unwrap(),
            Some(civil(&New_York, 2026, 3, 15, 2, 30))
        );
        assert_eq!(
            next_after_in(&rule, civil(&New_York, 2026, 3, 15, 2, 30), &New_York).unwrap(),
            Some(civil(&New_York, 2026, 3, 22, 2, 30))
        );
    }

    #[test]
    fn monthly_31st_0230_skips_berlin_spring_forward_and_short_months() {
        // 2024-03-31 02:30 does not exist in Europe/Berlin. February (including
        // leap day) and April have no 31st, so the next civil time is 2024-05-31.
        use chrono_tz::Europe::Berlin;
        let rule = ScheduleRule::Monthly {
            days: vec![31],
            hour: 2,
            minute: 30,
        };
        assert_eq!(
            next_after_in(&rule, civil(&Berlin, 2024, 1, 31, 2, 30), &Berlin).unwrap(),
            Some(civil(&Berlin, 2024, 5, 31, 2, 30))
        );
        assert_eq!(
            next_after_in(&rule, civil(&Berlin, 2024, 5, 31, 2, 30), &Berlin).unwrap(),
            Some(civil(&Berlin, 2024, 7, 31, 2, 30))
        );
    }

    #[test]
    fn webhook_and_file_watch_rules_validate_and_preserve_legacy_json() {
        let legacy: ScheduleRule = serde_json::from_str(r#"{"kind":"webhook"}"#).unwrap();
        assert_eq!(legacy, ScheduleRule::webhook());
        assert_eq!(
            serde_json::to_string(&legacy).unwrap(),
            r#"{"kind":"webhook"}"#
        );
        assert_eq!(next_after(&legacy, 1_000).unwrap(), None);

        let filtered = ScheduleRule::Webhook {
            filters: vec![WebhookFilter {
                source: "body.action".into(),
                op: WebhookFilterOp::Equals,
                value: "opened".into(),
            }],
        };
        assert!(validate(&filtered).is_ok());

        let bad_filter = ScheduleRule::Webhook {
            filters: vec![WebhookFilter {
                source: "invalid_root.field".into(),
                op: WebhookFilterOp::Equals,
                value: "x".into(),
            }],
        };
        assert!(validate(&bad_filter).is_err());

        let watch = ScheduleRule::FileWatch {
            path: "inbox".into(),
            patterns: vec!["*.csv".into(), "*.pdf".into()],
            debounce_seconds: 3,
            recursive: true,
        };
        assert!(validate(&watch).is_ok());
        assert_eq!(next_after(&watch, 1_000).unwrap(), None);

        assert!(validate(&ScheduleRule::FileWatch {
            path: "   ".into(),
            patterns: vec![],
            debounce_seconds: 3,
            recursive: true,
        })
        .is_err());
        assert!(validate(&ScheduleRule::FileWatch {
            path: "inbox".into(),
            patterns: vec![],
            debounce_seconds: 0,
            recursive: true,
        })
        .is_err());
    }
}
