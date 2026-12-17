//! 学术源适配器：每个源一个文件，签名统一 `async fn search(...)`
//!
//! 真实性约定：只调官方公开接口；响应原文落盘 `raw/` 供回查；单源失败
//! 作为独立错误上报，不静默吞掉。

use crate::error::{AppError, Result};
use crate::research::paper::Paper;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub mod arxiv;
pub mod crossref;
pub mod doaj;
pub mod openalex;
pub mod pubmed;
pub mod pubscholar;

pub const UA: &str = "qingqian-research/1.0 (academic literature helper)";

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(UA)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .expect("reqwest client")
}

/// 单源检索结果：成功拿文献，失败带原因（两者可并存于一次聚合）
pub struct SourceOutcome {
    pub source: &'static str,
    pub papers: Vec<Paper>,
    pub error: Option<String>,
}

/// 内置学术平台（检索源）：id 固定，适配代码在各自模块；顺序即聚合展示顺序
pub const SOURCE_IDS: [&str; 6] = ["arxiv", "crossref", "pubmed", "openalex", "doaj", "pubscholar"];

/// 并行聚合已启用的源；任一源失败不影响其余。
/// `enabled` 来自科研配置 `sources` 字段（设置页学术平台区块管理，内置源不可删除只可停用）。
/// `app` 给需要内置浏览器引导的源（pubscholar 的指纹/XSRF 从真实页面取）；
/// None 时这类源各自报错，不影响其余源。
pub async fn search_all(
    app: Option<&tauri::AppHandle>,
    client: &reqwest::Client,
    keyword: &str,
    limit: usize,
    page: usize,
    snapshot_dir: Option<&Path>,
    enabled: &[String],
) -> Vec<SourceOutcome> {
    let on = |id: &str| enabled.iter().any(|s| s == id);
    let kw = keyword.to_string();
    let snap = snapshot_dir.map(|p| p.to_path_buf());
    let (a, b, c, d, e, f) = tokio::join!(
        wrap_opt("arxiv", on("arxiv"), arxiv::search(client, &kw, limit, page, snap.as_deref())),
        wrap_opt("crossref", on("crossref"), crossref::search(client, &kw, limit, page, snap.as_deref())),
        wrap_opt("pubmed", on("pubmed"), pubmed::search(client, &kw, limit, page, snap.as_deref())),
        wrap_opt("openalex", on("openalex"), openalex::search(client, &kw, limit, page, snap.as_deref())),
        wrap_opt("doaj", on("doaj"), doaj::search(client, &kw, limit, page, snap.as_deref())),
        wrap_opt("pubscholar", on("pubscholar"), pubscholar::search(app, client, &kw, limit, page, snap.as_deref())),
    );
    vec![a, b, c, d, e, f].into_iter().flatten().collect()
}

/// 未启用的源不发请求、不出现在结果里；启用的走 wrap
async fn wrap_opt(
    name: &'static str,
    on: bool,
    fut: impl std::future::Future<Output = Result<Vec<Paper>>>,
) -> Option<SourceOutcome> {
    if !on {
        return None;
    }
    Some(wrap(name, fut).await)
}

/// 单源结果包装：成功拿文献，失败带原因（两者可并存于一次聚合）
async fn wrap(
    name: &'static str,
    fut: impl std::future::Future<Output = Result<Vec<Paper>>>,
) -> SourceOutcome {
    match fut.await {
        Ok(papers) => SourceOutcome { source: name, papers, error: None },
        Err(e) => SourceOutcome { source: name, papers: Vec::new(), error: Some(e.to_string()) },
    }
}

/// GET 并取回文本；HTTP 非 2xx 直接报错（带状态码与响应片段）
pub async fn get_text(client: &reqwest::Client, url: &str) -> Result<String> {
    let t0 = crate::diag::now_ms();
    let resp = client.get(url).send().await.map_err(|e| AppError::Http(e.to_string()))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| AppError::Http(e.to_string()))?;
    crate::diag::log(
        "research",
        &format!(
            "[lat] 网络 {}B {}ms {}",
            text.len(),
            crate::diag::now_ms() - t0,
            url.chars().take(100).collect::<String>()
        ),
    );
    if !status.is_success() {
        return Err(AppError::Http(format!(
            "{url} → HTTP {status}: {}",
            text.chars().take(200).collect::<String>()
        )));
    }
    Ok(text)
}

/// 原始响应快照：`raw/<source>_<ts>.<ext>`，供归一化失真时回查
pub fn snapshot(dir: Option<&Path>, source: &str, ext: &str, body: &str) {
    let Some(dir) = dir else { return };
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let path = dir.join(format!("{source}_{ts}.{ext}"));
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(path, body);
}

/// 清理摘要里的 JATS/HTML 标签与空白
pub fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// OpenAlex 的 abstract_inverted_index → 原文
pub fn invert_to_text(map: &serde_json::Map<String, serde_json::Value>) -> String {
    let mut words: Vec<(usize, &str)> = Vec::new();
    for (w, pos) in map {
        if let Some(arr) = pos.as_array() {
            for p in arr {
                if let Some(i) = p.as_u64() {
                    words.push((i as usize, w));
                }
            }
        }
    }
    words.sort_by_key(|(i, _)| *i);
    words.into_iter().map(|(_, w)| w).collect::<Vec<_>>().join(" ")
}
