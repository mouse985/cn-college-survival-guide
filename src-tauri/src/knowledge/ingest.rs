use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::error::{AppError, Result};
use crate::knowledge::embed;
use crate::knowledge::store::{ChunkRecord, DocumentRecord, KnowledgeStore};
use crate::research::paper::Paper;

pub const CHUNK_SIZE: usize = 600;
pub const OVERLAP: usize = 80;
pub const EMBED_BATCH: usize = 32;

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct IngestSummary {
    pub documents: usize,
    pub chunks: usize,
    pub embedded: usize,
    pub skipped: usize,
}

pub fn split(text: &str) -> Vec<String> {
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return Vec::new();
    }
    if text.chars().count() <= CHUNK_SIZE {
        return vec![text];
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let end = (start + CHUNK_SIZE).min(chars.len());
        out.push(chars[start..end].iter().collect());
        if end == chars.len() {
            break;
        }
        start += CHUNK_SIZE - OVERLAP;
    }
    out
}

pub fn estimate_tokens(text: &str) -> i64 {
    let mut cjk = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        if matches!(
            ch as u32,
            0x3400..=0x4DBF
                | 0x4E00..=0x9FFF
                | 0xF900..=0xFAFF
                | 0x3040..=0x30FF
                | 0xAC00..=0xD7AF
                | 0x3000..=0x303F
                | 0xFF00..=0xFFEF
        ) {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    (cjk + other.div_ceil(4)) as i64
}

struct SectionSlice {
    section: String,
    text: String,
}

fn split_sections(text: &str) -> Vec<SectionSlice> {
    let mut sections: Vec<SectionSlice> = Vec::new();
    let mut current = SectionSlice {
        section: String::new(),
        text: String::new(),
    };
    let mut has_heading = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix('#') {
            let heading = rest.trim_start_matches('#').trim();
            if !heading.is_empty() {
                has_heading = true;
                if !current.text.trim().is_empty() {
                    sections.push(current);
                }
                current = SectionSlice {
                    section: heading.to_string(),
                    text: String::new(),
                };
                continue;
            }
        }
        current.text.push_str(line);
        current.text.push('\n');
    }
    if !current.text.trim().is_empty() || !current.section.is_empty() {
        sections.push(current);
    }
    if !has_heading && sections.len() == 1 {
        sections[0].section = String::new();
    }
    sections
}

pub fn chunk_text(doc_id: &str, title: &str, text: &str) -> Vec<ChunkRecord> {
    let mut out = Vec::new();
    let sections = split_sections(text);
    let mut ord = 0i64;
    for slice in sections {
        let section_text = if title.trim().is_empty() {
            slice.text.trim().to_string()
        } else {
            format!("{}\n{}", title.trim(), slice.text.trim())
        };
        if section_text.trim().is_empty() {
            continue;
        }
        for window in split(&section_text) {
            out.push(ChunkRecord {
                id: format!("{doc_id}#{ord:04}"),
                doc_id: doc_id.to_string(),
                ord,
                section: slice.section.clone(),
                page: None,
                tokens: estimate_tokens(&window),
                text: window,
                para_start: None,
                para_end: None,
            });
            ord += 1;
        }
    }
    if out.is_empty() && !title.trim().is_empty() {
        let title_text = title.trim().to_string();
        out.push(ChunkRecord {
            id: format!("{doc_id}#0000"),
            doc_id: doc_id.to_string(),
            ord: 0,
            section: "title".to_string(),
            page: None,
            tokens: estimate_tokens(&title_text),
            text: title_text,
            para_start: None,
            para_end: None,
        });
    }
    out
}

pub fn chunk_paper(sig: &str, title: &str, abstract_text: &str) -> Vec<ChunkRecord> {
    let body = if title.is_empty() && abstract_text.is_empty() {
        String::new()
    } else {
        format!("{title}\n{abstract_text}")
    };
    chunk_text(sig, "", body.trim())
}

pub fn read_document_file(path: &Path) -> Result<(String, String)> {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_lowercase();
    let title = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("未命名文献")
        .to_string();
    let body = match ext.as_str() {
        "md" | "markdown" | "txt" => std::fs::read_to_string(path)
            .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?,
        "pdf" => {
            let bytes = std::fs::read(path)
                .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
            pdf_extract::extract_text_from_mem(&bytes)
                .map_err(|e| AppError::Store(format!("解析 PDF {} 失败: {e}", path.display())))?
        }
        other => {
            return Err(AppError::Store(format!(
                "不支持的文献文件类型 .{other}（支持 .md/.markdown/.txt/.pdf）"
            )));
        }
    };
    if body.trim().is_empty() {
        return Err(AppError::Store(format!(
            "{} 没有抽取到正文内容",
            path.display()
        )));
    }
    Ok((title, body))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) async fn write_embedded_document(
    store: &mut KnowledgeStore,
    http: &reqwest::Client,
    cfg: &crate::ai_store::ResolvedModel,
    doc: &DocumentRecord,
    chunks: &[ChunkRecord],
) -> Result<usize> {
    if chunks.is_empty() {
        return Err(AppError::Store(format!(
            "文献 {} 没有可切块的正文",
            doc.id
        )));
    }
    let texts: Vec<String> = chunks.iter().map(|chunk| chunk.text.clone()).collect();
    let vectors = embed::embed_texts(http, cfg, &texts).await?;
    let dim = vectors
        .first()
        .map(|vector| vector.len())
        .ok_or_else(|| AppError::Api("嵌入 API 未返回向量".into()))?;
    if vectors.iter().any(|vector| vector.len() != dim) {
        return Err(AppError::Api("嵌入 API 返回的向量维度不一致".into()));
    }
    store.check_or_init_embedding(&cfg.model_id, dim)?;
    store.upsert_document_chunks(doc, chunks, Some(&vectors))?;
    crate::knowledge::graph::extract_graph_for_document(store, doc, chunks)?;
    Ok(vectors.len())
}

pub async fn import_paths(
    store: &mut KnowledgeStore,
    http: &reqwest::Client,
    paths: &[PathBuf],
    session_id: &str,
) -> Result<IngestSummary> {
    if paths.is_empty() {
        return Ok(IngestSummary::default());
    }
    let cfg = embed::embedding_config()?;
    let mut summary = IngestSummary::default();
    for path in paths {
        let (title, body) = read_document_file(path)?;
        let bytes = std::fs::read(path)
            .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
        let content_hash = sha256_hex(&bytes);
        let doc_id = format!("local:{content_hash}");
        if let Some(existing) = store.document(&doc_id)? {
            if existing.content_hash == content_hash && existing.status == "ok" {
                summary.skipped += 1;
                continue;
            }
        }
        let chunks = chunk_text(&doc_id, &title, &body);
        let doc = DocumentRecord {
            id: doc_id,
            title,
            authors: String::new(),
            year: None,
            venue: String::new(),
            doi: String::new(),
            source: "local_file".to_string(),
            content_hash,
            status: "ok".to_string(),
            meta_json: json!({"path": path.display().to_string()}).to_string(),
            kind: "local_import".to_string(),
            scope: "session".to_string(),
            session_id: session_id.to_string(),
            paper_sig: String::new(),
            source_url: String::new(),
            original_path: path.display().to_string(),
        };
        let embedded = write_embedded_document(store, http, &cfg, &doc, &chunks).await?;
        summary.documents += 1;
        summary.chunks += chunks.len();
        summary.embedded += embedded;
    }
    Ok(summary)
}

fn collect_session_papers(project_root: &Path, session_id: &str) -> Result<Vec<(String, Paper)>> {
    let pool_path = project_root.join(session_id).join("pool.json");
    if !pool_path.exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(&pool_path)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", pool_path.display())))?;
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", pool_path.display())))?;
    let mut collected: Vec<(String, Paper)> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for item in value["library"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let Ok(paper) = serde_json::from_value::<Paper>(item["paper"].clone()) else {
            continue;
        };
        let sig = item["key"]
            .as_str()
            .map(str::to_string)
            .filter(|key| !key.trim().is_empty())
            .or_else(|| paper.pool_sig())
            .or_else(|| paper.merge_key())
            .unwrap_or_else(|| format!("title:{}", paper.title_fingerprint()));
        if let Some(index) = seen.get(&sig).copied() {
            if collected[index].1.abstract_text.trim().is_empty()
                && !paper.abstract_text.trim().is_empty()
            {
                collected[index].1 = paper;
            }
            continue;
        }
        seen.insert(sig.clone(), collected.len());
        collected.push((sig, paper));
    }
    Ok(collected)
}

struct UploadSource {
    doc_id: String,
    title: String,
    body: String,
    content_hash: String,
    meta_json: String,
    original_path: String,
}

fn collect_upload_sources(project_root: &Path, session_id: &str) -> Result<Vec<UploadSource>> {
    let parsed_dir = project_root
        .join(session_id)
        .join("workspace")
        .join("uploads")
        .join(".parsed");
    if !parsed_dir.exists() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&parsed_dir)
        .map_err(|e| AppError::Io(format!("读取上传解析目录失败: {e}")))?
        .filter_map(|entry| entry.ok().map(|item| item.path()))
        .filter(|path| path.is_file())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        })
        .collect();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_string();
        let source_name = file_name.strip_suffix(".md").unwrap_or(&file_name).to_string();
        if source_name.trim().is_empty() {
            continue;
        }
        let bytes = std::fs::read(&path)
            .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
        let body = String::from_utf8_lossy(&bytes).to_string();
        if body.trim().is_empty() {
            continue;
        }
        let title = Path::new(&source_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.trim().is_empty())
            .unwrap_or(&source_name)
            .to_string();
        let raw_path = project_root
            .join(session_id)
            .join("workspace")
            .join("uploads")
            .join(&source_name);
        let original_path = if raw_path.exists() { raw_path } else { path.clone() };
        out.push(UploadSource {
            doc_id: format!("upload:{source_name}"),
            title,
            body,
            content_hash: sha256_hex(&bytes),
            meta_json: json!({
                "rel": format!("workspace/uploads/{source_name}"),
                "parsed_rel": format!("workspace/uploads/.parsed/{file_name}"),
                "name": source_name,
            })
            .to_string(),
            original_path: original_path.display().to_string(),
        });
    }
    Ok(out)
}

fn collect_fulltext_sources(
    project_root: &Path,
    session_id: &str,
) -> Result<Vec<(DocumentRecord, Vec<ChunkRecord>)>> {
    let root = crate::knowledge::fulltext::root_dir(project_root, session_id);
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .map_err(|e| AppError::Io(format!("读取全文目录失败: {e}")))?
        .filter_map(|entry| entry.ok().map(|item| item.path()))
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    let mut out = Vec::new();
    for dir in dirs {
        let source_path = dir.join("source.json");
        let md_path = dir.join("fulltext.md");
        if !source_path.exists() || !md_path.exists() {
            continue;
        }
        let Ok(source_raw) = std::fs::read_to_string(&source_path) else {
            continue;
        };
        let Ok(source) = serde_json::from_str::<serde_json::Value>(&source_raw) else {
            continue;
        };
        let sig = source["ref"].as_str().unwrap_or("").trim().to_string();
        if sig.is_empty() {
            continue;
        }
        let doc_id = source["doc_id"]
            .as_str()
            .map(str::to_string)
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("fulltext:{session_id}:{sig}"));
        let md_bytes = std::fs::read(&md_path)
            .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", md_path.display())))?;
        let md_text = String::from_utf8_lossy(&md_bytes).to_string();
        let doc = crate::knowledge::fulltext::parse_md(&md_text);
        if doc.sections.is_empty() {
            continue;
        }
        let chunks = crate::knowledge::fulltext::chunk_records(&doc_id, &doc);
        if chunks.is_empty() {
            continue;
        }
        let content_hash = source["fingerprint"]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| sha256_hex(&md_bytes));
        let kind = source["kind"].as_str().unwrap_or("pdf");
        let original_name = if kind == "html" { "original.html" } else { "original.pdf" };
        let original_path = dir.join(original_name);
        let title = source["title"]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| doc.title.clone());
        let url = source["url"].as_str().unwrap_or("").to_string();
        let record = DocumentRecord {
            id: doc_id.clone(),
            title,
            authors: String::new(),
            year: None,
            venue: String::new(),
            doi: String::new(),
            source: "fulltext".to_string(),
            content_hash,
            status: "ok".to_string(),
            meta_json: json!({
                "ref": sig,
                "url": url,
                "kind": kind,
                "fetched_at": source["fetched_at"],
                "sections": doc.section_names(),
                "paras": doc.para_count(),
                "chars": doc.chars(),
                "chunk_count": chunks.len(),
            })
            .to_string(),
            kind: "fulltext".to_string(),
            scope: "session".to_string(),
            session_id: session_id.to_string(),
            paper_sig: sig,
            source_url: url,
            original_path: if original_path.exists() {
                original_path.display().to_string()
            } else {
                md_path.display().to_string()
            },
        };
        out.push((record, chunks));
    }
    Ok(out)
}

fn cleanup_stale_documents(
    store: &mut KnowledgeStore,
    project_root: &Path,
    session_id: &str,
    pool_sigs: &std::collections::HashSet<String>,
) -> Result<usize> {
    let docs = store.list_documents_filtered(None, Some(session_id))?;
    let mut removed = 0usize;
    for doc in docs {
        let stale = match doc.source.as_str() {
            "session_upload" => {
                let meta: serde_json::Value = serde_json::from_str(&doc.meta_json).unwrap_or_default();
                meta["parsed_rel"]
                    .as_str()
                    .map(|rel| !project_root.join(session_id).join(rel).exists())
                    .unwrap_or(true)
            }
            "research_library" => !pool_sigs.contains(&doc.id),
            "fulltext" => {
                !doc.original_path.trim().is_empty() && !Path::new(&doc.original_path).exists()
            }
            _ => false,
        };
        if stale && store.delete_document(&doc.id)? {
            removed += 1;
        }
    }
    Ok(removed)
}

pub async fn sync_session_library(
    project_root: &Path,
    session_id: &str,
    http: &reqwest::Client,
) -> Result<IngestSummary> {
    crate::research::session::validate_id(session_id)?;
    let store_path = crate::knowledge::session_store_path(project_root, session_id)?;
    let had_store = store_path.exists();
    let papers = collect_session_papers(project_root, session_id)?;
    let uploads = collect_upload_sources(project_root, session_id)?;
    let fulltexts = collect_fulltext_sources(project_root, session_id)?;
    if !had_store && papers.is_empty() && uploads.is_empty() && fulltexts.is_empty() {
        return Ok(IngestSummary::default());
    }
    let mut store = crate::knowledge::open_session_store(project_root, session_id)?;
    let pool_sigs: std::collections::HashSet<String> =
        papers.iter().map(|(sig, _)| sig.clone()).collect();
    let removed = cleanup_stale_documents(&mut store, project_root, session_id, &pool_sigs)?;
    if removed > 0 {
        crate::diag::log(
            "knowledge",
            &format!("[auto_sync] session={session_id} 清理已失效文献 {removed} 篇"),
        );
    }
    let mut summary = IngestSummary::default();
    let mut cfg: Option<crate::ai_store::ResolvedModel> = None;

    for (doc, chunks) in fulltexts {
        if let Some(existing) = store.document(&doc.id)? {
            if existing.content_hash == doc.content_hash && existing.status == "ok" {
                summary.skipped += 1;
                continue;
            }
        }
        if cfg.is_none() {
            cfg = Some(embed::embedding_config()?);
        }
        let embedded =
            write_embedded_document(&mut store, http, cfg.as_ref().unwrap(), &doc, &chunks).await?;
        summary.documents += 1;
        summary.chunks += chunks.len();
        summary.embedded += embedded;
    }

    for source in uploads {
        if let Some(existing) = store.document(&source.doc_id)? {
            if existing.content_hash == source.content_hash && existing.status == "ok" {
                summary.skipped += 1;
                continue;
            }
        }
        let chunks = chunk_text(&source.doc_id, &source.title, &source.body);
        if chunks.is_empty() {
            continue;
        }
        let doc = DocumentRecord {
            id: source.doc_id.clone(),
            title: source.title,
            authors: String::new(),
            year: None,
            venue: String::new(),
            doi: String::new(),
            source: "session_upload".to_string(),
            content_hash: source.content_hash,
            status: "ok".to_string(),
            meta_json: source.meta_json,
            kind: "local_import".to_string(),
            scope: "session".to_string(),
            session_id: session_id.to_string(),
            paper_sig: String::new(),
            source_url: String::new(),
            original_path: source.original_path,
        };
        if cfg.is_none() {
            cfg = Some(embed::embedding_config()?);
        }
        let embedded =
            write_embedded_document(&mut store, http, cfg.as_ref().unwrap(), &doc, &chunks).await?;
        summary.documents += 1;
        summary.chunks += chunks.len();
        summary.embedded += embedded;
    }

    for (sig, paper) in papers {
        let content_hash = sha256_hex(format!("{}\n{}", paper.title, paper.abstract_text).as_bytes());
        if let Some(existing) = store.document(&sig)? {
            if existing.content_hash == content_hash && existing.status == "ok" {
                summary.skipped += 1;
                continue;
            }
        }
        let chunks = chunk_paper(&sig, &paper.title, &paper.abstract_text);
        if chunks.is_empty() {
            continue;
        }
        let doc = DocumentRecord {
            id: sig.clone(),
            title: paper.title.clone(),
            authors: paper.authors.join(", "),
            year: paper.year.trim().parse::<i32>().ok(),
            venue: paper.journal.clone(),
            doi: paper.doi.clone(),
            source: "research_library".to_string(),
            content_hash,
            status: "ok".to_string(),
            meta_json: json!({
                "pub_ref": paper.pub_ref,
                "origin": paper.source,
                "url": paper.pdf_url,
            })
            .to_string(),
            kind: "pool_summary".to_string(),
            scope: "session".to_string(),
            session_id: session_id.to_string(),
            paper_sig: sig,
            source_url: paper.pdf_url.clone(),
            original_path: String::new(),
        };
        if cfg.is_none() {
            cfg = Some(embed::embedding_config()?);
        }
        let embedded =
            write_embedded_document(&mut store, http, cfg.as_ref().unwrap(), &doc, &chunks).await?;
        summary.documents += 1;
        summary.chunks += chunks.len();
        summary.embedded += embedded;
    }
    Ok(summary)
}

pub async fn reindex_all(
    store: &mut KnowledgeStore,
    http: &reqwest::Client,
) -> Result<IngestSummary> {
    let cfg = embed::embedding_config()?;
    let chunks = store.all_chunks()?;
    if chunks.is_empty() {
        let dim = probe_embedding_dim(http, &cfg).await?;
        store.reset_index_for_model(&cfg.model_id, dim)?;
        return Ok(IngestSummary::default());
    }
    let texts: Vec<String> = chunks
        .iter()
        .map(|(chunk, _title)| chunk.text.clone())
        .collect();
    let vectors = embed::embed_texts(http, &cfg, &texts).await?;
    let dim = vectors
        .first()
        .map(|vector| vector.len())
        .ok_or_else(|| AppError::Api("嵌入 API 未返回向量".into()))?;
    if vectors.iter().any(|vector| vector.len() != dim) {
        return Err(AppError::Api("嵌入 API 返回的向量维度不一致".into()));
    }
    let mut map = HashMap::new();
    for ((chunk, _), vector) in chunks.iter().zip(vectors.into_iter()) {
        map.insert(chunk.id.clone(), vector);
    }
    store.reset_index_for_model(&cfg.model_id, dim)?;
    store.replace_all_vectors(&map)?;
    Ok(IngestSummary {
        documents: 0,
        chunks: chunks.len(),
        embedded: chunks.len(),
        skipped: 0,
    })
}

pub async fn auto_index(
    store: &mut KnowledgeStore,
    http: &reqwest::Client,
) -> Result<IngestSummary> {
    let chunks = store.all_chunks()?;
    if chunks.is_empty() {
        return Ok(IngestSummary::default());
    }
    let cfg = embed::embedding_config()?;
    embed::ensure_embedding_config(&cfg)?;
    let (meta_model, meta_dim) = store.embedding_meta()?;
    let model_ok = meta_model.as_deref() == Some(cfg.model_id.as_str())
        && meta_dim.is_some()
        && store.vec_table_exists()?;
    if !model_ok {
        return reindex_all(store, http).await;
    }
    let missing = store.chunks_missing_vectors()?;
    if missing.is_empty() {
        return Ok(IngestSummary {
            documents: 0,
            chunks: 0,
            embedded: 0,
            skipped: chunks.len(),
        });
    }
    let texts: Vec<String> = missing.iter().map(|(_, _, text)| text.clone()).collect();
    let vectors = embed::embed_texts(http, &cfg, &texts).await?;
    let dim = vectors
        .first()
        .map(|vector| vector.len())
        .ok_or_else(|| AppError::Api("嵌入 API 未返回向量".into()))?;
    if vectors.iter().any(|vector| vector.len() != dim) {
        return Err(AppError::Api("嵌入 API 返回的向量维度不一致".into()));
    }
    if meta_dim != Some(dim) {
        return reindex_all(store, http).await;
    }
    let rows: Vec<(i64, String, Vec<f32>)> = missing
        .into_iter()
        .zip(vectors.into_iter())
        .map(|((rowid, chunk_id, _), vector)| (rowid, chunk_id, vector))
        .collect();
    store.insert_vectors(&rows)?;
    Ok(IngestSummary {
        documents: 0,
        chunks: rows.len(),
        embedded: rows.len(),
        skipped: 0,
    })
}

pub async fn probe_embedding_dim(
    http: &reqwest::Client,
    cfg: &crate::ai_store::ResolvedModel,
) -> Result<usize> {
    let vectors = embed::embed_texts(http, cfg, &["dimension probe".to_string()]).await?;
    vectors
        .first()
        .map(|vector| vector.len())
        .ok_or_else(|| AppError::Api("嵌入 API 未返回向量".into()))
}
