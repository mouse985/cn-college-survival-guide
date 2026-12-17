//! 文献统一数据模型：字段对齐 xueshu/common.py 的 Paper

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Paper {
    /// 文献题名
    pub title: String,
    /// 作者（原始顺序；解析姓用 [`crate::research::cite`] 的启发式）
    #[serde(default)]
    pub authors: Vec<String>,
    /// 年份；未知为空串
    #[serde(default)]
    pub year: String,
    /// 摘要
    #[serde(default)]
    pub abstract_text: String,
    /// DOI（无则空）
    #[serde(default)]
    pub doi: String,
    /// 源内标识（arXiv id / OpenAlex W 编号 / PMID / Crossref DOI）
    #[serde(default)]
    pub pub_ref: String,
    /// 来源名（arxiv/crossref/pubmed/openalex/doaj）
    #[serde(default)]
    pub source: String,
    /// 开放获取 PDF 直链（无则空）
    #[serde(default)]
    pub pdf_url: String,
    /// 期刊名
    #[serde(default)]
    pub journal: String,
    #[serde(default)]
    pub volume: String,
    #[serde(default)]
    pub issue: String,
    #[serde(default)]
    pub pages: String,
    /// 被引数；-1 = 源不提供（如实标注，不推断）
    #[serde(default)]
    pub citations: i64,
    /// 文献类型（citation-ts 风格：article-journal / chapter / book / paper-conference）
    #[serde(default)]
    pub doc_type: String,
}

impl Paper {
    /// 去重用的标题指纹：小写、只留字母数字
    pub fn title_fingerprint(&self) -> String {
        self.title
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect()
    }

    /// 归一化 DOI：小写、去掉 https://doi.org/ 前缀
    pub fn normalized_doi(&self) -> String {
        let d = self.doi.trim().to_lowercase();
        d.strip_prefix("https://doi.org/")
            .unwrap_or(&d)
            .trim_start_matches("doi.org/")
            .to_string()
    }

    /// 融合时的主键：DOI 优先（全局唯一），无 DOI 用标题指纹。
    /// 与 xueshu/merge.py 语义一致；返回 None 表示无标题无 DOI 的脏条目，融合时直接丢弃。
    pub fn merge_key(&self) -> Option<String> {
        let doi = self.normalized_doi();
        if !doi.is_empty() {
            return Some(format!("doi:{doi}"));
        }
        let t = self.title_fingerprint();
        if t.is_empty() { None } else { Some(format!("title:{t}")) }
    }

    /// 会话池签名：与 xueshu/state.py 一致（DOI → ref → 标题），用于池内去重
    pub fn pool_sig(&self) -> Option<String> {
        let doi = self.normalized_doi();
        if !doi.is_empty() {
            return Some(doi);
        }
        let r = self.pub_ref.trim();
        if !r.is_empty() {
            return Some(r.to_string());
        }
        let t = self.title.trim().to_lowercase();
        if t.is_empty() { None } else { Some(t) }
    }
}
