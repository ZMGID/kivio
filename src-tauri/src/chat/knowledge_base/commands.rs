//! Tauri commands for knowledge base management (library CRUD + document
//! list/delete). Ingest (upload/index) commands are added in `ingest.rs`.

use tauri::{AppHandle, Manager};

use super::{KnowledgeDocument, KnowledgeLibrary};

#[tauri::command]
pub(crate) async fn kb_list_libraries(app: AppHandle) -> Result<Vec<KnowledgeLibrary>, String> {
    let op = super::operation_guard().await;
    tauri::async_runtime::spawn_blocking(move || {
        let _op = op;
        // 懒触发：首次打开知识库面板时才复位上次中断的 indexing 状态（避免在启动时同步开 SQLite）。
        super::heal_stale_indexing_once(&app);
        super::load_libraries(&app)
    })
    .await
    .map_err(|error| format!("kb_list_libraries failed: {error}"))?
}

#[tauri::command]
pub(crate) async fn kb_create_library(
    app: AppHandle,
    name: String,
    provider_id: String,
    model: String,
) -> Result<KnowledgeLibrary, String> {
    let op = super::operation_guard().await;
    tauri::async_runtime::spawn_blocking(move || {
        let _op = op;
        // 防呆：库引用的 embedding 供应商必须已保存（存在于运行时设置）。否则会留下
        // 悬空 provider 引用 —— 检索时静默查不到模型（代码审查发现的根因）。
        {
            let state = app.state::<crate::state::AppState>();
            let settings = state.settings_read();
            if settings.get_provider(&provider_id).is_none() {
                return Err(format!(
                    "供应商「{provider_id}」尚未保存或不存在，请先在「设置」中保存该供应商再建库。"
                ));
            }
        }
        super::create_library(&app, &name, &provider_id, &model)
    })
    .await
    .map_err(|error| format!("kb_create_library failed: {error}"))?
}

#[tauri::command]
pub(crate) async fn kb_rename_library(
    app: AppHandle,
    kb_id: String,
    name: String,
) -> Result<(), String> {
    let op = super::operation_guard().await;
    tauri::async_runtime::spawn_blocking(move || {
        let _op = op;
        super::rename_library(&app, &kb_id, &name)
    })
    .await
    .map_err(|error| format!("kb_rename_library failed: {error}"))?
}

#[tauri::command]
pub(crate) async fn kb_delete_library(app: AppHandle, kb_id: String) -> Result<(), String> {
    let _op = super::operation_guard().await;
    let _guard = super::ingest::kb_lock_for(&kb_id).lock_owned().await;
    tauri::async_runtime::spawn_blocking(move || super::delete_library(&app, &kb_id))
        .await
        .map_err(|error| format!("kb_delete_library failed: {error}"))?
}

#[tauri::command]
pub(crate) async fn kb_list_documents(
    app: AppHandle,
    kb_id: String,
) -> Result<Vec<KnowledgeDocument>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _write = super::LIBRARY_WRITES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        super::load_docs(&app, &kb_id)
    })
    .await
    .map_err(|error| format!("kb_list_documents failed: {error}"))?
}

#[tauri::command]
pub(crate) async fn kb_delete_document(
    app: AppHandle,
    kb_id: String,
    doc_id: String,
) -> Result<(), String> {
    let _op = super::operation_guard().await;
    let _guard = super::ingest::kb_lock_for(&kb_id).lock_owned().await;
    tauri::async_runtime::spawn_blocking(move || super::delete_document(&app, &kb_id, &doc_id))
        .await
        .map_err(|error| format!("kb_delete_document failed: {error}"))?
}

/// Run a retrieval against the given libraries through the SAME core the
/// `knowledge_search` tool uses, with diagnostics on. Powers the Retrieval Test
/// UI: returns per-lane ranks/scores, per-stage timings, rerank status and the
/// effective config so the user can see exactly which stage surfaced or dropped
/// each passage. `top_k` overrides the configured context size when > 0.
#[tauri::command]
pub(crate) async fn kb_retrieval_test(
    app: AppHandle,
    kb_ids: Vec<String>,
    query: String,
    top_k: Option<u32>,
) -> Result<super::retrieval::RetrievalResponse, String> {
    let query = query.trim().to_string();
    if query.is_empty() {
        return Err("查询不能为空".to_string());
    }
    if kb_ids.is_empty() {
        return Err("请至少选择一个知识库".to_string());
    }

    // Resolve config exactly like the tool path (see `call_knowledge_search`).
    let state = app.state::<crate::state::AppState>();
    let settings = state.settings_read().clone();
    let kbcfg = &settings.knowledge_base;
    let context_top_k = top_k
        .map(|n| n as usize)
        .filter(|n| *n > 0)
        .unwrap_or((kbcfg.top_k as usize).clamp(1, 20))
        .min(20);
    let (w_vec, w_kw) = if kbcfg.hybrid_enabled {
        (kbcfg.weight_vector, kbcfg.weight_keyword)
    } else {
        (1.0, 0.0)
    };
    let rerank = (!kbcfg.rerank_provider_id.trim().is_empty()
        && !kbcfg.rerank_model.trim().is_empty())
    .then(|| super::retrieval::RerankConfig {
        provider_id: kbcfg.rerank_provider_id.clone(),
        model: kbcfg.rerank_model.clone(),
    });
    let req = super::retrieval::RetrievalRequest {
        query,
        kb_ids,
        candidate_k: kbcfg.candidate_k_clamped(),
        rerank_top_k: kbcfg.rerank_top_k_clamped(),
        context_top_k,
        weight_vector: w_vec,
        weight_keyword: w_kw,
        rerank,
        min_score: kbcfg.min_score.clamp(0.0, 1.0),
    };
    super::retrieval::retrieve(&app, &state, &settings, &req).await
}

/// Open the exact snapshot used for the cited document.
#[tauri::command]
pub(crate) async fn kb_open_source(
    app: AppHandle,
    kb_id: String,
    doc_id: String,
) -> Result<(), String> {
    let source_app = app.clone();
    let path = tauri::async_runtime::spawn_blocking(move || {
        if !doc_id.starts_with("doc_")
            || !doc_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("Invalid knowledge document id".to_string());
        }
        let _write = super::LIBRARY_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let conn = super::open_kb_at(&super::kb_root(&source_app)?, &kb_id)?;
        let registered: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM documents WHERE id=?1 UNION ALL SELECT 1 FROM web_sources WHERE doc_id=?1)",
            [&doc_id],
            |row| row.get(0),
        ).map_err(|error| error.to_string())?;
        if !registered {
            return Err("Knowledge document source no longer exists".to_string());
        }
        let path = super::ingest::find_source(&source_app, &kb_id, &doc_id)?;
        if !super::parse::is_supported_ext(&path) {
            return Err("Unsupported knowledge document type".to_string());
        }
        path.into_os_string()
            .into_string()
            .map_err(|_| "Invalid source path".to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    crate::commands::open_local_file(app, path, None).await
}
