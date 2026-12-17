//! PubMed：两步式（esearch → esummary），摘要走 efetch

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
    let retstart = (page.saturating_sub(1)) * limit;
    // 第一步：检索 PMID
    let esearch = format!(
        "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esearch.fcgi?db=pubmed&term={}&retmode=json&retmax={limit}&retstart={retstart}",
        urlencoding::encode(keyword)
    );
    let body = get_text(client, &esearch).await?;
    super::snapshot(snap_dir, "pubmed_esearch", "json", &body);
    let v: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
    let ids: Vec<String> = v["esearchresult"]["idlist"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    // 第二步：批量取元数据
    let esummary = format!(
        "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi?db=pubmed&retmode=json&id={}",
        ids.join(",")
    );
    let body = get_text(client, &esummary).await?;
    super::snapshot(snap_dir, "pubmed_esummary", "json", &body);
    let v: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
    let mut papers: Vec<Paper> = ids
        .iter()
        .filter_map(|id| map_summary(id, &v["result"][id]))
        .collect();

    // 第三步：批量补全文摘要（efetch 只出 XML）
    let abstracts = fetch_abstracts(client, &ids, snap_dir).await?;
    for p in papers.iter_mut() {
        if let Some(ab) = abstracts.get(&p.pub_ref) {
            p.abstract_text = ab.clone();
        }
    }
    Ok(papers)
}

/// PMID 单查（cite_fetch 回源核验）：esummary + efetch 补摘要
pub async fn lookup(client: &reqwest::Client, pmid: &str) -> Result<Option<Paper>> {
    if !pmid.chars().all(|c| c.is_ascii_digit()) {
        return Ok(None);
    }
    let ids = vec![pmid.to_string()];
    let esummary = format!(
        "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi?db=pubmed&retmode=json&id={pmid}"
    );
    let body = get_text(client, &esummary).await?;
    let v: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| AppError::Api(e.to_string()))?;
    let Some(mut p) = map_summary(pmid, &v["result"][pmid]) else {
        return Ok(None);
    };
    let abstracts = fetch_abstracts(client, &ids, None).await?;
    if let Some(ab) = abstracts.get(pmid) {
        p.abstract_text = ab.clone();
    }
    Ok(Some(p))
}

fn map_summary(id: &str, d: &serde_json::Value) -> Option<Paper> {
    if !d.is_object() {
        return None;
    }
    let mut p = Paper { source: "pubmed".into(), citations: -1, ..Default::default() };
    p.pub_ref = id.to_string();
    p.title = d["title"].as_str().unwrap_or("").trim_end_matches('.').to_string();
    p.year = d["pubdate"].as_str().map(|s| s.chars().take(4).collect()).unwrap_or_default();
    p.journal = d["source"].as_str().unwrap_or("").to_string();
    p.volume = d["volume"].as_str().unwrap_or("").to_string();
    p.issue = d["issue"].as_str().unwrap_or("").to_string();
    p.pages = d["pages"].as_str().unwrap_or("").to_string();
    p.doi = d["docdoi"].as_str().unwrap_or("").to_string();
    if p.doi.is_empty() {
        p.doi = d["elocationid"]
            .as_str()
            .unwrap_or("")
            .strip_prefix("doi:")
            .unwrap_or("")
            .to_string();
    }
    if let Some(authors) = d["authors"].as_array() {
        for a in authors {
            if let Some(name) = a["name"].as_str() {
                p.authors.push(name.to_string());
            }
        }
    }
    Some(p)
}

async fn fetch_abstracts(
    client: &reqwest::Client,
    ids: &[String],
    snap_dir: Option<&Path>,
) -> Result<std::collections::HashMap<String, String>> {
    let url = format!(
        "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/efetch.fcgi?db=pubmed&retmode=xml&id={}",
        ids.join(",")
    );
    let body = get_text(client, &url).await?;
    super::snapshot(snap_dir, "pubmed_efetch", "xml", &body);
    Ok(parse_efetch(&body))
}

/// 从 PubmedArticleSet XML 抽 (pmid → abstract)
fn parse_efetch(body: &str) -> std::collections::HashMap<String, String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(body);
    reader.config_mut().trim_text(false);

    let mut out = std::collections::HashMap::new();
    let mut pmid = String::new();
    let mut in_abstract = false;
    let mut buf = String::new();
    let mut last = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "Abstract" {
                    in_abstract = true;
                    buf.clear();
                }
                last = name;
            }
            Ok(Event::Text(t)) => {
                let s = String::from_utf8_lossy(&t).into_owned();
                match (last.as_str(), in_abstract) {
                    ("PMID", false) => pmid = s.trim().to_string(),
                    (_, true) => buf.push_str(s.trim()),
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "Abstract" {
                    in_abstract = false;
                    if !pmid.is_empty() && !buf.trim().is_empty() {
                        out.insert(pmid.clone(), buf.trim().to_string());
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_efetch_abstracts() {
        let xml = r#"<PubmedArticleSet>
        <PubmedArticle><MedlineCitation><PMID>43162162</PMID>
        <Article><Abstract><AbstractText>Pulmonary cryptococcosis is heterogeneous.</AbstractText></Abstract></Article>
        </MedlineCitation></PubmedArticle></PubmedArticleSet>"#;
        let m = parse_efetch(xml);
        assert_eq!(m.get("43162162").map(String::as_str), Some("Pulmonary cryptococcosis is heterogeneous."));
    }
}

