use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::error::{AppError, Result};
use crate::knowledge::store::{ChunkRecord, DocumentRecord, KnowledgeStore};

static LATIN_TERM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z][A-Za-z0-9_\-]{2,}").expect("valid regex"));
static GRAPH_MODEL_LOCK: LazyLock<std::sync::Mutex<()>> =
    LazyLock::new(|| std::sync::Mutex::new(()));

const LATIN_STOP: [&str; 76] = [
    "the", "and", "for", "with", "that", "this", "from", "are", "was", "were", "have", "has",
    "had", "not", "but", "can", "into", "using", "based", "results", "result", "paper", "study",
    "also", "their", "there", "these", "those", "which", "when", "where", "while", "been", "than",
    "then", "such", "only", "more", "most", "some", "each", "other", "between", "through", "over",
    "under", "about", "across", "within", "without", "among", "used", "show", "shows", "shown",
    "propose", "proposed", "present", "presents", "table", "figure", "data", "method", "methods",
    "approach", "model", "models", "system", "systems", "problem", "problems", "analysis", "task",
    "tasks", "experiment", "experiments",
];

const CJK_STOP: [&str; 15] = [
    "研究", "方法", "结果", "本文", "我们", "基于", "通过", "使用", "以及", "一个", "一种",
    "可以", "进行", "实验", "分析",
];

const MAX_DOC_CONCEPTS: usize = 12;
const MAX_PAIRS_PER_CHUNK: usize = 3;
pub const GRAPH_MODEL_VERSION: &str = "2";

const CJK_BOUNDARY_STOP: [char; 30] = [
    '的', '了', '和', '与', '在', '是', '为', '对', '中', '及', '而', '并', '或', '将', '把',
    '被', '由', '从', '到', '这', '那', '其', '之', '等', '也', '可', '以', '于', '所', '上',
];

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String,
    pub node_type: String,
    pub name: String,
    pub norm_name: String,
    pub doc_id: Option<String>,
    pub meta_json: String,
    pub degree: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphEdge {
    pub id: String,
    pub src: String,
    pub dst: String,
    pub rel_type: String,
    pub evidence_chunk_id: Option<String>,
    pub evidence_text: Option<String>,
    pub weight: f64,
    pub source: String,
    pub meta_json: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphView {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

fn short_hash(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hasher
        .finalize()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn norm_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn node_id(node_type: &str, norm: &str) -> String {
    format!("n:{node_type}:{}", short_hash(&format!("{node_type}|{norm}")))
}

fn edge_id(src: &str, dst: &str, rel: &str, doc_id: &str) -> String {
    format!("e:{}", short_hash(&format!("{src}|{dst}|{rel}|{doc_id}")))
}

fn upsert_node(
    store: &KnowledgeStore,
    node_type: &str,
    name: &str,
    norm: &str,
    doc_id: Option<&str>,
    meta: serde_json::Value,
) -> Result<String> {
    let id = node_id(node_type, norm);
    store
        .conn()
        .execute(
            "INSERT INTO graph_nodes(id, type, name, norm_name, doc_id, meta_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
               name = CASE WHEN excluded.name != '' THEN excluded.name ELSE graph_nodes.name END",
            params![id, node_type, name, norm, doc_id, meta.to_string()],
        )
        .map_err(|e| AppError::Store(format!("写入图谱节点失败: {e}")))?;
    Ok(id)
}

fn insert_edge(
    store: &KnowledgeStore,
    src: &str,
    dst: &str,
    rel: &str,
    evidence: Option<&str>,
    weight: f64,
    source: &str,
    doc_id: &str,
) -> Result<()> {
    let id = edge_id(src, dst, rel, doc_id);
    store
        .conn()
        .execute(
            "INSERT INTO graph_edges(id, src, dst, rel_type, evidence_chunk_id, weight, source, meta_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
               weight = graph_edges.weight + excluded.weight,
               evidence_chunk_id = COALESCE(graph_edges.evidence_chunk_id, excluded.evidence_chunk_id)",
            params![
                id,
                src,
                dst,
                rel,
                evidence,
                weight,
                source,
                json!({"doc_id": doc_id}).to_string()
            ],
        )
        .map_err(|e| AppError::Store(format!("写入图谱边失败: {e}")))?;
    Ok(())
}

pub fn extract_graph_for_document(
    store: &mut KnowledgeStore,
    doc: &DocumentRecord,
    chunks: &[ChunkRecord],
) -> Result<()> {
    store
        .conn()
        .execute(
            "DELETE FROM graph_edges WHERE json_extract(meta_json, '$.doc_id') = ?1",
            params![doc.id],
        )
        .map_err(|e| AppError::Store(format!("清理旧图谱边失败: {e}")))?;

    let paper_norm = norm_name(&doc.title);
    let paper_title = if doc.title.trim().is_empty() {
        doc.id.clone()
    } else {
        doc.title.clone()
    };
    let paper_id = upsert_node(
        store,
        "paper",
        &paper_title,
        &paper_norm,
        Some(&doc.id),
        json!({"year": doc.year, "venue": doc.venue, "doi": doc.doi}),
    )?;

    for author in doc
        .authors
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let norm = norm_name(author);
        if norm.is_empty() {
            continue;
        }
        let author_id = upsert_node(store, "author", author, &norm, None, json!({}))?;
        insert_edge(store, &paper_id, &author_id, "authored_by", None, 1.0, "rule", &doc.id)?;
    }

    if !doc.venue.trim().is_empty() {
        let norm = norm_name(&doc.venue);
        let venue_id = upsert_node(store, "venue", doc.venue.trim(), &norm, None, json!({}))?;
        insert_edge(store, &paper_id, &venue_id, "published_in", None, 1.0, "rule", &doc.id)?;
    }

    let mut term_chunks: HashMap<String, (String, HashSet<usize>)> = HashMap::new();
    let mut chunk_lower: Vec<String> = Vec::with_capacity(chunks.len());
    for (chunk_index, chunk) in chunks.iter().enumerate() {
        chunk_lower.push(chunk.text.to_lowercase());
        for term in extract_terms(&chunk.text) {
            let norm = norm_name(&term);
            if norm.is_empty() {
                continue;
            }
            term_chunks
                .entry(norm)
                .or_insert_with(|| (term, HashSet::new()))
                .1
                .insert(chunk_index);
        }
    }
    let mut ranked: Vec<(String, String, HashSet<usize>)> = term_chunks
        .into_iter()
        .map(|(norm, (name, covered))| (norm, name, covered))
        .collect();
    ranked.sort_by(|left, right| {
        let left_score = left.2.len() * 1000 + left.0.chars().count().pow(2);
        let right_score = right.2.len() * 1000 + right.0.chars().count().pow(2);
        right_score.cmp(&left_score).then_with(|| left.0.cmp(&right.0))
    });
    let mut selected: Vec<(String, String, HashSet<usize>)> = Vec::new();
    for candidate in ranked {
        if selected
            .iter()
            .any(|existing| existing.0.contains(&candidate.0) || candidate.0.contains(&existing.0))
        {
            continue;
        }
        selected.push(candidate);
        if selected.len() >= MAX_DOC_CONCEPTS {
            break;
        }
    }

    let mut concept_nodes: Vec<(String, String)> = Vec::new();
    for (norm, name, covered) in &selected {
        let concept_id = upsert_node(store, "concept", name, norm, None, json!({}))?;
        let evidence = covered
            .iter()
            .min()
            .and_then(|index| chunks.get(*index).map(|chunk| chunk.id.as_str()));
        insert_edge(
            store,
            &paper_id,
            &concept_id,
            "mentions",
            evidence,
            1.0,
            "rule",
            &doc.id,
        )?;
        concept_nodes.push((norm.clone(), concept_id));
    }

    let mut paired: HashSet<(String, String)> = HashSet::new();
    for (chunk_index, chunk) in chunks.iter().enumerate() {
        let haystack = &chunk_lower[chunk_index];
        let present: Vec<&str> = concept_nodes
            .iter()
            .filter(|(norm, _)| haystack.contains(norm))
            .map(|(_, id)| id.as_str())
            .collect();
        let mut pairs = 0usize;
        'outer: for left in 0..present.len() {
            for right in (left + 1)..present.len() {
                if pairs >= MAX_PAIRS_PER_CHUNK {
                    break 'outer;
                }
                let key = if present[left] < present[right] {
                    (present[left].to_string(), present[right].to_string())
                } else {
                    (present[right].to_string(), present[left].to_string())
                };
                if !paired.insert(key) {
                    continue;
                }
                insert_edge(
                    store,
                    present[left],
                    present[right],
                    "cooccurs",
                    Some(&chunk.id),
                    0.5,
                    "rule",
                    &doc.id,
                )?;
                pairs += 1;
            }
        }
    }
    Ok(())
}

pub fn extract_terms(text: &str) -> Vec<String> {
    let mut raw: Vec<String> = Vec::new();
    for found in LATIN_TERM.find_iter(text) {
        let word = found.as_str().to_lowercase();
        if word.len() < 3
            || LATIN_STOP.contains(&word.as_str())
            || word.chars().all(|ch| ch.is_ascii_digit())
        {
            continue;
        }
        raw.push(word);
    }
    let mut run = String::new();
    for ch in text.chars() {
        if is_cjk(ch) {
            run.push(ch);
        } else if !run.is_empty() {
            push_cjk_run(&mut raw, &run);
            run.clear();
        }
    }
    if !run.is_empty() {
        push_cjk_run(&mut raw, &run);
    }

    let mut unique: Vec<String> = Vec::new();
    for term in raw {
        let lowered = term.to_lowercase();
        if CJK_STOP.contains(&lowered.as_str()) {
            continue;
        }
        if unique.iter().any(|existing| existing.to_lowercase() == lowered) {
            continue;
        }
        unique.push(term);
    }
    unique
}

fn push_cjk_run(raw: &mut Vec<String>, run: &str) {
    let chars: Vec<char> = run.chars().collect();
    if chars.len() < 2 {
        return;
    }
    if chars.len() <= 8 {
        if !CJK_STOP.contains(&run) {
            raw.push(run.to_string());
        }
        return;
    }
    for size in [3usize, 4, 5] {
        if chars.len() < size {
            continue;
        }
        for start in 0..=(chars.len() - size) {
            let term: String = chars[start..start + size].iter().collect();
            if CJK_STOP.contains(&term.as_str()) {
                continue;
            }
            let first = term.chars().next().unwrap_or_default();
            let last = term.chars().last().unwrap_or_default();
            if CJK_BOUNDARY_STOP.contains(&first) || CJK_BOUNDARY_STOP.contains(&last) {
                continue;
            }
            raw.push(term);
        }
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

pub fn ensure_graph_model(store: &mut KnowledgeStore) -> Result<()> {
    let _guard = GRAPH_MODEL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if store.get_meta("graph_model_version")?.as_deref() == Some(GRAPH_MODEL_VERSION) {
        return Ok(());
    }
    store
        .conn()
        .execute("DELETE FROM graph_edges", [])
        .map_err(|e| AppError::Store(format!("清理旧图谱边失败: {e}")))?;
    store
        .conn()
        .execute("DELETE FROM graph_nodes", [])
        .map_err(|e| AppError::Store(format!("清理旧图谱节点失败: {e}")))?;
    let docs = store.list_documents_filtered(None, None)?;
    let doc_count = docs.len();
    for doc in docs {
        let chunks = store.doc_chunks(&doc.id)?;
        if chunks.is_empty() {
            continue;
        }
        extract_graph_for_document(store, &doc, &chunks)?;
    }
    store.set_meta("graph_model_version", GRAPH_MODEL_VERSION)?;
    crate::diag::log(
        "research",
        &format!("知识图谱模型升级到 v{GRAPH_MODEL_VERSION}，已重建 {doc_count} 篇文档的图谱"),
    );
    Ok(())
}

pub fn subgraph(
    store: &KnowledgeStore,
    center: Option<&str>,
    depth: usize,
    types: Option<&[String]>,
    limit: usize,
    session_id: Option<&str>,
) -> Result<GraphView> {
    let depth = depth.clamp(1, 3);
    let limit = limit.clamp(1, 500);
    let session = session_id.map(str::trim).filter(|value| !value.is_empty());
    if let Some(session) = session {
        let documents: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM documents WHERE session_id = ?1",
                params![session],
                |row| row.get(0),
            )
            .map_err(|e| AppError::Store(format!("统计会话文献失败: {e}")))?;
        if documents == 0 {
            return Ok(GraphView { nodes: Vec::new(), edges: Vec::new() });
        }
    }
    let allowed_edges: Option<HashSet<&str>> =
        types.map(|list| list.iter().map(|value| value.as_str()).collect());

    let mut visited: HashSet<String> = HashSet::new();
    let mut order: Vec<String> = Vec::new();
    let mut frontier: Vec<String> = Vec::new();

    if let Some(center) = center.map(str::trim).filter(|value| !value.is_empty()) {
        let norm = norm_name(center);
        let found: Option<String> = store
            .conn()
            .query_row(
                "SELECT id FROM graph_nodes
                 WHERE id = ?1 OR norm_name = ?2 OR lower(name) = lower(?1)
                    OR (type = 'paper' AND json_extract(meta_json, '$.doc_id') = ?1)
                 LIMIT 1",
                params![center, norm],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| AppError::Store(format!("查找中心节点失败: {e}")))?;
        let Some(id) = found else {
            return Err(AppError::Store(format!("图谱中没有找到节点：{center}")));
        };
        visited.insert(id.clone());
        order.push(id.clone());
        frontier.push(id);
    } else {
        let seeds: Vec<String> = if let Some(session) = session {
            let mut stmt = store
                .conn()
                .prepare(
                    "WITH docs AS (SELECT id FROM documents WHERE session_id = ?1),
                          scoped_edges AS (
                            SELECT id, src, dst FROM graph_edges
                            WHERE json_extract(meta_json, '$.doc_id') IN (SELECT id FROM docs)
                          )
                     SELECT n.id, COUNT(e.id) AS degree
                     FROM graph_nodes n
                     LEFT JOIN scoped_edges e ON e.src = n.id OR e.dst = n.id
                     WHERE n.doc_id IN (SELECT id FROM docs)
                        OR EXISTS (SELECT 1 FROM scoped_edges se WHERE se.src = n.id OR se.dst = n.id)
                     GROUP BY n.id
                     ORDER BY (n.type = 'paper') DESC, degree DESC, n.id
                     LIMIT 24",
                )
                .map_err(|e| AppError::Store(format!("读取图谱种子节点失败: {e}")))?;
            let rows = stmt
                .query_map(params![session], |row| row.get::<_, String>(0))
                .map_err(|e| AppError::Store(format!("读取图谱种子节点失败: {e}")))?;
            rows.filter_map(|item| item.ok()).collect()
        } else {
            let mut stmt = store
                .conn()
                .prepare(
                    "SELECT n.id, COUNT(e.id) AS degree
                     FROM graph_nodes n
                     LEFT JOIN graph_edges e ON e.src = n.id OR e.dst = n.id
                     GROUP BY n.id
                     ORDER BY (n.type = 'paper') DESC, degree DESC, n.id
                     LIMIT 24",
                )
                .map_err(|e| AppError::Store(format!("读取图谱种子节点失败: {e}")))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| AppError::Store(format!("读取图谱种子节点失败: {e}")))?;
            rows.filter_map(|item| item.ok()).collect()
        };
        for id in seeds {
            if visited.insert(id.clone()) {
                order.push(id.clone());
                frontier.push(id);
            }
            if order.len() >= limit.min(24) {
                break;
            }
        }
    }

    let mut edge_map: HashMap<String, GraphEdge> = HashMap::new();
    for _ in 0..depth {
        if frontier.is_empty() || order.len() >= limit {
            break;
        }
        let mut next: Vec<String> = Vec::new();
        for node_id in &frontier {
            let rows: Vec<(String, String, String, String, Option<String>, f64, String, String)> =
                if let Some(session) = session {
                    let mut stmt = store
                        .conn()
                        .prepare(
                            "WITH docs AS (SELECT id FROM documents WHERE session_id = ?2)
                             SELECT e.id, e.src, e.dst, e.rel_type, e.evidence_chunk_id, e.weight, e.source, e.meta_json
                             FROM graph_edges e
                             WHERE (e.src = ?1 OR e.dst = ?1)
                               AND json_extract(e.meta_json, '$.doc_id') IN (SELECT id FROM docs)",
                        )
                        .map_err(|e| AppError::Store(format!("读取图谱边失败: {e}")))?;
                    let mapped = stmt
                        .query_map(params![node_id, session], |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, Option<String>>(4)?,
                                row.get::<_, f64>(5)?,
                                row.get::<_, String>(6)?,
                                row.get::<_, String>(7)?,
                            ))
                        })
                        .map_err(|e| AppError::Store(format!("读取图谱边失败: {e}")))?;
                    mapped
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(|e| AppError::Store(format!("读取图谱边失败: {e}")))?
                } else {
                    let mut stmt = store
                        .conn()
                        .prepare(
                            "SELECT id, src, dst, rel_type, evidence_chunk_id, weight, source, meta_json
                             FROM graph_edges WHERE src = ?1 OR dst = ?1",
                        )
                        .map_err(|e| AppError::Store(format!("读取图谱边失败: {e}")))?;
                    let mapped = stmt
                        .query_map(params![node_id], |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, Option<String>>(4)?,
                                row.get::<_, f64>(5)?,
                                row.get::<_, String>(6)?,
                                row.get::<_, String>(7)?,
                            ))
                        })
                        .map_err(|e| AppError::Store(format!("读取图谱边失败: {e}")))?;
                    mapped
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(|e| AppError::Store(format!("读取图谱边失败: {e}")))?
                };
            for (id, src, dst, rel_type, evidence_chunk_id, weight, source, meta_json) in rows {
                if let Some(allowed) = &allowed_edges {
                    if !allowed.contains(rel_type.as_str()) {
                        continue;
                    }
                }
                let other = if src == *node_id { &dst } else { &src };
                if !visited.contains(other) {
                    if order.len() >= limit {
                        continue;
                    }
                    visited.insert(other.clone());
                    order.push(other.clone());
                    next.push(other.clone());
                }
                edge_map.entry(id.clone()).or_insert(GraphEdge {
                    id,
                    src,
                    dst,
                    rel_type,
                    evidence_chunk_id,
                    evidence_text: None,
                    weight,
                    source,
                    meta_json,
                });
            }
        }
        frontier = next;
    }

    let mut nodes = Vec::new();
    for node_id in &order {
        if let Some(mut node) = load_node(store, node_id)? {
            node.degree = if let Some(session) = session {
                store
                    .conn()
                    .query_row(
                        "SELECT COUNT(*) FROM graph_edges
                         WHERE (src = ?1 OR dst = ?1)
                           AND json_extract(meta_json, '$.doc_id') IN (SELECT id FROM documents WHERE session_id = ?2)",
                        params![node_id, session],
                        |row| row.get::<_, i64>(0),
                    )
                    .map(|value| value as usize)
                    .unwrap_or(0)
            } else {
                store
                    .conn()
                    .query_row(
                        "SELECT COUNT(*) FROM graph_edges WHERE src = ?1 OR dst = ?1",
                        params![node_id],
                        |row| row.get::<_, i64>(0),
                    )
                    .map(|value| value as usize)
                    .unwrap_or(0)
            };
            nodes.push(node);
        }
    }
    let mut merged: HashMap<(String, String, String), GraphEdge> = HashMap::new();
    for edge in edge_map.into_values() {
        if !visited.contains(&edge.src) || !visited.contains(&edge.dst) {
            continue;
        }
        let key = if edge.rel_type == "cooccurs" && edge.src > edge.dst {
            (edge.dst.clone(), edge.src.clone(), edge.rel_type.clone())
        } else {
            (edge.src.clone(), edge.dst.clone(), edge.rel_type.clone())
        };
        if let Some(existing) = merged.get_mut(&key) {
            existing.weight += edge.weight;
            if existing.evidence_chunk_id.is_none() {
                existing.evidence_chunk_id = edge.evidence_chunk_id;
            }
        } else {
            merged.insert(key, edge);
        }
    }
    let mut edges: Vec<GraphEdge> = merged.into_values().collect();
    edges.sort_by(|left, right| left.id.cmp(&right.id));
    for edge in edges.iter_mut() {
        if let Some(chunk_id) = &edge.evidence_chunk_id {
            edge.evidence_text = load_evidence(store, chunk_id)?;
        }
    }
    Ok(GraphView { nodes, edges })
}

fn load_node(store: &KnowledgeStore, node_id: &str) -> Result<Option<GraphNode>> {
    store
        .conn()
        .query_row(
            "SELECT id, type, name, norm_name, doc_id, meta_json FROM graph_nodes WHERE id = ?1",
            params![node_id],
            |row| {
                Ok(GraphNode {
                    id: row.get(0)?,
                    node_type: row.get(1)?,
                    name: row.get(2)?,
                    norm_name: row.get(3)?,
                    doc_id: row.get(4)?,
                    meta_json: row.get(5)?,
                    degree: 0,
                })
            },
        )
        .optional()
        .map_err(|e| AppError::Store(format!("读取图谱节点失败: {e}")))
}

fn load_evidence(store: &KnowledgeStore, chunk_id: &str) -> Result<Option<String>> {
    let text: Option<String> = store
        .conn()
        .query_row(
            "SELECT text FROM chunks WHERE id = ?1",
            params![chunk_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| AppError::Store(format!("读取证据文本失败: {e}")))?;
    Ok(text.map(|value| value.chars().take(240).collect()))
}

pub fn ensure_document_graph_cleanup(store: &KnowledgeStore, doc_id: &str) -> Result<()> {
    if store
        .conn()
        .execute(
            "DELETE FROM graph_edges WHERE json_extract(meta_json, '$.doc_id') = ?1",
            params![doc_id],
        )
        .is_err()
    {
        return Err(AppError::Store("清理旧图谱边失败".into()));
    }
    Ok(())
}
