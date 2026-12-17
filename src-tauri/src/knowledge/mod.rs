pub mod embed;
pub mod excerpt;
pub mod fulltext;
pub mod graph;
pub mod ingest;
pub mod search;
pub mod store;

use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};
pub use excerpt::LiteratureExcerpt;
pub use fulltext::FullHit;
pub use graph::{GraphEdge, GraphNode, GraphView};
pub use ingest::IngestSummary;
pub use store::{ChunkRecord, DocumentRecord, KnowledgeStatus, KnowledgeStore};

pub fn research_project_root() -> Result<PathBuf> {
    let data_dir = crate::research::config::ResearchStore::new().data_dir()?;
    Ok(data_dir.join("project_data"))
}

pub fn session_store_path(project_root: &Path, session_id: &str) -> Result<PathBuf> {
    let session_id = session_id.trim();
    crate::research::session::validate_id(session_id)?;
    Ok(project_root
        .join(session_id)
        .join(".knowledge")
        .join("kb.sqlite"))
}

pub fn open_session_store(project_root: &Path, session_id: &str) -> Result<KnowledgeStore> {
    let path = session_store_path(project_root, session_id)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Io(format!("创建知识库目录 {} 失败: {e}", parent.display())))?;
    }
    KnowledgeStore::open(&path)
}

pub fn open_existing_session_store(
    project_root: &Path,
    session_id: &str,
) -> Result<Option<KnowledgeStore>> {
    let path = session_store_path(project_root, session_id)?;
    if !path.exists() {
        return Ok(None);
    }
    KnowledgeStore::open(&path).map(Some)
}

fn session_of(session_id: Option<&str>) -> Option<&str> {
    session_id.map(str::trim).filter(|value| !value.is_empty())
}

fn require_session(session_id: Option<String>) -> Result<String> {
    session_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AppError::Api("未选择会话，无法操作会话独立知识库".into()))
}

fn empty_status() -> KnowledgeStatus {
    let configured_embed_model = crate::knowledge::embed::embedding_config()
        .ok()
        .map(|cfg| cfg.model_id)
        .filter(|value| !value.trim().is_empty());
    KnowledgeStatus {
        documents: 0,
        chunks: 0,
        graph_nodes: 0,
        graph_edges: 0,
        embed_model: None,
        configured_embed_model,
        embed_dim: None,
        vector_chunks: 0,
        pending_vectors: 0,
        vectors_ready: false,
        by_kind: Vec::new(),
    }
}

fn http_client() -> reqwest::Client {
    reqwest::Client::new()
}

#[tauri::command]
pub fn knowledge_status(session_id: Option<String>) -> Result<KnowledgeStatus> {
    let Some(session) = session_of(session_id.as_deref()) else {
        return Ok(empty_status());
    };
    let project = research_project_root()?;
    let Some(mut store) = open_existing_session_store(&project, session)? else {
        return Ok(empty_status());
    };
    graph::ensure_graph_model(&mut store)?;
    store.status_scoped(Some(session))
}

#[tauri::command]
pub fn knowledge_documents(
    kind: Option<String>,
    session_id: Option<String>,
) -> Result<Vec<DocumentRecord>> {
    let Some(session) = session_of(session_id.as_deref()) else {
        return Ok(Vec::new());
    };
    let project = research_project_root()?;
    let Some(mut store) = open_existing_session_store(&project, session)? else {
        return Ok(Vec::new());
    };
    graph::ensure_graph_model(&mut store)?;
    store.list_documents_filtered(kind.as_deref(), Some(session))
}

#[tauri::command]
pub fn knowledge_doc_chunks(
    doc_id: String,
    session_id: Option<String>,
) -> Result<Vec<ChunkRecord>> {
    let Some(session) = session_of(session_id.as_deref()) else {
        return Ok(Vec::new());
    };
    let project = research_project_root()?;
    let Some(store) = open_existing_session_store(&project, session)? else {
        return Ok(Vec::new());
    };
    store.doc_chunks(&doc_id)
}

#[tauri::command]
pub async fn knowledge_import(
    paths: Option<Vec<String>>,
    session_id: Option<String>,
) -> Result<IngestSummary> {
    let session = require_session(session_id)?;
    let targets: Vec<PathBuf> = match paths {
        Some(list) if !list.is_empty() => list.into_iter().map(PathBuf::from).collect(),
        _ => {
            let picked = tauri::async_runtime::spawn_blocking(|| {
                rfd::FileDialog::new()
                    .add_filter("文献", &["md", "markdown", "txt", "pdf"])
                    .pick_files()
            })
            .await
            .map_err(|e| AppError::Store(format!("打开文件选择框失败: {e}")))?;
            picked.unwrap_or_default()
        }
    };
    if targets.is_empty() {
        return Ok(IngestSummary::default());
    }
    let project = research_project_root()?;
    let mut store = open_session_store(&project, &session)?;
    let http = http_client();
    let summary = ingest::import_paths(&mut store, &http, &targets, &session).await?;
    crate::diag::log(
        "knowledge",
        &format!(
            "[import] session={session} docs={} chunks={} embedded={} skipped={}",
            summary.documents, summary.chunks, summary.embedded, summary.skipped
        ),
    );
    Ok(summary)
}

static AUTO_SYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static AUTO_INDEX_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn delete_session_safely(project_root: &Path, session_id: &str) -> Result<()> {
    let _guard = AUTO_SYNC_LOCK.lock().await;
    crate::research::session::delete(project_root, session_id)
}

pub async fn auto_sync_session(
    project_root: &Path,
    session_id: &str,
    http: &reqwest::Client,
) -> Result<IngestSummary> {
    let session = session_id.trim();
    crate::research::session::validate_id(session)?;
    let _guard = AUTO_SYNC_LOCK.lock().await;
    ingest::sync_session_library(project_root, session, http).await
}

#[tauri::command]
pub async fn knowledge_auto_sync(session_id: String) -> Result<IngestSummary> {
    let session = session_id.trim().to_string();
    if session.is_empty() {
        return Err(AppError::Api("未选择会话，无法同步会话知识库".into()));
    }
    let project = research_project_root()?;
    let http = http_client();
    let summary = auto_sync_session(&project, &session, &http).await?;
    crate::diag::log(
        "knowledge",
        &format!(
            "[auto_sync] session={session} docs={} chunks={} embedded={} skipped={}",
            summary.documents, summary.chunks, summary.embedded, summary.skipped
        ),
    );
    Ok(summary)
}

#[tauri::command]
pub async fn knowledge_sync(session_id: Option<String>) -> Result<IngestSummary> {
    let session = require_session(session_id)?;
    let project = research_project_root()?;
    let http = http_client();
    auto_sync_session(&project, &session, &http).await
}

#[tauri::command]
pub async fn knowledge_reindex(session_id: Option<String>) -> Result<IngestSummary> {
    let session = require_session(session_id)?;
    let project = research_project_root()?;
    let Some(mut store) = open_existing_session_store(&project, &session)? else {
        return Ok(IngestSummary::default());
    };
    let http = http_client();
    ingest::reindex_all(&mut store, &http).await
}

#[tauri::command]
pub async fn knowledge_auto_index(session_id: Option<String>) -> Result<IngestSummary> {
    let session = require_session(session_id)?;
    let project = research_project_root()?;
    let _guard = AUTO_INDEX_LOCK.lock().await;
    let Some(mut store) = open_existing_session_store(&project, &session)? else {
        return Ok(IngestSummary::default());
    };
    let http = http_client();
    let summary = ingest::auto_index(&mut store, &http).await?;
    crate::diag::log(
        "research",
        &format!(
            "向量索引自动检查：session={session} 补齐 {} 块 / 已向量化 {} / 跳过 {}",
            summary.chunks, summary.embedded, summary.skipped
        ),
    );
    Ok(summary)
}

#[tauri::command]
pub async fn knowledge_search(
    query: String,
    mode: Option<String>,
    limit: Option<usize>,
    kinds: Option<Vec<String>>,
    session_id: Option<String>,
) -> Result<Vec<LiteratureExcerpt>> {
    let Some(session) = session_of(session_id.as_deref()) else {
        return Ok(Vec::new());
    };
    let project = research_project_root()?;
    let Some(store) = open_existing_session_store(&project, session)? else {
        return Ok(Vec::new());
    };
    if store.status_scoped(Some(session))?.chunks == 0 {
        return Ok(Vec::new());
    }
    let mode = search::SearchMode::parse(mode.as_deref().unwrap_or("hybrid"))?;
    let http = http_client();
    let embedding = search::embed_query(&http, &query).await?;
    let filter = search::SearchFilter {
        kinds,
        session_id: Some(session.to_string()),
    };
    search::search_with_embedding(
        &store,
        &query,
        &embedding,
        mode,
        limit.unwrap_or(8),
        &filter,
    )
}

#[tauri::command]
pub fn knowledge_graph(
    center: Option<String>,
    depth: Option<usize>,
    types: Option<Vec<String>>,
    limit: Option<usize>,
    session_id: Option<String>,
) -> Result<GraphView> {
    let Some(session) = session_of(session_id.as_deref()) else {
        return Ok(GraphView {
            nodes: Vec::new(),
            edges: Vec::new(),
        });
    };
    let project = research_project_root()?;
    let Some(mut store) = open_existing_session_store(&project, session)? else {
        return Ok(GraphView {
            nodes: Vec::new(),
            edges: Vec::new(),
        });
    };
    graph::ensure_graph_model(&mut store)?;
    graph::subgraph(
        &store,
        center.as_deref(),
        depth.unwrap_or(1),
        types.as_deref(),
        limit.unwrap_or(90),
        Some(session),
    )
}
