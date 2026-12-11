//! SQLite's transaction is the publication boundary. The projection stores long
//! text as ordered fragments so a new token never rewrites the entire answer.

use std::collections::HashMap;
use std::error::Error;
use std::path::Path;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};

use super::{protocol, ChatRunEvent, ChatRunSnapshot, Header, Record, RecordRef, RecoveredStream};

type StoreResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

pub(super) struct Store {
    connection: Connection,
    // Text lives in text_parts. Only segment metadata and the current tool/task state live here.
    metadata: ChatRunSnapshot,
}

impl Store {
    pub(super) fn create(
        path: &Path,
        header: Header,
        snapshot: ChatRunSnapshot,
    ) -> StoreResult<Self> {
        let directory = path.parent().ok_or("Missing stream directory")?;
        std::fs::create_dir_all(directory)?;
        // Opening a file under its final name before the schema commits leaves an
        // unreadable journal if the process dies during the very first write.
        let temporary = tempfile::NamedTempFile::new_in(directory)?;
        {
            let mut connection = Connection::open(temporary.path())?;
            let tx = connection.transaction()?;
            tx.execute_batch(
                "CREATE TABLE events(sequence INTEGER PRIMARY KEY, record TEXT NOT NULL);
                 CREATE TABLE run_projection(id INTEGER PRIMARY KEY CHECK(id=1), header TEXT NOT NULL, metadata TEXT NOT NULL);
                 CREATE TABLE text_parts(sequence INTEGER NOT NULL, lane INTEGER NOT NULL, segment TEXT NOT NULL, body TEXT NOT NULL,
                     PRIMARY KEY(sequence,lane,segment)) WITHOUT ROWID;
                 CREATE TABLE compacted_history(id INTEGER PRIMARY KEY CHECK(id=1), checkpoint TEXT NOT NULL);
                 CREATE TABLE compaction_boundaries(id TEXT PRIMARY KEY, boundary TEXT NOT NULL);
                 CREATE TABLE deliveries(sequence INTEGER PRIMARY KEY REFERENCES events(sequence));
                 CREATE TABLE projection_cursor(id INTEGER PRIMARY KEY CHECK(id=1), sequence INTEGER NOT NULL REFERENCES events(sequence));",
            )?;
            tx.execute(
                "INSERT INTO run_projection VALUES(1,?1,?2)",
                params![
                    serde_json::to_string(&header)?,
                    serde_json::to_string(&snapshot)?
                ],
            )?;
            tx.execute("INSERT INTO events(record) VALUES('')", [])?;
            tx.execute(
                "INSERT INTO projection_cursor VALUES(1,?1)",
                [tx.last_insert_rowid()],
            )?;
            tx.commit()?;
        }
        temporary.persist_noclobber(path)?;
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA temp_store=MEMORY;
             PRAGMA cache_size=-4000;",
        )?;
        Ok(Self {
            connection,
            metadata: snapshot,
        })
    }

    pub(super) fn text_reader(&self) -> StoreResult<TextReader> {
        let path = self.connection.path().ok_or("Missing run history path")?;
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.execute_batch("BEGIN")?;
        // BEGIN is deferred. Pin the WAL view while the hub still owns the live cursor.
        db.query_row(
            "SELECT sequence FROM projection_cursor WHERE id=1",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(TextReader(db))
    }

    pub(super) fn checkpoint_compaction(
        &mut self,
        checkpoint: &super::CompactionCheckpoint,
    ) -> StoreResult<()> {
        let tx = self.connection.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO compacted_history VALUES(1,?1)",
            [serde_json::to_string(checkpoint)?],
        )?;
        if let Some((boundary, _)) = &checkpoint.records {
            tx.execute(
                "INSERT OR IGNORE INTO compaction_boundaries VALUES(?1,?2)",
                params![boundary.id, serde_json::to_string(boundary)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(super) fn append(&mut self, record: RecordRef<'_>) -> StoreResult<()> {
        let tx = self.connection.transaction()?;
        let sequence = match record {
            RecordRef::Event(event) => {
                tx.prepare_cached("INSERT INTO events(record) VALUES('')")?
                    .execute([])?;
                let sequence = tx.last_insert_rowid();
                project_event(&tx, sequence, &mut self.metadata, event)?;
                sequence
            }
            RecordRef::HostMessage(_) | RecordRef::Artifacts(_) => {
                let encoded = serde_json::to_string(&record)?;
                tx.prepare_cached("INSERT INTO events(record) VALUES(?1)")?
                    .execute([encoded])?;
                let sequence = tx.last_insert_rowid();
                tx.prepare_cached("INSERT INTO deliveries VALUES(?1)")?
                    .execute([sequence])?;
                sequence
            }
        };
        tx.prepare_cached("UPDATE projection_cursor SET sequence=?1 WHERE id=1")?
            .execute([sequence])?;
        tx.commit()?;
        Ok(())
    }
}

pub(in crate::chat) struct TextReader(Connection);

impl TextReader {
    pub(in crate::chat) fn restore(self, snapshot: &mut ChatRunSnapshot) -> Result<(), String> {
        snapshot.content.clear();
        snapshot.reasoning.clear();
        load_text(&self.0, snapshot).map_err(|e| format!("Reading committed run text failed: {e}"))
    }
}

const CONTENT: i64 = 0;
const REASONING: i64 = 1;
const SEGMENT: i64 = 2;

fn append_part(
    tx: &Transaction<'_>,
    seq: i64,
    lane: i64,
    segment: &str,
    body: &str,
) -> StoreResult<()> {
    if !body.is_empty() {
        tx.prepare_cached("INSERT INTO text_parts VALUES(?1,?2,?3,?4)")?
            .execute(params![seq, lane, segment, body])?;
    }
    Ok(())
}

fn project_event(
    tx: &Transaction<'_>,
    seq: i64,
    state: &mut ChatRunSnapshot,
    event: &ChatRunEvent,
) -> StoreResult<()> {
    match event {
        ChatRunEvent::TextDelta { segment, .. } | ChatRunEvent::ReasoningDelta { segment, .. } => {
            let previous = segment
                .as_ref()
                .and_then(|s| state.segments.iter().rev().find(|old| old.id == s.id))
                .cloned();
            protocol::fold_snapshot(state, event, true);
            append_part(tx, seq, CONTENT, "", &std::mem::take(&mut state.content))?;
            append_part(
                tx,
                seq,
                REASONING,
                "",
                &std::mem::take(&mut state.reasoning),
            )?;
            let Some(segment) = segment else {
                return Ok(());
            };
            let current = state
                .segments
                .iter_mut()
                .rev()
                .find(|item| item.id == segment.id)
                .ok_or("Missing projected segment")?;
            append_part(
                tx,
                seq,
                SEGMENT,
                &current.id,
                &current.text.take().unwrap_or_default(),
            )?;
            if previous.as_ref() == Some(current) {
                return Ok(());
            }
        }
        ChatRunEvent::TextSegmentReplaced {
            segment_id,
            text,
            content,
        } => {
            if state
                .segments
                .iter()
                .any(|segment| segment.id == *segment_id)
            {
                tx.prepare_cached("DELETE FROM text_parts WHERE lane=?1")?
                    .execute([CONTENT])?;
                tx.prepare_cached("DELETE FROM text_parts WHERE lane=?1 AND segment=?2")?
                    .execute(params![SEGMENT, segment_id])?;
                append_part(tx, seq, CONTENT, "", content)?;
                append_part(tx, seq, SEGMENT, segment_id, text)?;
            }
            return Ok(());
        }
        ChatRunEvent::RunCancelled { full, .. }
        | ChatRunEvent::RunCompleted { full, .. }
        | ChatRunEvent::RunFailed { full, .. } => {
            protocol::fold_snapshot(state, event, true);
            if !full.is_empty() {
                tx.prepare_cached("DELETE FROM text_parts WHERE lane=?1")?
                    .execute([CONTENT])?;
                append_part(tx, seq, CONTENT, "", &std::mem::take(&mut state.content))?;
            } else {
                state.content.clear();
            }
        }
        ChatRunEvent::StreamAttemptDiscarded { .. } => {
            // Discarded attempts truncate trailing text by Unicode character count
            // and drop rolled-back segment IDs using the live conversation reducer.
            load_text(tx, state)?;
            protocol::fold_snapshot(state, event, true);
            tx.execute("DELETE FROM text_parts", [])?;
            append_part(tx, seq, CONTENT, "", &std::mem::take(&mut state.content))?;
            append_part(
                tx,
                seq,
                REASONING,
                "",
                &std::mem::take(&mut state.reasoning),
            )?;
            for segment in &mut state.segments {
                append_part(
                    tx,
                    seq,
                    SEGMENT,
                    &segment.id,
                    &segment.text.take().unwrap_or_default(),
                )?;
            }
        }
        _ => protocol::fold_snapshot(state, event, true),
    }
    tx.prepare_cached("UPDATE run_projection SET metadata=?1 WHERE id=1")?
        .execute([serde_json::to_string(state)?])?;
    Ok(())
}

fn load_text(db: &Connection, snapshot: &mut ChatRunSnapshot) -> StoreResult<()> {
    let positions: HashMap<_, _> = snapshot
        .segments
        .iter_mut()
        .enumerate()
        .map(|(index, segment)| {
            segment.text = Some(String::new());
            (segment.id.clone(), index)
        })
        .collect();
    let mut query = db.prepare("SELECT lane, segment, body FROM text_parts ORDER BY sequence")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let body = row.get_ref(2)?.as_str()?;
        match row.get(0)? {
            CONTENT => snapshot.content.push_str(body),
            REASONING => snapshot.reasoning.push_str(body),
            SEGMENT => {
                let id = row.get_ref(1)?.as_str()?;
                let index = positions.get(id).ok_or("Unknown projected segment")?;
                snapshot.segments[*index]
                    .text
                    .get_or_insert_with(String::new)
                    .push_str(body);
            }
            _ => return Err("Invalid projected text lane".into()),
        }
    }
    Ok(())
}

pub(super) fn read(path: &Path) -> StoreResult<RecoveredStream> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = db.transaction()?;
    let (header, state): (String, String) = tx.query_row(
        "SELECT header,metadata FROM run_projection WHERE id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut stream = RecoveredStream {
        header: serde_json::from_str(&header)?,
        snapshot: serde_json::from_str(&state)?,
        artifacts: Vec::new(),
        host_messages: Vec::new(),
        checkpoint: None,
        boundaries: Vec::new(),
    };
    // Journals created before canonical compaction checkpoints remain readable.
    if tx.table_exists(None, "compacted_history")? {
        let record: Option<String> = tx
            .query_row(
                "SELECT checkpoint FROM compacted_history WHERE id=1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(record) = record {
            stream.checkpoint = Some(serde_json::from_str(&record)?);
            let mut query =
                tx.prepare("SELECT boundary FROM compaction_boundaries ORDER BY rowid")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                stream
                    .boundaries
                    .push(serde_json::from_str(row.get_ref(0)?.as_str()?)?);
            }
        }
    }
    stream.snapshot.last_seq = tx
        .query_row(
            "SELECT sequence FROM projection_cursor WHERE id=1",
            [],
            |row| row.get::<_, i64>(0),
        )?
        .try_into()?;
    load_text(&tx, &mut stream.snapshot)?;
    let mut query =
        tx.prepare("SELECT record FROM deliveries JOIN events USING(sequence) ORDER BY sequence")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        match serde_json::from_str(row.get_ref(0)?.as_str()?)? {
            Record::Artifacts(files) => stream.artifacts.extend(files),
            Record::HostMessage(message) => stream.host_messages.push(message),
            Record::Event(_) => return Err("Invalid projected host delivery".into()),
        }
    }
    Ok(stream)
}
