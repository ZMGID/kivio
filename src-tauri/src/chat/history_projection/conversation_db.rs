//! A new conversation commits its editable rows and display projection together.
use super::*;

pub(crate) fn is_primary(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "sqlite3")
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|id| crate::chat::storage::validate_conversation_id(id).is_ok())
}

pub(super) fn reader(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    db.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA cache_size=-4000;")?;
    Ok(db)
}

pub(crate) fn read_body(path: &Path) -> Result<String> {
    Ok(
        reader(path)?.query_row("SELECT payload FROM conversation_document", [], |r| {
            r.get(0)
        })?,
    )
}

pub(crate) fn revision(path: &Path) -> std::result::Result<u64, String> {
    let db = reader(path).map_err(|e| e.to_string())?;
    db.query_row("SELECT revision FROM snapshot WHERE singleton=1", [], |r| {
        r.get::<_, i64>(0)
    })
    .map(|rev| rev as u64)
    .map_err(|e| e.to_string())
}

pub(crate) fn header_field<T: serde::de::DeserializeOwned>(
    path: &Path,
    field: &str,
) -> std::result::Result<Option<T>, String> {
    let db = reader(path).map_err(|e| e.to_string())?;
    let json: Option<String> = db
        .query_row(
            "SELECT json_extract(metadata, ?1) FROM snapshot WHERE singleton=1",
            [field],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    json.map(|s| serde_json::from_str(&s))
        .transpose()
        .map_err(|e| e.to_string())
}

pub(crate) fn write(path: &Path, content: &str) -> Result<()> {
    let temp = if path.try_exists()? {
        None
    } else {
        Some(tempfile::NamedTempFile::new_in(
            path.parent().ok_or("Missing conversation directory")?,
        )?)
    };
    {
        let mut db = open_database(temp.as_ref().map_or(path, |file| file.path()))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if temp.is_some() {
            tx.execute_batch("CREATE TABLE source_header(singleton INTEGER PRIMARY KEY CHECK(singleton=1),payload TEXT NOT NULL);
                CREATE TABLE source_messages(ordinal INTEGER PRIMARY KEY,payload TEXT NOT NULL);
                CREATE VIEW conversation_document AS
                    SELECT json_set(payload, '$.messages', json((
                        SELECT json_group_array(json(payload))
                        FROM (SELECT payload FROM source_messages ORDER BY ordinal)
                    ))) AS payload FROM source_header WHERE singleton=1;")?;
        }
        project(&tx, &uuid::Uuid::new_v4().to_string(), content, true)?;
        tx.commit()?;
    }
    if let Some(temp) = temp {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}

pub(super) fn read_view<T>(
    path: &Path,
    operation: impl FnOnce(&View<'_>) -> Result<T>,
) -> Result<T> {
    let mut db = reader(path)?;
    let tx = db.transaction()?;
    let view = tx
        .query_row(
            "SELECT source,revision,total,turns FROM snapshot WHERE singleton=1",
            [],
            |row| {
                Ok(View {
                    db: &tx,
                    source: row.get(0)?,
                    revision: row.get::<_, i64>(1)? as u64,
                    total: row.get::<_, i64>(2)? as usize,
                    turn_count: row.get::<_, i64>(3)? as usize,
                })
            },
        )
        .optional()?
        .ok_or("Missing conversation projection")?;
    operation(&view)
}
