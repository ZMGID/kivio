mod models;
mod wire;

use super::*;
use prost::Message;
use rusqlite::{Connection, OpenFlags};
use std::collections::{BTreeSet, HashMap};
use std::sync::{LazyLock, Mutex};
use wire::{GenerationRow, Retry, Step, Timestamp, Trajectory, Usage};

struct Entry {
    idx: i64,
    step: bool,
    model_id: u32,
    model: String,
    at: Option<i64>,
    usage: Option<Usage>,
    retries: Vec<Retry>,
}

struct History {
    session: String,
    fallback_time: (u8, i64),
    entries: Vec<Entry>,
}

fn millis(timestamp: Option<Timestamp>) -> Option<i64> {
    let t = timestamp?;
    if t.seconds <= 0 || !(0..1_000_000_000).contains(&t.nanos) {
        return None;
    }
    t.seconds
        .checked_mul(1000)?
        .checked_add(i64::from(t.nanos) / 1_000_000)
}

fn read(path: &Path) -> Result<Option<History>, Box<dyn std::error::Error>> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = db.transaction()?;
    let tables = tx
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<HashSet<String>>>()?;
    if !tables.contains("steps") && !tables.contains("gen_metadata") {
        return Ok(None);
    }

    let mut entries = Vec::new();
    for (table, query) in [
        ("gen_metadata", "SELECT idx,data FROM gen_metadata"),
        (
            "steps",
            "SELECT idx,metadata FROM steps WHERE metadata IS NOT NULL",
        ),
    ] {
        if !tables.contains(table) {
            continue;
        }
        let mut stmt = tx.prepare(query)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let idx = row.get(0)?;
            let bytes = row.get_ref(1)?.as_blob()?;
            let mut entry = if table == "steps" {
                let s = Step::decode(bytes)?;
                let model = s.model.unwrap_or_default();
                Entry {
                    idx,
                    step: true,
                    model_id: model.id,
                    model: models::name(&model.display, &model.route),
                    at: millis(s.end).or_else(|| millis(s.start)),
                    usage: s.usage,
                    retries: s.retries,
                }
            } else {
                let g = GenerationRow::decode(bytes)?
                    .generation
                    .ok_or("Missing generation metadata")?;
                Entry {
                    idx,
                    step: false,
                    model_id: g.model_id,
                    model: models::name(&g.display, &g.route),
                    at: millis(g.timing.and_then(|t| t.time)),
                    usage: g.usage,
                    retries: g.retries,
                }
            };
            if entry.model_id == 0 {
                entry.model_id = entry.usage.as_ref().map_or(0, |u| u.model_id);
            }
            entries.push(entry);
        }
    }
    // A step may identify the actual effort variant while the generation names the base model.
    entries.sort_by_key(|entry| (!entry.step, entry.idx));
    let mut trajectory_time = None;
    if tables.contains("trajectory_metadata_blob") {
        let mut stmt = tx.prepare("SELECT data FROM trajectory_metadata_blob")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            trajectory_time = millis(Trajectory::decode(row.get_ref(0)?.as_blob()?)?.time);
            if trajectory_time.is_some() {
                break;
            }
        }
    }
    tx.commit()?;
    let fallback_time = match trajectory_time {
        Some(at) => (1, at),
        None => (
            0,
            chrono::DateTime::<chrono::Utc>::from(fs::metadata(path)?.modified()?)
                .timestamp_millis(),
        ),
    };
    Ok(Some(History {
        session: path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("Invalid Antigravity database name")?
            .into(),
        fallback_time,
        entries,
    }))
}

struct Request {
    keys: BTreeSet<String>,
    model: (u8, String),
    time: (u8, i64),
    session: String,
    // Uncached input, output, cache read, cache write, reasoning (included in output).
    counts: [u64; 5],
}

impl Request {
    fn merge(&mut self, other: Self) {
        self.keys.extend(other.keys);
        if other.model.0 > self.model.0 {
            self.model = other.model;
        }
        if other.time.0 > self.time.0 || (other.time.0 == self.time.0 && other.time.1 < self.time.1)
        {
            self.time = other.time;
        }
        for (a, b) in self.counts.iter_mut().zip(other.counts) {
            *a = (*a).max(b);
        }
    }
}

fn aggregate<'a>(
    histories: impl Iterator<Item = &'a History> + Clone,
) -> Vec<(UsageRecord, Vec<String>)> {
    // A numeric model is reusable only when all explicit names for it agree.
    let mut learned: HashMap<u32, Option<String>> = HashMap::new();
    for e in histories.clone().flat_map(|h| &h.entries) {
        if e.model_id != 0 && models::concrete(&e.model) {
            let name = learned
                .entry(e.model_id)
                .or_insert_with(|| Some(e.model.clone()));
            if name.as_deref().map(pricing::antigravity_rate_model)
                != Some(pricing::antigravity_rate_model(&e.model))
            {
                *name = None;
            }
        }
    }
    let mut aliases = HashMap::<String, usize>::new();
    let mut groups = BTreeMap::<usize, Request>::new();
    let mut next_id = 0;
    for h in histories {
        let generations: HashMap<_, _> = h
            .entries
            .iter()
            .filter(|e| !e.step)
            .map(|e| (e.idx, e))
            .collect();
        for e in &h.entries {
            let attempts =
                std::iter::once(e.usage.as_ref()).chain(e.retries.iter().map(|r| r.usage.as_ref()));
            for (attempt, usage) in attempts.enumerate() {
                let Some(u) = usage else { continue };
                let output = u.output.max(u.reasoning.saturating_add(u.text_output));
                let counts = [u.input, output, u.read, u.write, u.reasoning];
                if counts.iter().all(|v| *v == 0) {
                    continue;
                }
                let id = if u.model_id == 0 {
                    e.model_id
                } else {
                    u.model_id
                };
                let explicit = std::iter::once(e)
                    .chain(generations.get(&e.idx).copied())
                    .find(|m| (id == 0 || m.model_id == id) && !m.model.is_empty())
                    .map_or("", |m| m.model.as_str());
                let mut keys: BTreeSet<_> = [(11, &u.response), (12, &u.trace), (7, &u.request)]
                    .into_iter()
                    .filter(|(_, s)| !s.trim().is_empty())
                    .map(|(tag, s)| format!("{tag}:{}", s.trim()))
                    .collect();
                // This position also links an initially anonymous attempt when its
                // request identifiers arrive in a later SQLite commit.
                keys.insert(format!(
                    "row:{}:{}:{}:{attempt}",
                    h.session,
                    if e.step { "step" } else { "generation" },
                    e.idx
                ));
                let existing: BTreeSet<_> = keys
                    .iter()
                    .filter_map(|k| aliases.get(k).copied())
                    .collect();
                let owner = existing.first().copied().unwrap_or(next_id);
                let (quality, model) = models::resolve(id, explicit, learned.get(&id));
                let mut request = Request {
                    keys,
                    model: (quality * 2 + u8::from(e.step && explicit == e.model), model),
                    time: e.at.map(|t| (2, t)).unwrap_or(h.fallback_time),
                    session: h.session.clone(),
                    counts,
                };
                for group in existing.into_iter().rev() {
                    let mut prior = groups
                        .remove(&group)
                        .expect("request alias points to an active group");
                    prior.merge(request);
                    request = prior;
                }
                for key in &request.keys {
                    aliases.insert(key.clone(), owner);
                }
                groups.insert(owner, request);
                next_id += 1;
            }
        }
    }
    let mut records = Vec::new();
    for req in groups.into_values() {
        let mut keys = req.keys.into_iter();
        let key = keys.next().expect("request has an identity");
        let [input, output, read, write, reasoning] = req.counts;
        let mut usage = tokens(input, output, read, write, false);
        usage.reasoning_tokens = Some(reasoning);
        if let Some(r) = record(
            "antigravity",
            &req.session,
            &key,
            &req.model.1,
            req.time.1,
            usage,
            None,
        ) {
            let aliases = std::iter::once(r.id.clone())
                .chain(keys.map(|k| identity(&["antigravity", &k])))
                .collect();
            records.push((r, aliases));
        }
    }
    records
}

pub(super) fn sync(
    db: &mut Connection,
    databases: BTreeMap<PathBuf, String>,
    report: &mut SourceReport,
) -> Result<(), String> {
    // Names and request aliases can be completed by a different profile or backup.
    // Cache only decoded accounting metadata, and commit the combined view in one transaction.
    static CACHE: LazyLock<Mutex<BTreeMap<PathBuf, (String, Option<History>)>>> =
        LazyLock::new(Default::default);
    const KEY: &str = "antigravity:conversations";
    let mut cache = CACHE.lock().map_err(|_| "Antigravity scan lock poisoned")?;
    cache.retain(|p, _| databases.contains_key(p));
    if databases.is_empty() {
        return Ok(());
    }
    let mut hash = Sha256::new();
    for (path, stamp) in &databases {
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update([0]);
        hash.update(stamp.as_bytes());
        hash.update([0]);
    }
    let stamp = format!("v2:{:x}", hash.finalize());
    if store::cli_file_unchanged(db, KEY, &stamp)? {
        return Ok(());
    }
    for (path, fingerprint) in databases {
        if cache.get(&path).is_some_and(|(old, _)| old == &fingerprint) {
            continue;
        }
        match read(&path) {
            Ok(history) => {
                cache.insert(path, (fingerprint, history));
            }
            Err(error) => {
                cache.remove(&path);
                report.errors.push(format!("{}: {error}", path.display()));
            }
        }
    }
    let records = aggregate(cache.values().filter_map(|(_, h)| h.as_ref()));
    report.records += records.len();
    // A locked or malformed database is retried even if its timestamp does not change.
    let stamp = if report.errors.is_empty() {
        &stamp
    } else {
        "partial"
    };
    store::save_antigravity(db, KEY, stamp, records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_aliases_merge_and_retries_keep_their_own_model() {
        let temp = tempfile::tempdir().unwrap();
        let db = Connection::open(temp.path().join("desktop.db")).unwrap();
        db.execute_batch("CREATE TABLE steps(idx INTEGER PRIMARY KEY, metadata BLOB)")
            .unwrap();
        let step = Step {
            model: Some(wire::StepModel {
                display: "Gemini 4 Neon (Medium)".into(),
                ..Default::default()
            }),
            usage: Some(Usage {
                request: "shared".into(),
                response: "first".into(),
                input: 20,
                ..Default::default()
            }),
            retries: vec![Retry {
                usage: Some(Usage {
                    model_id: 1026,
                    output: 4,
                    ..Default::default()
                }),
            }],
            ..Default::default()
        };
        db.execute("INSERT INTO steps VALUES (1,?1)", [step.encode_to_vec()])
            .unwrap();

        let cli = Connection::open(temp.path().join("cli.db")).unwrap();
        cli.execute_batch("CREATE TABLE gen_metadata(idx INTEGER PRIMARY KEY,data BLOB)")
            .unwrap();
        let generation = GenerationRow {
            generation: Some(wire::Generation {
                display: "Gemini 4 Neon".into(),
                usage: Some(Usage {
                    request: "shared".into(),
                    trace: "second".into(),
                    input: 10,
                    read: 12,
                    reasoning: 2,
                    text_output: 3,
                    ..Default::default()
                }),
                timing: Some(wire::Timing {
                    time: Some(Timestamp {
                        seconds: 1700000000,
                        nanos: 0,
                    }),
                }),
                ..Default::default()
            }),
        };
        cli.execute(
            "INSERT INTO gen_metadata VALUES (7,?1)",
            [generation.encode_to_vec()],
        )
        .unwrap();
        fs::write(temp.path().join("damaged.db"), b"unfinished").unwrap();
        Connection::open(temp.path().join("index.db"))
            .unwrap()
            .execute_batch("CREATE TABLE conversation_names(id TEXT)")
            .unwrap();
        let mut ledger = store::open(&temp.path().join("ledger")).unwrap();
        let mut report = SourceReport::default();
        scan_source(
            &mut ledger,
            "antigravity",
            vec![temp.path().to_owned()],
            &mut report,
        );
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.records, 2);
        let mut query = ledger
            .prepare("SELECT model,total_tokens,created_at FROM records ORDER BY model")
            .unwrap();
        let rows = query
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!((&*rows[0].0, rows[0].1), ("claude-opus-4-6", 4));
        assert_eq!(rows[1], ("gemini-4-neon-medium".into(), 37, 1700000000));
        drop(query);
        // Only the CLI copy remains. Its trace still updates the original request.
        let mut updated = generation;
        let usage = updated.generation.as_mut().unwrap().usage.as_mut().unwrap();
        usage.input = 50;
        usage.request.clear();
        cli.execute("UPDATE gen_metadata SET data=?1", [updated.encode_to_vec()])
            .unwrap();
        scan_source(
            &mut ledger,
            "antigravity",
            vec![temp.path().join("cli.db")],
            &mut SourceReport::default(),
        );
        let totals: (i64, i64) = ledger
            .query_row("SELECT count(*),sum(total_tokens) FROM records", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(totals, (2, 71));
    }
}
