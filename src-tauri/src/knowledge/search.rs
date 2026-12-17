use std::collections::HashMap;

use std::collections::HashSet;

use rusqlite::{params, OptionalExtension};

use crate::error::{AppError, Result};
use crate::knowledge::embed;
use crate::knowledge::excerpt::{citation_key, LiteratureExcerpt};
use crate::knowledge::store::{vector_blob, KnowledgeStore};

const RRF_K: f64 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMode {
    Hybrid,
}

impl SearchMode {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_lowercase().as_str() {
            "" | "hybrid" => Ok(SearchMode::Hybrid),
            other => Err(AppError::Store(format!(
                "不支持的检索模式 {other}（仅支持 hybrid）"
            ))),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SearchFilter {
    pub kinds: Option<Vec<String>>,
    pub session_id: Option<String>,
}

impl SearchFilter {
    fn is_active(&self) -> bool {
        self.kinds
            .as_ref()
            .is_some_and(|list| list.iter().any(|kind| !kind.trim().is_empty()))
            || self
                .session_id
                .as_ref()
                .is_some_and(|value| !value.trim().is_empty())
    }
}

#[derive(Clone, Debug)]
pub struct QueryEmbedding {
    pub model: String,
    pub vector: Vec<f32>,
}

pub async fn embed_query(
    http: &reqwest::Client,
    query: &str,
) -> Result<QueryEmbedding> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::Store("检索词不能为空".into()));
    }
    let cfg = embed::embedding_config()?;
    embed::ensure_embedding_config(&cfg)?;
    let mut vectors = embed::embed_texts(http, &cfg, &[query.to_string()]).await?;
    let vector = vectors
        .pop()
        .ok_or_else(|| AppError::Api("查询嵌入未返回向量".into()))?;
    Ok(QueryEmbedding {
        model: cfg.model_id,
        vector,
    })
}

pub fn search_with_embedding(
    store: &KnowledgeStore,
    query: &str,
    embedding: &QueryEmbedding,
    _mode: SearchMode,
    limit: usize,
    filter: &SearchFilter,
) -> Result<Vec<LiteratureExcerpt>> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::Store("检索词不能为空".into()));
    }
    let limit = limit.clamp(1, 50);

    let (meta_model, meta_dim) = store.embedding_meta()?;
    let (Some(meta_model), Some(meta_dim)) = (meta_model, meta_dim) else {
        return Err(AppError::Store(
            "知识库还没有向量索引：请先导入文献或同步科研文献库".into(),
        ));
    };
    if !store.vec_table_exists()? {
        return Err(AppError::Store(
            "知识库向量表不存在，请执行 knowledge_reindex 重建索引".into(),
        ));
    }
    if meta_model != embedding.model {
        return Err(AppError::Store(format!(
            "知识库向量由 {meta_model} 生成，当前嵌入模型为 {}；请执行 knowledge_reindex 重建索引",
            embedding.model
        )));
    }
    if embedding.vector.len() != meta_dim {
        return Err(AppError::Store(format!(
            "查询向量维度 {} 与知识库索引维度 {meta_dim} 不一致；请执行 knowledge_reindex 重建索引",
            embedding.vector.len()
        )));
    }

    let filter_active = filter.is_active();
    let allowed = if filter_active {
        Some(allowed_chunks(store, filter)?)
    } else {
        None
    };
    let candidate_k = if filter_active {
        (limit * 20).max(200) as i64
    } else {
        (limit * 4).max(20) as i64
    };
    let mut vector_hits = vector_candidates(store, &embedding.vector, candidate_k)?;
    let mut fts_hits = fts_candidates(store, query, candidate_k)?;
    if let Some(allowed) = &allowed {
        vector_hits.retain(|chunk_id| allowed.contains(chunk_id));
        fts_hits.retain(|chunk_id| allowed.contains(chunk_id));
    }

    let mut fused: HashMap<String, (f64, bool, bool)> = HashMap::new();
    for (rank, chunk_id) in vector_hits.iter().enumerate() {
        let entry = fused.entry(chunk_id.clone()).or_insert((0.0, false, false));
        entry.0 += 1.0 / (RRF_K + (rank + 1) as f64);
        entry.1 = true;
    }
    for (rank, chunk_id) in fts_hits.iter().enumerate() {
        let entry = fused.entry(chunk_id.clone()).or_insert((0.0, false, false));
        entry.0 += 1.0 / (RRF_K + (rank + 1) as f64);
        entry.2 = true;
    }

    let mut ranked: Vec<(String, f64, bool, bool)> = fused
        .into_iter()
        .map(|(chunk_id, (score, vec, fts))| (chunk_id, score, vec, fts))
        .collect();
    ranked.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(left.0.cmp(&right.0))
    });
    ranked.truncate(limit);

    let mut out = Vec::new();
    for (chunk_id, score, vec_hit, fts_hit) in ranked {
        let basis = match (fts_hit, vec_hit) {
            (true, true) => "hybrid:fts+vec",
            (true, false) => "fts",
            (false, true) => "vec",
            (false, false) => continue,
        };
        if let Some(excerpt) = load_excerpt(store, &chunk_id, basis, score)? {
            out.push(excerpt);
        }
    }
    Ok(out)
}

fn allowed_chunks(store: &KnowledgeStore, filter: &SearchFilter) -> Result<HashSet<String>> {
    let mut sql = String::from(
        "SELECT c.id FROM chunks c JOIN documents d ON d.id = c.doc_id WHERE 1=1",
    );
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(kinds) = filter.kinds.as_ref() {
        let kinds: Vec<String> = kinds
            .iter()
            .map(|kind| kind.trim())
            .filter(|kind| !kind.is_empty())
            .map(str::to_string)
            .collect();
        if !kinds.is_empty() {
            let holders = vec!["?"; kinds.len()].join(", ");
            sql.push_str(&format!(" AND d.kind IN ({holders})"));
            for kind in kinds {
                values.push(kind.into());
            }
        }
    }
    if let Some(session_id) = filter
        .session_id
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        sql.push_str(" AND d.session_id = ?");
        values.push(session_id.to_string().into());
    }
    let mut stmt = store
        .conn()
        .prepare(&sql)
        .map_err(|e| AppError::Store(format!("读取过滤条件失败: {e}")))?;
    let rows = stmt
        .query_map(
            rusqlite::params_from_iter(values.iter()),
            |row| row.get::<_, String>(0),
        )
        .map_err(|e| AppError::Store(format!("读取过滤条件失败: {e}")))?;
    let mut allowed = HashSet::new();
    for item in rows {
        allowed.insert(item.map_err(|e| AppError::Store(format!("读取过滤条件失败: {e}")))?);
    }
    Ok(allowed)
}

fn vector_candidates(
    store: &KnowledgeStore,
    query_vector: &[f32],
    k: i64,
) -> Result<Vec<String>> {
    let mut stmt = store
        .conn()
        .prepare(
            "SELECT chunk_id, distance FROM vec_chunks
             WHERE embedding MATCH ?1 AND k = ?2
             ORDER BY distance",
        )
        .map_err(|e| AppError::Store(format!("向量检索失败: {e}")))?;
    let rows = stmt
        .query_map(params![vector_blob(query_vector), k], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })
        .map_err(|e| AppError::Store(format!("向量检索失败: {e}")))?;
    let mut hits = Vec::new();
    for item in rows {
        let (chunk_id, _distance) =
            item.map_err(|e| AppError::Store(format!("向量检索失败: {e}")))?;
        hits.push(chunk_id);
    }
    Ok(hits)
}

fn fts_candidates(store: &KnowledgeStore, query: &str, k: i64) -> Result<Vec<String>> {
    let terms: Vec<String> = query
        .split_whitespace()
        .filter(|term| !term.trim().is_empty())
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect();
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let expr = terms.join(" OR ");
    let mut stmt = store
        .conn()
        .prepare(
            "SELECT chunk_id, bm25(chunks_fts) AS score
             FROM chunks_fts
             WHERE chunks_fts MATCH ?1
             ORDER BY score
             LIMIT ?2",
        )
        .map_err(|e| AppError::Store(format!("全文检索失败: {e}")))?;
    let rows = stmt
        .query_map(params![expr, k], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })
        .map_err(|e| AppError::Store(format!("全文检索失败: {e}")))?;
    let mut hits = Vec::new();
    for item in rows {
        let (chunk_id, _score) =
            item.map_err(|e| AppError::Store(format!("全文检索失败: {e}")))?;
        hits.push(chunk_id);
    }
    Ok(hits)
}

fn load_excerpt(
    store: &KnowledgeStore,
    chunk_id: &str,
    basis: &str,
    score: f64,
) -> Result<Option<LiteratureExcerpt>> {
    let row = store
        .conn()
        .query_row(
            "SELECT c.id, c.doc_id, c.section, c.page, c.text, d.title, d.authors, d.year, d.venue, d.doi, d.source, c.para_start, c.para_end
             FROM chunks c JOIN documents d ON d.id = c.doc_id
             WHERE c.id = ?1",
            params![chunk_id],
            |row| {
                let chunk_id: String = row.get(0)?;
                let doc_id: String = row.get(1)?;
                let section: String = row.get(2)?;
                let page: Option<i64> = row.get(3)?;
                let text: String = row.get(4)?;
                let title: String = row.get(5)?;
                let authors: String = row.get(6)?;
                let year: Option<i32> = row.get(7)?;
                let venue: String = row.get(8)?;
                let doi: String = row.get(9)?;
                let source: String = row.get(10)?;
                let para_start: Option<i64> = row.get(11)?;
                let para_end: Option<i64> = row.get(12)?;
                Ok((
                    chunk_id,
                    doc_id,
                    section,
                    page,
                    text,
                    title,
                    authors,
                    year,
                    venue,
                    doi,
                    source,
                    para_start,
                    para_end,
                ))
            },
        )
        .optional()
        .map_err(|e| AppError::Store(format!("读取检索结果失败: {e}")))?;
    let Some((
        chunk_id,
        doc_id,
        section,
        page,
        text,
        title,
        authors,
        year,
        venue,
        doi,
        source,
        para_start,
        para_end,
    )) = row
    else {
        return Ok(None);
    };
    let locator = match (page, para_start, para_end) {
        (Some(page), _, _) => format!("{chunk_id}@p{page}"),
        (None, Some(start), Some(end)) => format!("{chunk_id}@paras{start}-{end}"),
        (None, Some(start), None) => format!("{chunk_id}@para{start}"),
        _ if !section.is_empty() => format!("{chunk_id}@{section}"),
        _ => chunk_id.clone(),
    };
    let citation_key = citation_key(&authors, year, &title, &doc_id);
    Ok(Some(LiteratureExcerpt {
        doc_id,
        title,
        authors,
        year,
        venue,
        doi,
        source,
        chunk_id,
        section,
        page,
        para_start,
        para_end,
        text,
        locator,
        citation_key,
        match_basis: basis.to_string(),
        score,
    }))
}
