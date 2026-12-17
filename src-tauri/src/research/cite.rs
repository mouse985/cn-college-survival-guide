//! 参考文献生成：文献元数据 → 标准引文条目与正文标注（对齐 xueshu/cite.py）
//!
//! 原则：字段缺就留空并显式提示（gaps），绝不编造作者、年份、页码。

use crate::research::paper::Paper;

fn is_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn is_initials(s: &str) -> bool {
    !s.is_empty() && s.len() <= 3 && s.chars().all(|c| c.is_ascii_uppercase())
}

/// 拆成 (姓, 名)。三种命名习惯分别处理：
/// - 中文名「张伟」：整体作为姓
/// - 西文名「Gabriele Corso」：末段是姓
/// - PubMed 风格「Li Y」：首段是姓，末段是名缩写
pub fn split_name(name: &str) -> (String, String) {
    let name = name.trim();
    if name.is_empty() {
        return (String::new(), String::new());
    }
    if is_cjk(name) {
        return (name.to_string(), String::new());
    }
    let parts: Vec<&str> = name.split_whitespace().collect();
    match parts.len() {
        1 => (name.to_string(), String::new()),
        2 if is_initials(parts[1]) => (parts[0].to_string(), parts[1].to_string()),
        _ => (
            parts.last().unwrap().to_string(),
            parts[..parts.len() - 1].join(" "),
        ),
    }
}

fn initials(given: &str) -> String {
    given
        .split_whitespace()
        .filter(|p| !p.is_empty())
        .map(|p| format!("{}.", p.chars().next().unwrap().to_uppercase()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// GB/T 7714：3 人以内全列，超出取前 3 后加「等」/「et al.」
fn authors_gb(authors: &[String]) -> String {
    if authors.is_empty() {
        return String::new();
    }
    let limit = 3;
    let mut out = Vec::new();
    for a in authors.iter().take(limit) {
        let (sur, given) = split_name(a);
        if !given.is_empty() {
            out.push(format!("{} {}", sur.to_uppercase(), initials(&given).replace('.', "")).trim().to_string());
        } else {
            out.push(sur);
        }
    }
    let mut s = out.join(", ");
    if authors.len() > limit {
        s += if is_cjk(&authors[0]) { "，等" } else { ", et al." };
    }
    s
}

fn authors_apa(authors: &[String]) -> String {
    if authors.is_empty() {
        return String::new();
    }
    let names: Vec<String> = authors
        .iter()
        .map(|a| {
            let (sur, given) = split_name(a);
            if given.is_empty() { sur } else { format!("{sur}, {}", initials(&given)) }
        })
        .collect();
    if names.len() == 1 {
        return names[0].clone();
    }
    format!("{}, & {}", names[..names.len() - 1].join(", "), names.last().unwrap())
}

fn authors_ieee(authors: &[String]) -> String {
    if authors.is_empty() {
        return String::new();
    }
    let limit = 6;
    let mut names = Vec::new();
    for a in authors.iter().take(limit) {
        let (sur, given) = split_name(a);
        names.push(if given.is_empty() { sur } else { format!("{} {}", initials(&given), sur) });
    }
    let mut s = names.join(", ");
    if authors.len() > limit {
        s += ", et al.";
    }
    s
}

fn authors_mla(authors: &[String]) -> String {
    if authors.is_empty() {
        return String::new();
    }
    let (sur, given) = split_name(&authors[0]);
    let first = if given.is_empty() { sur } else { format!("{sur}, {given}") };
    if authors.len() == 1 {
        return first;
    }
    format!("{first}, et al.")
}

/// GB/T 7714 的文献类型标识码
fn type_marker(p: &Paper) -> &'static str {
    let dt = p.doc_type.to_lowercase();
    if p.source == "arxiv" || dt.contains("preprint") {
        return "[EB/OL]";
    }
    if dt.contains("conference") || dt.contains("proceedings") {
        return "[C]";
    }
    if dt.contains("thesis") || dt.contains("dissertation") {
        return "[D]";
    }
    if dt.contains("book") && !dt.contains("chapter") {
        return "[M]";
    }
    "[J]"
}

/// gb7714（国标）格式
pub fn fmt_gb7714(p: &Paper) -> String {
    let au = authors_gb(&p.authors).trim_end_matches('.').to_string();
    let head = if au.is_empty() { String::new() } else { format!("{au}. ") };
    let mut s = format!("{head}{}{}", p.title, type_marker(p));
    if !p.journal.is_empty() {
        s.push_str(&format!(" {}", p.journal));
    }
    if !p.year.is_empty() {
        s.push_str(&format!(", {}", p.year));
        if !p.volume.is_empty() {
            s.push_str(&format!(", {}", p.volume));
            if !p.issue.is_empty() {
                s.push_str(&format!("({})", p.issue));
            }
        }
        if !p.pages.is_empty() {
            s.push_str(&format!(": {}", p.pages));
        }
    }
    while s.ends_with(',') || s.ends_with(' ') {
        s.pop();
    }
    s.push('.');
    if !p.doi.is_empty() {
        s.push_str(&format!(" DOI: {}.", p.doi));
    }
    s
}

/// APA 格式
pub fn fmt_apa(p: &Paper) -> String {
    let au = authors_apa(&p.authors);
    let year = if p.year.is_empty() { "n.d." } else { &p.year };
    let mut s = format!("{au} ({year}). {}.", p.title);
    if !p.journal.is_empty() {
        s.push_str(&format!(" {}", p.journal));
        if !p.volume.is_empty() {
            s.push_str(&format!(", {}", p.volume));
            if !p.issue.is_empty() {
                s.push_str(&format!("({})", p.issue));
            }
        }
        if !p.pages.is_empty() {
            s.push_str(&format!(", {}", p.pages));
        }
        s.push('.');
    }
    if !p.doi.is_empty() {
        s.push_str(&format!(" https://doi.org/{}", p.doi));
    } else if !p.pdf_url.is_empty() {
        s.push_str(&format!(" {}", p.pdf_url));
    }
    s
}

/// IEEE 格式（带序号）
pub fn fmt_ieee(p: &Paper, idx: usize) -> String {
    let au = authors_ieee(&p.authors);
    let mut s = format!("[{idx}] {au}, \"{}\",", p.title);
    if !p.journal.is_empty() {
        s.push_str(&format!(" {},", p.journal));
    }
    if !p.volume.is_empty() {
        s.push_str(&format!(" vol. {},", p.volume));
    }
    if !p.issue.is_empty() {
        s.push_str(&format!(" no. {},", p.issue));
    }
    if !p.pages.is_empty() {
        s.push_str(&format!(" pp. {},", p.pages));
    }
    if !p.year.is_empty() {
        s.push_str(&format!(" {}.", p.year));
    }
    s.trim_end_matches(',').to_string()
}

/// MLA 格式
pub fn fmt_mla(p: &Paper) -> String {
    let au = authors_mla(&p.authors);
    let mut s = format!("{}. \"{}.\" {}", au, p.title, p.journal);
    if !p.volume.is_empty() {
        s.push_str(&format!(", vol. {}", p.volume));
    }
    if !p.issue.is_empty() {
        s.push_str(&format!(", no. {}", p.issue));
    }
    if !p.year.is_empty() {
        s.push_str(&format!(", {}", p.year));
    }
    if !p.pages.is_empty() {
        s.push_str(&format!(", pp. {}", p.pages));
    }
    while s.ends_with(' ') || s.ends_with(',') {
        s.pop();
    }
    s.push('.');
    s
}

/// 正文标注：顺序编码制用 [n]，著者-年份制用 (作者, 年)
pub fn inline_label(p: &Paper, idx: usize, style: &str) -> String {
    if style == "gb7714" || style == "ieee" {
        return format!("[{idx}]");
    }
    let (sur, _) = split_name(p.authors.first().map(String::as_str).unwrap_or(""));
    if sur.is_empty() {
        return format!("[{idx}]");
    }
    let etal = if p.authors.len() > 2 { " et al." } else { "" };
    let year = if p.year.is_empty() { "n.d." } else { &p.year };
    format!("({sur}{etal}, {year})")
}

/// 唯一引用键：姓氏 + 年份 + 标题首词，冲突追加字母
pub fn cite_key(p: &Paper, used: &mut std::collections::HashSet<String>) -> String {
    let (sur, _) = split_name(p.authors.first().map(String::as_str).unwrap_or(""));
    let sur: String = sur.chars().filter(|c| c.is_ascii_alphabetic()).collect::<String>().to_lowercase();
    let sur = if sur.is_empty() { "anon".to_string() } else { sur };
    let year: String = p.year.chars().filter(|c| c.is_ascii_digit()).collect();
    let year = if year.is_empty() { "nd".to_string() } else { year };
    let word: String = p
        .title
        .split_whitespace()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_lowercase();
    let word = if word.is_empty() { "untitled".to_string() } else { word };
    let base = format!("{sur}{year}{word}");
    let mut k = base.clone();
    let mut i = 1;
    while used.contains(&k) {
        i += 1;
        k = format!("{}{}", base, char::from(b'a' + (i - 1) as u8));
    }
    used.insert(k.clone());
    k
}

/// 引文必需字段检查；缺失明确返回，不占位假装完整
pub fn gaps(p: &Paper) -> Vec<&'static str> {
    let mut miss = Vec::new();
    if p.title.is_empty() { miss.push("题名"); }
    if p.authors.is_empty() { miss.push("作者"); }
    if p.year.is_empty() { miss.push("年份"); }
    if p.journal.is_empty() { miss.push("刊名/出版者"); }
    miss
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_names_by_convention() {
        assert_eq!(split_name("张伟"), ("张伟".to_string(), String::new()));
        assert_eq!(split_name("Gabriele Corso"), ("Corso".to_string(), "Gabriele".to_string()));
        assert_eq!(split_name("Li Y"), ("Li".to_string(), "Y".to_string()));
    }

    #[test]
    fn gb7714_with_et_al() {
        let p = Paper {
            title: "Attention is all you need".into(),
            authors: vec!["Vaswani A".into(), "Shazeer N".into(), "Parmar N".into(), "Jones A".into()],
            year: "2017".into(),
            journal: "NeurIPS".into(),
            ..Default::default()
        };
        let s = fmt_gb7714(&p);
        assert!(s.contains("VASWANI A, SHAZEER N, PARMAR N, et al."));
        assert!(s.contains("[EB/OL]") == false);
    }

    #[test]
    fn arxiv_preprint_marks_ebol() {
        let p = Paper {
            title: "x".into(),
            source: "arxiv".into(),
            ..Default::default()
        };
        assert!(fmt_gb7714(&p).contains("[EB/OL]"));
    }

    #[test]
    fn cite_key_unique() {
        let mut used = std::collections::HashSet::new();
        let p = Paper { authors: vec!["Corso G".into()], year: "2024".into(), title: "Graph networks".into(), ..Default::default() };
        let k1 = cite_key(&p, &mut used);
        let k2 = cite_key(&p, &mut used);
        assert_eq!(k1, "corsondgraph"); // 无年份 → nd
        assert_eq!(k2, "corsondgraphb");
    }
}
