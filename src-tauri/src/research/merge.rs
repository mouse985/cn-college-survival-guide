//! 多源融合：去重 → 合并 → 过滤 → 排序（对齐 xueshu/merge.py）
//!
//! 去重原理：DOI 是全局唯一编号，有 DOI 用 DOI 做键；没有 DOI 用标题指纹
//! （小写、只留字母数字，抹平空格与标点差异）。无标题无 DOI 的脏条目直接丢弃。

use crate::research::paper::Paper;
use crate::research::sources::SourceOutcome;

/// 把各源结果融合成一份清单，保持首次出现顺序
pub fn fuse(outcomes: &[SourceOutcome]) -> Vec<Paper> {
    let mut groups: Vec<(String, Paper)> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for oc in outcomes {
        for p in &oc.papers {
            let Some(key) = p.merge_key() else { continue };
            match index.get(&key) {
                Some(&i) => groups[i].1 = merge_two(&groups[i].1, p),
                None => {
                    groups.push((key.clone(), p.clone()));
                    index.insert(key, groups.len() - 1);
                }
            }
        }
    }
    groups.into_iter().map(|(_, p)| p).collect()
}

/// 把 other 并入 base：文本取更完整的，作者/年份取非空，被引取更大值
fn merge_two(base: &Paper, other: &Paper) -> Paper {
    let mut out = base.clone();
    if out.title.chars().count() < other.title.chars().count() {
        out.title = other.title.clone();
    }
    if out.abstract_text.chars().count() < other.abstract_text.chars().count() {
        out.abstract_text = other.abstract_text.clone();
    }
    if out.journal.is_empty() { out.journal = other.journal.clone(); }
    if out.authors.is_empty() { out.authors = other.authors.clone(); }
    if out.year.is_empty() { out.year = other.year.clone(); }
    if out.doi.is_empty() { out.doi = other.doi.clone(); }
    if out.pub_ref.is_empty() { out.pub_ref = other.pub_ref.clone(); }
    if out.pdf_url.is_empty() { out.pdf_url = other.pdf_url.clone(); }
    if out.volume.is_empty() { out.volume = other.volume.clone(); }
    if out.issue.is_empty() { out.issue = other.issue.clone(); }
    if out.pages.is_empty() { out.pages = other.pages.clone(); }
    if out.doc_type.is_empty() { out.doc_type = other.doc_type.clone(); }
    out.citations = out.citations.max(other.citations);
    out
}

/// 过滤条件（与 search_literature 工具参数一一对应）
#[derive(Default, Clone, Copy)]
pub struct Filters {
    pub min_year: i64,
    pub max_year: i64,
    pub open_only: bool,
    pub has_abstract: bool,
}

pub fn apply_filters(items: Vec<Paper>, f: &Filters) -> Vec<Paper> {
    items
        .into_iter()
        .filter(|p| {
            let y: i64 = p.year.parse().unwrap_or(0);
            if f.min_year > 0 && y < f.min_year {
                return false;
            }
            if f.max_year > 0 && (y == 0 || y > f.max_year) {
                return false;
            }
            if f.open_only && p.pdf_url.is_empty() {
                return false;
            }
            if f.has_abstract && p.abstract_text.is_empty() {
                return false;
            }
            true
        })
        .collect()
}

/// 排序：relevance 看被引与年份（多源去重后命中数信息已并入 citations 取大）
pub fn sort_items(items: &mut [Paper], mode: &str) {
    match mode {
        "year" => items.sort_by(|a, b| b.year.cmp(&a.year)),
        "citations" => items.sort_by(|a, b| b.citations.cmp(&a.citations)),
        // 默认 relevance：被引高、年份新、有 OA 直链的排前
        _ => items.sort_by(|a, b| {
            b.citations
                .cmp(&a.citations)
                .then_with(|| b.year.cmp(&a.year))
                // a 有直链时 (!a)=false < (!b)=true → Less → a 排前
                .then_with(|| (!a.pdf_url.is_empty()).cmp(&(!b.pdf_url.is_empty())))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paper(title: &str, doi: &str, citations: i64, year: &str) -> Paper {
        Paper {
            title: title.into(),
            doi: doi.into(),
            citations,
            year: year.into(),
            ..Default::default()
        }
    }

    #[test]
    fn fuses_by_doi_then_title() {
        let mut a = paper("Same Title!", "10.1/x", 5, "2024");
        a.abstract_text = "short".into();
        let mut b = paper("Same Title", "10.1/x", 12, "");
        b.abstract_text = "the longer abstract wins".into();
        let mut c = paper("Same   Title", "", 3, "2024");
        c.doi = String::new();
        let oc = |ps: Vec<Paper>| SourceOutcome { source: "t", papers: ps, error: None };
        let fused = fuse(&[oc(vec![a]), oc(vec![b]), oc(vec![c])]);
        assert_eq!(fused.len(), 1, "DOI 相同合并；标题指纹相同（标点/空格抹平）也合并");
        assert_eq!(fused[0].citations, 12, "被引取更大值");
        assert_eq!(fused[0].abstract_text, "the longer abstract wins");
    }

    #[test]
    fn drops_dirty_entries_without_title_or_doi() {
        let dirty = Paper { authors: vec!["x".into()], ..Default::default() };
        let oc = SourceOutcome { source: "t", papers: vec![dirty], error: None };
        assert!(fuse(&[oc]).is_empty());
    }

    #[test]
    fn filters_by_year_and_open() {
        let mut items = vec![
            paper("A", "", 1, "2019"),
            paper("B", "", 1, "2024"),
            paper("C", "", 1, ""),
        ];
        items[1].pdf_url = "https://x".into();
        let f = Filters { min_year: 2020, max_year: 0, open_only: true, has_abstract: false };
        let out = apply_filters(items, &f);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title, "B");
    }
}
