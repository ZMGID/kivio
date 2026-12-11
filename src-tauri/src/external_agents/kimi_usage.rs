//! Kimi ACP normally publishes the current context through `usage_update`.
//! When that notification is absent, its main-agent wire log contains per-request
//! `usage.record` and `context.apply_compaction` events in protocol order.
//! Shared workspaces require a native session id. Old conversations can also
//! identify their dedicated conversation directory.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

/// Limit the amount read from the tail of a long-running session.
const MAX_WIRE_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// session_index.jsonl 的读取上限（每行约 300B，8MB ≈ 2.7 万条会话）。
const MAX_INDEX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// 从 kimi wire.jsonl 读到的一轮真实用量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KimiTurnUsage {
    /// `inputOther + inputCacheRead + inputCacheCreation`。
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// 缓存命中读取部分（已计入 `input_tokens`，单独留出供上层填 `cached_input_tokens`）。
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    /// 该轮实际使用的模型 id（形如 `kimi-code/k3-256k`），可用于窗口映射。
    pub model: Option<String>,
}

/// kimi 的数据根目录：`KIMI_CODE_HOME` 优先，回落 `~/.kimi-code`。
pub fn kimi_home() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("KIMI_CODE_HOME") {
        let dir = dir.trim();
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    directories::BaseDirs::new().map(|base| base.home_dir().join(".kimi-code"))
}

pub(super) enum WireMeasurement {
    Request(KimiTurnUsage),
    Compacted {
        before: Option<u64>,
        after: Option<u64>,
    },
}

impl WireMeasurement {
    pub(super) fn context_tokens(&self) -> Option<u64> {
        match self {
            Self::Request(usage) => Some(usage.input_tokens.saturating_add(usage.output_tokens)),
            Self::Compacted { after, .. } => *after,
        }
    }
}

pub(super) fn latest_measurement(
    work_dir: &Path,
    session: Option<&str>,
) -> Option<WireMeasurement> {
    read_measurement(&kimi_home()?, work_dir, session, None)
}

fn read_measurement(
    home: &Path,
    work_dir: &Path,
    session: Option<&str>,
    since_ms: Option<i64>,
) -> Option<WireMeasurement> {
    let mut candidates = wire_paths_for_work_dir(home, work_dir, session);
    candidates.sort_by(|a, b| b.1.cmp(&a.1));
    candidates
        .into_iter()
        .find_map(|(path, _)| last_measurement_in_wire(&path, since_ms))
}

pub(super) async fn wire_offsets(cwd: PathBuf) -> HashMap<PathBuf, u64> {
    tokio::task::spawn_blocking(move || {
        let Some(home) = kimi_home() else {
            return HashMap::new();
        };
        wire_paths_for_work_dir(&home, &cwd, None)
            .into_iter()
            .filter_map(|(path, _)| {
                let length = std::fs::metadata(&path).ok()?.len();
                Some((path, length))
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// Inspect the current native session even if ACP already published context usage.
pub(super) async fn completed_turn(
    app: tauri::AppHandle,
    conversation_id: String,
    cwd: PathBuf,
    offsets: HashMap<PathBuf, u64>,
    usage_since_ms: Option<i64>,
) -> Result<Option<super::types::UnifiedAgentEvent>, String> {
    tokio::task::spawn_blocking(move || {
        let Some((home, id)) = kimi_home().zip(super::session::bound_native_session_id(
            &app,
            &conversation_id,
        )) else {
            return Ok(None);
        };
        let Some(path) = wait_for_wire_turn(&home, &cwd, &id, &offsets)? else {
            return Ok(None);
        };
        let Some(reading) =
            usage_since_ms.and_then(|since| last_measurement_in_wire(&path, Some(since)))
        else {
            return Ok(None);
        };
        Ok(Some(match reading {
            WireMeasurement::Compacted { before, after } => {
                super::types::UnifiedAgentEvent::CliCompacted {
                    trigger: "auto".into(),
                    pre_tokens: before,
                    post_tokens: after,
                    dropped_tokens: None,
                    duration_ms: None,
                }
            }
            WireMeasurement::Request(_) => super::types::UnifiedAgentEvent::Usage {
                usage: crate::chat::model::ModelUsage {
                    context_tokens: reading.context_tokens(),
                    ..Default::default()
                },
            },
        }))
    })
    .await
    .unwrap_or(Ok(None))
}

fn wait_for_wire_turn(
    home: &Path,
    cwd: &Path,
    session: &str,
    offsets: &HashMap<PathBuf, u64>,
) -> Result<Option<PathBuf>, String> {
    let mut path = None;
    for attempt in 0..=20 {
        if path.is_none() {
            path = wire_paths_for_work_dir(home, cwd, Some(session))
                .into_iter()
                .max_by_key(|(_, modified)| *modified)
                .map(|(path, _)| path);
        }
        if let Some(wire) = path.as_ref() {
            if let Some(outcome) = turn_end_in_wire(wire, offsets.get(wire).copied().unwrap_or(0)) {
                outcome?;
                break;
            }
        }
        if attempt < 20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    Ok(path)
}

fn turn_end_in_wire(path: &Path, offset: u64) -> Option<Result<(), String>> {
    let tail = wire_tail(path, offset)?;
    let record = tail
        .split(|byte| *byte == b'\n')
        .rev()
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|record| record["type"] == "turn.ended" && record["agentId"] == "main")?;
    if record["reason"] != "failed" {
        return Some(Ok(()));
    }
    let error = &record["error"];
    let code = error["code"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| error["code"].as_i64().map(|code| code.to_string()));
    let message = error["message"]
        .as_str()
        .filter(|text| !text.trim().is_empty());
    let detail = code
        .as_deref()
        .into_iter()
        .chain(message)
        .collect::<Vec<_>>()
        .join(": ");
    Some(Err(super::spawn::redact_stderr_secrets(&format!(
        "Kimi 请求失败: {detail}"
    ))))
}

/// 扫 `session_index.jsonl`，返回 workDir 匹配的会话的 `(wire.jsonl 路径, mtime)`。
/// 只保留 wire.jsonl 真实存在的候选；空壳判定留给 `last_turn_usage_in_wire`（读到内容才知道）。
fn wire_paths_for_work_dir(
    home: &Path,
    work_dir: &Path,
    session: Option<&str>,
) -> Vec<(PathBuf, SystemTime)> {
    let index = match read_capped(&home.join("session_index.jsonl"), MAX_INDEX_FILE_BYTES) {
        Some(text) => text,
        None => return Vec::new(),
    };
    let mut out = Vec::new();
    for line in index.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // 单行坏 JSON 只跳过，不放弃整个索引（对齐流式 reader 的既有约定）。
        let entry: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let entry_work_dir = entry.get("workDir").and_then(|v| v.as_str()).unwrap_or("");
        if entry_work_dir.is_empty() || Path::new(entry_work_dir) != work_dir {
            continue;
        }
        if session.is_some_and(|id| entry.get("sessionId").and_then(Value::as_str) != Some(id)) {
            continue;
        }
        let session_dir = match entry.get("sessionDir").and_then(|v| v.as_str()) {
            Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir),
            _ => continue,
        };
        let wire = session_dir.join("agents").join("main").join("wire.jsonl");
        let mtime = match std::fs::metadata(&wire).and_then(|meta| meta.modified()) {
            Ok(mtime) => mtime,
            Err(_) => continue,
        };
        out.push((wire, mtime));
    }
    out
}

fn wire_tail(path: &Path, offset: u64) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let offset = offset.max(length.saturating_sub(MAX_WIRE_FILE_BYTES));
    if offset > length {
        return None;
    }
    let start = offset.saturating_sub(1);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.take(length - start).read_to_end(&mut tail).ok()?;
    if offset > 0 {
        // If the offset lands inside a record, only inspect complete subsequent lines.
        let first_complete = tail
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(tail.len(), |index| index + 1);
        tail.drain(..first_complete);
    }
    Some(tail)
}

fn last_measurement_in_wire(path: &Path, since_ms: Option<i64>) -> Option<WireMeasurement> {
    let tail = wire_tail(path, 0)?;
    let lines = tail.split(|byte| *byte == b'\n');
    lines.rev().find_map(|line| {
        let record: Value = serde_json::from_slice(line).ok()?;
        if let Some(since) = since_ms {
            if record.get("time")?.as_i64()? < since {
                return None;
            }
        }
        match record.get("type")?.as_str()? {
            "context.apply_compaction" => {
                return Some(WireMeasurement::Compacted {
                    before: record.get("tokensBefore").and_then(Value::as_u64),
                    after: record.get("tokensAfter").and_then(Value::as_u64),
                })
            }
            "usage.record" if record.get("usageScope")?.as_str()? == "turn" => {}
            _ => return None,
        }
        let usage = record.get("usage")?;
        let field = |key: &str| usage.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
        let cache_read = field("inputCacheRead");
        let cache_creation = field("inputCacheCreation");
        let input = field("inputOther")
            .saturating_add(cache_read)
            .saturating_add(cache_creation);
        let output = field("output");
        if input == 0 && output == 0 {
            return None;
        }
        Some(WireMeasurement::Request(KimiTurnUsage {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_creation_tokens: cache_creation,
            model: record
                .get("model")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
        }))
    })
}

/// 带大小上限的只读读取。文件不存在 / 超限 / 非 UTF-8 一律 `None`。
fn read_capped(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

#[cfg(test)]
fn latest_turn_usage_in(home: &Path, work_dir: &Path) -> Option<KimiTurnUsage> {
    match read_measurement(home, work_dir, None, None)? {
        WireMeasurement::Request(usage) => Some(usage),
        WireMeasurement::Compacted { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempHome(PathBuf);

    impl TempHome {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "kivio-kimi-usage-{tag}-{}-{:?}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        /// 造一个会话：写 index 行 + wire.jsonl 内容，返回 wire 路径。
        fn add_session(&self, session_id: &str, work_dir: &str, wire_lines: &str) -> PathBuf {
            let session_dir = self.0.join("sessions").join(session_id);
            let agent_dir = session_dir.join("agents").join("main");
            fs::create_dir_all(&agent_dir).unwrap();
            let wire = agent_dir.join("wire.jsonl");
            fs::write(&wire, wire_lines).unwrap();
            let mut index =
                fs::read_to_string(self.0.join("session_index.jsonl")).unwrap_or_default();
            index.push_str(&format!(
                "{}\n",
                serde_json::json!({
                    "sessionId": session_id,
                    "sessionDir": session_dir.to_string_lossy(),
                    "workDir": work_dir,
                })
            ));
            fs::write(self.0.join("session_index.jsonl"), index).unwrap();
            wire
        }
    }

    /// 显式设定 wire.jsonl 的 mtime，让「按 mtime 取最新」的分支可确定性地测。
    fn set_mtime(path: &Path, at: SystemTime) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// 本机实测样本（`conv_2c0108ea.../agents/main/wire.jsonl` 末条，2026-07-26）。
    const REAL_RECORD: &str = r#"{"type":"usage.record","model":"kimi-code/k3-256k","usage":{"inputOther":565,"output":228,"inputCacheRead":23040,"inputCacheCreation":0},"usageScope":"turn","time":1784987956825}"#;

    #[test]
    fn batch_a_wire_failure_uses_only_the_new_main_agent_turn_end() {
        use std::io::Write;
        let mut wire = tempfile::NamedTempFile::new().unwrap();
        writeln!(
            wire,
            "{}",
            serde_json::json!({
                "type":"turn.ended", "agentId":"main", "reason":"failed",
                "error":{"code":"old_failure","message":"previous turn"},
            })
        )
        .unwrap();
        let offset = wire.as_file().metadata().unwrap().len();
        writeln!(
            wire,
            "{}",
            serde_json::json!({
                "type":"turn.ended", "agentId":"worker", "reason":"failed",
                "error":{"message":"worker failed"},
            })
        )
        .unwrap();
        assert!(turn_end_in_wire(wire.path(), offset).is_none());
        writeln!(
            wire,
            "{}",
            serde_json::json!({
                "type":"turn.ended", "agentId":"main", "reason":"failed",
                "error":{"code":"provider.quota", "message":"Budget exhausted"},
            })
        )
        .unwrap();
        writeln!(
            wire,
            "{}",
            serde_json::json!({
                "type":"usage.record", "usageScope":"turn", "usage":{"inputOther":42},
            })
        )
        .unwrap();
        assert!(turn_end_in_wire(wire.path(), offset)
            .unwrap()
            .unwrap_err()
            .contains("provider.quota: Budget exhausted"));
        writeln!(
            wire,
            "{}",
            serde_json::json!({
                "type":"turn.ended", "agentId":"main", "reason":"completed",
            })
        )
        .unwrap();
        assert_eq!(turn_end_in_wire(wire.path(), offset), Some(Ok(())));
    }

    #[test]
    fn completed_turn_waits_for_a_delayed_wire_failure() {
        use std::io::Write;
        let home = TempHome::new("delayed-turn");
        let cwd = Path::new("/tmp/delayed-kimi-turn");
        let wire = home.add_session("bound", cwd.to_str().unwrap(), "");
        let writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&wire)
            .unwrap();
        std::thread::scope(|scope| {
            let append = scope.spawn(move || {
                let mut writer = writer;
                std::thread::sleep(std::time::Duration::from_millis(75));
                writeln!(writer, r#"{{"type":"turn.ended","agentId":"main","reason":"failed","error":{{"code":"provider.rate_limit","message":"try again"}}}}"#).unwrap();
            });
            let result = wait_for_wire_turn(home.path(), cwd, "bound", &HashMap::new());
            append.join().unwrap();
            assert_eq!(
                result.unwrap_err(),
                "Kimi 请求失败: provider.rate_limit: try again"
            );
        });
    }

    #[test]
    fn bound_turn_ignores_other_sessions_and_usage_predating_the_prompt() {
        let home = TempHome::new("bound-turn");
        let cwd = "/tmp/shared-kimi-project";
        home.add_session("current", cwd, REAL_RECORD);
        home.add_session(
            "other",
            cwd,
            &REAL_RECORD.replace("1784987956825", "1784987956835"),
        );
        let read = |at| read_measurement(home.path(), Path::new(cwd), Some("current"), Some(at));
        assert!(read(1784987956826).is_none());
        assert_eq!(read(1784987956825).unwrap().context_tokens(), Some(23833));
        let wire = home.add_session("current", cwd, &format!("{REAL_RECORD}\n{{\"type\":\"context.apply_compaction\",\"tokensAfter\":4000,\"time\":1784987956826}}"));
        assert_eq!(read(1784987956825).unwrap().context_tokens(), Some(4000));
        fs::write(
            wire,
            format!(
                "{REAL_RECORD}\n{{\"type\":\"context.apply_compaction\",\"time\":1784987956826}}"
            ),
        )
        .unwrap();
        assert_eq!(read(1784987956825).unwrap().context_tokens(), None);
    }

    #[test]
    fn reads_latest_turn_usage_including_cache() {
        let home = TempHome::new("basic");
        let work_dir = "/tmp/kivio-ws/conv-1";
        home.add_session("session-a", work_dir, &format!("{REAL_RECORD}\n"));

        let usage = latest_turn_usage_in(home.path(), Path::new(work_dir)).expect("usage");
        // 565 + 23040 + 0 —— cache 占 97.6%，漏掉就是漏一个数量级。
        assert_eq!(usage.input_tokens, 23_605);
        assert!(usage.input_tokens > 40 * 565, "cache 必须计入 input");
        assert_eq!(usage.output_tokens, 228);
        assert_eq!(usage.cache_read_tokens, 23_040);
        assert_eq!(usage.model.as_deref(), Some("kimi-code/k3-256k"));
    }

    #[test]
    fn takes_last_record_not_first() {
        let home = TempHome::new("last");
        let work_dir = "/tmp/kivio-ws/conv-2";
        let early = r#"{"type":"usage.record","model":"kimi-code/k3","usage":{"inputOther":10,"output":1,"inputCacheRead":0,"inputCacheCreation":0},"usageScope":"turn","time":1}"#;
        home.add_session("session-a", work_dir, &format!("{early}\n{REAL_RECORD}\n"));

        let usage = latest_turn_usage_in(home.path(), Path::new(work_dir)).expect("usage");
        assert_eq!(usage.input_tokens, 23_605);
    }

    #[test]
    fn skips_empty_shell_sessions_from_slash_probing() {
        let home = TempHome::new("shell");
        let work_dir = "/tmp/kivio-ws/conv-3";
        let real_wire = home.add_session("session-real", work_dir, &format!("{REAL_RECORD}\n"));
        // 斜杠探测残渣：有 wire.jsonl，但没有任何 usage.record。必须被跳过。
        let shell_wire = home.add_session(
            "session-shell",
            work_dir,
            "{\"type\":\"session.start\"}\n{\"type\":\"config\"}\n",
        );
        // 让空壳更"新"，确保跳过靠的是内容判据而不是碰巧的排序。
        set_mtime(
            &shell_wire,
            SystemTime::now() + std::time::Duration::from_secs(60),
        );
        set_mtime(
            &real_wire,
            SystemTime::now() - std::time::Duration::from_secs(60),
        );

        let usage = latest_turn_usage_in(home.path(), Path::new(work_dir)).expect("usage");
        assert_eq!(usage.input_tokens, 23_605);
    }

    #[test]
    fn newest_session_with_usage_wins() {
        let home = TempHome::new("newest");
        let work_dir = "/tmp/kivio-ws/conv-7";
        let old_record = r#"{"type":"usage.record","model":"kimi-code/k3","usage":{"inputOther":100,"output":2,"inputCacheRead":0,"inputCacheCreation":0},"usageScope":"turn","time":1}"#;
        let old_wire = home.add_session("session-old", work_dir, &format!("{old_record}\n"));
        let new_wire = home.add_session("session-new", work_dir, &format!("{REAL_RECORD}\n"));
        set_mtime(
            &old_wire,
            SystemTime::now() - std::time::Duration::from_secs(600),
        );
        set_mtime(&new_wire, SystemTime::now());

        let usage = latest_turn_usage_in(home.path(), Path::new(work_dir)).expect("usage");
        assert_eq!(usage.input_tokens, 23_605);
    }

    #[test]
    fn ignores_non_turn_scope_records() {
        let home = TempHome::new("scope");
        let work_dir = "/tmp/kivio-ws/conv-4";
        let session_scope = r#"{"type":"usage.record","model":"kimi-code/k3","usage":{"inputOther":999,"output":9,"inputCacheRead":0,"inputCacheCreation":0},"usageScope":"session","time":9}"#;
        home.add_session("session-a", work_dir, &format!("{session_scope}\n"));
        assert!(latest_turn_usage_in(home.path(), Path::new(work_dir)).is_none());
    }

    #[test]
    fn other_work_dirs_are_not_matched() {
        let home = TempHome::new("workdir");
        home.add_session(
            "session-a",
            "/tmp/kivio-ws/conv-other",
            &format!("{REAL_RECORD}\n"),
        );
        assert!(latest_turn_usage_in(home.path(), Path::new("/tmp/kivio-ws/conv-mine")).is_none());
    }

    #[test]
    fn missing_index_or_corrupt_json_yields_none_without_panic() {
        let home = TempHome::new("corrupt");
        // index 不存在。
        assert!(latest_turn_usage_in(home.path(), Path::new("/tmp/x")).is_none());

        let work_dir = "/tmp/kivio-ws/conv-5";
        home.add_session("session-a", work_dir, "not json at all\n{broken\n");
        // 坏 wire 行被跳过 → 该会话视为无用量。
        assert!(latest_turn_usage_in(home.path(), Path::new(work_dir)).is_none());

        // 坏 index 行不该拖垮后面的好行。
        let index_path = home.path().join("session_index.jsonl");
        let good = std::fs::read_to_string(&index_path).unwrap();
        std::fs::write(&index_path, format!("{{not json\n{good}")).unwrap();
        home.add_session("session-b", work_dir, &format!("{REAL_RECORD}\n"));
        let usage = latest_turn_usage_in(home.path(), Path::new(work_dir)).expect("usage");
        assert_eq!(usage.input_tokens, 23_605);
    }

    #[test]
    fn reads_the_latest_measurement_from_a_large_wire_log() {
        let home = TempHome::new("cap");
        let work_dir = "/tmp/kivio-ws/conv-6";
        let wire = home.add_session("session-a", work_dir, &format!("{REAL_RECORD}\n"));
        let mut file = fs::File::create(&wire).unwrap();
        file.set_len(MAX_WIRE_FILE_BYTES + 100).unwrap();
        file.seek(SeekFrom::End(0)).unwrap();
        use std::io::Write;
        writeln!(file, "\n{REAL_RECORD}").unwrap();
        assert_eq!(
            last_measurement_in_wire(&wire, None)
                .unwrap()
                .context_tokens(),
            Some(23833)
        );
    }

    #[test]
    fn kimi_home_prefers_env_override() {
        let original = std::env::var("KIMI_CODE_HOME").ok();
        std::env::set_var("KIMI_CODE_HOME", "/tmp/custom-kimi-home");
        assert_eq!(kimi_home(), Some(PathBuf::from("/tmp/custom-kimi-home")));
        match original {
            Some(value) => std::env::set_var("KIMI_CODE_HOME", value),
            None => std::env::remove_var("KIMI_CODE_HOME"),
        }
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    /// Live read against the real `~/.kimi-code` on this machine.
    ///
    /// 单测用的是临时目录里手工造的 index + wire；这条跑真实 kimi 数据，证明
    /// workDir 关联、空壳会话跳过、cache 求和在真数据上都成立。
    /// 断言宽松（本机可能没跑过 kimi），但会打印全部命中供人工对照
    /// `research/cli-wire-facts.md` 里记录的样本（23605 / 67728）。
    #[test]
    #[ignore = "reads the real ~/.kimi-code on this machine"]
    fn live_reads_real_kimi_home() {
        let home = kimi_home().expect("kimi home");
        eprintln!("kimi home: {}", home.display());
        let index = home.join("session_index.jsonl");
        let raw = std::fs::read_to_string(&index).expect("session_index.jsonl");

        let mut work_dirs: Vec<String> = raw
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| {
                v.get("workDir")
                    .and_then(|w| w.as_str())
                    .map(str::to_string)
            })
            .collect();
        work_dirs.sort();
        work_dirs.dedup();
        eprintln!("distinct workDirs: {}", work_dirs.len());

        let mut hits = 0usize;
        for wd in &work_dirs {
            let started = std::time::Instant::now();
            let found = latest_turn_usage_in(&home, Path::new(wd));
            let elapsed = started.elapsed();
            match found {
                Some(u) => {
                    hits += 1;
                    eprintln!(
                        "  HIT  {:>7}ms input={} output={} :: {}",
                        elapsed.as_millis(),
                        u.input_tokens,
                        u.output_tokens,
                        wd
                    );
                    // cache 必须计入：真实 kimi 会话的 inputCacheRead 通常占绝大头。
                    assert!(
                        u.input_tokens > 0,
                        "input must be positive when a turn exists"
                    );
                }
                None => eprintln!("  miss {:>7}ms :: {}", elapsed.as_millis(), wd),
            }
        }
        eprintln!("resolved {hits}/{} workDirs", work_dirs.len());
    }
}
