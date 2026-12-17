use std::collections::HashMap;
use std::ffi::c_char;
use std::os::raw::{c_int, c_void};
use std::path::Path;
use std::sync::Once;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

static VEC_INIT: Once = Once::new();

unsafe extern "C" {
    fn sqlite3_vec_init(
        db: *mut rusqlite::ffi::sqlite3,
        pz_err_msg: *mut *mut c_char,
        p_api: *const c_void,
    ) -> c_int;
}

fn register_vec_extension() {
    VEC_INIT.call_once(|| unsafe {
        rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute::<
            *const (),
            unsafe extern "C" fn(
                *mut rusqlite::ffi::sqlite3,
                *mut *mut c_char,
                *const rusqlite::ffi::sqlite3_api_routines,
            ) -> c_int,
        >(sqlite3_vec_init as *const ())));
    });
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRecord {
    pub id: String,
    pub title: String,
    pub authors: String,
    pub year: Option<i32>,
    pub venue: String,
    pub doi: String,
    pub source: String,
    pub content_hash: String,
    pub status: String,
    pub meta_json: String,
    pub kind: String,
    pub scope: String,
    pub session_id: String,
    pub paper_sig: String,
    pub source_url: String,
    pub original_path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkRecord {
    pub id: String,
    pub doc_id: String,
    pub ord: i64,
    pub section: String,
    pub page: Option<i64>,
    pub text: String,
    pub tokens: i64,
    pub para_start: Option<i64>,
    pub para_end: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KindCount {
    pub kind: String,
    pub documents: i64,
    pub chunks: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeStatus {
    pub documents: i64,
    pub chunks: i64,
    pub graph_nodes: i64,
    pub graph_edges: i64,
    pub embed_model: Option<String>,
    pub configured_embed_model: Option<String>,
    pub embed_dim: Option<usize>,
    pub vector_chunks: i64,
    pub pending_vectors: i64,
    pub vectors_ready: bool,
    pub by_kind: Vec<KindCount>,
}

const DOC_COLUMNS: &str = "id, title, authors, year, venue, doi, source, content_hash, status, meta_json, kind, scope, session_id, paper_sig, source_url, original_path";
const CHUNK_COLUMNS: &str = "id, doc_id, ord, section, page, text, tokens, para_start, para_end";

fn map_document(row: &rusqlite::Row<'_>) -> rusqlite::Result<DocumentRecord> {
    Ok(DocumentRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        authors: row.get(2)?,
        year: row.get(3)?,
        venue: row.get(4)?,
        doi: row.get(5)?,
        source: row.get(6)?,
        content_hash: row.get(7)?,
        status: row.get(8)?,
        meta_json: row.get(9)?,
        kind: row.get(10)?,
        scope: row.get(11)?,
        session_id: row.get(12)?,
        paper_sig: row.get(13)?,
        source_url: row.get(14)?,
        original_path: row.get(15)?,
    })
}

fn map_chunk(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChunkRecord> {
    Ok(ChunkRecord {
        id: row.get(0)?,
        doc_id: row.get(1)?,
        ord: row.get(2)?,
        section: row.get(3)?,
        page: row.get(4)?,
        text: row.get(5)?,
        tokens: row.get(6)?,
        para_start: row.get(7)?,
        para_end: row.get(8)?,
    })
}

pub struct KnowledgeStore {
    conn: Connection,
}

impl KnowledgeStore {
    pub fn open(path: &Path) -> Result<Self> {
        register_vec_extension();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Io(format!("创建知识库目录失败: {e}")))?;
        }
        let conn = Connection::open(path)
            .map_err(|e| AppError::Store(format!("打开知识库失败: {e}")))?;
        let store = Self::from_conn(conn)?;
        let _: String = store
            .conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(|e| AppError::Store(format!("设置 WAL 模式失败: {e}")))?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        register_vec_extension();
        let conn = Connection::open_in_memory()
            .map_err(|e| AppError::Store(format!("创建内存知识库失败: {e}")))?;
        Self::from_conn(conn)
    }

    fn from_conn(conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| AppError::Store(format!("设置数据库超时失败: {e}")))?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS documents (
               id TEXT PRIMARY KEY,
               title TEXT NOT NULL DEFAULT '',
               authors TEXT NOT NULL DEFAULT '',
               year INTEGER,
               venue TEXT NOT NULL DEFAULT '',
               doi TEXT NOT NULL DEFAULT '',
               source TEXT NOT NULL DEFAULT '',
               content_hash TEXT NOT NULL DEFAULT '',
               status TEXT NOT NULL DEFAULT 'pending',
               meta_json TEXT NOT NULL DEFAULT '{}',
               kind TEXT NOT NULL DEFAULT 'local_import',
               scope TEXT NOT NULL DEFAULT 'global',
               session_id TEXT NOT NULL DEFAULT '',
               paper_sig TEXT NOT NULL DEFAULT '',
               source_url TEXT NOT NULL DEFAULT '',
               original_path TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS chunks (
               id TEXT PRIMARY KEY,
               doc_id TEXT NOT NULL,
               ord INTEGER NOT NULL,
               section TEXT NOT NULL DEFAULT '',
               page INTEGER,
               text TEXT NOT NULL,
               tokens INTEGER NOT NULL DEFAULT 0,
               para_start INTEGER,
               para_end INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_chunks_doc ON chunks(doc_id);
             CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
               chunk_id,
               title,
               text,
               tokenize='unicode61'
             );
             CREATE TABLE IF NOT EXISTS graph_nodes (
               id TEXT PRIMARY KEY,
               type TEXT NOT NULL,
               name TEXT NOT NULL,
               norm_name TEXT NOT NULL,
               doc_id TEXT,
               meta_json TEXT NOT NULL DEFAULT '{}'
             );
             CREATE TABLE IF NOT EXISTS graph_edges (
               id TEXT PRIMARY KEY,
               src TEXT NOT NULL,
               dst TEXT NOT NULL,
               rel_type TEXT NOT NULL,
               evidence_chunk_id TEXT,
               weight REAL NOT NULL DEFAULT 1.0,
               source TEXT NOT NULL DEFAULT 'rule',
               meta_json TEXT NOT NULL DEFAULT '{}'
             );
             CREATE INDEX IF NOT EXISTS idx_graph_edges_src ON graph_edges(src);
             CREATE INDEX IF NOT EXISTS idx_graph_edges_dst ON graph_edges(dst);
             CREATE TABLE IF NOT EXISTS meta (
               key TEXT PRIMARY KEY,
               value TEXT NOT NULL
             );",
        )
        .map_err(|e| AppError::Store(format!("初始化知识库表结构失败: {e}")))?;
        ensure_column(&conn, "documents", "kind", "TEXT NOT NULL DEFAULT 'local_import'")?;
        ensure_column(&conn, "documents", "scope", "TEXT NOT NULL DEFAULT 'global'")?;
        ensure_column(&conn, "documents", "session_id", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "documents", "paper_sig", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "documents", "source_url", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "documents", "original_path", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "chunks", "para_start", "INTEGER")?;
        ensure_column(&conn, "chunks", "para_end", "INTEGER")?;
        Ok(Self { conn })
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| AppError::Store(format!("读取知识库元数据失败: {e}")))
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO meta(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|e| AppError::Store(format!("写入知识库元数据失败: {e}")))?;
        Ok(())
    }

    pub fn embedding_meta(&self) -> Result<(Option<String>, Option<usize>)> {
        let model = self.get_meta("embed_model")?;
        let dim = self
            .get_meta("embed_dim")?
            .and_then(|value| value.parse::<usize>().ok());
        Ok((model, dim))
    }

    pub fn vec_table_exists(&self) -> Result<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'vec_chunks'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| AppError::Store(format!("检查向量表失败: {e}")))?;
        Ok(found.is_some())
    }

    fn create_vec_table(&self, dim: usize) -> Result<()> {
        if dim == 0 {
            return Err(AppError::Store("向量维度不能为 0".into()));
        }
        self.conn
            .execute_batch(&format!(
                "DROP TABLE IF EXISTS vec_chunks;
                 CREATE VIRTUAL TABLE vec_chunks USING vec0(embedding float[{dim}], chunk_id TEXT);"
            ))
            .map_err(|e| AppError::Store(format!("创建向量表失败: {e}")))?;
        Ok(())
    }

    pub fn check_or_init_embedding(&mut self, model: &str, dim: usize) -> Result<()> {
        let (meta_model, meta_dim) = self.embedding_meta()?;
        match (meta_model, meta_dim) {
            (None, None) => {
                self.create_vec_table(dim)?;
                self.set_meta("embed_model", model)?;
                self.set_meta("embed_dim", &dim.to_string())?;
                Ok(())
            }
            (Some(meta_model), Some(meta_dim)) if meta_model == model && meta_dim == dim => {
                if !self.vec_table_exists()? {
                    self.create_vec_table(dim)?;
                }
                Ok(())
            }
            (Some(meta_model), Some(meta_dim)) => Err(AppError::Store(format!(
                "知识库向量由 {meta_model}（{meta_dim} 维）生成，当前嵌入模型为 {model}（{dim} 维）；请先执行 knowledge_reindex 重建索引"
            ))),
            _ => Err(AppError::Store(
                "知识库向量元数据不完整，请执行 knowledge_reindex 重建索引".into(),
            )),
        }
    }

    pub fn reset_index_for_model(&mut self, model: &str, dim: usize) -> Result<()> {
        self.create_vec_table(dim)?;
        self.set_meta("embed_model", model)?;
        self.set_meta("embed_dim", &dim.to_string())?;
        Ok(())
    }

    pub fn document(&self, id: &str) -> Result<Option<DocumentRecord>> {
        self.conn
            .query_row(
                &format!("SELECT {DOC_COLUMNS} FROM documents WHERE id = ?1"),
                params![id],
                map_document,
            )
            .optional()
            .map_err(|e| AppError::Store(format!("读取文献失败: {e}")))
    }

    pub fn upsert_document_chunks(
        &mut self,
        doc: &DocumentRecord,
        chunks: &[ChunkRecord],
        vectors: Option<&[Vec<f32>]>,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| AppError::Store(format!("开启事务失败: {e}")))?;
        {
            let mut old = tx
                .prepare("SELECT rowid, id FROM chunks WHERE doc_id = ?1")
                .map_err(|e| AppError::Store(format!("查询旧文本块失败: {e}")))?;
            let rows: Vec<(i64, String)> = old
                .query_map(params![doc.id], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|e| AppError::Store(format!("查询旧文本块失败: {e}")))?
                .collect::<std::result::Result<_, _>>()
                .map_err(|e| AppError::Store(format!("查询旧文本块失败: {e}")))?;
            drop(old);
            for (rowid, chunk_id) in rows {
                tx.execute("DELETE FROM vec_chunks WHERE rowid = ?1", params![rowid])
                    .map_err(|e| {
                        AppError::Store(format!(
                            "删除旧向量失败（{e}）；请执行 knowledge_reindex 重建索引"
                        ))
                    })?;
                tx.execute("DELETE FROM chunks_fts WHERE chunk_id = ?1", params![chunk_id])
                    .map_err(|e| AppError::Store(format!("删除旧全文索引失败: {e}")))?;
                tx.execute("DELETE FROM chunks WHERE id = ?1", params![chunk_id])
                    .map_err(|e| AppError::Store(format!("删除旧文本块失败: {e}")))?;
            }
            tx.execute(
                "INSERT INTO documents(id, title, authors, year, venue, doi, source, content_hash, status, meta_json, kind, scope, session_id, paper_sig, source_url, original_path)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT(id) DO UPDATE SET
                   title = excluded.title,
                   authors = excluded.authors,
                   year = excluded.year,
                   venue = excluded.venue,
                   doi = excluded.doi,
                   source = excluded.source,
                   content_hash = excluded.content_hash,
                   status = excluded.status,
                   meta_json = excluded.meta_json,
                   kind = excluded.kind,
                   scope = excluded.scope,
                   session_id = excluded.session_id,
                   paper_sig = excluded.paper_sig,
                   source_url = excluded.source_url,
                   original_path = excluded.original_path",
                params![
                    doc.id,
                    doc.title,
                    doc.authors,
                    doc.year,
                    doc.venue,
                    doc.doi,
                    doc.source,
                    doc.content_hash,
                    doc.status,
                    doc.meta_json,
                    doc.kind,
                    doc.scope,
                    doc.session_id,
                    doc.paper_sig,
                    doc.source_url,
                    doc.original_path,
                ],
            )
            .map_err(|e| AppError::Store(format!("写入文献失败: {e}")))?;
            for (index, chunk) in chunks.iter().enumerate() {
                tx.execute(
                    "INSERT INTO chunks(id, doc_id, ord, section, page, text, tokens, para_start, para_end)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        chunk.id,
                        chunk.doc_id,
                        chunk.ord,
                        chunk.section,
                        chunk.page,
                        chunk.text,
                        chunk.tokens,
                        chunk.para_start,
                        chunk.para_end,
                    ],
                )
                .map_err(|e| AppError::Store(format!("写入文本块失败: {e}")))?;
                let rowid = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO chunks_fts(chunk_id, title, text) VALUES (?1, ?2, ?3)",
                    params![chunk.id, doc.title, chunk.text],
                )
                .map_err(|e| AppError::Store(format!("写入全文索引失败: {e}")))?;
                if let Some(vectors) = vectors {
                    let vector = vectors.get(index).ok_or_else(|| {
                        AppError::Store("向量数量与文本块数量不一致".into())
                    })?;
                    tx.execute(
                        "INSERT INTO vec_chunks(rowid, embedding, chunk_id) VALUES (?1, ?2, ?3)",
                        params![rowid, vector_blob(vector), chunk.id],
                    )
                    .map_err(|e| AppError::Store(format!("写入向量失败: {e}")))?;
                }
            }
        }
        tx.commit()
            .map_err(|e| AppError::Store(format!("提交事务失败: {e}")))?;
        Ok(())
    }

    pub fn chunks_missing_vectors(&self) -> Result<Vec<(i64, String, String)>> {
        let mut existing = std::collections::HashSet::new();
        if self.vec_table_exists()? {
            let mut stmt = self
                .conn
                .prepare("SELECT chunk_id FROM vec_chunks")
                .map_err(|e| AppError::Store(format!("查询已有向量失败: {e}")))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| AppError::Store(format!("查询已有向量失败: {e}")))?;
            for item in rows {
                existing.insert(item.map_err(|e| AppError::Store(format!("查询已有向量失败: {e}")))?);
            }
        }
        let mut stmt = self
            .conn
            .prepare("SELECT rowid, id, text FROM chunks ORDER BY doc_id, ord")
            .map_err(|e| AppError::Store(format!("查询缺失向量文本块失败: {e}")))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| AppError::Store(format!("查询缺失向量文本块失败: {e}")))?;
        let mut missing = Vec::new();
        for item in rows {
            let (rowid, id, text) =
                item.map_err(|e| AppError::Store(format!("查询缺失向量文本块失败: {e}")))?;
            if !existing.contains(&id) {
                missing.push((rowid, id, text));
            }
        }
        Ok(missing)
    }

    pub fn insert_vectors(&mut self, rows: &[(i64, String, Vec<f32>)]) -> Result<()> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| AppError::Store(format!("开启事务失败: {e}")))?;
        for (rowid, chunk_id, vector) in rows {
            tx.execute("DELETE FROM vec_chunks WHERE rowid = ?1", params![rowid])
                .map_err(|e| AppError::Store(format!("替换旧向量失败: {e}")))?;
            tx.execute(
                "INSERT INTO vec_chunks(rowid, embedding, chunk_id) VALUES (?1, ?2, ?3)",
                params![rowid, vector_blob(vector), chunk_id],
            )
            .map_err(|e| AppError::Store(format!("写入向量失败: {e}")))?;
        }
        tx.commit()
            .map_err(|e| AppError::Store(format!("提交事务失败: {e}")))?;
        Ok(())
    }

    pub fn all_chunks(&self) -> Result<Vec<(ChunkRecord, String)>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT c.id, c.doc_id, c.ord, c.section, c.page, c.text, c.tokens, c.para_start, c.para_end, d.title
                 FROM chunks c JOIN documents d ON d.id = c.doc_id
                 ORDER BY c.doc_id, c.ord",
            )
            .map_err(|e| AppError::Store(format!("读取文本块失败: {e}")))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((map_chunk(row)?, row.get::<_, String>(9)?))
            })
            .map_err(|e| AppError::Store(format!("读取文本块失败: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| AppError::Store(format!("读取文本块失败: {e}")))
    }

    pub fn replace_all_vectors(&mut self, vectors: &HashMap<String, Vec<f32>>) -> Result<()> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| AppError::Store(format!("开启事务失败: {e}")))?;
        tx.execute("DELETE FROM vec_chunks", [])
            .map_err(|e| AppError::Store(format!("清空旧向量失败: {e}")))?;
        let rows: Vec<(i64, String)> = {
            let mut all = tx
                .prepare("SELECT rowid, id FROM chunks")
                .map_err(|e| AppError::Store(format!("查询文本块失败: {e}")))?;
            let list = all
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|e| AppError::Store(format!("查询文本块失败: {e}")))?;
            let mut rows = Vec::new();
            for item in list {
                rows.push(item.map_err(|e| AppError::Store(format!("查询文本块失败: {e}")))?);
            }
            rows
        };
        for (rowid, chunk_id) in rows {
            let Some(vector) = vectors.get(&chunk_id) else {
                return Err(AppError::Store(format!(
                    "重建索引时缺少文本块 {chunk_id} 的向量"
                )));
            };
            tx.execute(
                "INSERT INTO vec_chunks(rowid, embedding, chunk_id) VALUES (?1, ?2, ?3)",
                params![rowid, vector_blob(vector), chunk_id],
            )
            .map_err(|e| AppError::Store(format!("写入向量失败: {e}")))?;
        }
        tx.commit()
            .map_err(|e| AppError::Store(format!("提交事务失败: {e}")))?;
        Ok(())
    }

    pub fn list_documents(&self) -> Result<Vec<DocumentRecord>> {
        self.list_documents_filtered(None, None)
    }

    pub fn list_documents_filtered(
        &self,
        kind: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<Vec<DocumentRecord>> {
        let mut sql = format!("SELECT {DOC_COLUMNS} FROM documents WHERE 1=1");
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(kind) = kind.filter(|value| !value.trim().is_empty()) {
            sql.push_str(" AND kind = ?");
            values.push(kind.trim().to_string().into());
        }
        if let Some(session_id) = session_id.filter(|value| !value.trim().is_empty()) {
            sql.push_str(" AND session_id = ?");
            values.push(session_id.trim().to_string().into());
        }
        sql.push_str(" ORDER BY title");
        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| AppError::Store(format!("读取文献列表失败: {e}")))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(values.iter()), map_document)
            .map_err(|e| AppError::Store(format!("读取文献列表失败: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| AppError::Store(format!("读取文献列表失败: {e}")))
    }

    pub fn doc_chunks(&self, doc_id: &str) -> Result<Vec<ChunkRecord>> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {CHUNK_COLUMNS} FROM chunks WHERE doc_id = ?1 ORDER BY ord"
            ))
            .map_err(|e| AppError::Store(format!("读取文本块失败: {e}")))?;
        let rows = stmt
            .query_map(params![doc_id], map_chunk)
            .map_err(|e| AppError::Store(format!("读取文本块失败: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| AppError::Store(format!("读取文本块失败: {e}")))
    }

    pub fn delete_document(&mut self, doc_id: &str) -> Result<bool> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| AppError::Store(format!("开启事务失败: {e}")))?;
        let chunk_rows: Vec<(i64, String)> = {
            let mut stmt = tx
                .prepare("SELECT rowid, id FROM chunks WHERE doc_id = ?1")
                .map_err(|e| AppError::Store(format!("查询文本块失败: {e}")))?;
            let rows = stmt
                .query_map(params![doc_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|e| AppError::Store(format!("查询文本块失败: {e}")))?;
            rows.collect::<std::result::Result<_, _>>()
                .map_err(|e| AppError::Store(format!("查询文本块失败: {e}")))?
        };
        let existed = chunk_rows.len() as i64 > 0
            || tx
                .query_row(
                    "SELECT 1 FROM documents WHERE id = ?1",
                    params![doc_id],
                    |_| Ok(()),
                )
                .optional()
                .map_err(|e| AppError::Store(format!("查询文献失败: {e}")))?
                .is_some();
        for (rowid, chunk_id) in &chunk_rows {
            if tx
                .execute("DELETE FROM vec_chunks WHERE rowid = ?1", params![rowid])
                .is_err()
            {
                return Err(AppError::Store(
                    "删除文献向量失败；请先执行 knowledge_reindex 重建索引".into(),
                ));
            }
            tx.execute("DELETE FROM chunks_fts WHERE chunk_id = ?1", params![chunk_id])
                .map_err(|e| AppError::Store(format!("删除全文索引失败: {e}")))?;
        }
        tx.execute(
            "DELETE FROM graph_edges WHERE evidence_chunk_id LIKE ?1
                OR src IN (SELECT id FROM graph_nodes WHERE doc_id = ?2)
                OR dst IN (SELECT id FROM graph_nodes WHERE doc_id = ?2)",
            params![format!("{doc_id}#%"), doc_id],
        )
        .map_err(|e| AppError::Store(format!("删除图谱边失败: {e}")))?;
        tx.execute("DELETE FROM graph_nodes WHERE doc_id = ?1", params![doc_id])
            .map_err(|e| AppError::Store(format!("删除图谱节点失败: {e}")))?;
        tx.execute("DELETE FROM chunks WHERE doc_id = ?1", params![doc_id])
            .map_err(|e| AppError::Store(format!("删除文本块失败: {e}")))?;
        tx.execute("DELETE FROM documents WHERE id = ?1", params![doc_id])
            .map_err(|e| AppError::Store(format!("删除文献失败: {e}")))?;
        tx.commit()
            .map_err(|e| AppError::Store(format!("提交事务失败: {e}")))?;
        Ok(existed)
    }

    pub fn status(&self) -> Result<KnowledgeStatus> {
        self.status_scoped(None)
    }

    pub fn status_scoped(&self, session_id: Option<&str>) -> Result<KnowledgeStatus> {
        let session = session_id.map(str::trim).filter(|value| !value.is_empty());
        let (documents, chunks, graph_nodes, graph_edges, vector_chunks, by_kind) = if let Some(session) = session {
            let documents: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM documents WHERE session_id = ?1",
                    params![session],
                    |row| row.get(0),
                )
                .map_err(|e| AppError::Store(format!("统计文献失败: {e}")))?;
            let chunks: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM chunks c JOIN documents d ON d.id = c.doc_id WHERE d.session_id = ?1",
                    params![session],
                    |row| row.get(0),
                )
                .map_err(|e| AppError::Store(format!("统计文本块失败: {e}")))?;
            let graph_edges: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM graph_edges
                     WHERE json_extract(meta_json, '$.doc_id') IN (SELECT id FROM documents WHERE session_id = ?1)",
                    params![session],
                    |row| row.get(0),
                )
                .map_err(|e| AppError::Store(format!("统计图谱边失败: {e}")))?;
            let graph_nodes: i64 = self
                .conn
                .query_row(
                    "SELECT COUNT(DISTINCT n.id) FROM graph_nodes n
                     WHERE n.doc_id IN (SELECT id FROM documents WHERE session_id = ?1)
                        OR EXISTS (
                          SELECT 1 FROM graph_edges e
                          WHERE (e.src = n.id OR e.dst = n.id)
                            AND json_extract(e.meta_json, '$.doc_id') IN (SELECT id FROM documents WHERE session_id = ?1)
                        )",
                    params![session],
                    |row| row.get(0),
                )
                .map_err(|e| AppError::Store(format!("统计图谱节点失败: {e}")))?;
            let vector_chunks: i64 = if self.vec_table_exists()? {
                self.conn
                    .query_row(
                        "SELECT COUNT(*) FROM vec_chunks v
                         JOIN chunks c ON c.id = v.chunk_id
                         JOIN documents d ON d.id = c.doc_id
                         WHERE d.session_id = ?1",
                        params![session],
                        |row| row.get(0),
                    )
                    .map_err(|e| AppError::Store(format!("统计向量失败: {e}")))?
            } else {
                0
            };
            let mut by_kind = Vec::new();
            {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT d.kind, COUNT(DISTINCT d.id), COUNT(c.id)
                         FROM documents d LEFT JOIN chunks c ON c.doc_id = d.id
                         WHERE d.session_id = ?1
                         GROUP BY d.kind ORDER BY d.kind",
                    )
                    .map_err(|e| AppError::Store(format!("统计分类文献失败: {e}")))?;
                let rows = stmt
                    .query_map(params![session], |row| {
                        Ok(KindCount {
                            kind: row.get(0)?,
                            documents: row.get(1)?,
                            chunks: row.get(2)?,
                        })
                    })
                    .map_err(|e| AppError::Store(format!("统计分类文献失败: {e}")))?;
                for item in rows {
                    by_kind.push(item.map_err(|e| AppError::Store(format!("统计分类文献失败: {e}")))?);
                }
            }
            (documents, chunks, graph_nodes, graph_edges, vector_chunks, by_kind)
        } else {
            let documents: i64 = self
                .conn
                .query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))
                .map_err(|e| AppError::Store(format!("统计文献失败: {e}")))?;
            let chunks: i64 = self
                .conn
                .query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))
                .map_err(|e| AppError::Store(format!("统计文本块失败: {e}")))?;
            let graph_nodes: i64 = self
                .conn
                .query_row("SELECT COUNT(*) FROM graph_nodes", [], |row| row.get(0))
                .map_err(|e| AppError::Store(format!("统计图谱节点失败: {e}")))?;
            let graph_edges: i64 = self
                .conn
                .query_row("SELECT COUNT(*) FROM graph_edges", [], |row| row.get(0))
                .map_err(|e| AppError::Store(format!("统计图谱边失败: {e}")))?;
            let vector_chunks: i64 = if self.vec_table_exists()? {
                self.conn
                    .query_row("SELECT COUNT(*) FROM vec_chunks", [], |row| row.get(0))
                    .map_err(|e| AppError::Store(format!("统计向量失败: {e}")))?
            } else {
                0
            };
            let mut by_kind = Vec::new();
            {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT d.kind, COUNT(DISTINCT d.id), COUNT(c.id)
                         FROM documents d LEFT JOIN chunks c ON c.doc_id = d.id
                         GROUP BY d.kind ORDER BY d.kind",
                    )
                    .map_err(|e| AppError::Store(format!("统计分类文献失败: {e}")))?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok(KindCount {
                            kind: row.get(0)?,
                            documents: row.get(1)?,
                            chunks: row.get(2)?,
                        })
                    })
                    .map_err(|e| AppError::Store(format!("统计分类文献失败: {e}")))?;
                for item in rows {
                    by_kind.push(item.map_err(|e| AppError::Store(format!("统计分类文献失败: {e}")))?);
                }
            }
            (documents, chunks, graph_nodes, graph_edges, vector_chunks, by_kind)
        };
        let (embed_model, embed_dim) = self.embedding_meta()?;
        let configured_embed_model = crate::knowledge::embed::embedding_config()
            .ok()
            .map(|cfg| cfg.model_id)
            .filter(|value| !value.trim().is_empty());
        let model_mismatch = match (&configured_embed_model, &embed_model) {
            (Some(configured), Some(meta)) => configured != meta,
            (Some(_), None) => chunks > 0,
            _ => false,
        };
        let total_chunks: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))
            .map_err(|e| AppError::Store(format!("统计文本块失败: {e}")))?;
        let total_vectors: i64 = if self.vec_table_exists()? {
            self.conn
                .query_row("SELECT COUNT(*) FROM vec_chunks", [], |row| row.get(0))
                .map_err(|e| AppError::Store(format!("统计向量失败: {e}")))?
        } else {
            0
        };
        Ok(KnowledgeStatus {
            documents,
            chunks,
            graph_nodes,
            graph_edges,
            embed_model,
            configured_embed_model,
            embed_dim,
            vector_chunks,
            pending_vectors: (total_chunks - total_vectors).max(0),
            vectors_ready: chunk_count_matches(chunks, vector_chunks) && !model_mismatch,
            by_kind,
        })
    }

    pub fn graph_counts(&self) -> Result<(i64, i64)> {
        let nodes: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM graph_nodes", [], |row| row.get(0))
            .map_err(|e| AppError::Store(format!("统计图谱节点失败: {e}")))?;
        let edges: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM graph_edges", [], |row| row.get(0))
            .map_err(|e| AppError::Store(format!("统计图谱边失败: {e}")))?;
        Ok((nodes, edges))
    }
}

fn ensure_column(
    conn: &Connection,
    table: &str,
    column: &str,
    ddl: &str,
) -> Result<()> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| AppError::Store(format!("读取表结构失败: {e}")))?;
    let exists = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| AppError::Store(format!("读取表结构失败: {e}")))?
        .filter_map(|item| item.ok())
        .any(|name| name == column);
    if !exists {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {ddl}"))
            .map_err(|e| AppError::Store(format!("升级表结构 {table}.{column} 失败: {e}")))?;
    }
    Ok(())
}

fn chunk_count_matches(chunks: i64, vectors: i64) -> bool {
    chunks > 0 && chunks == vectors
}

pub fn vector_blob(vector: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vector.len() * 4);
    for value in vector {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}
