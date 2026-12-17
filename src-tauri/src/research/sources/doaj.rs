//! DOAJ：开放获取期刊目录，纯 OA，无被引数

use super::get_text;
use crate::error::{AppError, Result};
use crate::research::paper::Paper;
use std::path::Path;

pub async fn search(
    client: &reqwest::Client,
    keyword: &str,
    limit: usize,
    page: usize,
    snap_dir: Option<&Path>,
) -> Result<Vec<Paper>> {
    let page_num = page.max(1);
    let url = format!(
        "https://doaj.org/api/search/articles/{}?pageSize={limit}&page={page_num}",
        urlencoding::encode(keyword)
    );
    let body = get_text(client, &url).await?;
    super::snapshot(snap_dir, "doaj", "json", &body);
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
    let items = v["results"].as_array().cloned().unwrap_or_default();
    Ok(items.iter().map(map_item).collect())
}

fn map_item(it: &serde_json::Value) -> Paper {
    let b = &it["bibjson"];
    let mut p = Paper { source: "doaj".into(), citations: -1, ..Default::default() };
    p.title = b["title"].as_str().unwrap_or("").to_string();
    p.year = b["year"].as_str().unwrap_or("").to_string();
    p.journal = b["journal"]["title"].as_str().unwrap_or("").to_string();
    p.volume = b["journal"]["volume"].as_str().unwrap_or("").to_string();
    p.issue = b["journal"]["number"].as_str().unwrap_or("").to_string();
    p.abstract_text = b["abstract"].as_str().unwrap_or("").to_string();
    if let Some(authors) = b["author"].as_array() {
        for a in authors {
            if let Some(name) = a["name"].as_str() {
                p.authors.push(name.to_string());
            }
        }
    }
    if let Some(idents) = b["identifier"].as_array() {
        for i in idents {
            if i["type"].as_str() == Some("doi") {
                p.doi = i["id"].as_str().unwrap_or("").to_string();
                p.pub_ref = p.doi.clone();
            }
        }
    }
    if p.pub_ref.is_empty() {
        p.pub_ref = b["id"].as_str().unwrap_or("").to_string();
    }
    if let Some(links) = b["link"].as_array() {
        for l in links {
            if l["type"].as_str() == Some("fulltext") {
                p.pdf_url = l["url"].as_str().unwrap_or("").to_string();
            }
        }
    }
    p
}
