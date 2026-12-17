//! arXiv 预印本：官方 Atom API。预印本无被引数（如实 -1），PDF 可直下

use super::{get_text, snapshot};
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
    let start = (page.saturating_sub(1)) * limit;
    let url = format!(
        "http://export.arxiv.org/api/query?search_query=all:{}&start={start}&max_results={limit}",
        urlencoding::encode(keyword)
    );
    let body = get_text(client, &url).await?;
    snapshot(snap_dir, "arxiv", "xml", &body);
    parse_atom(&body)
}

/// arXiv id 单查（cite_fetch 回源核验）
pub async fn lookup(client: &reqwest::Client, id: &str) -> Result<Option<Paper>> {
    let url = format!(
        "http://export.arxiv.org/api/query?id_list={}",
        urlencoding::encode(id.trim())
    );
    let body = get_text(client, &url).await?;
    let papers = parse_atom(&body)?;
    Ok(papers.into_iter().next())
}

/// 最小 Atom 解析：只关心 entry 内的 title/summary/published/author/id/link
fn parse_atom(body: &str) -> Result<Vec<Paper>> {
    let mut reader = quick_xml::Reader::from_str(body);
    reader.config_mut().trim_text(false);

    let mut papers = Vec::new();
    let mut cur: Option<Paper> = None;
    let mut in_entry = false;
    let mut tag_stack: Vec<String> = Vec::new();
    let mut text_buf = String::new();
    let mut last_tag = String::new();

    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "entry" {
                    in_entry = true;
                    cur = Some(Paper { citations: -1, source: "arxiv".into(), ..Default::default() });
                }
                // PDF 直链：<link rel="related" type="application/pdf" href="..."/>
                if in_entry && name == "link" {
                    let rel = e.attributes().flatten().find(|a| a.key.as_ref() == b"rel");
                    let typ = e.attributes().flatten().find(|a| a.key.as_ref() == b"type");
                    let href = e.attributes().flatten().find(|a| a.key.as_ref() == b"href");
                    if let (Some(_), Some(href)) = (rel, href) {
                        if typ
                            .map(|t| t.value.as_ref() == b"application/pdf")
                            .unwrap_or(false)
                        {
                            if let Some(p) = cur.as_mut() {
                                p.pdf_url = String::from_utf8_lossy(&href.value).to_string();
                            }
                        }
                    }
                }
                tag_stack.push(name.clone());
                last_tag = name;
                text_buf.clear();
            }
            Ok(quick_xml::events::Event::Text(t)) => {
                if in_entry {
                    // arXiv Atom 是 UTF-8，直接按字节转字符串（不依赖 encoding feature）
                    text_buf.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Ok(quick_xml::events::Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let content = text_buf.trim().to_string();
                if in_entry {
                    if let Some(p) = cur.as_mut() {
                        match last_tag.as_str() {
                            "title" if name == "title" && !content.is_empty() => {
                                // entry 的 title 与总 feed title 区分：in_entry 已保证
                                p.title = content;
                            }
                            "summary" => p.abstract_text = content,
                            "published" => {
                                p.year = content.chars().take(4).collect();
                            }
                            "id" => {
                                // http://arxiv.org/abs/2301.00001v1 → 2301.00001v1
                                p.pub_ref = content.rsplit('/').next().unwrap_or("").to_string();
                            }
                            "doi" => p.doi = content,
                            "name" => p.authors.push(content),
                            _ => {}
                        }
                    }
                }
                if name == "entry" {
                    in_entry = false;
                    if let Some(p) = cur.take() {
                        if !p.title.is_empty() {
                            papers.push(p);
                        }
                    }
                }
                tag_stack.pop();
                last_tag = tag_stack.last().cloned().unwrap_or_default();
                text_buf.clear();
            }
            Ok(quick_xml::events::Event::Eof) => break,
            Err(e) => return Err(AppError::Api(format!("arXiv XML 解析失败: {e}"))),
            _ => {}
        }
    }
    Ok(papers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_atom_entries() {
        let body = r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>Feed</title>
        <entry><id>http://arxiv.org/abs/2301.00001v1</id>
        <title>NFTrig</title>
        <published>2023-01-01T00:00:00Z</published>
        <summary>An app.</summary>
        <author><name>Alice Wang</name></author>
        <link rel="related" type="application/pdf" href="https://arxiv.org/pdf/2301.00001v1"/>
        </entry></feed>"#;
        let papers = parse_atom(body).unwrap();
        assert_eq!(papers.len(), 1);
        let p = &papers[0];
        assert_eq!(p.title, "NFTrig");
        assert_eq!(p.pub_ref, "2301.00001v1");
        assert_eq!(p.year, "2023");
        assert_eq!(p.authors, vec!["Alice Wang"]);
        assert_eq!(p.pdf_url, "https://arxiv.org/pdf/2301.00001v1");
        assert_eq!(p.citations, -1);
        assert_eq!(p.source, "arxiv");
    }
}
