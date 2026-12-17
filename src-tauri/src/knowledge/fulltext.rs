//! 开放全文获取、精读与全文检索（能力 R1、R2）。
//!
//! 存放规则：参考文献源文件快照仍放在会话的 `.refs/` 隐藏目录（沿用旧布局）：
//!
//! ```text
//! project_data/<会话>/.refs/
//! └── <sig 的 16 位哈希>/
//!     ├── original.pdf|html  下载到的原始文件，原样保留（可追溯快照）
//!     ├── fulltext.md        解析后的全文，按章节分段，段落带全局编号 [n]
//!     └── source.json        来源地址、获取时间、章节目录、字数、内容指纹、向量化状态
//! ```
//!
//! 检索块与向量统一写入 knowledge SQLite 单库（`kind = "fulltext"`，
//! `doc_id = fulltext:<会话>:<sig>`），不再维护 `.refs/index/` 的独立索引文件。
//!
//! 硬约束：
//! - 只取合法开放来源（OA PDF / arXiv / 公开 HTML）；内容指纹比对，未变化不重新解析与向量化；
//! - 嵌入失败时全文快照保留、source.json 如实记录，数据库不写半截，错误显式返回，不静默降级；
//! - 文献被剔除出库时，全文目录与知识库文档（含块 / FTS / 向量 / 图谱）一并移除。

use crate::error::{AppError, Result};
use crate::knowledge::embed;
use crate::knowledge::ingest::{self, estimate_tokens, CHUNK_SIZE};
use crate::knowledge::search::{self, SearchFilter, SearchMode};
use crate::knowledge::store::{ChunkRecord, DocumentRecord, KnowledgeStore};
use crate::research::paper::Paper;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// 下载体积上限：单篇 PDF 超过 40MB 视为异常（多数论文 < 10MB）
const MAX_DOWNLOAD_BYTES: usize = 40 * 1024 * 1024;
/// 解析出的正文低于这个字数视为没有取到全文（落地页 / 付费墙 / 纯图片 PDF）
const MIN_BODY_CHARS: usize = 500;
/// PDF 提取的正文按行累积，单段超过这个字数就断段（PDF 文本层没有可靠的段落边界）
const PDF_PARA_SOFT_LIMIT: usize = 600;
/// read 单次回填上限（工具回执整体还有 20000 字符的截断线）
const READ_CHAR_LIMIT: usize = 12_000;
/// 知识库中全文文档的 kind 标识
const FULLTEXT_KIND: &str = "fulltext";

// ---------- 数据结构 ----------

/// 段落：`no` 是全文范围的全局编号（fulltext.md 里写作 [n]）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Para {
    pub no: usize,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Section {
    pub name: String,
    pub paras: Vec<Para>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct FullDoc {
    pub title: String,
    pub sections: Vec<Section>,
}

impl FullDoc {
    pub(crate) fn chars(&self) -> usize {
        self.sections
            .iter()
            .map(|s| s.paras.iter().map(|p| p.text.chars().count()).sum::<usize>())
            .sum()
    }
    pub(crate) fn para_count(&self) -> usize {
        self.sections.iter().map(|s| s.paras.len()).sum()
    }
    pub(crate) fn section_names(&self) -> Vec<String> {
        self.sections.iter().map(|s| s.name.clone()).collect()
    }
}

// ---------- 目录与指纹 ----------

/// 会话参考文献源文件根：`<project>/<会话>/.refs/`
pub fn root_dir(project_root: &Path, session_id: &str) -> PathBuf {
    project_root.join(session_id).join(".refs")
}

/// 单篇全文目录：sig 的 16 位哈希（sig 可能含 `/`、`:` 等不宜作目录名的字符）
fn paper_dir(root: &Path, sig: &str) -> PathBuf {
    let mut h = DefaultHasher::new();
    sig.hash(&mut h);
    root.join(format!("{:016x}", h.finish()))
}

/// knowledge 单库中的全文文档 id：带会话前缀，避免覆盖池摘要（doc id = sig）且不跨会话冲突
fn doc_id_of(session_id: &str, sig: &str) -> String {
    format!("fulltext:{session_id}:{sig}")
}

/// 内容指纹：同 sig 重复获取时比对，未变化不重新解析与向量化
fn fingerprint(bytes: &[u8]) -> String {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    format!("{:016x}", h.finish())
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// ---------- 全文地址解析 ----------

/// arXiv id 启发式（与 agent.rs resolve_paper 的判定一致）：`2401.12345` / `arXiv:2401.12345v2`
fn maybe_arxiv_pdf(pub_ref: &str) -> Option<String> {
    let t = pub_ref.trim();
    let t = t.strip_prefix("arXiv:").unwrap_or(t);
    let core = t.split('v').next().unwrap_or(t);
    let valid = core.len() >= 9
        && core.chars().take(4).all(|c| c.is_ascii_digit())
        && core.as_bytes().get(4) == Some(&b'.')
        && core[5..].chars().all(|c| c.is_ascii_digit());
    valid.then(|| format!("https://arxiv.org/pdf/{core}"))
}

/// 全文地址优先级：显式直链 → 文献记录里的 pdf_url → 由 arXiv id 构造。
/// DOI 落地页不在候选内：那多半是付费墙，不猜。
fn resolve_url(paper: &Paper, url_override: Option<&str>) -> Option<String> {
    if let Some(u) = url_override.map(str::trim).filter(|u| !u.is_empty()) {
        return Some(abs_to_pdf(u));
    }
    if !paper.pdf_url.trim().is_empty() {
        return Some(abs_to_pdf(paper.pdf_url.trim()));
    }
    maybe_arxiv_pdf(&paper.pub_ref)
}

/// arXiv 摘要页没有正文，直接换成对应 PDF
fn abs_to_pdf(url: &str) -> String {
    if let Some(rest) = url.split("/abs/").nth(1) {
        let host_end = url.find("/abs/").unwrap_or(0);
        format!("{}/pdf/{rest}", &url[..host_end])
    } else {
        url.to_string()
    }
}

// ---------- 下载 ----------

async fn download(http: &reqwest::Client, url: &str) -> Result<(Vec<u8>, String)> {
    let t0 = crate::diag::now_ms();
    let resp = http
        .get(url)
        .timeout(std::time::Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| AppError::Http(format!("下载全文失败（{url}）：{e}")))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(AppError::Http(format!("下载全文失败（{url}）：HTTP {status}")));
    }
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if let Some(len) = resp.content_length() {
        if len as usize > MAX_DOWNLOAD_BYTES {
            return Err(AppError::Http(format!(
                "全文文件过大（{len} 字节，上限 {MAX_DOWNLOAD_BYTES}），未下载"
            )));
        }
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| AppError::Http(format!("读取全文响应失败（{url}）：{e}")))?;
    if bytes.len() > MAX_DOWNLOAD_BYTES {
        return Err(AppError::Http(format!(
            "全文文件过大（{} 字节，上限 {MAX_DOWNLOAD_BYTES}），未下载",
            bytes.len()
        )));
    }
    crate::diag::log(
        "knowledge",
        &format!(
            "[lat] 下载全文 {}B {}ms {}",
            bytes.len(),
            crate::diag::now_ms() - t0,
            url.chars().take(100).collect::<String>()
        ),
    );
    Ok((bytes.to_vec(), ctype))
}

// ---------- 解析：PDF ----------

/// PDF → 文本（pdf-extract）。扫描版无文本层时返回空串由调用方如实报错。
pub(crate) fn parse_pdf(bytes: &[u8]) -> Result<String> {
    let text = pdf_extract::extract_text_from_mem(bytes)
        .map_err(|e| AppError::Store(format!("PDF 文本抽取失败: {e}")))?;
    Ok(text)
}

/// 章节名关键词（中英），精确匹配行内容（允许编号前缀与结尾句点）
const HEADING_WORDS: [&str; 35] = [
    "abstract", "summary", "introduction", "background", "related work", "literature review",
    "preliminaries", "problem formulation", "overview", "proposed method", "method", "methods",
    "materials and methods", "methodology", "experiments", "experimental setup", "evaluation",
    "results", "results and discussion", "discussion", "conclusion", "conclusions",
    "limitations", "future work", "acknowledgments", "acknowledgements", "references", "appendix",
    "引言", "摘要", "背景", "相关工作", "方法", "结论", "参考文献",
];

/// 去掉行首编号（`3.` / `3.2` / `IV.`）与结尾句点后的正文词
fn heading_core(line: &str) -> String {
    let mut t = line.trim();
    // 阿拉伯数字编号前缀
    let stripped = t.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ' ');
    if stripped.len() < t.len() && !stripped.is_empty() {
        t = stripped;
    }
    // 罗马数字编号前缀（I. / IV.）
    let upper = t.to_uppercase();
    if upper.starts_with(|c| matches!(c, 'I' | 'V' | 'X')) && t[1..].starts_with('.') {
        t = t[2..].trim_start();
    }
    t.trim_end_matches('.').trim().to_string()
}

fn is_known_heading(line: &str) -> bool {
    let core = heading_core(line);
    if core.is_empty() || core.chars().count() > 60 {
        return false;
    }
    HEADING_WORDS.iter().any(|w| core.eq_ignore_ascii_case(w))
}

/// 形如 "3.2 Method" / "4 Experimental Setup" 的多级编号标题
fn is_numbered_heading(line: &str) -> bool {
    let t = line.trim();
    if t.chars().count() > 80 {
        return false;
    }
    let nums: String = t.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    if !nums.contains('.') || nums.trim_end_matches('.').is_empty() {
        return false;
    }
    let rest = t[nums.len()..].trim_start();
    if rest.is_empty() {
        return false;
    }
    // 标题行不会以句号结尾，也不该长成一句完整的话
    let first = rest.chars().next().unwrap_or(' ');
    (first.is_uppercase() || ('\u{4e00}'..='\u{9fff}').contains(&first))
        && !rest.ends_with('.')
        && rest.chars().count() <= 60
}

fn is_heading(line: &str) -> bool {
    is_known_heading(line) || is_numbered_heading(line)
}

/// PDF 文本层 → 章节化文档。启发式：关键词/编号行作章节，空行或超长段断段，
/// 纯数字行（页码）丢弃。识别不出章节时全部归入「正文」。
fn structure_pdf_text(text: &str) -> FullDoc {
    let mut doc = FullDoc {
        title: String::new(),
        sections: vec![Section {
            name: "正文".into(),
            paras: vec![],
        }],
    };
    let mut cur = String::new();
    let flush = |doc: &mut FullDoc, cur: &mut String| {
        let t = cur.trim();
        if !t.is_empty() {
            let no = doc.sections.iter().map(|s| s.paras.len()).sum::<usize>() + 1;
            if let Some(s) = doc.sections.last_mut() {
                s.paras.push(Para {
                    no,
                    text: t.to_string(),
                });
            }
        }
        cur.clear();
    };
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            flush(&mut doc, &mut cur);
            continue;
        }
        // 页码 / 页脚纯数字行
        if t.chars().all(|c| c.is_ascii_digit()) && t.chars().count() <= 5 {
            continue;
        }
        if is_heading(t) {
            flush(&mut doc, &mut cur);
            let name = heading_core(t);
            let dup = doc.sections.last().map(|s| s.name == name).unwrap_or(false);
            if !dup {
                doc.sections.push(Section {
                    name,
                    paras: vec![],
                });
            }
            continue;
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(t);
        if cur.chars().count() >= PDF_PARA_SOFT_LIMIT {
            flush(&mut doc, &mut cur);
        }
    }
    flush(&mut doc, &mut cur);
    // 空章节（只有标题没有正文的，如封面行被误判）剔除
    doc.sections.retain(|s| !s.paras.is_empty());
    if doc.sections.is_empty() {
        doc.sections.push(Section {
            name: "正文".into(),
            paras: vec![],
        });
    }
    doc
}

// ---------- 解析：HTML ----------

fn text_of(el: &scraper::ElementRef<'_>) -> String {
    el.text().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 公开 HTML 全文（arXiv HTML、出版社开放页、作者主页版本）→ 章节化文档。
/// h1~h4 作章节名，p / pre 作段落，table 按行转成「单元格 | 单元格」文本。
fn parse_html(bytes: &[u8]) -> Result<FullDoc> {
    let html = String::from_utf8_lossy(bytes);
    let dom = scraper::Html::parse_document(&html);
    let sel = scraper::Selector::parse("h1,h2,h3,h4,p,pre,table")
        .map_err(|e| AppError::Store(format!("HTML 选择器解析失败: {e}")))?;
    let tr_sel = scraper::Selector::parse("tr").expect("valid tr selector");
    let cell_sel = scraper::Selector::parse("td,th").expect("valid td selector");

    let mut doc = FullDoc {
        title: String::new(),
        sections: vec![Section {
            name: "正文".into(),
            paras: vec![],
        }],
    };
    for el in dom.select(&sel) {
        match el.value().name() {
            "h1" | "h2" | "h3" | "h4" => {
                let name = text_of(&el);
                if name.is_empty() || name.chars().count() > 120 {
                    continue;
                }
                let dup = doc.sections.last().map(|s| s.name == name).unwrap_or(false);
                if !dup {
                    doc.sections.push(Section {
                        name,
                        paras: vec![],
                    });
                }
            }
            "p" | "pre" => {
                let t = text_of(&el);
                if t.chars().count() < 20 {
                    continue;
                }
                push_para(&mut doc, t);
            }
            "table" => {
                let mut rows: Vec<String> = Vec::new();
                for tr in el.select(&tr_sel) {
                    let cells: Vec<String> = tr
                        .select(&cell_sel)
                        .map(|c| text_of(&c))
                        .filter(|c| !c.is_empty())
                        .collect();
                    if !cells.is_empty() {
                        rows.push(cells.join(" | "));
                    }
                }
                if rows.len() >= 2 {
                    push_para(&mut doc, format!("【表格】\n{}", rows.join("\n")));
                }
            }
            _ => {}
        }
    }
    doc.sections.retain(|s| !s.paras.is_empty());
    if doc.sections.is_empty() {
        return Err(AppError::Store("HTML 中没有提取到正文段落".into()));
    }
    Ok(doc)
}

fn push_para(doc: &mut FullDoc, text: String) {
    let no = doc.sections.iter().map(|s| s.paras.len()).sum::<usize>() + 1;
    if let Some(s) = doc.sections.last_mut() {
        s.paras.push(Para { no, text });
    }
}

// ---------- fulltext.md：渲染与回读 ----------

/// 渲染为带全局段落编号的 Markdown：`## 章节名` + `[n] 段落`
pub fn render_md(doc: &FullDoc) -> String {
    let mut out = String::new();
    if !doc.title.is_empty() {
        out.push_str(&format!("# {}\n\n", doc.title));
    }
    for s in &doc.sections {
        out.push_str(&format!("## {}\n\n", s.name));
        for p in &s.paras {
            out.push_str(&format!("[{}] {}\n\n", p.no, p.text));
        }
    }
    out
}

/// 回读 fulltext.md：编号以文中 [n] 标记为准
pub fn parse_md(md: &str) -> FullDoc {
    let mut doc = FullDoc::default();
    let mut cur_section = Section {
        name: "正文".into(),
        paras: vec![],
    };
    let mut cur_para: Option<Para> = None;
    for line in md.lines() {
        let t = line.trim_end();
        let trimmed = t.trim();
        if let Some(name) = trimmed.strip_prefix("## ") {
            if let Some(p) = cur_para.take() {
                cur_section.paras.push(p);
            }
            doc.sections.push(std::mem::replace(
                &mut cur_section,
                Section {
                    name: name.trim().to_string(),
                    paras: vec![],
                },
            ));
            continue;
        }
        if trimmed.starts_with("# ") && doc.title.is_empty() {
            doc.title = trimmed[2..].trim().to_string();
            continue;
        }
        if trimmed.is_empty() {
            if let Some(p) = cur_para.take() {
                cur_section.paras.push(p);
            }
            continue;
        }
        // [n] 开头 = 新段落开始；其余行并入当前段（多行表格等）
        if trimmed.starts_with('[') {
            if let Some(close) = trimmed.find(']') {
                if let Ok(no) = trimmed[1..close].parse::<usize>() {
                    if let Some(p) = cur_para.take() {
                        cur_section.paras.push(p);
                    }
                    cur_para = Some(Para {
                        no,
                        text: trimmed[close + 1..].trim_start().to_string(),
                    });
                    continue;
                }
            }
        }
        match &mut cur_para {
            Some(p) => {
                p.text.push('\n');
                p.text.push_str(trimmed);
            }
            None => {
                cur_para = Some(Para {
                    no: usize::MAX,
                    text: trimmed.to_string(),
                })
            }
        }
    }
    if let Some(p) = cur_para.take() {
        cur_section.paras.push(p);
    }
    doc.sections.push(cur_section);
    doc.sections.retain(|s| !s.paras.is_empty());
    doc
}

// ---------- 切块（knowledge ChunkRecord） ----------

fn push_chunk(
    out: &mut Vec<ChunkRecord>,
    ord: &mut i64,
    doc_id: &str,
    section: &str,
    text: String,
    start: usize,
    end: usize,
) {
    let tokens = estimate_tokens(&text);
    out.push(ChunkRecord {
        id: format!("{doc_id}#{:04}", *ord),
        doc_id: doc_id.to_string(),
        ord: *ord,
        section: section.to_string(),
        page: None,
        text,
        tokens,
        para_start: Some(start as i64),
        para_end: Some(end as i64),
    });
    *ord += 1;
}

/// 全文 → knowledge 文本块：按章节累积段落到 600 字窗口（不跨章节），
/// 单段超长用滑窗再切（各片共用该段编号），段落号范围保持准确。
pub fn chunk_records(doc_id: &str, doc: &FullDoc) -> Vec<ChunkRecord> {
    let mut out = Vec::new();
    let mut ord = 0i64;
    for s in &doc.sections {
        let mut acc: Vec<String> = Vec::new();
        let mut start = 0usize;
        let mut end = 0usize;
        for p in &s.paras {
            if acc.is_empty() {
                start = p.no;
            }
            let prev_end = end;
            end = p.no;
            // 单段超长：先落掉已积累的窗口（范围到前一段为止），再把这一段滑窗切成多片
            if p.text.chars().count() > CHUNK_SIZE * 2 {
                if !acc.is_empty() {
                    let text = acc.join("\n");
                    acc.clear();
                    push_chunk(&mut out, &mut ord, doc_id, &s.name, text, start, prev_end.max(start));
                }
                for piece in ingest::split(&p.text) {
                    push_chunk(&mut out, &mut ord, doc_id, &s.name, piece, p.no, p.no);
                }
                start = 0;
                continue;
            }
            acc.push(p.text.clone());
            let len: usize = acc.iter().map(|t| t.chars().count() + 1).sum();
            if len >= CHUNK_SIZE {
                let text = acc.join("\n");
                acc.clear();
                push_chunk(&mut out, &mut ord, doc_id, &s.name, text, start, end);
            }
        }
        if !acc.is_empty() {
            let text = acc.join("\n");
            push_chunk(&mut out, &mut ord, doc_id, &s.name, text, start, end);
        }
    }
    out
}

fn write_source_json(path: &Path, value: &Value) -> Result<()> {
    std::fs::write(path, serde_json::to_vec_pretty(value).unwrap_or_default())
        .map_err(|e| AppError::Io(format!("写入 source.json 失败: {e}")))
}

// ---------- 工具一：获取全文 ----------

/// 获取一篇文献的全文：下载 → 解析 → 落盘快照 → 切块 → 嵌入并写入 knowledge 单库。
///
/// `sig` 是文献池签名，`paper` 是该文献的完整题录。
/// 嵌入配置 / API 失败时保留全文快照，在 source.json 如实记录 `vector_state: "failed"`
/// 与 `vector_error`，不写半截数据库，并返回明确错误（不静默降级）。
pub async fn fetch(
    http: &reqwest::Client,
    project_root: &Path,
    session_id: &str,
    sig: &str,
    paper: &Paper,
    url_override: Option<&str>,
) -> Result<Value> {
    let Some(url) = resolve_url(paper, url_override) else {
        return Ok(json!({
            "ok": false,
            "error": format!(
                "「{}」没有可用的开放全文地址（无 pdf_url、非 arXiv），需要付费或登录的全文不获取。若你知道 OA 副本的直链，可用 url 参数传入。",
                paper.title
            )
        }));
    };
    let root = root_dir(project_root, session_id);
    let dir = paper_dir(&root, sig);
    let src_path = dir.join("source.json");
    let doc_id = doc_id_of(session_id, sig);

    let (bytes, _ctype) = download(http, &url).await?;
    let fp = fingerprint(&bytes);

    // 指纹比对：内容未变化且知识库里该文档完整在库 → 不重新解析、不重新向量化
    if let Ok(prev) = std::fs::read(&src_path)
        .map_err(|_| ())
        .and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|_| ()))
    {
        if prev["fingerprint"].as_str() == Some(fp.as_str()) {
            if let Some(store) =
                crate::knowledge::open_existing_session_store(project_root, session_id)?
            {
                if let Some(existing) = store.document(&doc_id)? {
                    if existing.status == "ok" && existing.content_hash == fp {
                        let chunk_count = store.doc_chunks(&doc_id)?.len();
                        return Ok(json!({
                            "ok": true,
                            "status": "unchanged",
                            "ref": sig,
                            "doc_id": doc_id,
                            "title": prev["title"],
                            "url": prev["url"],
                            "kind": prev["kind"],
                            "chars": prev["chars"],
                            "paras": prev["paras"],
                            "sections": prev["sections"],
                            "chunks": chunk_count,
                            "vector_state": "ok",
                            "note": "全文已在库中且内容指纹未变化，没有重新解析或向量化。用 read 阅读，或 search 检索。"
                        }));
                    }
                }
            }
        }
    }

    // 类型判定按内容而非扩展名：声称是 PDF 的 URL 返回 HTML 时按落地页处理
    let is_pdf = bytes.starts_with(b"%PDF");
    let doc = if is_pdf {
        let text = parse_pdf(&bytes)?;
        structure_pdf_text(&text)
    } else {
        parse_html(&bytes)?
    };
    let body_chars = doc.chars();
    if body_chars < MIN_BODY_CHARS {
        return Err(AppError::Store(format!(
            "未能从 {url} 提取到正文（仅 {body_chars} 字，疑似落地页、付费墙或纯图片 PDF），未保存。请改用其他开放来源的直链。"
        )));
    }
    let mut doc = doc;
    if doc.title.trim().is_empty() || is_pdf {
        doc.title = paper.title.clone();
    }

    // 落盘：原始文件 + fulltext.md（先建目录再写，失败即报错不留半截）
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", dir.display())))?;
    let original_name = if is_pdf { "original.pdf" } else { "original.html" };
    let original_path = dir.join(original_name);
    std::fs::write(&original_path, &bytes)
        .map_err(|e| AppError::Io(format!("写入原始全文失败: {e}")))?;
    std::fs::write(dir.join("fulltext.md"), render_md(&doc))
        .map_err(|e| AppError::Io(format!("写入 fulltext.md 失败: {e}")))?;

    // 切块并写 knowledge 单库（嵌入由 write_embedded_document 统一分批执行）
    let chunks = chunk_records(&doc_id, &doc);
    let kind = if is_pdf { "pdf" } else { "html" };
    let record = DocumentRecord {
        id: doc_id.clone(),
        title: doc.title.clone(),
        authors: paper.authors.join(", "),
        year: paper.year.trim().parse::<i32>().ok(),
        venue: paper.journal.clone(),
        doi: paper.doi.clone(),
        source: "fulltext".to_string(),
        content_hash: fp.clone(),
        status: "ok".to_string(),
        meta_json: json!({
            "ref": sig,
            "url": url,
            "kind": kind,
            "fetched_at": now_secs(),
            "sections": doc.section_names(),
            "paras": doc.para_count(),
            "chars": body_chars,
            "chunk_count": chunks.len(),
        })
        .to_string(),
        kind: FULLTEXT_KIND.to_string(),
        scope: "session".to_string(),
        session_id: session_id.to_string(),
        paper_sig: sig.to_string(),
        source_url: url.clone(),
        original_path: original_path.display().to_string(),
    };

    let outcome: Result<usize> = async {
        let cfg = embed::embedding_config()?;
        let mut store = crate::knowledge::open_session_store(project_root, session_id)?;
        ingest::write_embedded_document(&mut store, http, &cfg, &record, &chunks).await
    }
    .await;

    let embedded = match outcome {
        Ok(count) => count,
        Err(e) => {
            let src = json!({
                "ref": sig,
                "doc_id": doc_id,
                "title": doc.title,
                "url": url,
                "kind": kind,
                "fetched_at": now_secs(),
                "fingerprint": fp,
                "sections": doc.section_names(),
                "paras": doc.para_count(),
                "chars": body_chars,
                "chunk_count": chunks.len(),
                "vector_state": "failed",
                "vector_error": e.to_string(),
                "vector_chunks": null,
            });
            write_source_json(&src_path, &src)?;
            return Err(e);
        }
    };

    let src = json!({
        "ref": sig,
        "doc_id": doc_id,
        "title": doc.title,
        "url": url,
        "kind": kind,
        "fetched_at": now_secs(),
        "fingerprint": fp,
        "sections": doc.section_names(),
        "paras": doc.para_count(),
        "chars": body_chars,
        "chunk_count": chunks.len(),
        "vector_state": "ok",
        "vector_error": "",
        "vector_chunks": embedded,
    });
    write_source_json(&src_path, &src)?;

    Ok(json!({
        "ok": true,
        "status": "fetched",
        "ref": sig,
        "doc_id": doc_id,
        "title": doc.title,
        "url": url,
        "kind": kind,
        "chars": body_chars,
        "paras": doc.para_count(),
        "sections": doc.section_names(),
        "chunks": chunks.len(),
        "vector_state": "ok",
        "note": "全文已获取并按章节与段落编号落盘，已写入知识库。用 read 精读章节，用 search 在全文中定位片段。"
    }))
}

// ---------- 工具二：精读全文 ----------

/// 在 fulltext 根目录下按标识找文献目录：ref 精确（不分大小写）或标题包含
fn find_paper(root: &Path, key: &str) -> Result<(PathBuf, Value)> {
    let k = key.trim().to_lowercase();
    let entries = std::fs::read_dir(root)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", root.display())))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let src_path = p.join("source.json");
        let Ok(bytes) = std::fs::read(&src_path) else { continue };
        let Ok(src) = serde_json::from_slice::<Value>(&bytes) else { continue };
        let ref_match = src["ref"].as_str().map(|r| r.to_lowercase() == k).unwrap_or(false);
        let title_match = src["title"]
            .as_str()
            .map(|t| t.to_lowercase().contains(&k))
            .unwrap_or(false);
        if ref_match || title_match {
            return Ok((p, src));
        }
    }
    Err(AppError::Store(format!(
        "本地没有「{key}」的全文：先用 fetch 获取，或换用文献池中的 ref / DOI / 标题片段"
    )))
}

/// 返回目录（无 section/paras）或带编号原文（指定范围）；从快照 fulltext.md 读取
pub fn read(
    project_root: &Path,
    session_id: &str,
    key: &str,
    section: Option<&str>,
    paras: Option<&str>,
    max_chars: usize,
) -> Result<Value> {
    let root = root_dir(project_root, session_id);
    let (dir, src) = find_paper(&root, key)?;
    let md = std::fs::read_to_string(dir.join("fulltext.md"))
        .map_err(|e| AppError::Io(format!("读取 fulltext.md 失败: {e}")))?;
    let doc = parse_md(&md);
    let range = paras.map(parse_range).transpose()?;

    // 目录模式：neither section nor paras → 返回章节目录，让模型决定读哪里
    if section.is_none() && range.is_none() {
        let toc: Vec<Value> = doc
            .sections
            .iter()
            .map(|s| {
                json!({
                    "section": s.name,
                    "paras": format!("{}-{}",
                        s.paras.first().map(|p| p.no).unwrap_or(0),
                        s.paras.last().map(|p| p.no).unwrap_or(0)),
                    "chars": s.paras.iter().map(|p| p.text.chars().count()).sum::<usize>(),
                })
            })
            .collect();
        return Ok(json!({
            "ok": true,
            "ref": src["ref"],
            "title": src["title"],
            "chars_total": src["chars"],
            "sections": toc,
            "note": "以上是章节目录。用 section 参数读某一章，或用 paras 参数按段落编号读范围。"
        }));
    }

    // 章节过滤：精确或前缀匹配；未给 section 时跨全文按全局段落编号取
    let mut picked: Vec<&Para> = Vec::new();
    let mut used_section = String::new();
    for s in &doc.sections {
        if let Some(sec) = section {
            let sec = sec.trim();
            if s.name != sec && !s.name.to_lowercase().starts_with(&sec.to_lowercase()) {
                continue;
            }
            used_section = s.name.clone();
        }
        picked.extend(
            s.paras
                .iter()
                .filter(|p| range.map(|(a, b)| p.no >= a && p.no <= b).unwrap_or(true)),
        );
    }
    if let Some(sec) = section {
        if used_section.is_empty() {
            let names: Vec<&str> = doc.sections.iter().map(|s| s.name.as_str()).collect();
            return Ok(json!({
                "ok": false,
                "error": format!("没有找到章节「{sec}」。已有章节：{}", names.join(" / "))
            }));
        }
    }
    if picked.is_empty() {
        return Ok(json!({
            "ok": false,
            "error": "指定范围内没有段落（先不带 section/paras 调用可看章节目录与编号）"
        }));
    }

    let mut body = String::new();
    let mut truncated = false;
    for p in &picked {
        let line = format!("[{}] {}\n", p.no, p.text);
        if body.chars().count() + line.chars().count() > max_chars.min(READ_CHAR_LIMIT) {
            truncated = true;
            break;
        }
        body.push_str(&line);
    }
    Ok(json!({
        "ok": true,
        "ref": src["ref"],
        "title": src["title"],
        "section": if used_section.is_empty() { json!(null) } else { json!(used_section) },
        "text": body,
        "truncated": truncated,
        "note": if truncated { "原文已按上限截断，可用 paras 缩小范围继续读。" } else { "引用这段内容前，编号 [n] 就是段落出处。" }
    }))
}

fn parse_range(s: &str) -> std::result::Result<(usize, usize), AppError> {
    let s = s.trim();
    if let Some((a, b)) = s.split_once('-') {
        let a: usize = a
            .trim()
            .parse()
            .map_err(|_| AppError::Api(format!("paras 段落范围不合法：{s}")))?;
        let b: usize = b
            .trim()
            .parse()
            .map_err(|_| AppError::Api(format!("paras 段落范围不合法：{s}")))?;
        return Ok((a.min(b), a.max(b)));
    }
    let a: usize = s
        .parse()
        .map_err(|_| AppError::Api(format!("paras 段落范围不合法：{s}")))?;
    Ok((a, a))
}

// ---------- 工具三：全文检索 ----------

#[derive(Serialize, Clone, Debug)]
pub struct FullHit {
    pub score: f64,
    /// 池内 sig（与 fetch 的 ref 一致）
    #[serde(rename = "ref")]
    pub ref_: String,
    pub title: String,
    pub section: String,
    pub paras: [usize; 2],
    pub text: String,
    pub truncated: bool,
}

/// 在 knowledge 单库的全文块（`kind = "fulltext"`）中做混合检索（FTS5 + 向量 RRF）。
///
/// `session_id` 提供则只检索该会话的全文，否则全局检索全部全文块。
/// 嵌入配置 / API 不可用、向量模型或维度不匹配时直接返回错误，不降级。
/// `rerank_on = true` 时用「科研重排」角色对候选做精排；重排配置缺失或 API 失败同样明确报错。
pub async fn search(
    http: &reqwest::Client,
    project_root: &Path,
    session_id: &str,
    query: &str,
    top_k: usize,
    max_chars: usize,
    rerank_on: bool,
) -> Result<Vec<FullHit>> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::Store("检索词不能为空".into()));
    }
    let session = session_id.trim();
    crate::research::session::validate_id(session)?;
    let Some(store) = crate::knowledge::open_existing_session_store(project_root, session)? else {
        return Ok(Vec::new());
    };
    if store.status_scoped(Some(session))?.chunks == 0 {
        return Ok(Vec::new());
    }
    let top_k = top_k.clamp(1, 50);
    let embedding = search::embed_query(http, query).await?;
    let filter = SearchFilter {
        kinds: Some(vec![FULLTEXT_KIND.to_string()]),
        session_id: Some(session.to_string()),
    };
    let recall = if rerank_on {
        (top_k * 4).max(20).min(50)
    } else {
        top_k
    };
    let excerpts =
        search::search_with_embedding(&store, query, &embedding, SearchMode::Hybrid, recall, &filter)?;

    let mut hits: Vec<FullHit> = Vec::with_capacity(excerpts.len());
    for ex in excerpts {
        let doc = store.document(&ex.doc_id)?;
        let ref_ = doc
            .as_ref()
            .map(|d| d.paper_sig.clone())
            .filter(|sig| !sig.trim().is_empty())
            .unwrap_or_else(|| ex.doc_id.clone());
        let title = doc
            .map(|d| d.title)
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(ex.title);
        let total = ex.text.chars().count();
        let text: String = ex.text.chars().take(max_chars).collect();
        hits.push(FullHit {
            score: ex.score,
            ref_,
            title,
            section: ex.section,
            paras: [
                ex.para_start.unwrap_or(0).max(0) as usize,
                ex.para_end.unwrap_or(0).max(0) as usize,
            ],
            text,
            truncated: total > max_chars,
        });
    }

    if !rerank_on || hits.is_empty() {
        return Ok(hits);
    }
    let rerank_cfg = crate::ai_store::AiStore::new()
        .resolve_role(crate::ai_store::Role::ResearchRerank)?;
    let docs: Vec<String> = hits
        .iter()
        .map(|h| format!("{} {}", h.title, h.text))
        .collect();
    let ranked = embed::rerank(
        http,
        &rerank_cfg.provider,
        &rerank_cfg.base_url,
        &rerank_cfg.api_key,
        &rerank_cfg.model_id,
        query,
        &docs,
        top_k,
    )
    .await?;
    let mut reranked: Vec<FullHit> = ranked
        .into_iter()
        .filter_map(|h| hits.get(h.index).map(|hit| FullHit { score: h.score, ..hit.clone() }))
        .collect();
    reranked.truncate(top_k);
    Ok(reranked)
}

// ---------- 剔除联动 ----------

/// 文献被剔除出库时调用：删除 `.refs/<hash>` 快照目录 + 删除 knowledge 单库中的全文文档
/// （内部会清理 chunks / chunks_fts / vec_chunks / 图谱）。返回是否真的删了任何内容。
pub fn remove(project_root: &Path, session_id: &str, sig: &str) -> Result<bool> {
    let root = root_dir(project_root, session_id);
    let dir = paper_dir(&root, sig);
    let removed_snapshot = if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| AppError::Io(format!("删除全文目录 {} 失败: {e}", dir.display())))?;
        true
    } else {
        false
    };
    let removed_doc = match crate::knowledge::open_existing_session_store(project_root, session_id)? {
        Some(mut store) => store.delete_document(&doc_id_of(session_id, sig))?,
        None => false,
    };
    Ok(removed_snapshot || removed_doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- md 渲染与回读 ----------

    fn sample_doc() -> FullDoc {
        FullDoc {
            title: "A Study".into(),
            sections: vec![
                Section {
                    name: "Abstract".into(),
                    paras: vec![Para {
                        no: 1,
                        text: "This paper studies X. ".repeat(3).trim().to_string(),
                    }],
                },
                Section {
                    name: "1 Introduction".into(),
                    paras: vec![
                        Para { no: 2, text: "First paragraph.".into() },
                        Para { no: 3, text: "Second paragraph.".into() },
                    ],
                },
            ],
        }
    }

    #[test]
    fn md_roundtrip() {
        let doc = sample_doc();
        let md = render_md(&doc);
        assert!(md.contains("## 1 Introduction"));
        assert!(md.contains("[2] First paragraph."));
        let back = parse_md(&md);
        assert_eq!(back.title, "A Study");
        assert_eq!(back.sections.len(), 2);
        assert_eq!(back.sections[1].name, "1 Introduction");
        assert_eq!(back.sections[1].paras[0].no, 2);
        assert_eq!(back.sections[1].paras[1].text, "Second paragraph.");
    }

    #[test]
    fn md_multiline_para_kept() {
        // 表格段落里的换行在回读时保留在同一个段落里
        let md = "# T\n\n## Body\n\n[1] a | b\nline2\n\n[2] next\n";
        let back = parse_md(md);
        assert_eq!(back.sections[0].paras[0].text, "a | b\nline2");
    }

    // ---------- PDF 结构启发 ----------

    #[test]
    fn pdf_structure_sections() {
        let text = "Some title line\nJohn Doe\n\nAbstract\nWe study the effect of X on Y in this work and find that it matters a lot.\n\n1. Introduction\nUnderstanding X is important because many systems rely on it today.\n\n2 Method\nWe propose a new way to measure the effect with rigorous controls in place.\n\nReferences\n[1] Someone 2020. A paper title.\n";
        let doc = structure_pdf_text(text);
        let names: Vec<&str> = doc.sections.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Abstract"));
        assert!(names.contains(&"Introduction"));
        assert!(names.contains(&"Method"));
        assert!(names.contains(&"References"));
        // 参考文献条目不误判成章节
        assert!(doc.sections.iter().all(|s| !s.name.contains("Someone")));
    }

    #[test]
    fn pdf_structure_page_numbers_dropped() {
        let doc = structure_pdf_text("Abstract\nWe study X here with enough text to be a body.\n\n12\n\n1. Intro\nMore content follows here in this section of the paper.\n");
        assert!(doc.sections.iter().all(|s| s.paras.iter().all(|p| p.text != "12")));
    }

    // ---------- HTML 解析 ----------

    #[test]
    fn html_sections_and_table() {
        let html = r#"<html><body>
            <h1>Paper Title</h1>
            <h2>Introduction</h2>
            <p>This is the introduction paragraph with plenty of words to survive the length filter.</p>
            <h2>Results</h2>
            <table><tr><th>Method</th><th>Acc</th></tr><tr><td>Ours</td><td>95.2</td></tr></table>
        </body></html>"#;
        let doc = parse_html(html.as_bytes()).unwrap();
        let names: Vec<&str> = doc.sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["Introduction", "Results"]);
        assert!(doc.sections[1].paras[0].text.contains("Ours | 95.2"));
    }

    // ---------- 切块 ----------

    #[test]
    fn chunk_records_ranges_and_uniqueness() {
        let mut paras = Vec::new();
        for i in 1..=12 {
            paras.push(Para { no: i, text: format!("para {i} {}", "x".repeat(80)) });
        }
        let doc = FullDoc {
            title: "T".into(),
            sections: vec![Section { name: "Body".into(), paras }],
        };
        let chunks = chunk_records("fulltext:s1:sig1", &doc);
        assert!(chunks.len() >= 2);
        assert_eq!(chunks[0].doc_id, "fulltext:s1:sig1");
        assert_eq!(chunks[0].para_start, Some(1));
        assert_eq!(chunks[0].id, "fulltext:s1:sig1#0000");
        assert!(chunks.iter().all(|c| c.tokens > 0));
        // 块 id 唯一
        let mut ids: Vec<_> = chunks.iter().map(|c| c.id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), chunks.len());
        // 段落范围连续覆盖
        assert_eq!(chunks.last().unwrap().para_end, Some(12));
    }

    #[test]
    fn chunk_records_no_cross_section() {
        let doc = FullDoc {
            title: "T".into(),
            sections: vec![
                Section { name: "A".into(), paras: vec![Para { no: 1, text: "a".repeat(100) }] },
                Section { name: "B".into(), paras: vec![Para { no: 2, text: "b".repeat(100) }] },
            ],
        };
        let chunks = chunk_records("fulltext:s1:sig1", &doc);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].section, "A");
        assert_eq!(chunks[1].section, "B");
        assert_eq!(chunks[1].para_start, Some(2));
        assert_eq!(chunks[1].para_end, Some(2));
    }

    // ---------- 地址解析 ----------

    #[test]
    fn arxiv_construction() {
        let mut p = Paper::default();
        p.pub_ref = "2401.12345".into();
        assert_eq!(maybe_arxiv_pdf(&p.pub_ref).as_deref(), Some("https://arxiv.org/pdf/2401.12345"));
        p.pub_ref = "arXiv:2401.12345v2".into();
        assert_eq!(maybe_arxiv_pdf(&p.pub_ref).as_deref(), Some("https://arxiv.org/pdf/2401.12345"));
        p.pub_ref = "10.1234/abc".into();
        assert!(maybe_arxiv_pdf(&p.pub_ref).is_none());
    }

    #[test]
    fn abs_url_to_pdf() {
        assert_eq!(abs_to_pdf("https://arxiv.org/abs/2401.12345"), "https://arxiv.org/pdf/2401.12345");
        assert_eq!(abs_to_pdf("https://example.com/a.pdf"), "https://example.com/a.pdf");
    }

    // ---------- read 的范围与目录 ----------

    fn write_session(root: &Path) {
        // 与 root_dir(project_root, session_id) 的层级一致：<root>/<会话>/.refs/<文献>/
        let dir = root.join("s1").join(".refs").join("abc");
        std::fs::create_dir_all(&dir).unwrap();
        let doc = sample_doc();
        std::fs::write(dir.join("fulltext.md"), render_md(&doc)).unwrap();
        let src = json!({ "ref": "10.1234/x", "title": "A Study", "chars": doc.chars(), "vector_state": "ok" });
        std::fs::write(dir.join("source.json"), serde_json::to_vec(&src).unwrap()).unwrap();
    }

    #[test]
    fn read_catalog_and_ranges() {
        let root = std::env::temp_dir().join(format!("qq_kft_read_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        write_session(&root);

        // 目录模式
        let v = read(&root, "s1", "10.1234/x", None, None, 4000).unwrap();
        assert_eq!(v["sections"].as_array().unwrap().len(), 2);

        // 章节 + 段落范围
        let v = read(&root, "s1", "A Study", Some("Introduction"), Some("2-3"), 4000).unwrap();
        assert_eq!(v["ok"], json!(true));
        let text = v["text"].as_str().unwrap();
        assert!(text.contains("[2] First paragraph."));
        assert!(text.contains("[3] Second paragraph."));

        // 不存在的章节如实报错
        let v = read(&root, "s1", "A Study", Some("Nope"), None, 4000).unwrap();
        assert_eq!(v["ok"], json!(false));

        // 查无此文献
        let e = read(&root, "s1", "nonexistent-paper", None, None, 4000);
        assert!(e.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
