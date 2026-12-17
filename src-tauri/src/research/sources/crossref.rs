//! Crossref：DOI 全球注册处，元数据最规范

use super::{get_text, strip_tags};
use crate::error::Result;
use crate::research::paper::Paper;
use std::path::Path;

pub async fn search(
    client: &reqwest::Client,
    keyword: &str,
    limit: usize,
    page: usize,
    snap_dir: Option<&Path>,
) -> Result<Vec<Paper>> {
    let offset = (page.saturating_sub(1)) * limit;
    let url = format!(
        "https://api.crossref.org/works?query={}&rows={limit}&offset={offset}",
        urlencoding::encode(keyword)
    );
    let body = get_text(client, &url).await?;
    super::snapshot(snap_dir, "crossref", "json", &body);
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| crate::error::AppError::Api(e.to_string()))?;
    let items = v["message"]["items"].as_array().cloned().unwrap_or_default();
    Ok(items.iter().map(map_item).collect())
}

/// DOI 单查（cite_fetch 回源核验）；查无此 DOI 由 HTTP 404 → get_text 报错，
/// 错误如实上抛（网络失败与「查无文献」在上层统一按 errors 记录，不静默吞）
pub async fn lookup(client: &reqwest::Client, doi: &str) -> Result<Option<Paper>> {
    let url = format!("https://api.crossref.org/works/{}", urlencoding::encode(doi));
    let body = match super::get_text(client, &url).await {
        Ok(b) => b,
        Err(e) if e.to_string().contains("404") => return Ok(None),
        Err(e) => return Err(e),
    };
    let v: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| crate::error::AppError::Api(e.to_string()))?;
    Ok(Some(map_item(&v["message"])))
}

fn map_item(it: &serde_json::Value) -> Paper {
    let mut p = Paper {
        source: "crossref".into(),
        citations: -1,
        ..Default::default()
    };
    p.title = it["title"].as_array().and_then(|a| a.first())
        .and_then(|x| x.as_str()).unwrap_or("").to_string();
    p.doi = it["DOI"].as_str().unwrap_or("").to_string();
    p.pub_ref = p.doi.clone();
    p.year = it["issued"]["date-parts"][0][0]
        .as_u64().map(|y| y.to_string()).unwrap_or_default();
    p.journal = it["container-title"].as_array().and_then(|a| a.first())
        .and_then(|x| x.as_str()).unwrap_or("").to_string();
    p.volume = it["volume"].as_str().unwrap_or("").to_string();
    p.issue = it["issue"].as_str().unwrap_or("").to_string();
    p.pages = it["page"].as_str().unwrap_or("").to_string();
    p.citations = it["is-referenced-by-count"].as_i64().unwrap_or(-1);
    p.abstract_text = strip_tags(it["abstract"].as_str().unwrap_or(""));
    if let Some(authors) = it["author"].as_array() {
        for a in authors {
            let given = a["given"].as_str().unwrap_or("");
            let family = a["family"].as_str().unwrap_or("");
            let name = if given.is_empty() { family.to_string() } else { format!("{given} {family}") };
            if !name.trim().is_empty() {
                p.authors.push(name);
            }
        }
    }
    // 文献类型 → 中文习惯标注（按 Crossref type 映射，未知的如实留空）
    let t = it["type"].as_str().unwrap_or("");
    p.doc_type = match t {
        "journal-article" => "article-journal".into(),
        "book-chapter" => "chapter".into(),
        "book" => "book".into(),
        "proceedings-article" => "paper-conference".into(),
        _ => t.to_string(),
    };
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_crossref_item() {
        let it: serde_json::Value = serde_json::json!({
            "title": ["Graph neural networks"],
            "DOI": "10.1038/s43586-024-00294-7",
            "issued": {"date-parts": [[2024, 4]]},
            "container-title": ["Nature Reviews Methods Primers"],
            "volume": "4", "issue": "1", "page": "17",
            "is-referenced-by-count": 12,
            "author": [{"given": "Gabriele", "family": "Corso"}],
            "type": "journal-article"
        });
        let p = map_item(&it);
        assert_eq!(p.title, "Graph neural networks");
        assert_eq!(p.year, "2024");
        assert_eq!(p.authors, vec!["Gabriele Corso"]);
        assert_eq!(p.citations, 12);
        assert_eq!(p.doc_type, "article-journal");
    }
}
