use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
};

use base64::{engine::general_purpose, Engine as _};
use tauri::AppHandle;
use uuid::Uuid;

use crate::chat::model::MessagePart;
use crate::mcp::types::ChatToolArtifact;

use super::storage::conversation_attachments_dir;
use super::{Attachment, ChatMessage};

const MAX_ATTACHMENT_PREVIEW_BYTES: u64 = 12 * 1024 * 1024;
const MAX_PASTED_IMAGE_BYTES: usize = 12 * 1024 * 1024;
const MAX_PASTED_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

/// 内存文本附件（粘贴长文本自动生成的虚拟 txt）：正文只存在于请求内存、不落盘。
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TextAttachmentInput {
    pub name: String,
    pub content: String,
}

/// 判断是否为内存虚拟文本附件：path 以 `memory://` 标记（正文不落盘，仅持久化附件记录）。
pub(crate) fn is_memory_text_attachment(attachment: &Attachment) -> bool {
    attachment.path.starts_with("memory://")
}

pub(crate) enum PastedImageSave {
    Saved {
        path: PathBuf,
        name: String,
        mime_type: &'static str,
    },
    Failed {
        error: String,
    },
}

pub(crate) enum PastedAttachmentSave {
    Saved { path: PathBuf, name: String },
    Failed { error: String },
}

pub(crate) fn save_pasted_image(
    name: &str,
    mime_type: &str,
    data_base64: &str,
) -> Result<PastedImageSave, String> {
    let mime = normalize_pasted_image_mime(mime_type)?;
    let ext = extension_for_image_mime(mime);
    let mut safe_name = sanitize_attachment_name(name);
    if attachment_type_for_name(&safe_name) != "image" {
        safe_name = format!("{safe_name}.{ext}");
    }

    let payload = data_base64.trim();
    if payload.is_empty() {
        return Ok(PastedImageSave::Failed {
            error: "剪贴板图片为空".to_string(),
        });
    }

    let bytes = match general_purpose::STANDARD.decode(payload) {
        Ok(bytes) => bytes,
        Err(err) => {
            return Ok(PastedImageSave::Failed {
                error: format!("解析剪贴板图片失败: {err}"),
            });
        }
    };
    if bytes.len() > MAX_PASTED_IMAGE_BYTES {
        return Ok(PastedImageSave::Failed {
            error: "剪贴板图片过大，无法添加".to_string(),
        });
    }

    let (path, saved_name) = write_pasted_attachment_bytes(&safe_name, &bytes)
        .map_err(|e| format!("保存剪贴板图片失败: {e}"))?;

    Ok(PastedImageSave::Saved {
        path,
        name: saved_name,
        mime_type: mime,
    })
}

pub(crate) fn save_pasted_attachment(
    name: &str,
    data_base64: &str,
) -> Result<PastedAttachmentSave, String> {
    let safe_name = sanitize_attachment_name(name);
    if !is_attachable_file_name(&safe_name) {
        return Ok(PastedAttachmentSave::Failed {
            error: "无效的文件名".to_string(),
        });
    }

    let payload = data_base64.trim();
    if payload.is_empty() {
        return Ok(PastedAttachmentSave::Failed {
            error: "剪贴板附件为空".to_string(),
        });
    }

    let bytes = match general_purpose::STANDARD.decode(payload) {
        Ok(bytes) => bytes,
        Err(err) => {
            return Ok(PastedAttachmentSave::Failed {
                error: format!("解析剪贴板附件失败: {err}"),
            });
        }
    };
    if bytes.len() > MAX_PASTED_ATTACHMENT_BYTES {
        return Ok(PastedAttachmentSave::Failed {
            error: "剪贴板附件过大，无法添加".to_string(),
        });
    }

    let (path, saved_name) = write_pasted_attachment_bytes(&safe_name, &bytes)?;
    Ok(PastedAttachmentSave::Saved {
        path,
        name: saved_name,
    })
}

fn write_pasted_attachment_bytes(name: &str, bytes: &[u8]) -> Result<(PathBuf, String), String> {
    let dir = std::env::temp_dir().join("kivio-chat-paste");
    fs::create_dir_all(&dir).map_err(|e| format!("创建临时附件目录失败: {e}"))?;
    let file_name = format!("paste-{}-{}", Uuid::new_v4(), name);
    let path = dir.join(&file_name);
    fs::write(&path, bytes).map_err(|e| format!("保存剪贴板附件失败: {e}"))?;
    Ok((path, name.to_string()))
}

pub(crate) fn is_attachable_file_name(name: &str) -> bool {
    !name.trim().is_empty()
}

pub(crate) fn resolve_attachment_file_path(
    app: &AppHandle,
    conversation_id: Option<&str>,
    path: &str,
) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err("附件路径为空".to_string());
    }

    let candidate = PathBuf::from(path);
    if candidate.is_absolute() {
        if candidate.is_file() || candidate.is_dir() {
            return Ok(candidate);
        }
        return Err(format!("附件不存在: {path}"));
    }

    if let Some(conversation_id) = conversation_id {
        if path.contains('/') || path.contains('\\') {
            return Err("无效的附件路径".to_string());
        }
        let dir = conversation_attachments_dir(app, conversation_id)?;
        let full = dir.join(path);
        if !full.is_file() && !full.is_dir() {
            return Err(format!("附件不存在: {path}"));
        }
        return Ok(full);
    }

    if !candidate.is_file() && !candidate.is_dir() {
        return Err(format!("文件不存在: {path}"));
    }
    Ok(candidate)
}

fn normalize_pasted_image_mime(mime_type: &str) -> Result<&'static str, String> {
    match mime_type.trim().to_ascii_lowercase().as_str() {
        "image/png" => Ok("image/png"),
        "image/jpeg" | "image/jpg" => Ok("image/jpeg"),
        "image/gif" => Ok("image/gif"),
        "image/webp" => Ok("image/webp"),
        "image/bmp" => Ok("image/bmp"),
        "image/tiff" => Ok("image/tiff"),
        "image/heic" => Ok("image/heic"),
        "image/heif" => Ok("image/heif"),
        _ => Err("仅支持粘贴图片".to_string()),
    }
}

fn extension_for_image_mime(mime_type: &str) -> &'static str {
    match mime_type {
        "image/svg+xml" => "svg",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        "image/heic" => "heic",
        "image/heif" => "heif",
        _ => "png",
    }
}

pub(crate) fn mime_type_for_attachment(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "pdf" => "application/pdf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsm" => "application/vnd.ms-excel.sheet.macroenabled.12",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "txt" => "text/plain",
        "md" => "text/markdown",
        _ => "application/octet-stream",
    }
}

pub(crate) fn read_attachment_thumbnail(path: &Path) -> Result<String, String> {
    let metadata = fs::metadata(path).map_err(|e| format!("读取附件信息失败: {e}"))?;
    if metadata.len() > MAX_ATTACHMENT_PREVIEW_BYTES {
        return Err("附件过大，无法在界面内预览".to_string());
    }
    // Animated and vector formats keep their existing browser preview behavior.
    let extension = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    if extension.eq_ignore_ascii_case("gif")
        || extension.eq_ignore_ascii_case("svg")
        || extension.eq_ignore_ascii_case("webp")
    {
        return read_attachment_as_data_url(path);
    }
    let bytes = fs::read(path).map_err(|e| format!("读取附件失败: {e}"))?;
    // shortcut: browser-only formats retain full previews until the native decoder supports them.
    make_thumbnail_data_url(&bytes).map_or_else(|| read_attachment_as_data_url(path), Ok)
}

pub(crate) fn read_attachment_as_data_url(path: &Path) -> Result<String, String> {
    let metadata = fs::metadata(path).map_err(|e| format!("读取附件信息失败: {e}"))?;
    if metadata.len() > MAX_ATTACHMENT_PREVIEW_BYTES {
        return Err("附件过大，无法在界面内预览".to_string());
    }
    let bytes = fs::read(path).map_err(|e| format!("读取附件失败: {e}"))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("attachment");
    let mime = mime_type_for_attachment(file_name);
    let encoded = general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

// 图片可保留缩略预览；非图片无论大小都只保留文件引用。
const ARTIFACT_INLINE_THRESHOLD_BYTES: usize = 32 * 1024;
// 缩略图最长边像素：列表里只需要小预览，原图点开时再按 path 懒加载。
const ARTIFACT_THUMBNAIL_MAX_DIM: u32 = 256;

/// 把一条消息里内联的大 artifact（含 `tool_calls` 内的）外置到对话附件目录：
/// 原文件写盘并置 `path`；图片的 `data_url` 替换为缩略图，其他类型留空。
/// 返回是否发生了修改。已带 `path` 且文件在盘上的 artifact 只缩 `data_url` 不再写盘，
/// 因此可重复安全调用（极噪的图缩略后可能仍超阈值、被再缩一次，幂等无害）。
pub(crate) fn externalize_message_artifacts(
    app: &AppHandle,
    conversation_id: &str,
    message: &mut ChatMessage,
) -> bool {
    let mut changed = false;
    for artifact in message.artifacts.iter_mut() {
        changed |= externalize_artifact(app, conversation_id, artifact);
    }
    for tool_call in message.tool_calls.iter_mut() {
        for artifact in tool_call.artifacts.iter_mut() {
            changed |= externalize_artifact(app, conversation_id, artifact);
        }
    }
    changed |= externalize_model_message_images(app, conversation_id, message);
    changed |= externalize_api_message_images(app, conversation_id, message);
    changed
}

/// 图片外置文件名前缀。`msgimg-<sha256 前 16 位>.<ext>`：内容寻址 ⇒ 同一张图被
/// `read` 看 N 次只落一个文件（实测同图读 3 次曾在 JSON 里存 3 份 2.5MB base64）。
const MODEL_IMAGE_FILE_PREFIX: &str = "msgimg-";

/// 把 `model_messages` 里 `MessagePart::Image` 的 base64 外置到会话附件目录：
/// 字节按内容哈希写盘、`path` 置文件名、`data` 清空。返回是否发生修改。
///
/// **这是"会话 JSON 里绝不出现 base64"的落地点**。`model_messages` 是模型看到的完整
/// 转录，模型每看一张图就有一份整图 base64 被追加进去并随消息落盘；`artifacts` 那条
/// 路径早就外置了，唯独这里漏了，于是一张 1.8MB 截图读三次 = 7.57MB JSON（占文件
/// 99.8%），而每轮工具执行完的部分快照都要整本读 + clone + 序列化 + fsync 一遍。
///
/// 已有 `path` 的部件直接跳过 ⇒ 可重复安全调用（每次落盘都会跑）。写盘失败保守留着
/// base64 不动：宁可文件大，也不要让模型丢一张已经看过的图。
fn externalize_model_message_images(
    app: &AppHandle,
    conversation_id: &str,
    message: &mut ChatMessage,
) -> bool {
    if !message_has_model_message_image_to_externalize(message) {
        return false;
    }
    let Ok(dir) = conversation_attachments_dir(app, conversation_id) else {
        return false;
    };
    externalize_model_message_images_in_dir(&dir, &mut message.model_messages)
}

/// [`externalize_model_message_images`] 的纯目录版（可单测，不需要 `AppHandle`）。
fn externalize_model_message_images_in_dir(
    dir: &Path,
    messages: &mut [crate::chat::model::ModelMessage],
) -> bool {
    let mut changed = false;
    for model_message in messages.iter_mut() {
        for part in model_message.content.iter_mut() {
            if let MessagePart::GeminiNativePart { part, path, .. } = part {
                if let Some(file) = externalize_gemini_image(dir, part) {
                    *path = Some(file);
                    changed = true;
                }
                continue;
            }
            if let MessagePart::ImageUrl { url, .. } = part {
                let mut wire = vec![
                    serde_json::json!({"content":[{"type":"image_url", "image_url":{"url":url}}]}),
                ];
                if externalize_api_message_images_in_dir(dir, &mut wire) {
                    *url = wire[0]["content"][0]["image_url"]["url"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    changed = true;
                }
                continue;
            }
            if let MessagePart::ToolResult { artifacts, .. } = part {
                for artifact in artifacts {
                    changed |= externalize_artifact_in_dir(dir, artifact);
                }
                continue;
            }
            let (MessagePart::Image {
                mime_type,
                data,
                path,
                ..
            }
            | MessagePart::Video {
                mime_type,
                data,
                path,
            }) = part
            else {
                continue;
            };
            if path.as_deref().is_some_and(|p| !p.is_empty()) || data.is_empty() {
                continue;
            }
            let Ok(bytes) = general_purpose::STANDARD.decode(data.as_bytes()) else {
                continue; // 解不出来就别动，保守留着原样
            };
            let file_name = format!(
                "{MODEL_IMAGE_FILE_PREFIX}{}.{}",
                &sha256_hex(&bytes)[..16],
                extension_for_media_mime(&normalize_stored_image_mime(mime_type))
            );
            let dest = dir.join(&file_name);
            // 内容寻址：同哈希同内容，已存在就直接复用，不重复写盘。
            if !dest.exists() && fs::write(&dest, &bytes).is_err() {
                continue;
            }
            *path = Some(file_name);
            data.clear();
            changed = true;
        }
    }
    changed
}

fn inline_gemini_image(part: &serde_json::Value) -> Option<(&str, &str)> {
    let inline = part.get("inlineData")?;
    let mime = inline["mimeType"].as_str().unwrap_or("image/png");
    let data = inline["data"].as_str().filter(|s| !s.is_empty())?;
    mime.starts_with("image/").then_some((mime, data))
}

fn externalize_gemini_image(dir: &Path, part: &mut serde_json::Value) -> Option<String> {
    let (mime, data) = inline_gemini_image(part)?;
    let bytes = general_purpose::STANDARD.decode(data).ok()?;
    // Use the same content address as the generated image shown in the UI.
    let file = format!(
        "artifact-{}.{}",
        sha256_hex(&bytes),
        extension_for_image_mime(mime)
    );
    write_artifact_bytes(dir, &file, &bytes).ok()?;
    part["inlineData"]["data"] = serde_json::Value::String(String::new());
    Some(file)
}

fn rehydrate_gemini_image(dir: &Path, part: &mut serde_json::Value, file: &str) {
    let Some(data) = part
        .pointer_mut("/inlineData/data")
        .filter(|data| data.as_str() == Some(""))
    else {
        return;
    };
    let path = Path::new(file);
    if path.file_name().is_none_or(|name| name != path.as_os_str())
        || file.contains(['/', '\\', ':'])
    {
        return;
    }
    let path = dir.join(path);
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
        if let Ok(bytes) = fs::read(path) {
            *data = general_purpose::STANDARD.encode(bytes).into();
        }
    }
}

/// 廉价预扫描：`model_messages` 里有没有"带 base64 且没 path"的图片部件。
pub(crate) fn message_has_model_message_image_to_externalize(message: &ChatMessage) -> bool {
    message.model_messages.iter().any(|model_message| {
        model_message.content.iter().any(|part| {
            if let MessagePart::GeminiNativePart { part, .. } = part {
                return inline_gemini_image(part).is_some();
            }
            if let MessagePart::ToolResult { artifacts, .. } = part {
                return artifacts
                    .iter()
                    .any(|artifact| parse_data_url(artifact.data_url.trim()).is_some());
            }
            if let MessagePart::ImageUrl { url, .. } = part {
                return parse_data_url(url).is_some();
            }
            matches!(
                part,
                MessagePart::Image { data, path, .. } | MessagePart::Video { data, path, .. }
                    if !data.is_empty() && path.as_deref().is_none_or(|p| p.is_empty())
            )
        })
    })
}

pub(crate) fn externalize_history_media(
    app: &AppHandle,
    conversation_id: &str,
    history: &mut kivio_agent_sdk::agent::SessionHistory,
) -> Result<(), String> {
    let Ok(dir) = conversation_attachments_dir(app, conversation_id) else {
        return Ok(());
    };
    externalize_history_media_in_dir(&dir, history)
}

pub(crate) fn externalize_history_media_in_dir(
    dir: &Path,
    history: &mut kivio_agent_sdk::agent::SessionHistory,
) -> Result<(), String> {
    super::session_history::map_history_messages(history, |message| {
        if let Some(model) = message.model_message_mut() {
            externalize_model_message_images_in_dir(dir, std::slice::from_mut(model));
        }
    })
}

pub(crate) fn copy_builtin_conversation_resources(
    app: &AppHandle,
    source_id: &str,
    conversation: &mut super::Conversation,
) -> Result<(), String> {
    let Some(state) = &conversation.builtin_history else {
        return Ok(());
    };
    let source = conversation_attachments_dir(app, source_id)?;
    let target = conversation_attachments_dir(app, &conversation.id)?;
    copy_history_resources_in_dirs(&source, &target, state.snapshot.history())?;
    super::storage::rewrite_conversation_artifact_paths(conversation, &[(source, target)])?;
    Ok(())
}

fn copy_history_resources_in_dirs(
    source: &Path,
    target: &Path,
    history: &kivio_agent_sdk::agent::SessionHistory,
) -> Result<(), String> {
    let mut copied = std::collections::HashSet::new();
    for reference in history.attachment_references() {
        let Some(raw) = super::gc::local_attachment_reference(reference.reference) else {
            continue;
        };
        let path = Path::new(raw);
        let name = if path.is_absolute() {
            let Ok(relative) = path.strip_prefix(source) else {
                continue;
            };
            relative
        } else {
            path
        };
        if !matches!(
            name.components().next(),
            Some(std::path::Component::Normal(_))
        ) || name.components().count() != 1
            || name
                .to_str()
                .is_none_or(|name| name.contains(['/', '\\', ':']))
        {
            return Err(format!("Invalid session attachment reference: {raw}"));
        }
        if !copied.insert(name.to_path_buf()) {
            continue;
        }
        match fs::copy(source.join(name), target.join(name)) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("fork: missing session attachment {raw}: {error}");
            }
            Err(error) => return Err(format!("Copy session attachment {raw}: {error}")),
        }
    }
    Ok(())
}

pub(crate) fn externalize_builtin_history_media(
    app: &AppHandle,
    conversation_id: &str,
    state: &mut super::session_history::BuiltinHistory,
) -> Result<(), String> {
    let Ok(dir) = conversation_attachments_dir(app, conversation_id) else {
        return Ok(());
    };
    super::session_history::map_runtime_messages(state, |message| {
        if let Some(model) = message.model_message_mut() {
            externalize_model_message_images_in_dir(&dir, std::slice::from_mut(model));
        }
    })?;
    for branch in &mut state.archived_branches {
        for message in &mut branch.messages {
            externalize_message_artifacts(app, conversation_id, message);
        }
        if let Some(replay) = branch
            .context_state
            .summary
            .as_mut()
            .and_then(|s| s.replay.as_mut())
        {
            externalize_api_message_images_in_dir(&dir, &mut replay.messages);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn all_tree_resource_fixture() -> super::Conversation {
    use crate::chat::model::{ModelMessage, ModelRole};
    use kivio_agent_sdk::agent::{session::CompactionPlan, RuntimeMessage, SessionHistory};
    let image = |bytes: &[u8]| {
        RuntimeMessage::model(ModelMessage {
            role: ModelRole::User,
            content: vec![MessagePart::Image {
                mime_type: "image/png".into(),
                data: general_purpose::STANDARD.encode(bytes),
                path: None,
                detail: None,
            }],
        })
    };
    let mut history = SessionHistory::default();
    history.push(image(b"root"));
    let root = history.active_leaf();
    history.push(RuntimeMessage::model(ModelMessage {
        role: ModelRole::User,
        content: vec![MessagePart::Video {
            mime_type: "video/mp4".into(),
            data: general_purpose::STANDARD.encode(b"inactive"),
            path: None,
        }],
    }));
    history.push(RuntimeMessage::from_legacy(serde_json::json!({
        "role":"assistant", "content":"", "tool_calls":[{"id":"artifact-call", "type":"function", "function":{"name":"report", "arguments":"{}"}}],
    })).unwrap());
    history.push(RuntimeMessage::from_legacy(serde_json::json!({
        "role":"tool", "tool_call_id":"artifact-call", "content":"report", "artifacts":[{
            "name":"report.pdf", "mime_type":"application/pdf", "data_url":format!("data:application/pdf;base64,{}", general_purpose::STANDARD.encode(b"%PDF-tree")),
        }],
    })).unwrap());
    history.switch_branch(root).unwrap();
    history.push(RuntimeMessage::model(ModelMessage {
        role: ModelRole::User,
        content: vec![MessagePart::ImageUrl {
            url: format!(
                "data:image/png;base64,{}",
                general_purpose::STANDARD.encode(b"active")
            ),
            detail: None,
        }],
    }));
    history
        .compact(CompactionPlan {
            covered: 0..2,
            replacement: vec![image(b"compaction")],
        })
        .unwrap();
    history.reset_context(vec![image(b"reset")]).unwrap();
    let mut conversation: super::Conversation = serde_json::from_value(serde_json::json!({
        "id":"conv_one", "title":"tree", "provider_id":"p", "model":"m", "set_id":"set_one",
        "created_at":1, "updated_at":2, "messages":[],
    }))
    .unwrap();
    super::session_history::ensure_migrated(&mut conversation).unwrap();
    conversation.builtin_history.as_mut().unwrap().snapshot = history.snapshot().unwrap();
    conversation
}

/// [`externalize_model_message_images`] 的逆操作：按 `path` 读盘把 base64 填回 `data`，
/// 供回放发给模型。文件缺失/读失败就留空，由适配器换成
/// [`crate::chat::model::MISSING_IMAGE_PLACEHOLDER`] 文本（绝不发空 base64，provider 会 400）。
///
/// 在 `build_chat_api_messages` 展开 `model_messages` 之前调用；只动传入的内存副本。
pub(crate) fn rehydrate_model_message_images(
    app: &AppHandle,
    conversation_id: &str,
    messages: &mut [crate::chat::model::ModelMessage],
) {
    if !messages.iter().any(|model_message| {
        model_message.content.iter().any(|part| {
            if let MessagePart::GeminiNativePart { part, path:Some(_), .. } = part {
                return inline_gemini_image(part).is_none();
            }
            if let MessagePart::ImageUrl { url, .. } = part {
                return url.starts_with(ATTACHMENT_URI_SCHEME);
            }
            matches!(part, MessagePart::Image { data, path, .. } | MessagePart::Video { data, path, .. }
                if data.is_empty() && path.as_deref().is_some_and(|p| !p.is_empty()))
        })
    }) {
        return;
    }
    let Ok(dir) = conversation_attachments_dir(app, conversation_id) else {
        return;
    };
    rehydrate_model_message_images_in_dir(&dir, messages);
}

/// [`rehydrate_model_message_images`] 的纯目录版（可单测，不需要 `AppHandle`）。
fn rehydrate_model_message_images_in_dir(
    dir: &Path,
    messages: &mut [crate::chat::model::ModelMessage],
) {
    for model_message in messages.iter_mut() {
        for part in model_message.content.iter_mut() {
            if let MessagePart::GeminiNativePart {
                part,
                path: Some(path),
                ..
            } = part
            {
                rehydrate_gemini_image(dir, part, path);
                continue;
            }
            if let MessagePart::ImageUrl { url, detail } = part {
                if let Some((mime_type, file_name)) = parse_attachment_uri(url) {
                    let data = fs::read(dir.join(file_name))
                        .map(|bytes| general_purpose::STANDARD.encode(bytes))
                        .unwrap_or_default();
                    *part = MessagePart::Image {
                        mime_type,
                        data,
                        path: Some(file_name.to_owned()),
                        detail: detail.clone(),
                    };
                }
                continue;
            }
            let (MessagePart::Image { data, path, .. } | MessagePart::Video { data, path, .. }) =
                part
            else {
                continue;
            };
            if !data.is_empty() {
                continue;
            }
            let Some(file_name) = path.as_deref().filter(|p| !p.is_empty()) else {
                continue;
            };
            let path = Path::new(file_name);
            let relative = if path.is_absolute() {
                let Ok(relative) = path.strip_prefix(dir) else {
                    continue;
                };
                relative
            } else {
                path
            };
            // Persisted absolute references must stay directly inside this conversation's directory.
            if relative.components().count() != 1
                || !matches!(
                    relative.components().next(),
                    Some(std::path::Component::Normal(_))
                )
            {
                continue;
            }
            if let Ok(bytes) = fs::read(dir.join(relative)) {
                *data = general_purpose::STANDARD.encode(bytes);
            }
        }
    }
}

/// 外置后写在 `api_messages` 图片部件 url 位置的哨兵 URI：`kivio-attachment://<mime>/<文件名>`。
///
/// 为什么要自造一个 scheme 而不是直接塞文件名：`api_messages` 是**原始 wire JSON**
/// （`Vec<Value>`），没有 `MessagePart` 那样的结构化 `path` 字段可用。哨兵必须
/// ① 不含 base64、② 能原样还原出 `data:<mime>;base64,<payload>`（mime 不能靠扩展名猜，
/// `image/jpeg` 与 `.jpg` 不是双射）、③ 一眼能认出不是真 URL（免得漏 rehydrate 时被
/// 当成远程图发出去）。
const ATTACHMENT_URI_SCHEME: &str = "kivio-attachment://";

/// `api_messages` 里可能出现的图片部件 `type`（与 `agent::prepare::IMAGE_PART_TYPES` 同口径）。
const API_IMAGE_PART_TYPES: [&str; 4] = ["image_url", "input_image", "image", "video_url"];

/// 把 `api_messages`（OpenAI wire 格式的隐藏转录）里的图片 base64 外置。
///
/// **为什么它和 `model_messages` 都要处理**：中断草稿（`stream_outcome == "interrupted"`）
/// 是唯一同时持有两份转录的形态（`commands/messages.rs::persist_partial_assistant_snapshot`
/// 两个字段都填，因为「继续」要靠它恢复工具上下文）。只外置 `model_messages` 的话，
/// 「读了图之后点停止」这条路径照样把整张 base64 落进 JSON —— 同一个 bug 的另一半。
///
/// 完成态消息走 `build_assistant_message`，`model_messages` 非空时 `api_messages` 会被清空，
/// 所以那条路径上这个函数是空转（廉价谓词直接返回）。
fn externalize_api_message_images(
    app: &AppHandle,
    conversation_id: &str,
    message: &mut ChatMessage,
) -> bool {
    if !message_has_api_message_image_to_externalize(message) {
        return false;
    }
    let Ok(dir) = conversation_attachments_dir(app, conversation_id) else {
        return false;
    };
    externalize_api_message_images_in_dir(&dir, &mut message.api_messages)
}

/// [`externalize_api_message_images`] 的纯目录版（可单测，不需要 `AppHandle`）。
fn externalize_api_message_images_in_dir(dir: &Path, messages: &mut [serde_json::Value]) -> bool {
    let mut changed = false;
    for message in messages.iter_mut() {
        for entry in message
            .get_mut("gemini_content")
            .and_then(serde_json::Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if entry["type"] == "gemini_native_part" {
                if let Some(file) = entry
                    .get_mut("part")
                    .and_then(|part| externalize_gemini_image(dir, part))
                {
                    entry["path"] = file.into();
                    changed = true;
                }
            }
        }
        for url_slot in api_message_image_url_slots(message) {
            let Some(url) = url_slot.as_str() else {
                continue;
            };
            let Some((mime, payload)) = parse_data_url(url.trim()) else {
                continue; // 已经是哨兵 / 远程 URL / 非 base64 → 不动
            };
            if !mime.starts_with("image/") && !mime.starts_with("video/") {
                continue;
            }
            let Ok(bytes) = general_purpose::STANDARD.decode(payload) else {
                continue;
            };
            let normalized = normalize_stored_image_mime(&mime);
            let file_name = format!(
                "{MODEL_IMAGE_FILE_PREFIX}{}.{}",
                &sha256_hex(&bytes)[..16],
                extension_for_media_mime(&normalized)
            );
            let dest = dir.join(&file_name);
            // 内容寻址 ⇒ 与 `model_messages` 侧同名同文件，两份转录引用同一张图不重复写盘。
            if !dest.exists() && fs::write(&dest, &bytes).is_err() {
                continue;
            }
            *url_slot = serde_json::Value::String(format!(
                "{ATTACHMENT_URI_SCHEME}{normalized}/{file_name}"
            ));
            changed = true;
        }
    }
    changed
}

/// 廉价预扫描：`api_messages` 里有没有内联 base64 图片。
pub(crate) fn message_has_api_message_image_to_externalize(message: &ChatMessage) -> bool {
    message.api_messages.iter().any(|api_message| {
        if api_message["gemini_content"]
            .as_array()
            .is_some_and(|parts| {
                parts.iter().any(|entry| {
                    entry["type"] == "gemini_native_part"
                        && inline_gemini_image(&entry["part"]).is_some()
                })
            })
        {
            return true;
        }
        let mut probe = api_message.clone();
        api_message_image_url_slots(&mut probe)
            .into_iter()
            .any(|slot| {
                slot.as_str()
                    .and_then(|url| parse_data_url(url.trim()))
                    .is_some_and(|(mime, _)| {
                        mime.starts_with("image/") || mime.starts_with("video/")
                    })
            })
    })
}

/// [`externalize_api_message_images`] 的逆操作：把哨兵 URI 还原成 `data:` URL。
///
/// 文件读不到就把整个部件换成文本占位符（与 `MessagePart` 侧的
/// [`crate::chat::model::MISSING_IMAGE_PLACEHOLDER`] 同语义）——绝不把
/// `kivio-attachment://` 原样发给 provider。
pub(crate) fn rehydrate_api_message_images(
    app: &AppHandle,
    conversation_id: &str,
    messages: &mut [serde_json::Value],
) {
    if !messages.iter().any(api_message_has_attachment_uri) {
        return;
    }
    let Ok(dir) = conversation_attachments_dir(app, conversation_id) else {
        return;
    };
    rehydrate_api_message_images_in_dir(&dir, messages);
}

fn api_message_has_attachment_uri(message: &serde_json::Value) -> bool {
    if message["gemini_content"].as_array().is_some_and(|parts| {
        parts
            .iter()
            .any(|entry| entry["type"] == "gemini_native_part" && entry["path"].is_string())
    }) {
        return true;
    }
    let mut probe = message.clone();
    api_message_image_url_slots(&mut probe)
        .into_iter()
        .any(|slot| {
            slot.as_str()
                .is_some_and(|url| url.starts_with(ATTACHMENT_URI_SCHEME))
        })
}

/// [`rehydrate_api_message_images`] 的纯目录版（可单测，不需要 `AppHandle`）。
fn rehydrate_api_message_images_in_dir(dir: &Path, messages: &mut [serde_json::Value]) {
    for message in messages.iter_mut() {
        for entry in message
            .get_mut("gemini_content")
            .and_then(serde_json::Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if entry["type"] == "gemini_native_part" {
                if let Some(file) = entry["path"].as_str().map(str::to_owned) {
                    if let Some(part) = entry.get_mut("part") {
                        rehydrate_gemini_image(dir, part, &file);
                    }
                }
            }
        }
        for url_slot in api_message_image_url_slots(message) {
            let Some(url) = url_slot.as_str() else {
                continue;
            };
            let Some((mime, file_name)) = parse_attachment_uri(url) else {
                continue;
            };
            match fs::read(dir.join(file_name)) {
                Ok(bytes) => {
                    let encoded = general_purpose::STANDARD.encode(bytes);
                    *url_slot = serde_json::Value::String(format!("data:{mime};base64,{encoded}"));
                }
                // 读不到：留下人类可读的说明。这里只能改 url 字段（拿不到 part 本体），
                // 而空 url / 残留哨兵都会被 provider 当成非法图片，所以退化成 data URL 形态的
                // 1x1 透明 PNG 不可行——直接置空串，由 `sanitize_api_message_for_model`
                // 之后的适配器按空 url 跳过该部件。
                Err(_) => {
                    *url_slot = serde_json::Value::String(String::new());
                }
            }
        }
    }
}

/// 解析哨兵 URI → `(mime, 文件名)`。
///
/// 严格要求 scheme 之后**恰好三段** `image/<subtype>/<文件名>`：`rsplit_once('/')` 那种松散
/// 切法会把 `image/png/../../etc/passwd` 切成 mime=`image/png/../..` + file=`passwd`
/// —— 文件名本身是安全的（单段，join 不会逃出目录），但那个 mime 会被原样拼进
/// `data:<mime>;base64,` 发给 provider。宁可整条拒绝。
fn parse_attachment_uri(url: &str) -> Option<(String, &str)> {
    let rest = url.strip_prefix(ATTACHMENT_URI_SCHEME)?;
    let mut segments = rest.split('/');
    let top = segments.next()?;
    let subtype = segments.next()?;
    let file_name = segments.next()?;
    if segments.next().is_some() {
        return None; // 多于三段 ⇒ 脏数据
    }
    if !matches!(top, "image" | "video") || subtype.is_empty() || file_name.is_empty() {
        return None;
    }
    // 文件名是外置时我们自己生成的，必须是单段、不含任何路径分量。
    if Path::new(file_name).components().count() != 1 {
        return None;
    }
    Some((format!("{top}/{subtype}"), file_name))
}

/// 收集一条 wire 消息里所有「装着图片 URL 的槽位」的可变引用。
///
/// 三种 wire 形状共用一个出口，免得每个调用方各写一遍 match：
/// - OpenAI Chat：`{type:"image_url", image_url:{url:"data:…"}}`
/// - Responses：`{type:"input_image", image_url:"data:…"}`（url 直接是字符串）
/// - 少数中转仿写：`{type:"image", image_url:…}`
///
/// Anthropic 的 `source.data` 形状**不在**此列：`api_messages` 按定义是 OpenAI 兼容转录
/// （`model_messages_from_openai_messages` 只认这几种），Anthropic 的块数组从不落到这里。
fn api_message_image_url_slots(message: &mut serde_json::Value) -> Vec<&mut serde_json::Value> {
    let mut slots = Vec::new();
    let Some(parts) = message.get_mut("content").and_then(|c| c.as_array_mut()) else {
        return slots;
    };
    for part in parts.iter_mut() {
        let is_image = part
            .get("type")
            .and_then(|t| t.as_str())
            .is_some_and(|kind| API_IMAGE_PART_TYPES.contains(&kind));
        if !is_image {
            continue;
        }
        let key = if part.get("type").and_then(serde_json::Value::as_str) == Some("video_url") {
            "video_url"
        } else {
            "image_url"
        };
        let Some(image_url) = part.get_mut(key) else {
            continue;
        };
        // 对象形（`image_url.url`）与字符串形（`image_url` 本身）都要覆盖。
        if image_url.is_object() {
            if let Some(url) = image_url.get_mut("url") {
                slots.push(url);
            }
        } else if image_url.is_string() {
            slots.push(image_url);
        }
    }
    slots
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn extension_for_media_mime(mime: &str) -> &str {
    match mime {
        "video/mp4" => "mp4",
        "video/mpeg" => "mpeg",
        "video/mov" => "mov",
        "video/avi" => "avi",
        "video/x-flv" => "flv",
        "video/webm" => "webm",
        "video/wmv" => "wmv",
        "video/3gpp" => "3gpp",
        _ => extension_for_image_mime(mime),
    }
}

/// 把 `MessagePart::Image` 的 mime 归一到 `extension_for_image_mime` 认识的形态
/// （它只匹配全小写、且 `image/jpg` 不在其列）。
fn normalize_stored_image_mime(mime_type: &str) -> String {
    let lowered = mime_type.trim().to_ascii_lowercase();
    if lowered == "image/jpg" {
        "image/jpeg".to_string()
    } else {
        lowered
    }
}
/// 图片按预览阈值检查；其他附件只要内联了内容就需外置，不按大小豁免。
/// 用于会话持久化的廉价预扫描——没有这类 artifact 就完全不必克隆对话。
/// 注意**不能**把"已带 path"当豁免条件：present_artifacts 这类已落盘的成果卡
/// 会同时带 path 和整图 data_url（曾让 10 条消息的会话膨胀到 54MB），
/// 有 path 只影响外置方式（免写盘、只缩 data_url），不影响是否需要外置。
pub(crate) fn message_has_inline_artifact_to_externalize(message: &ChatMessage) -> bool {
    let needs = |artifact: &ChatToolArtifact| match parse_data_url(artifact.data_url.trim()) {
        Some((mime, payload)) => {
            !mime.starts_with("image/")
                || decoded_base64_len(payload) > ARTIFACT_INLINE_THRESHOLD_BYTES
        }
        None => false,
    };
    message.artifacts.iter().any(needs)
        || message
            .tool_calls
            .iter()
            .any(|tool_call| tool_call.artifacts.iter().any(needs))
}

fn externalize_artifact(
    app: &AppHandle,
    conversation_id: &str,
    artifact: &mut ChatToolArtifact,
) -> bool {
    let dir = match conversation_attachments_dir(app, conversation_id) {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    externalize_artifact_in_dir(&dir, artifact)
}

/// [`externalize_artifact`] 的纯目录版（可单测，不需要 `AppHandle`）。
fn externalize_artifact_in_dir(dir: &Path, artifact: &mut ChatToolArtifact) -> bool {
    let Some((mime, payload)) = parse_data_url(artifact.data_url.trim()) else {
        return false;
    };
    let is_image = mime.starts_with("image/");
    let Ok(bytes) = general_purpose::STANDARD.decode(payload) else {
        return false;
    };
    if is_image && bytes.len() <= ARTIFACT_INLINE_THRESHOLD_BYTES {
        return false;
    }

    // 已带 path 且文件在盘上（present_artifacts 等已落盘的成果卡）：字节不必再写一份，
    // 只把整图 data_url 缩成缩略图。相对 path（外置附件的裸文件名）解析到附件目录，
    // 带分隔符的按绝对路径原样查。文件丢了就落回下面的写盘分支，把 path 重指过去。
    if let Some(existing) = artifact
        .path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let on_disk = if existing.contains('/') || existing.contains('\\') {
            Path::new(existing).is_file()
        } else {
            dir.join(existing).is_file()
        };
        if on_disk {
            let preview = if is_image {
                make_thumbnail_data_url(&bytes).unwrap_or_default()
            } else {
                String::new()
            };
            if artifact.data_url == preview {
                return false;
            }
            if !is_image && !Path::new(existing).is_absolute() {
                artifact.path = Some(dir.join(existing).to_string_lossy().into_owned());
            }
            artifact.size_bytes = artifact.size_bytes.or(Some(bytes.len() as u64));
            artifact.data_url = preview;
            return true;
        }
    }

    let file_name = format!(
        "artifact-{}.{}",
        sha256_hex(&bytes),
        if is_image {
            extension_for_image_mime(&mime)
        } else {
            Path::new(&artifact.name)
                .extension()
                .and_then(|ext| ext.to_str())
                .filter(|ext| {
                    !ext.is_empty()
                        && ext.len() <= 10
                        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                .unwrap_or("bin")
        }
    );
    if write_artifact_bytes(dir, &file_name, &bytes).is_err() {
        return false;
    }

    artifact.size_bytes = Some(bytes.len() as u64);
    artifact.data_url = if is_image {
        make_thumbnail_data_url(&bytes).unwrap_or_default()
    } else {
        String::new()
    };
    artifact.path = Some(if is_image {
        file_name
    } else {
        // Generated file chips open through the OS and require an absolute path.
        dir.join(file_name).to_string_lossy().into_owned()
    });
    true
}

fn write_artifact_bytes(dir: &Path, file_name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let destination = dir.join(file_name);
    if destination.is_file() {
        return Ok(());
    }
    let temporary = dir.join(format!("{file_name}.{}.tmp", Uuid::new_v4()));
    let result = fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, destination));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

/// 解析 `data:<mime>;base64,<payload>`，返回 (小写 mime, payload)。非 base64 data URL 返回 None。
fn parse_data_url(data_url: &str) -> Option<(String, &str)> {
    let rest = data_url.strip_prefix("data:")?;
    let comma = rest.find(',')?;
    let meta = &rest[..comma];
    if !meta.contains("base64") {
        return None;
    }
    let mime = meta.split(';').next().unwrap_or("").to_ascii_lowercase();
    Some((mime, &rest[comma + 1..]))
}

/// 不真正解码，估算 base64 payload 的解码字节数(用于阈值预扫描)。
fn decoded_base64_len(payload: &str) -> usize {
    let len = payload.trim_end_matches('=').len();
    len / 4 * 3 + (len % 4).saturating_sub(1)
}

/// 用已有的 `image` crate 生成 PNG 缩略图的内联 data URL。解码/编码失败返回 None。
/// 也被 `native_tools::sandbox_exports` 用于成果卡：图片在出生点就只内联缩略图。
pub(crate) fn make_thumbnail_data_url(bytes: &[u8]) -> Option<String> {
    let img = super::image_prep::decode_oriented(bytes)?;
    let thumb = img.thumbnail(ARTIFACT_THUMBNAIL_MAX_DIM, ARTIFACT_THUMBNAIL_MAX_DIM);
    let mut buf = Cursor::new(Vec::new());
    thumb.write_to(&mut buf, image::ImageFormat::Png).ok()?;
    Some(format!(
        "data:image/png;base64,{}",
        general_purpose::STANDARD.encode(buf.get_ref())
    ))
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InspectedAttachment {
    pub path: String,
    pub name: String,
    #[serde(rename = "type")]
    pub attachment_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

pub(crate) fn inspect_attachment_sources<I, S>(paths: I) -> Vec<InspectedAttachment>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    paths
        .into_iter()
        .filter_map(|source| inspect_attachment_source(Path::new(source.as_ref())))
        .collect()
}

fn inspect_attachment_source(source_path: &Path) -> Option<InspectedAttachment> {
    let original_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("attachment")
        .to_string();
    let metadata = source_path.metadata().ok()?;
    let attachment_type = if metadata.is_dir() {
        "folder".to_string()
    } else if metadata.is_file() {
        if !is_attachable_file_name(&original_name) {
            return None;
        }
        attachment_type_for_name(&original_name).to_string()
    } else {
        return None;
    };
    Some(InspectedAttachment {
        path: source_path.to_string_lossy().into_owned(),
        name: original_name,
        attachment_type,
        size_bytes: metadata.is_file().then(|| metadata.len()),
    })
}

/// Persist one dropped/picked path. Files are copied into the conversation
/// attachments dir; folders stay at their native path (no tree copy).
fn persist_source_attachment(source_path: &Path, dest_dir: &Path) -> Result<Attachment, String> {
    let source = source_path.display().to_string();
    if source_path.is_dir() {
        let original_name = source_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("attachment");
        return Ok(Attachment {
            id: format!("att_{}", Uuid::new_v4()),
            attachment_type: "folder".to_string(),
            name: original_name.to_string(),
            path: source,
            content: None,
        });
    }
    if !source_path.is_file() {
        return Err(format!("附件不存在或不是文件: {source}"));
    }

    let id = format!("att_{}", Uuid::new_v4());
    let original_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("attachment");
    let safe_name = sanitize_attachment_name(original_name);
    let stored_name = format!("{}-{}", id, safe_name);
    let dest = dest_dir.join(&stored_name);
    fs::copy(source_path, &dest).map_err(|e| format!("保存附件失败: {e}"))?;

    Ok(Attachment {
        id,
        attachment_type: attachment_type_for_name(original_name).to_string(),
        name: original_name.to_string(),
        path: stored_name,
        content: None,
    })
}

pub(crate) fn save_message_attachments(
    app: &AppHandle,
    conversation_id: &str,
    attachment_paths: Vec<String>,
) -> Result<Vec<Attachment>, String> {
    let mut attachments = Vec::new();
    if attachment_paths.is_empty() {
        return Ok(attachments);
    }

    let dir = conversation_attachments_dir(app, conversation_id)?;
    for source in attachment_paths {
        attachments.push(persist_source_attachment(Path::new(&source), &dir)?);
    }

    Ok(attachments)
}

fn sanitize_attachment_name(name: &str) -> String {
    // Keep Unicode letters/digits (CJK, etc.). Only replace path separators and
    // other non-identifier junk — ASCII-only used to store 销售报表.xlsx as
    // att_<id>-________.xlsx (or even lose the extension after trim).
    let sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches(['.', ' ', '_']).trim();
    if trimmed.is_empty() {
        "attachment".to_string()
    } else {
        trimmed.to_string()
    }
}

fn attachment_type_for_name(name: &str) -> &'static str {
    if super::video::mime_for_name(name).is_some() {
        return "video";
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tiff" | "tif" | "heic" | "heif" => {
            "image"
        }
        _ => "file",
    }
}

fn attachment_type_label(attachment_type: &str) -> &'static str {
    match attachment_type {
        "image" => "图片",
        "video" => "视频",
        "folder" => "文件夹",
        _ => "文件",
    }
}

fn is_folder_attachment(attachment: &Attachment) -> bool {
    attachment.attachment_type == "folder"
}

fn attachment_extension(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn attachment_format_label(attachment: &Attachment) -> &'static str {
    if attachment.attachment_type == "image" {
        return "图片";
    }
    if is_folder_attachment(attachment) {
        return "文件夹";
    }

    match attachment_extension(&attachment.name).as_str() {
        "pdf" => "PDF",
        "doc" | "docx" => "Word 文档",
        "xls" | "xlsx" | "xlsm" => "Excel 工作簿",
        "csv" => "CSV 表格",
        "tsv" => "TSV 表格",
        "txt" | "md" => "文本文件",
        _ => attachment_type_label(&attachment.attachment_type),
    }
}

fn stored_attachment_path_for_prompt(
    attachment: &Attachment,
    attachment_dir: Option<&Path>,
) -> String {
    let stored = Path::new(&attachment.path);
    if stored.is_absolute() || is_folder_attachment(attachment) {
        return attachment.path.clone();
    }
    attachment_dir
        .map(|dir| dir.join(stored).display().to_string())
        .unwrap_or_else(|| attachment.path.clone())
}

pub(crate) fn attachments_for_composer(
    attachments: &[Attachment],
    attachment_dir: &Path,
) -> Vec<Attachment> {
    attachments
        .iter()
        .cloned()
        .map(|mut attachment| {
            if !is_memory_text_attachment(&attachment) {
                attachment.path =
                    stored_attachment_path_for_prompt(&attachment, Some(attachment_dir));
            }
            attachment
        })
        .collect()
}

fn attachment_processing_hint(attachment: &Attachment) -> String {
    if is_folder_attachment(attachment) {
        return "此文件夹按本机路径附加，未复制。用 glob/read/grep 等工具按该绝对路径查看内容，不要仅凭文件夹名臆测。".to_string();
    }
    if attachment.attachment_type == "video" {
        return "内置运行时会将视频内容发送给支持视频输入的模型。".to_string();
    }
    if attachment.attachment_type == "image" {
        return "图片附件会随本轮请求发送给视觉模型。".to_string();
    }

    if matches!(
        attachment_extension(&attachment.name).as_str(),
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "xlsm"
    ) {
        "此文件已保存为 Kivio 安全副本；read 工具不解析此类二进制文档。需要读取正文时用 bash 或本机可用的解析工具处理该路径；没有可用工具时如实告诉用户，不要仅凭文件名臆测内容。".to_string()
    } else {
        "此文件已保存为 Kivio 安全副本；可直接用 read 工具查看正文，或用 bash 等工具处理该路径。"
            .to_string()
    }
}

pub(crate) fn compose_user_content_for_api(
    content: &str,
    attachments: &[Attachment],
    attachment_dir: Option<&Path>,
) -> String {
    let trimmed = content.trim();
    // 虚拟文本附件（memory://）正文已由 text_attachments 通道内联进 API content，
    // 这里过滤掉，避免再输出一段「Kivio 安全副本路径」造成重复。
    let real_attachments: Vec<&Attachment> = attachments
        .iter()
        .filter(|attachment| !is_memory_text_attachment(attachment))
        .collect();
    if real_attachments.is_empty() {
        return trimmed.to_string();
    }

    let has_images = real_attachments
        .iter()
        .any(|attachment| attachment.attachment_type == "image");
    let has_files = real_attachments
        .iter()
        .any(|attachment| !matches!(attachment.attachment_type.as_str(), "image" | "video"));
    let attachment_lines = real_attachments
        .iter()
        .map(|attachment| {
            let stored_path = stored_attachment_path_for_prompt(attachment, attachment_dir);
            format!(
                "- {} ({})\n  - 附件 ID：{}\n  - Kivio 安全副本路径：{}\n  - 处理建议：{}",
                attachment.name,
                attachment_format_label(attachment),
                attachment.id,
                stored_path,
                attachment_processing_hint(attachment)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let capability_note = match (has_images, has_files) {
        (true, true) => {
            "图片附件会随本轮请求发送给视觉模型；文档/表格附件不会直接随模型请求内联正文，必须复用对应 Agent Skill 或可用工具实际读取安全副本后再分析。"
        }
        (true, false) => "图片附件会随本轮请求发送给视觉模型。",
        (false, true) => {
            "文档/表格附件不会直接随模型请求内联正文，必须复用对应 Agent Skill 或可用工具实际读取安全副本后再分析；不要仅凭文件名臆测内容。"
        }
        (false, false) => "",
    };
    let attachment_note = format!(
        "[已添加附件]\n{}\n\n注意：{}",
        attachment_lines, capability_note
    );
    let attachment_note = if real_attachments
        .iter()
        .any(|a| a.attachment_type == "video")
    {
        format!("{attachment_note}\n视频附件随内置运行时请求发送；外部 CLI 代理仅收到文件路径。")
    } else {
        attachment_note
    };

    if trimmed.is_empty() {
        attachment_note
    } else {
        format!("{trimmed}\n\n{attachment_note}")
    }
}

/// 把内存文本附件（虚拟 txt）正文直接内联进 API 内容：模型直接可见、无需工具读取，
/// 与磁盘附件的「安全副本 + 工具读取」路径不同。虚拟附件不落盘、不持久化到历史消息。
pub(crate) fn compose_text_attachments_for_api(
    content: &str,
    text_attachments: &[TextAttachmentInput],
) -> String {
    if text_attachments.is_empty() {
        return content.to_string();
    }

    let attachment_blocks = text_attachments
        .iter()
        .map(|attachment| {
            format!(
                "--- 文本附件：{} ---\n{}",
                attachment.name, attachment.content
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let note = format!(
        "[已添加文本附件]\n{}\n\n注意：文本附件正文已直接内联在本消息中，直接阅读使用即可，无需工具读取。",
        attachment_blocks
    );

    let trimmed = content.trim();
    if trimmed.is_empty() {
        note
    } else {
        format!("{trimmed}\n\n{note}")
    }
}

/// 从已持久化的附件记录还原虚拟文本附件（正文只存在 `attachment.content` 里，
/// 落库消息的原始 content 不含正文）：发送失败重试 / 重新生成时据此重建请求体。
pub(crate) fn text_attachments_from_attachments(
    attachments: &[Attachment],
) -> Vec<TextAttachmentInput> {
    attachments
        .iter()
        .filter_map(|attachment| {
            attachment
                .content
                .as_ref()
                .map(|content| TextAttachmentInput {
                    name: attachment.name.clone(),
                    content: content.clone(),
                })
        })
        .collect()
}

/// 去掉输入框自动插入的图片引用占位（`[图片 #1]`、`[Image #2]` 等），避免它们占满临时标题开头。
/// 只清理被移除占位留下的多余水平空格，保留正文里的换行语义。
pub(crate) fn strip_inline_image_references(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    let mut stripped_any = false;
    while let Some(pos) = rest.find('[') {
        out.push_str(&rest[..pos]);
        let after_bracket = &rest[pos + 1..];
        let matched_len = ["图片 #", "Image #"].iter().find_map(|prefix| {
            let digits_and_rest = after_bracket.strip_prefix(prefix)?;
            let digit_len = digits_and_rest
                .bytes()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if digit_len == 0 {
                return None;
            }
            if digits_and_rest.as_bytes().get(digit_len) == Some(&b']') {
                Some(1 + prefix.len() + digit_len + 1)
            } else {
                None
            }
        });
        if let Some(len) = matched_len {
            stripped_any = true;
            rest = &rest[pos + len..];
        } else {
            out.push('[');
            rest = after_bracket;
        }
    }
    out.push_str(rest);
    if !stripped_any {
        return content.trim().to_string();
    }
    // 仅压缩占位被删后相邻的重复空格，不改原有换行。
    let mut collapsed = String::with_capacity(out.len());
    let mut prev_space = false;
    for ch in out.chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = false;
            collapsed.push(ch);
        }
    }
    collapsed.trim().to_string()
}

pub(crate) fn title_source_for_user_message(content: &str, attachments: &[Attachment]) -> String {
    let cleaned = strip_inline_image_references(content);
    if !cleaned.is_empty() {
        return cleaned;
    }

    let names = attachments
        .iter()
        .map(|attachment| attachment.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if !names.is_empty() {
        return format!("附件: {names}");
    }

    content.trim().to_string()
}

pub(crate) fn stored_image_paths_for_attachments(
    app: &AppHandle,
    conversation_id: &str,
    attachments: &[Attachment],
) -> Result<Vec<PathBuf>, String> {
    let image_attachments = attachments
        .iter()
        .filter(|attachment| attachment.attachment_type == "image")
        .collect::<Vec<_>>();
    if image_attachments.is_empty() {
        return Ok(Vec::new());
    }

    let dir = conversation_attachments_dir(app, conversation_id)?;
    image_attachments
        .into_iter()
        .map(|attachment| {
            let stored = Path::new(&attachment.path);
            if stored.components().count() != 1 {
                return Err(format!("Invalid attachment path: {}", attachment.path));
            }
            let path = dir.join(stored);
            if !path.is_file() {
                return Err(format!("图片附件不存在: {}", attachment.name));
            }
            Ok(path)
        })
        .collect()
}

/// 解析非图片文件附件的绝对路径（外部 CLI 用：拼进 prompt + allowed-dir）。
/// 缺失文件跳过（best-effort），不致命——避免一个失效附件阻断整条消息。
pub(crate) fn stored_file_paths_for_attachments(
    app: &AppHandle,
    conversation_id: &str,
    attachments: &[Attachment],
) -> Result<Vec<PathBuf>, String> {
    let file_attachments = attachments
        .iter()
        .filter(|attachment| attachment.attachment_type != "image")
        .collect::<Vec<_>>();
    if file_attachments.is_empty() {
        return Ok(Vec::new());
    }
    let dir = conversation_attachments_dir(app, conversation_id)?;
    let mut paths = Vec::new();
    for attachment in file_attachments {
        // 虚拟文本附件（memory://）无磁盘文件，跳过。
        if is_memory_text_attachment(attachment) {
            continue;
        }
        let stored = Path::new(&attachment.path);
        let path = if stored.is_absolute() || is_folder_attachment(attachment) {
            stored.to_path_buf()
        } else {
            if stored.components().count() != 1 {
                return Err(format!("Invalid attachment path: {}", attachment.path));
            }
            dir.join(stored)
        };
        if path.is_file() || path.is_dir() {
            paths.push(path);
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn all_tree_media_survives_externalization_gc_and_fork_copy() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let mut conversation = all_tree_resource_fixture();
        let state = conversation.builtin_history.as_mut().unwrap();
        let mut history = state.snapshot.clone().into_history();
        let topology: Vec<_> = history
            .entries()
            .iter()
            .map(|entry| (entry.id, entry.parent_id))
            .collect();
        externalize_history_media_in_dir(source.path(), &mut history).unwrap();
        assert_eq!(
            history
                .entries()
                .iter()
                .map(|entry| (entry.id, entry.parent_id))
                .collect::<Vec<_>>(),
            topology
        );
        assert_eq!(history.attachment_references().len(), 6);
        for part in history
            .entries()
            .iter()
            .filter_map(|entry| match &entry.kind {
                kivio_agent_sdk::agent::SessionEntryKind::Message(runtime) => {
                    runtime.model_message()
                }
                _ => None,
            })
            .flat_map(|model| &model.content)
        {
            if let MessagePart::Image { data, path, .. } = part {
                assert!(data.is_empty());
                assert!(source.path().join(path.as_ref().unwrap()).is_file());
            }
        }
        state.snapshot = history.snapshot().unwrap();
        let referenced = crate::chat::gc::referenced_attachment_names(&conversation);
        let mut files: Vec<_> = fs::read_dir(source.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.push("msgimg-orphan.png".into());
        assert_eq!(
            crate::chat::gc::unreferenced_attachment_names(source.path(), &files, &referenced),
            vec!["msgimg-orphan.png"]
        );
        copy_history_resources_in_dirs(source.path(), target.path(), &history).unwrap();
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 6);
        crate::chat::storage::rewrite_conversation_artifact_paths(
            &mut conversation,
            &[(source.path().to_path_buf(), target.path().to_path_buf())],
        )
        .unwrap();
        for reference in conversation
            .builtin_history
            .as_ref()
            .unwrap()
            .snapshot
            .history()
            .attachment_references()
        {
            let raw = crate::chat::gc::local_attachment_reference(reference.reference)
                .expect("fixture has local media references");
            let path = Path::new(raw);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                target.path().join(path)
            };
            assert!(
                path.is_file(),
                "missing copied attachment {}",
                path.display()
            );
        }
    }

    #[test]
    fn all_tree_externalization_keeps_inline_bytes_when_write_fails() {
        let source = tempfile::tempdir().unwrap();
        let blocked = source.path().join("not-a-directory");
        fs::write(&blocked, b"blocked").unwrap();
        let conversation = all_tree_resource_fixture();
        let mut history = conversation
            .builtin_history
            .unwrap()
            .snapshot
            .into_history();
        let before = serde_json::to_value(history.snapshot().unwrap()).unwrap();
        externalize_history_media_in_dir(&blocked, &mut history).unwrap();
        assert_eq!(
            serde_json::to_value(history.snapshot().unwrap()).unwrap(),
            before
        );
    }

    #[test]
    fn missing_inactive_media_does_not_block_loading_or_forking_history() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let mut conversation = all_tree_resource_fixture();
        let state = conversation.builtin_history.as_mut().unwrap();
        let mut history = state.snapshot.clone().into_history();
        externalize_history_media_in_dir(source.path(), &mut history).unwrap();
        let inactive = history
            .attachment_references()
            .into_iter()
            .find(|reference| reference.reference.ends_with(".mp4"))
            .unwrap()
            .reference
            .to_owned();
        fs::remove_file(source.path().join(&inactive)).unwrap();
        state.snapshot = history.snapshot().unwrap();
        let expected = serde_json::to_value(&*state).unwrap();
        let disk = source.path().join("conv_one.json");
        fs::write(&disk, serde_json::to_vec(&conversation).unwrap()).unwrap();
        let restored = crate::chat::storage::read_conversation_file(&disk, "conv_one").unwrap();
        assert_eq!(
            serde_json::to_value(restored.builtin_history.unwrap()).unwrap(),
            expected
        );
        copy_history_resources_in_dirs(source.path(), target.path(), &history).unwrap();
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 5);
        assert!(history
            .attachment_references()
            .iter()
            .any(|reference| reference.reference == inactive));
    }

    #[test]
    fn svg_attachment_preview_preserves_mime_and_content() {
        let dir = tempfile::tempdir().unwrap();
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 30"><rect width="40" height="30" fill="red"/></svg>"#;
        for name in ["diagram.svg", "diagram.SVG"] {
            let path = dir.path().join(name);
            fs::write(&path, svg).unwrap();
            let data_url = read_attachment_as_data_url(&path).unwrap();
            let (mime, encoded) = parse_data_url(&data_url).unwrap();
            assert_eq!(mime, "image/svg+xml");
            assert_eq!(general_purpose::STANDARD.decode(encoded).unwrap(), svg);
        }
    }

    #[test]
    fn attachment_type_detects_images_case_insensitively() {
        assert_eq!(attachment_type_for_name("screenshot.PNG"), "image");
        assert_eq!(attachment_type_for_name("scan.tif"), "image");
        assert_eq!(attachment_type_for_name("photo.heic"), "image");
        assert_eq!(attachment_type_for_name("notes.pdf"), "file");
    }

    #[test]
    fn attachable_file_names_accept_any_non_empty_name() {
        assert!(is_attachable_file_name("notes.pdf"));
        assert!(is_attachable_file_name("sheet.xlsx"));
        assert!(is_attachable_file_name("archive.zip"));
        assert!(is_attachable_file_name("main.rs"));
        assert!(!is_attachable_file_name("   "));
    }

    #[test]
    fn composer_attachments_preserve_files_for_resend_and_virtual_text() {
        let dir = tempfile::tempdir().unwrap();
        let mut stored = Vec::new();
        for name in ["one.png", "two.png"] {
            let source = dir.path().join(name);
            fs::write(&source, name).unwrap();
            stored.push(persist_source_attachment(&source, dir.path()).unwrap());
        }
        stored.push(Attachment {
            id: "text".into(),
            attachment_type: "file".into(),
            name: "notes.txt".into(),
            path: "memory://notes.txt".into(),
            content: Some("virtual notes".into()),
        });
        stored.push(persist_source_attachment(dir.path(), dir.path()).unwrap());
        let restored = attachments_for_composer(&stored, dir.path());
        for attachment in &restored[..2] {
            assert!(Path::new(&attachment.path).is_absolute());
            assert_eq!(
                fs::read_to_string(&attachment.path).unwrap(),
                attachment.name
            );
            let resent =
                persist_source_attachment(Path::new(&attachment.path), dir.path()).unwrap();
            assert_eq!(
                fs::read_to_string(dir.path().join(resent.path)).unwrap(),
                attachment.name
            );
        }
        assert_eq!(restored[2].path, "memory://notes.txt");
        assert_eq!(restored[2].content.as_deref(), Some("virtual notes"));
        assert_eq!(restored[3].path, stored[3].path);
        assert!(!Path::new(&stored[0].path).is_absolute());
    }

    #[test]
    fn persist_attachment_keeps_directory_at_native_path() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("testend");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.txt"), "hi").unwrap();
        let dest = root.path().join("attachments");
        fs::create_dir_all(&dest).unwrap();

        let attachment = persist_source_attachment(&folder, &dest).unwrap();
        assert_eq!(attachment.attachment_type, "folder");
        assert_eq!(attachment.name, "testend");
        assert_eq!(Path::new(&attachment.path), folder.as_path());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[test]
    fn persist_attachment_still_rejects_missing_path() {
        let dest = tempfile::tempdir().unwrap();
        let missing = dest.path().join("gone");
        let err = persist_source_attachment(&missing, dest.path()).unwrap_err();
        assert!(err.contains("附件不存在或不是文件"));
    }

    #[test]
    fn inspect_attachment_sources_marks_directories() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("testend");
        let file = root.path().join("notes.pdf");
        fs::create_dir_all(&folder).unwrap();
        fs::write(&file, "x").unwrap();
        let inspected = inspect_attachment_sources([
            folder.to_string_lossy(),
            file.to_string_lossy(),
            root.path().join("missing").to_string_lossy(),
        ]);
        assert_eq!(inspected.len(), 2);
        assert_eq!(inspected[0].attachment_type, "folder");
        assert_eq!(inspected[0].name, "testend");
        assert_eq!(inspected[0].size_bytes, None);
        assert_eq!(inspected[1].attachment_type, "file");
        assert_eq!(inspected[1].size_bytes, Some(1));
    }

    #[test]
    fn compose_user_content_for_api_keeps_folder_native_path() {
        let folder = r"E:\ZM database\testend";
        let content = compose_user_content_for_api(
            "看看这个",
            &[Attachment {
                id: "att_1".to_string(),
                attachment_type: "folder".to_string(),
                name: "testend".to_string(),
                path: folder.to_string(),
                content: None,
            }],
            Some(Path::new("/attachments")),
        );

        assert!(content.contains("看看这个"));
        assert!(content.contains("testend"));
        assert!(content.contains("文件夹"));
        assert!(content.contains(folder));
        assert!(!content.contains("/attachments"));
        assert!(content.contains("按本机路径附加"));
    }

    #[test]
    fn sanitize_attachment_name_removes_path_like_characters() {
        assert_eq!(sanitize_attachment_name("../secret?.png"), "secret_.png");
        assert_eq!(sanitize_attachment_name("   "), "attachment");
        assert_eq!(sanitize_attachment_name("销售报表.xlsx"), "销售报表.xlsx");
        assert_eq!(sanitize_attachment_name("Q1 销售.xlsx"), "Q1 销售.xlsx");
    }

    #[test]
    fn compose_user_content_for_api_mentions_attachment_names() {
        let content = compose_user_content_for_api(
            "看看这个",
            &[Attachment {
                id: "att_1".to_string(),
                attachment_type: "image".to_string(),
                name: "screen.png".to_string(),
                path: "att_1-screen.png".to_string(),
                content: None,
            }],
            None,
        );

        assert!(content.contains("看看这个"));
        assert!(content.contains("screen.png"));
    }

    #[test]
    fn compose_user_content_for_api_describes_document_without_skill() {
        let content = compose_user_content_for_api(
            "总结一下",
            &[Attachment {
                id: "att_1".to_string(),
                attachment_type: "file".to_string(),
                name: "report.PDF".to_string(),
                path: "att_1-report.PDF".to_string(),
                content: None,
            }],
            Some(Path::new("/Users/test/Library/Application Support/com.zmair.kivio/conversations/conv_1_attachments")),
        );

        assert!(content.contains("report.PDF"));
        assert!(content.contains("PDF"));
        assert!(content.contains("Kivio 安全副本路径"));
        assert!(content.contains("read 工具不解析此类二进制文档"));
        assert!(!content.contains("skill(name="));
        assert!(content.contains("不要仅凭文件名臆测内容"));
    }

    #[test]
    fn compose_text_attachments_inlines_body_without_tools_note() {
        let content = compose_text_attachments_for_api(
            "分析这段日志",
            &[TextAttachmentInput {
                name: "已粘贴的文本.txt".to_string(),
                content: "line1\nline2".to_string(),
            }],
        );
        assert!(content.contains("分析这段日志"));
        assert!(content.contains("已粘贴的文本.txt"));
        assert!(content.contains("line1\nline2"));
        assert!(content.contains("无需工具读取"));
    }

    #[test]
    fn compose_text_attachments_empty_is_passthrough() {
        let content = compose_text_attachments_for_api("hello", &[]);
        assert_eq!(content, "hello");
    }

    #[test]
    fn compose_text_attachments_works_with_blank_prompt() {
        let content = compose_text_attachments_for_api(
            "   ",
            &[TextAttachmentInput {
                name: "a.txt".to_string(),
                content: "body".to_string(),
            }],
        );
        assert!(content.contains("a.txt"));
        assert!(content.contains("body"));
    }

    #[test]
    fn title_source_uses_attachment_name_when_content_empty() {
        let title = title_source_for_user_message(
            "",
            &[Attachment {
                id: "att_1".to_string(),
                attachment_type: "file".to_string(),
                name: "notes.pdf".to_string(),
                path: "att_1-notes.pdf".to_string(),
                content: None,
            }],
        );

        assert_eq!(title, "附件: notes.pdf");
    }

    #[test]
    fn title_source_is_empty_without_content_or_attachments() {
        assert_eq!(title_source_for_user_message("  \n  ", &[]), "");
    }

    #[test]
    fn title_source_strips_inline_image_references_from_text() {
        let image = Attachment {
            id: "att_img".to_string(),
            attachment_type: "image".to_string(),
            name: "paste-123-image.png".to_string(),
            path: "att_img-paste.png".to_string(),
            content: None,
        };
        assert_eq!(
            title_source_for_user_message("[图片 #1]我想就是调用mcp", std::slice::from_ref(&image)),
            "我想就是调用mcp"
        );
        assert_eq!(
            title_source_for_user_message(
                "对比 [Image #1] 和 [Image #2] 样式",
                std::slice::from_ref(&image)
            ),
            "对比 和 样式"
        );
        assert_eq!(
            title_source_for_user_message("[图片 #1]", std::slice::from_ref(&image)),
            "附件: paste-123-image.png"
        );
        assert_eq!(
            title_source_for_user_message("你好\n世界", &[]),
            "你好\n世界"
        );
    }

    #[test]
    fn text_attachments_from_attachments_restores_inline_bodies() {
        let restored = text_attachments_from_attachments(&[
            Attachment {
                id: "att_1".to_string(),
                attachment_type: "file".to_string(),
                name: "日志.txt".to_string(),
                path: "memory://abc".to_string(),
                content: Some("日志正文".to_string()),
            },
            // 磁盘附件没有正文，不得被还原成虚拟附件。
            Attachment {
                id: "att_2".to_string(),
                attachment_type: "file".to_string(),
                name: "notes.pdf".to_string(),
                path: "att_2-notes.pdf".to_string(),
                content: None,
            },
        ]);

        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].name, "日志.txt");
        assert_eq!(restored[0].content, "日志正文");
        assert!(text_attachments_from_attachments(&[]).is_empty());
    }

    #[test]
    fn parse_data_url_extracts_mime_and_payload() {
        let (mime, payload) = parse_data_url("data:image/png;base64,aGVsbG8=").unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(payload, "aGVsbG8=");
        // 大小写 mime 归一化
        let (mime, _) = parse_data_url("data:IMAGE/JPEG;base64,QQ==").unwrap();
        assert_eq!(mime, "image/jpeg");
        // 非 base64 / 非 data URL 返回 None
        assert!(parse_data_url("data:text/plain,hi").is_none());
        assert!(parse_data_url("https://example.com/a.png").is_none());
    }

    #[test]
    fn decoded_base64_len_estimates_within_one_byte() {
        // "aGVsbG8=" 解码为 "hello"(5 字节)
        assert_eq!(decoded_base64_len("aGVsbG8="), 5);
        // 无 padding 的 4 字符块 → 3 字节
        assert_eq!(decoded_base64_len("QUJD"), 3);
    }

    #[test]
    fn make_thumbnail_data_url_shrinks_large_image() {
        // 生成 512x512 PNG,缩略图(<=256)应远小于原图。
        let img = image::RgbImage::from_fn(512, 512, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let mut original = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut original, image::ImageFormat::Png)
            .unwrap();

        let data_url = make_thumbnail_data_url(original.get_ref()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.png");
        fs::write(&path, original.get_ref()).unwrap();
        assert_eq!(read_attachment_thumbnail(&path).unwrap(), data_url);
        assert_eq!(fs::read(&path).unwrap(), *original.get_ref());
        let thumbnail = general_purpose::STANDARD
            .decode(data_url.split_once(',').unwrap().1)
            .unwrap();
        let decoded = image::load_from_memory(&thumbnail).unwrap();
        assert!(decoded.width() <= ARTIFACT_THUMBNAIL_MAX_DIM);
        assert!(decoded.height() <= ARTIFACT_THUMBNAIL_MAX_DIM);
        assert!(data_url.starts_with("data:image/png;base64,"));
        let thumb_payload = data_url.split_once(',').unwrap().1;
        assert!(decoded_base64_len(thumb_payload) < original.get_ref().len());
    }

    #[test]
    fn message_inline_image_scan_respects_threshold_and_path() {
        let big_payload = "A".repeat(60_000); // 解码约 45KB > 32KB 阈值
        let make_message = |data_url: &str, path: Option<&str>| -> ChatMessage {
            serde_json::from_value(serde_json::json!({
                "id": "m1",
                "role": "assistant",
                "content": "",
                "timestamp": 0,
                "artifacts": [{
                    "name": "chart.png",
                    "mime_type": "image/png",
                    "data_url": data_url,
                    "path": path,
                }],
            }))
            .unwrap()
        };

        // 大内联图、无 path → 需要外置
        let msg = make_message(&format!("data:image/png;base64,{big_payload}"), None);
        assert!(message_has_inline_artifact_to_externalize(&msg));

        // 已有 path 但 data_url 仍是整图 → 一样要外置（present_artifacts 的成果卡
        // 曾同时带绝对 path 和整图 base64，把 path 当豁免就漏成 54MB 会话文件）。
        let msg = make_message(
            &format!("data:image/png;base64,{big_payload}"),
            Some("artifact-x.png"),
        );
        assert!(message_has_inline_artifact_to_externalize(&msg));

        // 小图 → 跳过（带不带 path 都一样）
        let msg = make_message("data:image/png;base64,aGVsbG8=", None);
        assert!(!message_has_inline_artifact_to_externalize(&msg));
        let msg = make_message("data:image/png;base64,aGVsbG8=", Some("artifact-x.png"));
        assert!(!message_has_inline_artifact_to_externalize(&msg));
    }

    /// 造一张 >32KB 阈值、可被 image crate 解码的噪声 PNG。
    fn big_png_bytes() -> Vec<u8> {
        let img = image::RgbImage::from_fn(512, 512, |x, y| {
            let v = x
                .wrapping_mul(2654435761)
                .wrapping_add(y.wrapping_mul(40503));
            image::Rgb([
                (v & 0xff) as u8,
                ((v >> 8) & 0xff) as u8,
                ((v >> 16) & 0xff) as u8,
            ])
        });
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        let bytes = buf.into_inner();
        assert!(bytes.len() > ARTIFACT_INLINE_THRESHOLD_BYTES);
        bytes
    }

    fn artifact_with(data_url: String, path: Option<String>) -> ChatToolArtifact {
        serde_json::from_value(serde_json::json!({
            "name": "photo.png",
            "mime_type": "image/png",
            "data_url": data_url,
            "path": path,
        }))
        .unwrap()
    }

    #[test]
    fn externalized_svg_can_be_reopened_as_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><!--{}--><rect width="40" height="30" fill="red"/></svg>"#,
            " ".repeat(ARTIFACT_INLINE_THRESHOLD_BYTES)
        );
        let data_url = format!(
            "data:image/svg+xml;base64,{}",
            general_purpose::STANDARD.encode(svg.as_bytes())
        );
        let mut artifact: ChatToolArtifact = serde_json::from_value(serde_json::json!({
            "name": "diagram.svg",
            "mime_type": "image/svg+xml",
            "data_url": data_url,
        }))
        .unwrap();

        assert!(externalize_artifact_in_dir(dir.path(), &mut artifact));
        let path = dir.path().join(artifact.path.as_ref().unwrap());
        assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("svg"));
        assert_eq!(read_attachment_as_data_url(&path).unwrap(), data_url);
        assert!(artifact.data_url.is_empty());
        assert!(!externalize_artifact_in_dir(dir.path(), &mut artifact));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn binary_artifacts_are_externalized_without_losing_bytes() {
        for mime in [
            "video/mp4",
            "application/octet-stream",
            "text/plain",
            "application/pdf",
        ] {
            for size in [0, 11, 100_000] {
                for existing in [false, true] {
                    let dir = tempfile::tempdir().unwrap();
                    let bytes = vec![42u8; size];
                    let original = dir.path().join("movie.mp4");
                    if existing {
                        fs::write(&original, &bytes).unwrap();
                    }
                    let mut artifact: ChatToolArtifact = serde_json::from_value(serde_json::json!({
                    "name": "movie.mp4", "mime_type": mime,
                    "data_url": format!("data:{mime};base64,{}", general_purpose::STANDARD.encode(&bytes)),
                    "path": original.to_string_lossy(),
                })).unwrap();
                    let message: ChatMessage = serde_json::from_value(serde_json::json!({
                    "id": "m", "role": "assistant", "content": "", "timestamp": 0,
                    "tool_calls": [{"id": "t", "name": "video", "arguments": "{}", "status": "success", "artifacts": [artifact.clone()]}],
                })).unwrap();
                    assert!(message_has_inline_artifact_to_externalize(&message));
                    assert!(externalize_artifact_in_dir(dir.path(), &mut artifact));
                    assert!(artifact.data_url.is_empty());
                    // File chips open the path directly through the OS, without a conversation id.
                    assert!(Path::new(artifact.path.as_ref().unwrap()).is_absolute());
                    let stored = dir.path().join(artifact.path.as_ref().unwrap());
                    assert_eq!(fs::read(&stored).unwrap(), bytes);
                    assert_eq!(stored.extension().unwrap(), "mp4");
                    assert!(!externalize_artifact_in_dir(dir.path(), &mut artifact));
                    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
                }
            }
        }
        // A failed write must retain the only copy of the artifact.
        let dir = tempfile::tempdir().unwrap();
        let mut artifact = artifact_with(
            format!(
                "data:video/mp4;base64,{}",
                general_purpose::STANDARD.encode(vec![0u8; 100_000])
            ),
            None,
        );
        let before = artifact.data_url.clone();
        assert!(!externalize_artifact_in_dir(
            &dir.path().join("missing"),
            &mut artifact
        ));
        assert_eq!(artifact.data_url, before);
        assert!(artifact.path.is_none());
    }

    #[test]
    fn repeated_draft_snapshots_share_one_original_image() {
        let dir = tempfile::tempdir().unwrap();
        let original = artifact_with(
            format!(
                "data:image/png;base64,{}",
                general_purpose::STANDARD.encode(big_png_bytes())
            ),
            None,
        );
        let mut paths = std::collections::HashSet::new();
        for _ in 0..10 {
            let mut snapshot = original.clone();
            assert!(externalize_artifact_in_dir(dir.path(), &mut snapshot));
            paths.insert(snapshot.path.unwrap());
        }
        assert_eq!(
            paths.len(),
            1,
            "saving a fresh draft clone must not duplicate the original"
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// present_artifacts 的成果卡：文件已在盘上 ⇒ 只缩 data_url，不写第二份字节，path 不动。
    #[test]
    fn externalize_shrinks_oversized_inline_when_path_file_exists() {
        let root = std::env::temp_dir().join(format!("kivio-extart-{}", Uuid::new_v4()));
        let attachments_dir = root.join("attachments");
        fs::create_dir_all(&attachments_dir).unwrap();
        let bytes = big_png_bytes();
        let original = root.join("delivery.png");
        fs::write(&original, &bytes).unwrap();

        let data_url = format!(
            "data:image/png;base64,{}",
            general_purpose::STANDARD.encode(&bytes)
        );
        let original_str = original.to_string_lossy().into_owned();
        let mut artifact = artifact_with(data_url, Some(original_str.clone()));
        assert!(externalize_artifact_in_dir(&attachments_dir, &mut artifact));

        // path 原样保留（前端按它懒加载原图），附件目录没有多写一份字节
        assert_eq!(artifact.path.as_deref(), Some(original_str.as_str()));
        assert_eq!(fs::read_dir(&attachments_dir).unwrap().count(), 0);
        // data_url 缩成缩略图
        let (mime, payload) = parse_data_url(&artifact.data_url).unwrap();
        assert_eq!(mime, "image/png");
        assert!(decoded_base64_len(payload) < bytes.len());
        assert!(original.is_file(), "原文件不能被动过");

        let _ = fs::remove_dir_all(root);
    }

    /// path 指向的文件丢了：落回写附件目录，path 重指为裸文件名，图不丢。
    #[test]
    fn externalize_rehomes_bytes_when_path_file_is_missing() {
        let root = std::env::temp_dir().join(format!("kivio-extart-{}", Uuid::new_v4()));
        let attachments_dir = root.join("attachments");
        fs::create_dir_all(&attachments_dir).unwrap();
        let bytes = big_png_bytes();

        let data_url = format!(
            "data:image/png;base64,{}",
            general_purpose::STANDARD.encode(&bytes)
        );
        let missing = root.join("gone.png").to_string_lossy().into_owned();
        let mut artifact = artifact_with(data_url, Some(missing));
        assert!(externalize_artifact_in_dir(&attachments_dir, &mut artifact));

        let new_path = artifact.path.expect("path");
        assert!(
            !new_path.contains('/') && !new_path.contains('\\'),
            "{new_path}"
        );
        assert_eq!(
            fs::read(attachments_dir.join(&new_path)).unwrap(),
            bytes,
            "字节要完整落进附件目录"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn signed_gemini_image_survives_storage_fork_and_replay() {
        use kivio_agent_sdk::agent::{RuntimeMessage, SessionHistory};
        use kivio_agent_sdk::model::{gemini, GenerateRequest};
        use serde_json::json;

        let source = tempfile::tempdir().unwrap();
        let fork = tempfile::tempdir().unwrap();
        let model = "gemini-3.1-flash-image";
        let data = general_purpose::STANDARD.encode(b"large generated image".repeat(8192));
        let parts = json!([{"text":"before"}, {"inlineData":{"mimeType":"image/png","data":data},
            "thoughtSignature":"signed-image"}, {"text":"after"}]);
        let raw = json!({"candidates":[{"content":{"parts":parts},"finishReason":"STOP"}]});
        let output = gemini::decode_gemini_body(
            &raw.to_string(),
            "fixture",
            model,
            Some("source"),
            gemini::GeminiResponseFormat::Native,
        )
        .unwrap();
        let mut history = SessionHistory::default();
        history.push(RuntimeMessage::model(output.replay_message()));
        externalize_history_media_in_dir(source.path(), &mut history).unwrap();
        assert!(!serde_json::to_string(&history.snapshot().unwrap())
            .unwrap()
            .contains(&data));
        assert_eq!(history.attachment_references().len(), 1);
        // Interrupted turns and old compaction snapshots use the compatibility representation.
        let mut wire =
            kivio_agent_sdk::model::openai_messages_from_model_messages(&[output.replay_message()]);
        assert!(externalize_api_message_images_in_dir(
            source.path(),
            &mut wire
        ));
        assert!(!serde_json::to_string(&wire).unwrap().contains(&data));
        assert_eq!(fs::read_dir(source.path()).unwrap().count(), 1);
        copy_history_resources_in_dirs(source.path(), fork.path(), &history).unwrap();
        rehydrate_api_message_images_in_dir(fork.path(), &mut wire);
        assert_eq!(wire[0]["gemini_content"][1]["part"], parts[1]);
        let mut messages = vec![history.context()[0].model_message().unwrap().clone()];
        rehydrate_model_message_images_in_dir(fork.path(), &mut messages);
        let request = GenerateRequest {
            model: model.into(),
            messages,
            system: String::new(),
            tools: vec![],
            options: Default::default(),
            metadata: Default::default(),
        };
        let body = |provider: &str| {
            gemini::request_body(
                &request,
                &gemini::GeminiOptions {
                    provider_id: Some(provider.into()),
                    ..Default::default()
                },
            )
        };
        assert_eq!(body("source")["contents"][0]["parts"], parts);
        let other = body("other");
        assert_eq!(
            other["contents"][0]["parts"],
            json!([{"text":"before"},{"text":"after"}])
        );
    }

    /// 造一条只含图片部件的 `model_messages`。
    fn image_model_messages(
        parts: Vec<(&str, &str, Option<&str>)>,
    ) -> Vec<crate::chat::model::ModelMessage> {
        vec![crate::chat::model::ModelMessage {
            role: crate::chat::model::ModelRole::User,
            content: parts
                .into_iter()
                .map(|(mime, data, path)| MessagePart::Image {
                    mime_type: mime.to_string(),
                    data: data.to_string(),
                    path: path.map(str::to_string),
                    detail: None,
                })
                .collect(),
        }]
    }

    fn image_parts(messages: &[crate::chat::model::ModelMessage]) -> Vec<(&str, Option<&str>)> {
        messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|part| match part {
                MessagePart::Image { data, path, .. } => Some((data.as_str(), path.as_deref())),
                _ => None,
            })
            .collect()
    }

    /// 落盘的会话 JSON 里绝不能出现 base64：图片必须写成附件文件 + `path` 引用。
    #[test]
    fn externalize_model_message_images_moves_base64_to_disk() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let payload = general_purpose::STANDARD.encode(b"fake-png-bytes");

        let mut messages = image_model_messages(vec![("image/png", &payload, None)]);
        assert!(externalize_model_message_images_in_dir(&dir, &mut messages));

        let parts = image_parts(&messages);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].0, "", "base64 必须从内存形态清空");
        let file_name = parts[0].1.expect("path 必须被填上");
        assert!(file_name.starts_with(MODEL_IMAGE_FILE_PREFIX));
        assert!(file_name.ends_with(".png"));
        assert_eq!(fs::read(dir.join(file_name)).unwrap(), b"fake-png-bytes");

        // 序列化后不含 data 字段（skip_serializing_if）⇒ JSON 里没有 base64。
        let json = serde_json::to_string(&messages).unwrap();
        assert!(!json.contains(&payload));
        assert!(!json.contains("\"data\""));

        fs::remove_dir_all(&dir).ok();
    }

    /// 同一张图被读 N 次只落一个文件（内容寻址）。这是本次修复省得最狠的一处：
    /// 实测同图读 3 次曾在 JSON 里存 3 份 2.5MB base64。
    #[test]
    fn externalize_model_message_images_dedupes_identical_images() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let payload = general_purpose::STANDARD.encode(b"same-image");

        let mut messages = image_model_messages(vec![
            ("image/png", &payload, None),
            ("image/png", &payload, None),
            ("image/png", &payload, None),
        ]);
        assert!(externalize_model_message_images_in_dir(&dir, &mut messages));

        let parts = image_parts(&messages);
        assert_eq!(parts.len(), 3);
        let names: std::collections::HashSet<_> = parts.iter().map(|(_, p)| *p).collect();
        assert_eq!(names.len(), 1, "三份相同图片必须指向同一个文件");
        let files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(files.len(), 1, "磁盘上只该有一个文件，实际 {files:?}");

        fs::remove_dir_all(&dir).ok();
    }

    /// 已有 path 的部件跳过 ⇒ 每次落盘都跑也是幂等的。
    #[test]
    fn externalize_model_message_images_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let mut messages = image_model_messages(vec![(
            "image/png",
            &general_purpose::STANDARD.encode(b"bytes"),
            None,
        )]);
        assert!(externalize_model_message_images_in_dir(&dir, &mut messages));
        assert!(
            !externalize_model_message_images_in_dir(&dir, &mut messages),
            "第二次不该再改动"
        );

        fs::remove_dir_all(&dir).ok();
    }

    /// 回放时按 path 读盘填回 base64，模型看到的内容与当初一字不差。
    #[test]
    fn rehydrate_model_message_images_restores_base64_from_disk() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let bytes = b"round-trip-bytes";
        let payload = general_purpose::STANDARD.encode(bytes);

        let mut messages = image_model_messages(vec![("image/png", &payload, None)]);
        externalize_model_message_images_in_dir(&dir, &mut messages);
        assert_eq!(image_parts(&messages)[0].0, "");

        rehydrate_model_message_images_in_dir(&dir, &mut messages);
        assert_eq!(image_parts(&messages)[0].0, payload, "必须原样还原");

        fs::remove_dir_all(&dir).ok();
    }

    /// 附件文件被删 → data 留空，由适配器换成占位文本，绝不发空 base64 让 provider 400。
    #[test]
    fn rehydrate_tolerates_missing_and_unsafe_paths() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let mut messages = image_model_messages(vec![
            ("image/png", "", Some("msgimg-deadbeef.png")),
            ("image/png", "", Some("../../../etc/passwd")),
        ]);
        rehydrate_model_message_images_in_dir(&dir, &mut messages);

        for (data, _) in image_parts(&messages) {
            assert_eq!(data, "", "读不到就留空");
        }

        fs::remove_dir_all(&dir).ok();
    }

    /// `image/jpg`（非标准写法）不能落成 `.image/jpg` 之类的坏扩展名。
    #[test]
    fn externalize_normalizes_jpg_mime_to_jpeg_extension() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let mut messages = image_model_messages(vec![(
            "IMAGE/JPG",
            &general_purpose::STANDARD.encode(b"jpeg-bytes"),
            None,
        )]);
        externalize_model_message_images_in_dir(&dir, &mut messages);
        assert!(image_parts(&messages)[0].1.unwrap().ends_with(".jpg"));

        fs::remove_dir_all(&dir).ok();
    }

    /// 造一条带图的 OpenAI wire 消息（对象形 `image_url.url`）。
    fn api_image_message(data_url: &str) -> serde_json::Value {
        serde_json::json!({
            "role": "user",
            "content": [
                { "type": "text", "text": "看这张图" },
                { "type": "image_url", "image_url": { "url": data_url } },
            ]
        })
    }

    fn api_image_url(message: &serde_json::Value) -> &str {
        message["content"][1]["image_url"]["url"]
            .as_str()
            .expect("url is a string")
    }

    /// 中断草稿的 `api_messages` 同样不许把 base64 落盘（同一个 bug 的另一半）。
    #[test]
    fn externalize_api_message_images_replaces_base64_with_sentinel() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let payload = general_purpose::STANDARD.encode(b"wire-png-bytes");

        let mut messages = vec![api_image_message(&format!(
            "data:image/png;base64,{payload}"
        ))];
        assert!(externalize_api_message_images_in_dir(&dir, &mut messages));

        let url = api_image_url(&messages[0]);
        assert!(url.starts_with("kivio-attachment://image/png/msgimg-"));
        let json = serde_json::to_string(&messages).unwrap();
        assert!(!json.contains(&payload), "JSON 里不许有 base64");

        // 文件真的落盘了，且与 model_messages 侧同名（内容寻址 ⇒ 两份转录共享一个文件）。
        let file_name = url.rsplit('/').next().unwrap();
        assert_eq!(fs::read(dir.join(file_name)).unwrap(), b"wire-png-bytes");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn migrated_pdf_survives_message_deletion_gc_from_each_artifact_source() {
        for source in ["message", "tool_call", "model_tool_result"] {
            let dir = tempfile::tempdir().unwrap();
            let mut retained: ChatToolArtifact = serde_json::from_value(serde_json::json!({
                "name": "report.pdf", "mime_type": "application/pdf",
                "data_url": format!("data:application/pdf;base64,{}", general_purpose::STANDARD.encode(b"%PDF-retained")),
            })).unwrap();
            let mut deleted = retained.clone();
            deleted.data_url = format!(
                "data:application/pdf;base64,{}",
                general_purpose::STANDARD.encode(b"%PDF-deleted"),
            );
            assert!(externalize_artifact_in_dir(dir.path(), &mut retained));
            assert!(externalize_artifact_in_dir(dir.path(), &mut deleted));
            let retained_path = Path::new(retained.path.as_deref().unwrap()).to_path_buf();
            assert!(retained_path.is_absolute());
            let retained_name = retained_path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            let orphan_name = Path::new(deleted.path.as_deref().unwrap())
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            let upload_name = "att_original-user.pdf".to_string();
            fs::write(dir.path().join(&upload_name), b"user upload").unwrap();

            let mut message = serde_json::json!({
                "id": "remaining", "role": "assistant", "content": "report", "timestamp": 1,
            });
            match source {
                "message" => message["artifacts"] = serde_json::json!([retained]),
                "tool_call" => {
                    message["tool_calls"] = serde_json::json!([{
                        "id": "call", "name": "report", "status": "success", "artifacts": [retained],
                    }])
                }
                "model_tool_result" => {
                    message["model_messages"] = serde_json::json!([{
                        "role": "tool", "content": [{
                            "type": "tool_result", "tool_call_id": "call", "content": "report",
                            "is_error": false, "artifacts": [retained],
                        }],
                    }])
                }
                _ => unreachable!(),
            }
            let mut conversation: crate::chat::Conversation =
                serde_json::from_value(serde_json::json!({
                    "id": "conv_gc_pdf", "title": "test", "provider_id": "p", "model": "m",
                    "created_at": 1, "updated_at": 2, "messages": [message, {
                        "id": "deleted", "role": "assistant", "content": "old report",
                        "timestamp": 2, "artifacts": [deleted],
                    }],
                }))
                .unwrap();
            conversation.messages.pop();
            let disk = dir.path().join("conversation.json");
            fs::write(&disk, serde_json::to_vec(&conversation).unwrap()).unwrap();
            let restored = serde_json::from_slice(&fs::read(disk).unwrap()).unwrap();
            let references = crate::chat::gc::referenced_attachment_names(&restored);
            let orphans = crate::chat::gc::unreferenced_attachment_names(
                dir.path(),
                &[retained_name, orphan_name.clone(), upload_name.clone()],
                &references,
            );
            assert_eq!(orphans, vec![orphan_name.clone()], "{source}");
            for name in orphans {
                fs::remove_file(dir.path().join(name)).unwrap();
            }
            assert_eq!(
                fs::read(retained_path).unwrap(),
                b"%PDF-retained",
                "{source}"
            );
            assert!(!dir.path().join(orphan_name).exists(), "{source}");
            assert_eq!(
                fs::read(dir.path().join(upload_name)).unwrap(),
                b"user upload"
            );
        }
    }

    #[test]
    fn compaction_fix_replay_image_survives_gc_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let payload = general_purpose::STANDARD.encode(b"retained-image");
        let original = format!("data:image/png;base64,{payload}");
        let mut replay = vec![api_image_message(&original)];
        externalize_api_message_images_in_dir(dir.path(), &mut replay);
        let file_name = api_image_url(&replay[0])
            .rsplit('/')
            .next()
            .unwrap()
            .to_string();
        let conversation: crate::chat::Conversation = serde_json::from_value(serde_json::json!({
            "id":"gc-replay", "title":"test", "provider_id":"p", "model":"m", "created_at":1, "updated_at":1,
            "messages":[{"id":"u", "role":"user", "content":"image", "timestamp":1,
                "attachments":[{"id":"a", "type":"image", "name":"photo.png", "path":"att_original.png"}]},
                {"id":"a", "role":"assistant", "content":"answer", "timestamp":2}],
            "context_state":{"summary":{"id":"s", "content":"summary", "source_message_ids":["u"],
                "source_until_message_id":"u", "token_estimate_before":10, "token_estimate_after":5,
                "created_at":2, "provider_id":"p", "model":"m", "stale":false,
                "replay":{"through_message_id":"a", "messages":replay}}}
        })).unwrap();
        let disk = dir.path().join("conversation.json");
        fs::write(&disk, serde_json::to_vec(&conversation).unwrap()).unwrap();
        let mut restored: crate::chat::Conversation =
            serde_json::from_slice(&fs::read(disk).unwrap()).unwrap();
        let referenced = crate::chat::gc::referenced_attachment_names(&restored);
        let orphan = "msgimg-unreferenced.png".to_string();
        fs::write(dir.path().join(&orphan), b"unused").unwrap();
        for name in crate::chat::gc::unreferenced_attachment_names(
            dir.path(),
            &[file_name.clone(), orphan.clone()],
            &referenced,
        ) {
            fs::remove_file(dir.path().join(name)).unwrap();
        }
        assert!(
            dir.path().join(&file_name).exists(),
            "live replay image was deleted"
        );
        assert!(
            !dir.path().join(orphan).exists(),
            "unused files must still be collected"
        );
        let tail = &mut restored
            .context_state
            .summary
            .as_mut()
            .unwrap()
            .replay
            .as_mut()
            .unwrap()
            .messages;
        rehydrate_api_message_images_in_dir(dir.path(), tail);
        assert_eq!(api_image_url(&tail[0]), original);
    }

    /// 回放前必须还原成 data URL，且 mime 逐字保留（不能靠扩展名猜）。
    #[test]
    fn rehydrate_api_message_images_round_trips() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let payload = general_purpose::STANDARD.encode(b"jpeg-wire-bytes");
        let original = format!("data:image/jpeg;base64,{payload}");

        let mut messages = vec![api_image_message(&original)];
        externalize_api_message_images_in_dir(&dir, &mut messages);
        assert!(api_image_url(&messages[0]).starts_with("kivio-attachment://"));

        rehydrate_api_message_images_in_dir(&dir, &mut messages);
        assert_eq!(api_image_url(&messages[0]), original, "必须逐字还原");

        fs::remove_dir_all(&dir).ok();
    }

    /// Responses 的 `input_image` 是字符串形（`image_url` 本身就是 url），也要覆盖。
    #[test]
    fn externalize_api_message_images_handles_string_image_url() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let payload = general_purpose::STANDARD.encode(b"responses-bytes");

        let mut messages = vec![serde_json::json!({
            "role": "user",
            "content": [{
                "type": "input_image",
                "image_url": format!("data:image/png;base64,{payload}"),
            }]
        })];
        assert!(externalize_api_message_images_in_dir(&dir, &mut messages));
        assert!(messages[0]["content"][0]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("kivio-attachment://"));

        rehydrate_api_message_images_in_dir(&dir, &mut messages);
        assert!(messages[0]["content"][0]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));

        fs::remove_dir_all(&dir).ok();
    }

    /// 文件缺失 ⇒ url 置空（由适配器跳过该部件），**绝不把哨兵原样发给 provider**。
    #[test]
    fn rehydrate_api_message_images_blanks_missing_files() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let mut messages = vec![api_image_message(
            "kivio-attachment://image/png/msgimg-deadbeef.png",
        )];
        rehydrate_api_message_images_in_dir(&dir, &mut messages);
        assert_eq!(api_image_url(&messages[0]), "");

        fs::remove_dir_all(&dir).ok();
    }

    /// 哨兵里的文件名必须是单段，路径穿越一律拒绝。
    #[test]
    fn parse_attachment_uri_rejects_traversal_and_malformed() {
        assert_eq!(
            parse_attachment_uri("kivio-attachment://image/png/msgimg-a.png"),
            Some(("image/png".to_string(), "msgimg-a.png"))
        );
        assert!(parse_attachment_uri("kivio-attachment://image/png/../../etc/passwd").is_none());
        assert!(parse_attachment_uri("kivio-attachment://noslash").is_none());
        assert!(parse_attachment_uri("data:image/png;base64,AAAA").is_none());
    }

    /// 幂等：第二次不该再改动（已是哨兵，不是 data URL）。
    #[test]
    fn externalize_api_message_images_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("kivio-extimg-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let mut messages = vec![api_image_message(&format!(
            "data:image/png;base64,{}",
            general_purpose::STANDARD.encode(b"bytes")
        ))];
        assert!(externalize_api_message_images_in_dir(&dir, &mut messages));
        assert!(
            !externalize_api_message_images_in_dir(&dir, &mut messages),
            "第二次不该再改动"
        );

        fs::remove_dir_all(&dir).ok();
    }
}

/// Reuse the existing attachment store for the compacted provider tail.
pub(crate) fn externalize_compaction_images(
    app: &AppHandle,
    conversation_id: &str,
    messages: &mut [serde_json::Value],
) {
    if let Ok(dir) = conversation_attachments_dir(app, conversation_id) {
        externalize_api_message_images_in_dir(&dir, messages);
    }
}
