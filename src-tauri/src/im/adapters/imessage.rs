//! Native Messages transport. The Apple database is only opened for reading.

#[cfg(target_os = "macos")]
pub use native::{spawn, test_connection};

#[cfg(target_os = "macos")]
mod native {
    use std::{
        ffi::OsStr,
        path::{Path, PathBuf},
        sync::Arc,
        time::Duration,
    };

    use rusqlite::{Connection, ErrorCode, OpenFlags};
    use serde_json::Value;
    use tokio::{process::Command, sync::mpsc};
    use tokio_util::sync::CancellationToken;

    use super::super::super::{
        format::{markdown_to_plain_text, outbound_markdown_chunks},
        types::{
            ImChannelStatus, ImInboundAttachment, ImInboundMessage, ImOutboundTarget,
            ImPendingAttachment, ImPlatform, ImPlatformOptions, ImTestResult,
        },
    };
    use super::super::{
        connection_test_result, emit_connected, read_local_media, save_inbox_media, AdapterEvent,
        BoxFuture, ChannelRuntimeContext, ImOutboundClient, IM_MAX_ATTACHMENT_BYTES,
    };

    const CURSOR_KEY: &str = "imessage_rowid";
    const DISPLAY_NAME: &str = "macOS Messages";
    const POLL_INTERVAL: Duration = Duration::from_millis(1500);
    const OSASCRIPT_TIMEOUT: Duration = Duration::from_secs(30);
    const DISK_ACCESS: &str = "无法读取 ~/Library/Messages/chat.db，请在「系统设置 → 隐私与安全性 → 完全磁盘访问权限」中勾选 Kivio 后重启。";

    const SEND_SCRIPT: &str = r#"on run argv
        set targetId to item 1 of argv
        set payload to item 2 of argv
        set serviceName to item 3 of argv
        set buddyId to targetId
        set dmMarker to offset of ";-;" in targetId
        if dmMarker > 0 then set buddyId to text (dmMarker + 3) thru -1 of targetId
        if sendFile then set payload to (POSIX file payload) as alias
        tell application id "com.apple.MobileSMS"
            if exists (chat id targetId) then
                set recipient to chat id targetId
            else if my allowBuddyFallback then
                if serviceName is "SMS" then
                    set messagingService to first service whose service type is SMS
                else
                    set messagingService to first service whose service type is iMessage
                end if
                set recipient to buddy buddyId of messagingService
            else
                error "找不到指定的 Messages 群聊。"
            end if
            send payload to recipient
        end tell
    end run"#;

    struct Imessage {
        service: &'static str,
    }

    pub fn spawn(
        ctx: ChannelRuntimeContext,
        events: mpsc::UnboundedSender<AdapterEvent>,
        cancel: CancellationToken,
    ) -> Arc<dyn ImOutboundClient> {
        let service = if ctx.config.platform_options.imessage_service.as_deref() == Some("SMS") {
            "SMS"
        } else {
            "iMessage"
        };
        tauri::async_runtime::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = events.closed() => {}
                _ = async {
                    if let Err(error) = poll_messages(ctx, &events).await {
                        emit_error(&events, error);
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
        });
        Arc::new(Imessage { service })
    }

    pub async fn test_connection(options: &ImPlatformOptions) -> ImTestResult {
        let result = async {
            let path = database_path(options)?;
            read_database(path, |db| {
                db.query_row("SELECT COUNT(*) FROM message", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .await?;
            Ok(DISPLAY_NAME.to_owned())
        }
        .await;
        connection_test_result(result)
    }

    fn expand_home(path: &str) -> Option<PathBuf> {
        if let Some(relative) = path.strip_prefix("~/") {
            let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
            Some(PathBuf::from(home).join(relative.trim_start_matches('/')))
        } else {
            Some(PathBuf::from(path))
        }
    }

    fn database_path(options: &ImPlatformOptions) -> Result<PathBuf, String> {
        let path = options
            .imessage_db_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .unwrap_or("~/Library/Messages/chat.db");
        expand_home(path).ok_or_else(|| "无法解析 Messages 数据库路径：缺少 HOME".into())
    }

    fn database_error(error: rusqlite::Error) -> String {
        if error
            .sqlite_error_code()
            .is_some_and(|code| matches!(code, ErrorCode::CannotOpen | ErrorCode::PermissionDenied))
            || error.to_string().contains("Operation not permitted")
        {
            DISK_ACCESS.into()
        } else {
            format!("读取 Messages 数据库失败: {error}")
        }
    }

    async fn read_database<T: Send + 'static>(
        path: PathBuf,
        read: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        tokio::task::spawn_blocking(move || {
            let db = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(database_error)?;
            db.busy_timeout(Duration::from_secs(2))
                .map_err(database_error)?;
            read(&db).map_err(database_error)
        })
        .await
        .map_err(|err| format!("Messages 数据库读取任务失败: {err}"))?
    }

    fn emit_error(events: &mpsc::UnboundedSender<AdapterEvent>, error: String) {
        let _ = events.send(AdapterEvent::Status {
            status: ImChannelStatus::Error,
            error: Some(error),
            bot_username: None,
            reconnect_attempt: 0,
        });
    }

    fn update_cursor(events: &mpsc::UnboundedSender<AdapterEvent>, rowid: i64) {
        let _ = events.send(AdapterEvent::CursorUpdate {
            key: CURSOR_KEY.into(),
            value: rowid.to_string(),
        });
    }

    async fn poll_messages(
        ctx: ChannelRuntimeContext,
        events: &mpsc::UnboundedSender<AdapterEvent>,
    ) -> Result<(), String> {
        let path = database_path(&ctx.config.platform_options)?;
        let saved = ctx
            .initial_cursor
            .as_deref()
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|rowid| *rowid >= 0);
        let newest = read_database(path.clone(), |db| {
            db.query_row("SELECT COALESCE(MAX(ROWID), 0) FROM message", [], |row| {
                row.get(0)
            })
        })
        .await?;
        let mut last_rowid = saved.unwrap_or(newest);
        if saved.is_none() {
            update_cursor(events, last_rowid);
        }
        emit_connected(events, DISPLAY_NAME);
        let mut last_error = None;
        let channel_id = Arc::<str>::from(ctx.config.id);
        loop {
            tokio::time::sleep(POLL_INTERVAL).await;
            let channel_id = Arc::clone(&channel_id);
            let batch = read_database(path.clone(), move |db| {
                read_batch(db, last_rowid, &channel_id)
            })
            .await;
            match batch {
                Ok((newest, messages)) => {
                    if last_error.take().is_some() {
                        emit_connected(events, DISPLAY_NAME);
                    }
                    for message in messages {
                        if events.send(AdapterEvent::Inbound(message)).is_err() {
                            return Ok(());
                        }
                    }
                    if newest > last_rowid {
                        last_rowid = newest;
                        update_cursor(events, last_rowid);
                    }
                }
                Err(error) if last_error.as_ref() != Some(&error) => {
                    emit_error(events, error.clone());
                    last_error = Some(error);
                }
                Err(_) => {}
            }
        }
    }

    fn read_batch(
        db: &Connection,
        mut last_rowid: i64,
        channel_id: &str,
    ) -> rusqlite::Result<(i64, Vec<ImInboundMessage>)> {
        let mut statement = db.prepare(
            "SELECT m.ROWID, m.guid, m.text, m.attributedBody, c.guid, c.style, h.id
             FROM message m
             JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
             JOIN chat c ON c.ROWID = cmj.chat_id
             LEFT JOIN handle h ON m.handle_id = h.ROWID
             WHERE m.ROWID > ?1 AND m.is_from_me = 0
             ORDER BY m.ROWID ASC LIMIT 50",
        )?;
        let mut rows = statement.query([last_rowid])?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next()? {
            last_rowid = row.get(0)?;
            let Some(sender_id) = row
                .get::<_, Option<String>>(6)?
                .filter(|value| !value.is_empty())
            else {
                continue;
            };
            let chat_id: String = row.get(4)?;
            let is_group = row.get::<_, Option<i64>>(5)? == Some(43) || chat_id.contains(";+;");
            let text = row
                .get::<_, Option<String>>(2)?
                .filter(|text| !text.trim().is_empty())
                .or_else(|| {
                    row.get_ref(3)
                        .ok()?
                        .as_blob()
                        .ok()
                        .and_then(extract_attributed_body_text)
                })
                .unwrap_or_default()
                .replace('\u{fffc}', "")
                .trim()
                .to_owned();
            let pending_attachments = message_attachments(db, last_rowid)?;
            if text.is_empty() && pending_attachments.is_empty() {
                continue;
            }
            messages.push(ImInboundMessage {
                channel_id: channel_id.to_owned(),
                platform: ImPlatform::Imessage,
                platform_message_id: row.get(1)?,
                thread_key: chat_id.clone(),
                chat_id,
                thread_id: None,
                is_group,
                mentioned_bot: !is_group,
                is_at_all: false,
                quoted_text: None,
                quoted_sender: None,
                sender_id,
                sender_name: None,
                text,
                attachments: Vec::new(),
                pending_attachments,
                reply_token: None,
                action_payload: None,
            });
        }
        Ok((last_rowid, messages))
    }

    fn message_attachments(
        db: &Connection,
        rowid: i64,
    ) -> rusqlite::Result<Vec<ImPendingAttachment>> {
        let mut statement = db.prepare_cached(
            "SELECT a.ROWID, a.filename, a.mime_type, a.transfer_name
             FROM message_attachment_join maj
             JOIN attachment a ON a.ROWID = maj.attachment_id
             WHERE maj.message_id = ?1 ORDER BY a.ROWID",
        )?;
        let mut rows = statement.query([rowid])?;
        let mut attachments = Vec::new();
        while let Some(row) = rows.next()? {
            let _id: i64 = row.get(0)?;
            let Some(path) = row
                .get::<_, Option<String>>(1)?
                .as_deref()
                .and_then(expand_home)
            else {
                continue;
            };
            if !path
                .metadata()
                .ok()
                .is_some_and(|meta| meta.is_file() && meta.len() <= IM_MAX_ATTACHMENT_BYTES as u64)
            {
                continue;
            }
            let mime_type = row.get(2)?;
            let file_name = row
                .get::<_, Option<String>>(3)?
                .filter(|name| !name.is_empty())
                .or_else(|| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| "attachment".into());
            attachments.push(ImPendingAttachment {
                file_name,
                mime_type,
                url_or_key: path.to_string_lossy().into_owned(),
                aes_key: None,
                kind: "file".into(),
                extra: Value::Null,
            });
        }
        Ok(attachments)
    }

    /// The first NSString in an attributed-string archive carries the visible UTF-8 text.
    fn extract_attributed_body_text(blob: &[u8]) -> Option<String> {
        let blob = blob.strip_prefix(b"\x04\x0bstreamtyped")?;
        let marker = b"\x84\x84\x08NSString";
        let start = blob
            .windows(marker.len())
            .position(|window| window == marker)?
            + marker.len();
        let (_, mut classes) = typedstream_integer(blob.get(start..)?)?;
        // A superclass may be a literal class chain, an existing class reference, or nil.
        while let Some(class) = classes.strip_prefix(&[0x84, 0x84]) {
            let (length, class) = typedstream_integer(class)?;
            let (_, rest) = typedstream_integer(class.get(length..)?)?;
            classes = rest;
        }
        let field = match classes {
            [0x85 | 0x92..=0xff, rest @ ..] => rest,
            [0x81 | 0x82, ..] => typedstream_integer(classes)?.1,
            _ => return None,
        };
        let (length, data) = typedstream_integer(field.strip_prefix(b"\x84\x01+")?)?;
        let text = std::str::from_utf8(data.get(..length)?).ok()?;
        (data.get(length) == Some(&0x86)).then(|| text.to_owned())
    }

    fn typedstream_integer(bytes: &[u8]) -> Option<(usize, &[u8])> {
        match bytes {
            [0x81, lo, hi, rest @ ..] => Some((u16::from_le_bytes([*lo, *hi]) as usize, rest)),
            [0x82, a, b, c, d, rest @ ..] => {
                Some((u32::from_le_bytes([*a, *b, *c, *d]) as usize, rest))
            }
            [length @ 0..=0x7f | length @ 0x92..=0xff, rest @ ..] => Some((*length as usize, rest)),
            _ => None,
        }
    }

    impl Imessage {
        async fn send(
            &self,
            target: &ImOutboundTarget,
            payload: &OsStr,
            is_file: bool,
        ) -> Result<(), String> {
            let fallback = if target.is_group {
                "property allowBuddyFallback : false"
            } else {
                "property allowBuddyFallback : true"
            };
            let file_mode = if is_file {
                "property sendFile : true"
            } else {
                "property sendFile : false"
            };
            let output = tokio::time::timeout(
                OSASCRIPT_TIMEOUT,
                Command::new("/usr/bin/osascript")
                    .args(["-e", fallback, "-e", file_mode, "-e", SEND_SCRIPT, "--"])
                    .arg(&target.chat_id)
                    .arg(payload)
                    .arg(self.service)
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .map_err(|_| "Messages 发送超时（osascript 超过 30 秒未响应）".to_string())?
            .map_err(|err| format!("无法启动 osascript: {err}"))?;
            if output.status.success() {
                Ok(())
            } else {
                let error = String::from_utf8_lossy(&output.stderr);
                Err(format!("Messages 发送失败: {}", error.trim()))
            }
        }
    }

    impl ImOutboundClient for Imessage {
        fn platform(&self) -> ImPlatform {
            ImPlatform::Imessage
        }

        fn supports_markdown(&self) -> bool {
            false
        }

        fn send_text<'a>(
            &'a self,
            target: &'a ImOutboundTarget,
            text: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let text = markdown_to_plain_text(text);
                for chunk in outbound_markdown_chunks(self.platform(), &text) {
                    self.send(target, OsStr::new(&chunk), false).await?;
                }
                Ok(())
            })
        }

        fn send_media_file<'a>(
            &'a self,
            target: &'a ImOutboundTarget,
            file_path: &'a Path,
            caption: Option<&'a str>,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let file_path = tokio::fs::canonicalize(file_path)
                    .await
                    .map_err(|err| format!("无法读取 Messages 附件: {err}"))?;
                self.send(target, file_path.as_os_str(), true).await?;
                if let Some(caption) = caption.filter(|text| !text.trim().is_empty()) {
                    self.send_text(target, caption).await?;
                }
                Ok(())
            })
        }

        fn download_pending_attachment<'a>(
            &'a self,
            pending: &'a ImPendingAttachment,
            inbox_dir: &'a Path,
        ) -> BoxFuture<'a, Result<Option<ImInboundAttachment>, String>> {
            Box::pin(async move {
                let path = Path::new(&pending.url_or_key);
                let metadata = tokio::fs::metadata(path)
                    .await
                    .map_err(|err| format!("无法读取 Messages 附件: {err}"))?;
                if !metadata.is_file() {
                    return Err("Messages 附件必须是普通文件".into());
                }
                let bytes = read_local_media(path, IM_MAX_ATTACHMENT_BYTES).await?;
                let local_path = save_inbox_media(inbox_dir, &pending.file_name, &bytes).await?;
                Ok(Some(ImInboundAttachment {
                    file_name: pending.file_name.clone(),
                    local_path: local_path.to_string_lossy().into_owned(),
                    mime_type: pending.mime_type.clone(),
                }))
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use std::fs::File;

        use super::super::super::{spawn_adapter, test_runtime_context};
        use super::*;
        use rusqlite::params;

        fn attributed_body(text: &str) -> Vec<u8> {
            // Header and class layout from a Foundation NSArchiver attributed-string archive.
            let mut blob = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+".to_vec();
            match text.len() {
                n @ 0..=127 => blob.push(n as u8),
                n @ 128..=65535 => {
                    blob.push(0x81);
                    blob.extend((n as u16).to_le_bytes());
                }
                n => {
                    blob.push(0x82);
                    blob.extend((n as u32).to_le_bytes());
                }
            }
            blob.extend(text.as_bytes());
            blob.extend(b"\x86\x84\x02iI\x01\x05\x92");
            blob
        }

        fn fixture(path: &Path) -> Connection {
            let db = Connection::open(path).unwrap();
            db.execute_batch(
                "CREATE TABLE message (guid TEXT, text TEXT, attributedBody BLOB, handle_id INTEGER, is_from_me INTEGER);
                 CREATE TABLE chat (guid TEXT, style INTEGER);
                 CREATE TABLE handle (id TEXT);
                 CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
                 CREATE TABLE attachment (filename TEXT, mime_type TEXT, transfer_name TEXT);
                 CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
                 INSERT INTO handle VALUES ('+15550001234'), ('person@example.org');
                 INSERT INTO chat VALUES ('iMessage;-;+15550001234', 45), ('iMessage;+;group', 45), ('SMS;+group-style', 43);
                 INSERT INTO message VALUES ('history', 'historical', NULL, 1, 0);
                 INSERT INTO chat_message_join VALUES (1, 1);",
            ).unwrap();
            db
        }

        fn options(path: &Path) -> ImPlatformOptions {
            ImPlatformOptions {
                imessage_db_path: Some(path.to_string_lossy().into_owned()),
                ..Default::default()
            }
        }

        async fn next(events: &mut mpsc::UnboundedReceiver<AdapterEvent>) -> AdapterEvent {
            tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .unwrap()
                .unwrap()
        }

        #[test]
        fn attributed_text_uses_the_byte_length_for_utf8_and_rejects_truncated_payloads() {
            for text in [
                "你好 Ć 👋".to_owned(),
                "你好 👋".repeat(51),
                "界".repeat(22_000),
            ] {
                let blob = attributed_body(&text);
                assert_eq!(
                    extract_attributed_body_text(&blob).as_deref(),
                    Some(text.as_str())
                );
                assert_eq!(extract_attributed_body_text(&blob[..blob.len() - 12]), None);
            }
            let mut invalid_utf8 = attributed_body("abc");
            let ascii = invalid_utf8
                .windows(3)
                .position(|window| window == b"abc")
                .unwrap();
            invalid_utf8[ascii] = 0xff;
            assert_eq!(extract_attributed_body_text(&invalid_utf8), None);
            assert_eq!(
                extract_attributed_body_text(b"NSString with no archive header"),
                None
            );
        }

        #[tokio::test]
        async fn native_poll_starts_at_watermark_and_copies_new_dm_and_group_attachments() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("chat.db");
            let inbox = dir.path().join("inbox");
            let db = fixture(&path);
            let attachment = dir.path().join("native.png");
            std::fs::write(&attachment, b"png data").unwrap();
            let oversized = dir.path().join("large.png");
            File::create(&oversized)
                .unwrap()
                .set_len(IM_MAX_ATTACHMENT_BYTES as u64 + 1)
                .unwrap();
            let (tx, mut events) = mpsc::unbounded_channel();
            let cancel = CancellationToken::new();
            let ctx = test_runtime_context(
                ImPlatform::Imessage,
                options(&path),
                Default::default(),
                inbox.clone(),
            );
            let outbound = spawn_adapter(ctx, tx, cancel.clone()).unwrap();
            assert!(
                matches!(next(&mut events).await, AdapterEvent::CursorUpdate { key, value } if key == "imessage_rowid" && value == "1")
            );
            assert!(
                matches!(next(&mut events).await, AdapterEvent::Status { status: ImChannelStatus::Connected, bot_username: Some(name), .. } if name == "macOS Messages")
            );

            db.execute_batch(
                "INSERT INTO message VALUES ('dm-id', 'private text', NULL, 1, 0);
                 INSERT INTO message VALUES ('group-id', NULL, NULL, 2, 0);
                 INSERT INTO message VALUES ('style-id', 'style identifies group', NULL, 2, 0);
                 INSERT INTO message VALUES ('outbound', 'ignore my echo', NULL, NULL, 1);
                 INSERT INTO chat_message_join VALUES (1, 2), (2, 3), (3, 4), (1, 5);
                 INSERT INTO message_attachment_join VALUES (3, 1), (3, 2);",
            )
            .unwrap();
            db.execute(
                "UPDATE message SET attributedBody = ?1 WHERE ROWID = 3",
                [attributed_body("群聊 👋\u{fffc}")],
            )
            .unwrap();
            for path in [&attachment, &oversized] {
                db.execute(
                    "INSERT INTO attachment VALUES (?1, 'image/png', 'transfer.png')",
                    params![path.to_str().unwrap()],
                )
                .unwrap();
            }

            let AdapterEvent::Inbound(dm) = next(&mut events).await else {
                panic!("missing DM")
            };
            assert_eq!(
                (
                    dm.chat_id.as_str(),
                    dm.platform_message_id.as_str(),
                    dm.sender_id.as_str(),
                    dm.text.as_str()
                ),
                (
                    "iMessage;-;+15550001234",
                    "dm-id",
                    "+15550001234",
                    "private text"
                )
            );
            assert!(!dm.is_group && dm.mentioned_bot);
            let AdapterEvent::Inbound(group) = next(&mut events).await else {
                panic!("missing group message")
            };
            assert_eq!(
                (
                    group.chat_id.as_str(),
                    group.platform_message_id.as_str(),
                    group.sender_id.as_str(),
                    group.text.as_str()
                ),
                (
                    "iMessage;+;group",
                    "group-id",
                    "person@example.org",
                    "群聊 👋"
                )
            );
            assert!(group.is_group && !group.mentioned_bot);
            assert!(group.attachments.is_empty());
            assert_eq!(group.pending_attachments.len(), 1);
            assert!(std::fs::read_dir(&inbox).is_err());
            let attachment = outbound
                .download_pending_attachment(&group.pending_attachments[0], &inbox)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(attachment.file_name, "transfer.png");
            assert_eq!(attachment.mime_type.as_deref(), Some("image/png"));
            assert!(Path::new(&attachment.local_path).starts_with(&inbox));
            assert_eq!(std::fs::read(&attachment.local_path).unwrap(), b"png data");
            assert!(
                matches!(next(&mut events).await, AdapterEvent::Inbound(message)
                if message.is_group && message.platform_message_id == "style-id")
            );
            assert!(
                matches!(next(&mut events).await, AdapterEvent::CursorUpdate { key, value } if key == "imessage_rowid" && value == "4")
            );
            cancel.cancel();
            assert!(tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .is_none());
        }

        #[tokio::test]
        async fn connection_check_requires_the_messages_table_and_database_reader_is_read_only() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("chat.db");
            let db = fixture(&path);
            let result = test_connection(&options(&path)).await;
            assert!(result.ok);
            assert_eq!(result.bot_username.as_deref(), Some("macOS Messages"));
            let write = read_database(path.clone(), |reader| {
                reader.execute("DELETE FROM message", [])
            })
            .await;
            assert!(write.unwrap_err().contains("readonly"));
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM message", [], |row| row
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
            let missing = test_connection(&options(&dir.path().join("missing.db"))).await;
            assert!(!missing.ok);
            assert_eq!(missing.message, DISK_ACCESS);
            let empty = dir.path().join("empty.db");
            Connection::open(&empty).unwrap();
            let empty = test_connection(&options(&empty)).await;
            assert!(!empty.ok);
            assert!(empty.message.contains("no such table: message"));
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub use unsupported::{spawn, test_connection};

#[cfg(not(target_os = "macos"))]
mod unsupported {
    use std::sync::Arc;

    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::super::super::types::{
        ImChannelStatus, ImOutboundTarget, ImPlatform, ImPlatformOptions, ImTestResult,
    };
    use super::super::{
        connection_test_result, AdapterEvent, BoxFuture, ChannelRuntimeContext, ImOutboundClient,
    };

    const UNSUPPORTED: &str = "iMessage 渠道仅支持在 macOS 上运行";

    struct Imessage;

    impl ImOutboundClient for Imessage {
        fn platform(&self) -> ImPlatform {
            ImPlatform::Imessage
        }

        fn send_text<'a>(
            &'a self,
            _: &'a ImOutboundTarget,
            _: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async { Err(UNSUPPORTED.into()) })
        }
    }

    pub fn spawn(
        _ctx: ChannelRuntimeContext,
        events: mpsc::UnboundedSender<AdapterEvent>,
        cancel: CancellationToken,
    ) -> Arc<dyn ImOutboundClient> {
        let _ = events.send(AdapterEvent::Status {
            status: ImChannelStatus::Error,
            error: Some(UNSUPPORTED.into()),
            bot_username: None,
            reconnect_attempt: 0,
        });
        tauri::async_runtime::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = events.closed() => {}
            }
        });
        Arc::new(Imessage)
    }

    pub async fn test_connection(_options: &ImPlatformOptions) -> ImTestResult {
        connection_test_result(Err(UNSUPPORTED.into()))
    }
}
