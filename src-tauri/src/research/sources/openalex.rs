//! OpenAlex：学术图谱，被引数 + 开放获取直链 + 引用网络扩展

use super::{get_text, invert_to_text};
use crate::error::{AppError, Result};
use crate::research::paper::Paper;

pub async fn search(
    client: &reqwest::Client,
    keyword: &str,
    limit: usize,
    page: usize,
    snap_dir: Option<&std::path::Path>,
) -> Result<Vec<Paper>> {
    // OpenAlex 已下线 offset 分页（请求直接 HTTP 400），只支持 cursor：
    // 从首页游标 "*" 起，逐页跟随 meta.next_cursor 走到目标页。
    // page=1 只发一次请求（默认路径，与聚合检索的实际用法一致）。
    let target = page.max(1);
    let mut cursor: Option<String> = Some("*".to_string());
    let mut results: Vec<serde_json::Value> = Vec::new();
    for _p in 1..=target {
        let Some(cur) = cursor.clone() else {
            break; // 到末页：meta.next_cursor 为空
        };
        let url = format!(
            "https://api.openalex.org/works?search={}&per-page={limit}&cursor={}&mailto=qingqian@local",
            urlencoding::encode(keyword),
            urlencoding::encode(&cur),
        );
        let body = get_text(client, &url).await?;
        super::snapshot(snap_dir, "openalex", "json", &body);
        let v: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
        results = v["results"].as_array().cloned().unwrap_or_default();
        cursor = v["meta"]["next_cursor"].as_str().map(String::from);
        // 这一页已经不满 per-page，说明没有下一页，不再空走游标
        if results.len() < limit {
            break;
        }
    }
    Ok(results.iter().map(map_work).collect())
}

/// W 编号 / DOI 单查（cite_fetch 回源核验）
pub async fn lookup(client: &reqwest::Client, id: &str) -> Result<Option<Paper>> {
    let url = format!(
        "https://api.openalex.org/works/{}?mailto=qingqian@local",
        urlencoding::encode(id.trim())
    );
    let body = match get_text(client, &url).await {
        Ok(b) => b,
        Err(e) if e.to_string().contains("404") => return Ok(None),
        Err(e) => return Err(e),
    };
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
    Ok(Some(map_work(&v)))
}

/// 引用网络扩展：references / citations / related
pub async fn expand(
    client: &reqwest::Client,
    seed_ref: &str,
    kind: &str,
    limit: usize,
) -> Result<Vec<Paper>> {
    // OpenAlex 内部用 W 编号；DOI 也能直接作 id 用
    let seed = seed_ref.trim().to_string();
    let papers = match kind {
        "references" => {
            let url = format!(
                "https://api.openalex.org/works/{}?mailto=qingqian@local",
                urlencoding::encode(&seed)
            );
            let body = get_text(client, &url).await?;
            let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
            let refs = v["referenced_works"].as_array().cloned().unwrap_or_default();
            fetch_by_ids(client, &refs, limit).await
        }
        "citations" => {
            // cites: 过滤器只认 OpenAlex id；DOI 先解析成 W 编号
            let wid = ensure_w_id(client, &seed).await?;
            let url = format!(
                "https://api.openalex.org/works?filter=cites:{wid}&per-page={limit}&mailto=qingqian@local"
            );
            let body = get_text(client, &url).await?;
            let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
            let items = v["results"].as_array().cloned().unwrap_or_default();
            Ok(items.iter().map(map_work).collect())
        }
        "related" => {
            let url = format!(
                "https://api.openalex.org/works/{}?mailto=qingqian@local",
                urlencoding::encode(&seed)
            );
            let body = get_text(client, &url).await?;
            let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
            let refs = v["related_works"].as_array().cloned().unwrap_or_default();
            fetch_by_ids(client, &refs, limit).await
        }
        other => Err(AppError::Api(format!(
            "未知的扩展方向: {other:?}，只接受 references/citations/related"
        )))?,
    };
    papers
}

async fn ensure_w_id(client: &reqwest::Client, seed: &str) -> Result<String> {
    if seed.starts_with('W') && seed[1..].chars().all(|c| c.is_ascii_digit()) {
        return Ok(seed.to_string());
    }
    // DOI → W 编号
    let url = format!(
        "https://api.openalex.org/works/{}?mailto=qingqian@local",
        urlencoding::encode(seed)
    );
    let body = get_text(client, &url).await?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
    let id = v["id"].as_str().unwrap_or("");
    Ok(id.rsplit('/').next().unwrap_or("").to_string())
}

async fn fetch_by_ids(
    client: &reqwest::Client,
    ids: &[serde_json::Value],
    limit: usize,
) -> Result<Vec<Paper>> {
    let list: Vec<String> = ids
        .iter()
        .filter_map(|v| v.as_str())
        .map(|s| s.rsplit('/').next().unwrap_or("").to_string())
        .filter(|s| !s.is_empty())
        .take(limit)
        .collect();
    if list.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!(
        "https://api.openalex.org/works?filter=openalex:{}&per-page={limit}&mailto=qingqian@local",
        list.join("|")
    );
    let body = get_text(client, &url).await?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
    let items = v["results"].as_array().cloned().unwrap_or_default();
    Ok(items.iter().map(map_work).collect())
}

fn map_work(w: &serde_json::Value) -> Paper {
    let mut p = Paper { source: "openalex".into(), citations: -1, ..Default::default() };
    p.title = w["display_name"].as_str().unwrap_or("").to_string();
    p.year = w["publication_year"].as_u64().map(|y| y.to_string()).unwrap_or_default();
    p.citations = w["cited_by_count"].as_i64().unwrap_or(-1);
    p.doi = w["doi"].as_str().unwrap_or("").trim_start_matches("https://doi.org/").to_string();
    p.pub_ref = w["ids"]["openalex"]
        .as_str()
        .and_then(|s| s.rsplit('/').next())
        .unwrap_or("")
        .to_string();
    if p.pub_ref.is_empty() {
        p.pub_ref = p.doi.clone();
    }
    p.pdf_url = w["open_access"]["oa_url"].as_str().unwrap_or("").to_string();
    p.journal = w["primary_location"]["source"]["display_name"]
        .as_str()
        .unwrap_or("")
        .to_string();
    p.volume = w["biblio"]["volume"].as_str().unwrap_or("").to_string();
    p.issue = w["biblio"]["issue"].as_str().unwrap_or("").to_string();
    p.pages = first_last_pages(w);
    if let Some(authors) = w["authorships"].as_array() {
        for a in authors {
            if let Some(name) = a["author"]["display_name"].as_str() {
                p.authors.push(name.to_string());
            }
        }
    }
    if let Some(inv) = w["abstract_inverted_index"].as_object() {
        p.abstract_text = invert_to_text(inv);
    }
    p
}

fn first_last_pages(w: &serde_json::Value) -> String {
    let f = w["biblio"]["first_page"].as_str().unwrap_or("");
    let l = w["biblio"]["last_page"].as_str().unwrap_or("");
    if f.is_empty() {
        return String::new();
    }
    if f == l { f.to_string() } else { format!("{f}-{l}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconstructs_inverted_abstract() {
        let mut map = serde_json::Map::new();
        map.insert("Graph".into(), serde_json::json!([0]));
        map.insert("neural".into(), serde_json::json!([1]));
        map.insert("networks".into(), serde_json::json!([2]));
        assert_eq!(invert_to_text(&map), "Graph neural networks");
    }
}
