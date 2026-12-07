use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

const BOT_DIRECTORY: &str = "bots";
const BOT_DATABASE: &str = "bots.sqlite";
const DIRECTORY_VERSIONS: [(&str, u64); 8] = [
    ("conversations", 1),
    ("external-agent-sessions", 1),
    ("subagents", 1),
    ("artifacts", 1),
    (crate::notes::DIRECTORY, 2),
    (crate::chat::memory::DIRECTORY, 3),
    (crate::chat::knowledge_base::DIRECTORY, 4),
    (BOT_DIRECTORY, 5),
];
const FORMAT: &str = "kivio-chat-backup";
const VERSION: u64 = 5;
pub(super) const MAX_BYTES: u64 = 50 * 1024 * 1024 * 1024;

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn sibling(root: &Path, suffix: &str) -> PathBuf {
    root.with_file_name(format!(
        "{}.{suffix}",
        root.file_name().unwrap_or_default().to_string_lossy()
    ))
}
fn stage_path(root: &Path) -> PathBuf {
    sibling(root, "chat-restore")
}

fn is_backup_sidecar(relative: &Path) -> bool {
    let name = relative
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let primary_sidecar = ["-journal", "-shm", "-wal"]
        .iter()
        .filter_map(|suffix| name.strip_suffix(suffix))
        .any(|db| {
            relative.parent() == Some(Path::new("conversations"))
                && crate::chat::history_projection::conversation_db::is_primary(Path::new(db))
        });
    primary_sidecar
        || crate::chat::history_projection::is_archive_sidecar(relative)
        || crate::chat::knowledge_base::is_backup_sidecar(relative)
        || (relative.parent() == Some(Path::new(BOT_DIRECTORY))
            && relative
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    ["bots.sqlite-wal", "bots.sqlite-shm", "bots.sqlite-journal"]
                        .iter()
                        .any(|sidecar| name.eq_ignore_ascii_case(sidecar))
                }))
}

fn open_bot_database(path: &Path) -> Result<rusqlite::Connection, String> {
    use rusqlite::OpenFlags;

    if !path.symlink_metadata().map_err(error)?.is_file() {
        return Err("Bot 备份需要常规数据库文件".into());
    }
    let path = path.canonicalize().map_err(error)?;
    rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|err| format!("无法读取 Bot 数据库：{err}"))
}

pub(crate) fn export(root: &Path, destination: &Path) -> Result<(), String> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(error)?;
    let mut zip = zip::ZipWriter::new(temporary.as_file_mut());
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("manifest.json", options).map_err(error)?;
    serde_json::to_writer(
        &mut zip,
        &serde_json::json!({"type": FORMAT, "version": VERSION, "sourceRoot": root,
            "appVersion": option_env!("CARGO_PKG_VERSION").unwrap_or("development"),
            "createdAt": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(error)?.as_secs()}),
    )
    .map_err(error)?;
    fn append(
        zip: &mut zip::ZipWriter<&mut fs::File>,
        root: &Path,
        path: &Path,
        remaining: &mut u64,
    ) -> Result<(), String> {
        let relative = path.strip_prefix(root).map_err(error)?;
        if is_backup_sidecar(relative) {
            return Ok(());
        }
        let metadata = fs::symlink_metadata(path).map_err(error)?;
        if metadata.file_type().is_symlink() {
            return Err(format!("不能备份符号链接：{}", path.display()));
        }
        if metadata.is_dir() {
            if relative.starts_with(BOT_DIRECTORY) && relative != Path::new(BOT_DIRECTORY) {
                let name = relative
                    .to_str()
                    .ok_or("备份路径不是 UTF-8")?
                    .replace('\\', "/");
                zip.add_directory(name, zip::write::SimpleFileOptions::default())
                    .map_err(error)?;
            }
            for entry in fs::read_dir(path).map_err(error)? {
                append(zip, root, &entry.map_err(error)?.path(), remaining)?;
            }
        } else if metadata.is_file() {
            let primary = relative.parent() == Some(Path::new("conversations"))
                && crate::chat::history_projection::conversation_db::is_primary(relative);
            let portable = if primary {
                relative.with_extension("json")
            } else {
                relative.to_owned()
            };
            let name = portable
                .to_str()
                .ok_or("备份路径不是 UTF-8")?
                .replace('\\', "/");
            zip.start_file(
                name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .large_file(metadata.len() >= u32::MAX as u64),
            )
            .map_err(error)?;
            let source: Box<dyn Read> = if primary {
                let body = crate::chat::history_projection::conversation_db::read_body(path)
                    .map_err(error)?;
                Box::new(std::io::Cursor::new(body))
            } else {
                Box::new(fs::File::open(path).map_err(error)?)
            };
            let copied = std::io::copy(&mut source.take(*remaining + 1), zip).map_err(error)?;
            *remaining = remaining.checked_sub(copied).ok_or("聊天数据超过 50 GiB")?;
        } else {
            return Err("不支持的聊天文件类型".into());
        }
        Ok(())
    }
    let parent = parent.canonicalize().map_err(error)?;
    let target = parent.join(destination.file_name().ok_or("无效备份路径")?);
    let mut remaining = MAX_BYTES;
    for (directory, _) in DIRECTORY_VERSIONS {
        let _notes = (directory == crate::notes::DIRECTORY).then(crate::notes::lock_storage);
        let _kb = (directory == crate::chat::knowledge_base::DIRECTORY)
            .then(crate::chat::knowledge_base::lock_storage);
        let path = root.join(directory);
        let _memory = (directory == crate::chat::memory::DIRECTORY && root.is_dir())
            .then(|| crate::chat::memory::lock_memory(&path))
            .transpose()?;
        if path.exists() {
            if target.starts_with(path.canonicalize().map_err(error)?) {
                return Err("请将备份保存到聊天数据目录之外".into());
            }
            if directory == crate::chat::knowledge_base::DIRECTORY {
                crate::chat::knowledge_base::checkpoint_for_backup(&path)?;
            }
            let bot_db = path.join(BOT_DATABASE);
            if directory == BOT_DIRECTORY && bot_db.exists() {
                if !path.symlink_metadata().map_err(error)?.is_dir() {
                    return Err("Bot 备份源必须是本机目录".into());
                }
                let snapshot = tempfile::tempdir_in(&parent).map_err(error)?;
                let snapshot_dir = snapshot.path().join(BOT_DIRECTORY);
                fs::create_dir(&snapshot_dir).map_err(error)?;
                let snapshot_db = snapshot_dir.join(BOT_DATABASE);
                let db = open_bot_database(&bot_db)?;
                db.busy_timeout(std::time::Duration::from_secs(5))
                    .map_err(error)?;
                db.execute(
                    "VACUUM INTO ?1",
                    [snapshot_db.to_str().ok_or("备份路径不是 UTF-8")?],
                )
                .map_err(|err| format!("无法备份 Bot 数据库：{err}"))?;
                append(&mut zip, snapshot.path(), &snapshot_db, &mut remaining)?;
                for entry in fs::read_dir(&path).map_err(error)? {
                    let entry = entry.map_err(error)?;
                    if entry.file_name() != BOT_DATABASE {
                        append(&mut zip, root, &entry.path(), &mut remaining)?;
                    }
                }
            } else {
                append(&mut zip, root, &path, &mut remaining)?;
            }
        }
    }
    zip.finish().map_err(error)?;
    temporary.as_file().sync_all().map_err(error)?;
    temporary.persist(destination).map_err(error)?;
    Ok(())
}

fn remap(value: &mut serde_json::Value, source: &str, target: &str) {
    match value {
        serde_json::Value::String(text) => {
            if let Some(tail) = text
                .strip_prefix(source)
                .filter(|tail| tail.starts_with(['/', '\\']))
            {
                // Only app-owned resource paths move; project working directories stay unchanged.
                if DIRECTORY_VERSIONS.iter().any(|(dir, _)| {
                    tail.trim_start_matches(['/', '\\'])
                        .starts_with(&format!("{dir}/"))
                        || tail
                            .trim_start_matches(['/', '\\'])
                            .starts_with(&format!("{dir}\\"))
                }) {
                    *text = format!(
                        "{target}{}",
                        tail.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR)
                    );
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                remap(item, source, target);
            }
        }
        serde_json::Value::Object(items) => {
            for item in items.values_mut() {
                remap(item, source, target);
            }
        }
        _ => {}
    }
}

pub(crate) fn prepare(root: &Path, archive: &Path) -> Result<(), String> {
    let stage = stage_path(root);
    if stage.exists() {
        return Err("已有待恢复的聊天备份，请先重启应用".into());
    }
    let mut zip = zip::ZipArchive::new(fs::File::open(archive).map_err(error)?).map_err(error)?;
    let manifest: serde_json::Value = serde_json::from_reader(
        zip.by_name("manifest.json")
            .map_err(error)?
            .take(1024 * 1024),
    )
    .map_err(error)?;
    let Some(version) = manifest["version"]
        .as_u64()
        .filter(|version| manifest["type"] == FORMAT && (1..=VERSION).contains(version))
    else {
        return Err("不支持的聊天备份格式或版本".into());
    };
    let source = manifest["sourceRoot"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("备份缺少原始数据路径")?;
    let temporary = tempfile::tempdir_in(root.parent().ok_or("无效数据目录")?).map_err(error)?;
    let data = temporary.path().join("data");
    let directories = DIRECTORY_VERSIONS
        .into_iter()
        .filter_map(|(directory, since)| (version >= since).then_some(directory))
        .collect::<Vec<_>>();
    for directory in &directories {
        fs::create_dir_all(data.join(directory)).map_err(error)?;
    }
    let mut names = HashSet::new();
    let mut remaining = MAX_BYTES;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(error)?;
        let name = entry.name().map_err(error)?.into_owned();
        if name == "manifest.json" {
            continue;
        }
        let path = Path::new(&name);
        if name.contains(['\\', ':'])
            || name
                .split('/')
                .any(|part| part == "." || part == ".." || part.ends_with(['.', ' ']))
            || !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            || !directories
                .iter()
                .any(|dir| name.starts_with(&format!("{dir}/")))
            || !names.insert(name.to_lowercase())
            || entry
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(format!("无效或重复的备份路径：{name}"));
        }
        if is_backup_sidecar(path) {
            continue;
        }
        let destination = data.join(path);
        if entry.is_dir() {
            fs::create_dir_all(destination).map_err(error)?;
            continue;
        }
        fs::create_dir_all(destination.parent().ok_or("无效路径")?).map_err(error)?;
        let mut file = fs::File::create(&destination).map_err(error)?;
        let copied =
            std::io::copy(&mut (&mut entry).take(remaining + 1), &mut file).map_err(error)?;
        remaining = remaining
            .checked_sub(copied)
            .ok_or("聊天备份解压后超过 50 GiB")?;
        file.sync_all().map_err(error)?;
        drop(file);
        if path.components().count() == 2
            && (name.starts_with("conversations/") || name.starts_with("external-agent-sessions/"))
            && path.extension().is_some_and(|ext| ext == "json")
        {
            let mut value: serde_json::Value =
                serde_json::from_reader(fs::File::open(&destination).map_err(error)?)
                    .map_err(error)?;
            if source != root.to_string_lossy() {
                remap(&mut value, source, &root.to_string_lossy());
                fs::write(&destination, serde_json::to_vec(&value).map_err(error)?)
                    .map_err(error)?;
            }
        }
        if name.starts_with("conversations/")
            && path.components().count() == 2
            && name.ends_with(".draft.jsonl")
            && source != root.to_string_lossy()
        {
            let raw = fs::read_to_string(&destination).map_err(error)?;
            let mut output = String::new();
            for line in raw.lines() {
                if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(line) {
                    remap(&mut value, source, &root.to_string_lossy());
                    output.push_str(&serde_json::to_string(&value).map_err(error)?);
                } else {
                    output.push_str(line);
                }
                output.push('\n');
            }
            fs::write(&destination, output).map_err(error)?;
        }
        fs::OpenOptions::new()
            .write(true)
            .open(&destination)
            .map_err(error)?
            .sync_all()
            .map_err(error)?;
    }
    let bot_db = data.join(BOT_DIRECTORY).join(BOT_DATABASE);
    if bot_db.exists() {
        let db = open_bot_database(&bot_db)?;
        db.prepare("SELECT id, slug FROM bots LIMIT 0")
            .map_err(error)?;
        let check: String = db
            .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
            .map_err(error)?;
        if check != "ok" {
            return Err(format!("Bot 数据库备份损坏：{check}"));
        }
    }
    fs::write(temporary.path().join("ready"), FORMAT).map_err(error)?;
    fs::OpenOptions::new()
        .write(true)
        .open(temporary.path().join("ready"))
        .map_err(error)?
        .sync_all()
        .map_err(error)?;
    fs::rename(temporary.path(), &stage).map_err(error)?;
    let _ = temporary.keep();
    Ok(())
}

/// Before stores open, resume interrupted directory switches. Previous data is retained.
pub(crate) fn restore_at_startup(root: &Path) -> Result<(), String> {
    let stage = stage_path(root);
    if !stage.join("ready").exists() {
        return Ok(());
    }
    let previous = stage.join("previous");
    fs::create_dir_all(&previous).map_err(error)?;
    fs::create_dir_all(root).map_err(error)?;
    for (directory, _) in DIRECTORY_VERSIONS {
        let incoming = stage.join("data").join(directory);
        if !incoming.exists() {
            continue;
        }
        let current = root.join(directory);
        let _memory = (directory == crate::chat::memory::DIRECTORY)
            .then(|| crate::chat::memory::lock_memory(&current))
            .transpose()?;
        let old = previous.join(directory);
        if !old.exists() {
            if current.exists() {
                fs::rename(&current, &old).map_err(error)?;
            } else {
                fs::create_dir(&old).map_err(error)?;
            }
        }
        fs::rename(incoming, current).map_err(error)?;
    }
    if previous.join(BOT_DIRECTORY).is_dir() {
        crate::chat::orchestration_queue::OrchestrationQueue::reconcile_restored_bot_mail(
            root, &previous,
        )?;
    }
    let retained = sibling(
        root,
        &format!("chat-before-restore-{}", uuid::Uuid::new_v4()),
    );
    fs::rename(stage, retained).map_err(error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::memory::{
        memory_dir_at, read_layer_at, save_layer_at, tool_modify_at, MemoryLayer,
    };
    use std::io::Write;

    #[test]
    fn full_archive_restores_live_bot_data_and_home_files() {
        use crate::bots::{
            items::{list_items, save_item, SaveBotItemArgs},
            routing::SendDestination,
            store::{
                direct::{DirectKind, DirectSend, DirectSendRoute, DirectSource},
                BotStore,
            },
            types::BotCreateInput,
        };

        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        let store = BotStore::open(source.join("bots")).unwrap();
        let create = |name: &str| {
            store
                .create_bot(BotCreateInput {
                    name: name.into(),
                    ..Default::default()
                })
                .unwrap()
                .0
        };
        let sender = create("Assistant");
        let recipient = create("Researcher");
        store
            .set_home_conversation_id(&sender.id, "conv_sender")
            .unwrap();
        store
            .set_home_conversation_id(&recipient.id, "conv_recipient")
            .unwrap();
        save_item(
            &store,
            &recipient.id,
            "conv_recipient",
            SaveBotItemArgs {
                title: Some("Prepare the report".into()),
                done_means: Some("A verified report".into()),
                conversation_id: Some("conv_recipient".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let message = store
            .direct_send(
                &DirectSource {
                    bot_id: &sender.id,
                    conversation_id: "conv_sender",
                    scope_id: "conv_sender",
                    operation_key: None,
                },
                &DirectSend {
                    target: &recipient.id,
                    subject: "Report",
                    body: "Please check the attachment",
                    kind: DirectKind::Question,
                    destination: SendDestination::Home,
                    causal_message_id: None,
                },
                &DirectSendRoute {
                    to_bot_id: &recipient.id,
                    target_conversation_id: "conv_recipient",
                    item_uid: None,
                },
                |_| Ok("Check the attachment".into()),
            )
            .unwrap();
        let home = store.bot_home_dir(&recipient);
        fs::write(home.join("SOUL.md"), b"Research and verify reports").unwrap();
        fs::write(home.join("MEMORY.md"), b"Remember the weekly report").unwrap();
        fs::create_dir_all(home.join("deliverables/drafts")).unwrap();
        fs::write(home.join("deliverables/report.bin"), [0, 1, 2, 255]).unwrap();
        fs::create_dir_all(source.join("conversations")).unwrap();
        fs::write(
            source.join("conversations/conv_recipient.json"),
            serde_json::to_vec(&serde_json::json!({
                "botId": recipient.id,
                "workingDir": home,
            }))
            .unwrap(),
        )
        .unwrap();

        let archive = workspace.path().join("chat.zip");
        assert!(
            source
                .join("bots/bots.sqlite-wal")
                .metadata()
                .unwrap()
                .len()
                > 0
        );
        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        let restored = BotStore::open(target.join("bots")).unwrap();
        let bot = restored.get_bot(&recipient.id).unwrap();
        let restored_home = restored.bot_home_dir(&bot);
        assert_eq!(bot.home_conversation_id.as_deref(), Some("conv_recipient"));
        assert_eq!(
            restored.read_soul_document(&bot.id).unwrap().content,
            "Research and verify reports"
        );
        assert_eq!(
            restored.read_memory_document(&bot.id).unwrap().content,
            "Remember the weekly report"
        );
        assert_eq!(
            list_items(&restored, &bot.id, false).unwrap()[0].title,
            "Prepare the report"
        );
        assert_eq!(
            restored
                .direct_message(&message.message_id)
                .unwrap()
                .unwrap()
                .body,
            "Please check the attachment"
        );
        assert_eq!(
            fs::read(restored_home.join("deliverables/report.bin")).unwrap(),
            [0, 1, 2, 255]
        );
        assert!(restored_home.join("deliverables/drafts").is_dir());
        let conversation: serde_json::Value = serde_json::from_slice(
            &fs::read(target.join("conversations/conv_recipient.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(conversation["workingDir"], serde_json::json!(restored_home));
    }

    #[test]
    fn full_archive_roundtrips_notes_and_trash_and_preserves_previous_notes() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        let note_dir = source.join("notes");
        fs::create_dir_all(note_dir.join(".trash/item")).unwrap();
        fs::create_dir_all(target.join("notes")).unwrap();
        fs::write(note_dir.join("周报.md"), "---\ntags: [work]\n---\n周报正文").unwrap();
        fs::write(note_dir.join("folders.json"), r#"["工作"]"#).unwrap();
        fs::write(note_dir.join(".trash/item/old.md"), b"deleted draft").unwrap();
        fs::write(target.join("notes/previous.md"), b"previous").unwrap();
        let archive = workspace.path().join("full.zip");

        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        for name in ["周报.md", "folders.json", ".trash/item/old.md"] {
            assert_eq!(
                fs::read(target.join("notes").join(name)).unwrap(),
                fs::read(note_dir.join(name)).unwrap()
            );
        }
        assert!(!target.join("notes/previous.md").exists());
        let retained = workspace
            .path()
            .read_dir()
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("target.chat-before-restore-")
            })
            .unwrap();
        assert_eq!(
            fs::read(retained.path().join("previous/notes/previous.md")).unwrap(),
            b"previous"
        );
    }

    #[test]
    fn full_archive_restores_compacted_memory_and_keeps_previous_memory() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        let source_memory = memory_dir_at(&source).unwrap();
        let target_memory = memory_dir_at(&target).unwrap();
        let layers = [MemoryLayer::L1, MemoryLayer::L2];
        let old_detail = format!("## 项目细节\n\n{}", "细节".repeat(815));
        let new_preference = "当前偏好".repeat(20);
        save_layer_at(&source_memory, MemoryLayer::L1, &old_detail).unwrap();
        save_layer_at(&source_memory, MemoryLayer::L2, "长期记录").unwrap();
        tool_modify_at(
            &source_memory,
            &serde_json::json!({
                "layer": "l1", "operation": "append", "content": &new_preference,
            }),
        )
        .unwrap();
        for layer in layers {
            save_layer_at(&target_memory, layer, "Previous memory").unwrap();
        }
        let archive = workspace.path().join("chat.zip");

        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        for layer in layers {
            assert_eq!(
                read_layer_at(&target_memory, layer).unwrap().content,
                read_layer_at(&source_memory, layer).unwrap().content
            );
        }
        let online = read_layer_at(&target_memory, MemoryLayer::L1)
            .unwrap()
            .content;
        let long_term = read_layer_at(&target_memory, MemoryLayer::L2)
            .unwrap()
            .content;
        assert!(online.contains(&new_preference));
        assert!(long_term.contains(&old_detail));
        let retained_memory = fs::read_dir(workspace.path())
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("target.chat-before-restore-")
            })
            .unwrap()
            .path()
            .join("previous/chat-memory");
        for layer in layers {
            assert_eq!(
                read_layer_at(&retained_memory, layer).unwrap().content,
                "Previous memory"
            );
        }
    }

    #[test]
    fn full_archive_roundtrips_knowledge_base_flushes_wal_and_preserves_previous() {
        use crate::chat::knowledge_base::{store, DocStatus, KnowledgeChunk, KnowledgeDocument};

        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        let scratch = workspace.path().join("scratch");
        let kb_id = "kb_demo";
        let kb_dir = source.join("knowledge_base").join(kb_id);
        fs::create_dir_all(kb_dir.join("sources")).unwrap();
        fs::create_dir_all(target.join("knowledge_base")).unwrap();
        fs::write(
            source.join("knowledge_base/libraries.json"),
            r#"[{"id":"kb_demo","name":"手册","embeddingProviderId":"openai","embeddingModel":"text-embedding-3-small","embeddingDim":2,"createdAt":1,"updatedAt":1,"docCount":1,"chunkCount":1,"embedBatchSize":0}]"#,
        )
        .unwrap();
        fs::write(
            kb_dir.join("sources/doc_1__guide.md"),
            b"# Kivio Guide\nFull backup includes knowledge bases.",
        )
        .unwrap();
        fs::write(target.join("knowledge_base/libraries.json"), b"previous-kb").unwrap();

        // Build a WAL-mode SQLite store whose newly committed document + vector chunk
        // reside only in `store.db-wal` (autocheckpoint disabled), then copy `store.db`
        // and `store.db-wal` to simulate an uncheckpointed WAL on disk before backup.
        let scratch_db = scratch.join("store.db");
        let conn = store::open_db(&scratch_db).unwrap();
        conn.execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        let doc = KnowledgeDocument {
            id: "doc_1".into(),
            name: "guide.md".into(),
            size_bytes: 51,
            hash: "abc".into(),
            chunk_count: 1,
            status: DocStatus::Ready,
            error: None,
            created_at: 1,
            source_url: None,
        };
        store::insert_doc(&conn, &doc).unwrap();
        let chunk = KnowledgeChunk {
            id: "chk_1".into(),
            doc_id: "doc_1".into(),
            doc_name: "guide.md".into(),
            text: "全量备份包含知识库与向量索引".into(),
            heading_path: Some("备份".into()),
            page: None,
            char_start: 0,
            char_end: 14,
            order_index: 0,
            embedding: vec![1.0, 0.0],
        };
        store::replace_doc_chunks(&conn, "doc_1", 2, &[chunk]).unwrap();
        let scratch_wal = scratch_db.with_extension("db-wal");
        assert!(
            fs::metadata(&scratch_wal).unwrap().len() > 0,
            "expected committed WAL frames before copying into source"
        );
        fs::copy(&scratch_db, kb_dir.join("store.db")).unwrap();
        fs::copy(&scratch_wal, kb_dir.join("store.db-wal")).unwrap();
        drop(conn);

        let archive = workspace.path().join("full-kb.zip");
        export(&source, &archive).unwrap();

        let mut zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
        assert!(zip.by_name("knowledge_base/libraries.json").is_ok());
        assert!(zip.by_name("knowledge_base/kb_demo/store.db").is_ok());
        assert!(zip
            .by_name("knowledge_base/kb_demo/sources/doc_1__guide.md")
            .is_ok());
        assert!(zip.by_name("knowledge_base/kb_demo/store.db-wal").is_err());
        assert!(zip.by_name("knowledge_base/kb_demo/store.db-shm").is_err());
        drop(zip);

        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();

        assert_eq!(
            fs::read(target.join("knowledge_base/libraries.json")).unwrap(),
            fs::read(source.join("knowledge_base/libraries.json")).unwrap()
        );
        assert_eq!(
            fs::read(target.join("knowledge_base/kb_demo/sources/doc_1__guide.md")).unwrap(),
            b"# Kivio Guide\nFull backup includes knowledge bases."
        );
        let restored_conn =
            store::open_db(&target.join("knowledge_base/kb_demo/store.db")).unwrap();
        let docs = store::load_docs(&restored_conn).unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].id, "doc_1");
        let hits =
            store::hybrid_search(&restored_conn, &[1.0, 0.0], "知识库", 5, 0.7, 0.3).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0.doc_id, "doc_1");

        let retained = workspace
            .path()
            .read_dir()
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("target.chat-before-restore-")
            })
            .unwrap();
        assert_eq!(
            fs::read(
                retained
                    .path()
                    .join("previous/knowledge_base/libraries.json")
            )
            .unwrap(),
            b"previous-kb"
        );
    }

    #[test]
    fn export_rejects_busy_knowledge_base_wal_without_overwriting_archive() {
        use crate::chat::knowledge_base::{store, DocStatus, KnowledgeDocument};

        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let db_path = source.join("knowledge_base/kb_busy/store.db");
        let writer = store::open_db(&db_path).unwrap();
        writer
            .execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        let reader = store::open_db(&db_path).unwrap();
        // Hold an active read transaction so TRUNCATE checkpoint cannot complete.
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))
            .unwrap();
        store::insert_doc(
            &writer,
            &KnowledgeDocument {
                id: "doc_busy".into(),
                name: "busy.md".into(),
                size_bytes: 10,
                hash: "h".into(),
                chunk_count: 0,
                status: DocStatus::Ready,
                error: None,
                created_at: 1,
                source_url: None,
            },
        )
        .unwrap();

        let archive = workspace.path().join("existing.zip");
        fs::write(&archive, b"keep-existing").unwrap();
        let err = export(&source, &archive).unwrap_err();
        assert!(err.contains("busy") || err.contains("占用"), "got: {err}");
        assert_eq!(fs::read(&archive).unwrap(), b"keep-existing");
        drop(reader);
        drop(writer);
    }

    #[test]
    fn older_archives_preserve_data_outside_their_scope() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        let target = workspace.path().join("target");
        fs::create_dir_all(target.join("notes")).unwrap();
        fs::write(target.join("notes/current.md"), b"keep me").unwrap();
        let memory = memory_dir_at(&target).unwrap();
        save_layer_at(&memory, MemoryLayer::L1, "keep memory").unwrap();
        fs::create_dir_all(target.join("knowledge_base")).unwrap();
        fs::write(target.join("knowledge_base/libraries.json"), b"keep kb").unwrap();
        fs::create_dir_all(target.join("bots/existing")).unwrap();
        fs::write(target.join("bots/existing/notes.md"), b"keep Bot files").unwrap();
        let archive = workspace.path().join("old.zip");
        for (version, note, mem) in [
            (1, "keep me", "keep memory"),
            (2, "from version 2", "keep memory"),
            (3, "from version 3", "from version 3 memory"),
            (4, "from version 4", "from version 4 memory"),
        ] {
            let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            write!(
                zip,
                "{}",
                serde_json::json!({"type": FORMAT, "version": version, "sourceRoot": source})
            )
            .unwrap();
            if version >= 2 {
                zip.start_file("notes/current.md", options).unwrap();
                zip.write_all(note.as_bytes()).unwrap();
            }
            if version >= 3 {
                zip.start_file("chat-memory/L1.md", options).unwrap();
                zip.write_all(mem.as_bytes()).unwrap();
            }
            if version >= 4 {
                zip.start_file("knowledge_base/libraries.json", options)
                    .unwrap();
                zip.write_all(b"keep kb").unwrap();
            }
            zip.finish().unwrap();

            prepare(&target, &archive).unwrap();
            restore_at_startup(&target).unwrap();
            assert_eq!(
                fs::read_to_string(target.join("notes/current.md")).unwrap(),
                note
            );
            assert_eq!(
                read_layer_at(&memory, MemoryLayer::L1).unwrap().content,
                mem
            );
            assert_eq!(
                fs::read_to_string(target.join("knowledge_base/libraries.json")).unwrap(),
                "keep kb"
            );
            assert_eq!(
                fs::read(target.join("bots/existing/notes.md")).unwrap(),
                b"keep Bot files"
            );
        }

        let archive = workspace.path().join("current.zip");
        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        assert_eq!(target.join("notes").read_dir().unwrap().count(), 0);
        assert_eq!(memory.read_dir().unwrap().count(), 0);
        assert_eq!(target.join("knowledge_base").read_dir().unwrap().count(), 0);
        assert_eq!(target.join("bots").read_dir().unwrap().count(), 0);
    }
    #[test]
    fn restart_resumes_after_old_directory_was_moved() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        fs::create_dir_all(source.join("conversations")).unwrap();
        fs::write(source.join("conversations/conv_new.json"), b"{}").unwrap();
        let archive = workspace.path().join("chat.zip");
        export(&source, &archive).unwrap();
        let target = workspace.path().join("target.dev");
        fs::create_dir_all(target.join("conversations")).unwrap();
        fs::write(target.join("conversations/conv_old.json"), b"{}").unwrap();
        prepare(&target, &archive).unwrap();
        let stage = stage_path(&target);
        fs::create_dir(stage.join("previous")).unwrap();
        fs::rename(
            target.join("conversations"),
            stage.join("previous/conversations"),
        )
        .unwrap();
        restore_at_startup(&target).unwrap();
        assert!(target.join("conversations/conv_new.json").exists());
        assert!(fs::read_dir(workspace.path())
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("target.dev.chat-before-restore-")
                && entry
                    .path()
                    .join("previous/conversations/conv_old.json")
                    .exists()));
        assert_ne!(
            stage_path(&target),
            stage_path(&workspace.path().join("target.test"))
        );
    }

    #[test]
    fn failed_export_preserves_previous_archive_and_rejects_self_inclusion() {
        let workspace = tempfile::tempdir().unwrap();
        fs::create_dir(workspace.path().join("conversations")).unwrap();
        let path = workspace.path().join("conversations/backup.zip");
        fs::write(&path, b"previous").unwrap();
        assert!(export(workspace.path(), &path).is_err());
        assert_eq!(fs::read(path).unwrap(), b"previous");
    }
    #[test]
    fn sqlite_and_legacy_conversations_share_the_portable_backup_format() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let target = temp.path().join("target");
        let archive = temp.path().join("backup.zip");
        let dir = source.join("conversations");
        fs::create_dir_all(&dir).unwrap();
        let document = |id: &str, root: &Path| {
            serde_json::json!({
                "id": id, "title":"test", "provider_id":"p", "model":"m", "created_at":1, "updated_at":2,
                "messages":[{"id":"msg_a","role":"assistant","timestamp":1,"content":"完整回复",
                "api_messages":[{"path":root.join("conversations").join("image.png")}]}]
            })
        };
        fs::write(
            dir.join("conv_old.json"),
            document("conv_old", &source).to_string(),
        )
        .unwrap();
        crate::chat::history_projection::conversation_db::write(
            &dir.join("conv_new.sqlite3"),
            &document("conv_new", &source).to_string(),
        )
        .unwrap();
        export(&source, &archive).unwrap();
        prepare(&target, &archive).unwrap();
        restore_at_startup(&target).unwrap();
        for id in ["conv_old", "conv_new"] {
            let file =
                fs::File::open(target.join("conversations").join(format!("{id}.json"))).unwrap();
            assert_eq!(
                serde_json::from_reader::<_, serde_json::Value>(file).unwrap(),
                document(id, &target)
            );
        }
    }

    #[test]
    fn round_trip_keeps_project_order_messages_and_binary_attachments() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source");
        fs::create_dir_all(source.join("conversations/conv_one_attachments")).unwrap();
        fs::write(
            source.join("conversations/projects.json"),
            br#"{"projects":[{"id":"b","path":"D:/code/demo"},{"id":"a"}]}"#,
        )
        .unwrap();
        fs::write(source.join("conversations/conv_one.json"), serde_json::to_vec(&serde_json::json!({"projectId":"b","messages":[{"content":"hello","path":source.join("conversations/conv_one_attachments/image.png") }]})).unwrap()).unwrap();
        fs::write(
            source.join("conversations/conv_one_attachments/image.png"),
            [0, 1, 2, 255],
        )
        .unwrap();
        fs::write(
            source.join("conversations/conv_one_attachments/raw.json"),
            b"not parsed: user attachment",
        )
        .unwrap();
        fs::write(source.join("settings.json"), b"private configuration").unwrap();
        let archive = workspace.path().join("chat.zip");
        export(&source, &archive).unwrap();
        let target = workspace.path().join("target");
        fs::create_dir_all(target.join("conversations")).unwrap();
        fs::write(target.join("conversations/old.json"), b"{}").unwrap();
        prepare(&target, &archive).unwrap();
        assert!(target.join("conversations/old.json").exists());
        restore_at_startup(&target).unwrap();
        restore_at_startup(&target).unwrap();
        assert!(!target.join("conversations/old.json").exists());
        assert!(!target.join("settings.json").exists());
        assert_eq!(
            fs::read(target.join("conversations/conv_one_attachments/raw.json")).unwrap(),
            b"not parsed: user attachment"
        );
        assert_eq!(
            fs::read(target.join("conversations/conv_one_attachments/image.png")).unwrap(),
            [0, 1, 2, 255]
        );
        let restored: serde_json::Value =
            serde_json::from_slice(&fs::read(target.join("conversations/conv_one.json")).unwrap())
                .unwrap();
        assert!(restored["messages"][0]["path"]
            .as_str()
            .unwrap()
            .starts_with(&*target.to_string_lossy()));
        assert_eq!(
            fs::read(target.join("conversations/projects.json")).unwrap(),
            fs::read(source.join("conversations/projects.json")).unwrap()
        );
    }
    #[test]
    fn rejects_traversal_without_touching_live_data() {
        let workspace = tempfile::tempdir().unwrap();
        let path = workspace.path().join("bad.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("manifest.json", options).unwrap();
        zip.write_all(br#"{"type":"kivio-chat-backup","version":1,"sourceRoot":"/old"}"#)
            .unwrap();
        zip.start_file("conversations/../../escape", options)
            .unwrap();
        zip.write_all(b"no").unwrap();
        zip.finish().unwrap();
        let root = workspace.path().join("target");
        assert!(prepare(&root, &path).is_err());
        assert!(!root.exists());
        assert!(!stage_path(&root).exists());
    }
}
