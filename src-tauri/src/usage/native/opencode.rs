use super::*;
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;

pub(super) fn database_name(name: &str) -> bool {
    name == "opencode.db"
        || name
            .strip_prefix("opencode-")
            .and_then(|n| n.strip_suffix(".db"))
            .is_some_and(|n| {
                !n.is_empty()
                    && n.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
}

pub(super) fn history_files(roots: Vec<PathBuf>, report: &mut SourceReport) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for root in roots {
        if root.is_file() {
            files.push(root);
            continue;
        }
        match fs::read_dir(&root) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(e)
                            if database_name(&e.file_name().to_string_lossy())
                                && e.file_type().is_ok_and(|t| t.is_file()) =>
                        {
                            files.push(e.path())
                        }
                        Err(e) => report.errors.push(format!("{}: {e}", root.display())),
                        _ => {}
                    }
                }
                files.push(root.join("storage/message"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => report.errors.push(format!("{}: {e}", root.display())),
        }
    }
    files
}

type History = (Vec<UsageRecord>, usize, Vec<String>);

fn message(v: &Value, id: &str, session: &str, created: Option<i64>) -> Option<UsageRecord> {
    if v.get("role").is_some_and(|role| role != "assistant") {
        return None;
    }
    let u = &v["tokens"];
    let reasoning = count(u, "reasoning");
    let mut usage = tokens(
        count(u, "input"),
        count(u, "output").saturating_add(reasoning),
        count(&u["cache"], "read"),
        count(&u["cache"], "write"),
        false,
    );
    if usage.total_tokens == Some(0) {
        return None;
    }
    usage.reasoning_tokens = Some(reasoning);
    let model = v["model"]["id"]
        .as_str()
        .or(v["model"]["modelID"].as_str())
        .unwrap_or(string(v, "modelID"));
    let provider = v["model"]["providerID"]
        .as_str()
        .unwrap_or(string(v, "providerID"));
    let free = matches!(provider, "opencode" | "opencode-go") && model.ends_with("-free");
    record(
        "opencode",
        session,
        id,
        model,
        v["time"]["created"].as_i64().or(created)?,
        usage,
        v["cost"]
            .as_f64()
            .filter(|n| *n > 0.0 || (free && *n == 0.0)),
    )
}

pub(super) fn read_legacy(path: &Path) -> Result<History, String> {
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let Ok(v) = serde_json::from_reader::<_, Value>(BufReader::new(file)) else {
        return Ok((vec![], 1, vec![]));
    };
    let id = v["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).unwrap_or(""));
    Ok((
        message(&v, id, string(&v, "sessionID"), None)
            .into_iter()
            .collect(),
        0,
        vec![],
    ))
}

fn columns(db: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    db.prepare("SELECT name FROM pragma_table_info(?1)")?
        .query_map([table], |r| r.get(0))?
        .collect()
}

pub(super) fn read_database(path: &Path) -> rusqlite::Result<History> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let db = db.transaction()?;
    let modern = columns(&db, "session_message")?;
    let legacy = columns(&db, "message")?;
    if modern.is_empty() && legacy.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let mut forks: HashMap<String, (String, i64, i64)> = HashMap::new();
    let sessions = columns(&db, "session_v2")?;
    if modern.contains("seq")
        && modern.contains("time_created")
        && ["id", "fork_boundary", "fork_session_id", "time_created"]
            .iter()
            .all(|k| sessions.contains(*k))
    {
        let mut stmt = db.prepare("SELECT f.id,f.fork_session_id,f.time_created,MAX(m.seq)
            FROM session_v2 f JOIN session_message b ON b.session_id=f.fork_session_id
            AND b.id=json_extract(CASE WHEN json_valid(f.fork_boundary) THEN f.fork_boundary END,'$.messageID')
            JOIN session_message m ON m.session_id=f.fork_session_id AND CASE json_extract(f.fork_boundary,'$.type')
            WHEN 'through' THEN m.seq<=b.seq WHEN 'before' THEN m.seq<b.seq END
            WHERE json_valid(f.fork_boundary) GROUP BY f.id")?;
        for row in stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))? {
            let (id, fork) = row?;
            forks.insert(id, fork);
        }
    }
    let mut records = BTreeMap::new();
    let mut lineage: HashMap<(String, i64), (String, bool)> = HashMap::new();
    let mut superseded = Vec::new();
    for (table, cols) in [("message", legacy), ("session_message", modern)] {
        if cols.is_empty() {
            continue;
        }
        let time = if cols.contains("time_created") {
            "time_created"
        } else {
            "NULL"
        };
        let seq = if table == "session_message" && !forks.is_empty() {
            "seq"
        } else {
            "NULL"
        };
        let kind = if table == "session_message" {
            "AND type IN ('assistant','compaction')"
        } else {
            ""
        };
        // Keep large message bodies and tool payloads inside SQLite.
        let mut stmt = db.prepare(&format!("SELECT id,session_id,{time},{seq},json_object(
            'model',data -> '$.model','modelID',data -> '$.modelID','providerID',data -> '$.providerID',
            'time',data -> '$.time','tokens',data -> '$.tokens','cost',data -> '$.cost')
            FROM {table} WHERE CASE WHEN json_valid(data) THEN COALESCE(data ->> '$.role','assistant')='assistant' END {kind} ORDER BY rowid"))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let session: String = row.get(1)?;
            let created: Option<i64> = row.get(2)?;
            let raw: String = row.get(4)?;
            let Ok(v) = serde_json::from_str(&raw) else {
                continue;
            };
            let Some(record) = message(&v, &id, &session, created) else {
                continue;
            };
            if let (Some(seq), Some(at)) = (row.get::<_, Option<i64>>(3)?, created) {
                let mut original = &session;
                let mut seen = HashSet::new();
                while let Some((parent, fork_time, last)) = forks.get(original) {
                    if seq > *last || at >= *fork_time || !seen.insert(original) {
                        break;
                    }
                    original = parent;
                }
                let copy = *original != session;
                let key = (original.clone(), seq);
                if let Some((prior_id, prior_copy)) = lineage.get(&key) {
                    if &record.id != prior_id {
                        if copy || !*prior_copy {
                            superseded.push(record.id);
                            continue;
                        }
                        records.remove(prior_id);
                        superseded.push(prior_id.clone());
                    }
                }
                lineage.insert(key, (record.id.clone(), copy));
            }
            records
                .entry(record.id.clone())
                .and_modify(|old| merge_records(old, &record))
                .or_insert(record);
        }
    }
    Ok((records.into_values().collect(), 0, superseded))
}
