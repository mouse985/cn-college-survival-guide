//! 归一化：把来源里的「脏文本」变成可交付的题干
//!
//! 设计见 `docs/主控智能体-设计.md` 第 4 节。这里只做确定性处理：
//! - 去 HTML 标签、还原实体（`&lt;` / `&#60;` / `&#x3C;`，含多层转义）；
//! - 压缩空白，保留段落；
//! - 给脚手架一个确定性提示（是否像官方空实现），最终标注仍由抽取/主控判断。
//!
//! 注意：这里**不处理** `\u003c` 这类 JSON Unicode 转义。那是写回层的平台协议
//! （见 `Site::needs_unicode_shield`），与题干清洗无关，混在一起会把两类问题
//! 搅成同一件事。

/// 清洗题干：去标签 → 还原实体 → 压缩空白
pub fn normalize_stem(raw: &str) -> String {
    let without_tags = strip_tags(raw);
    let (decoded, _) = decode_entities(&without_tags);
    collapse_whitespace(&decoded)
}

/// 去掉 HTML 标签
///
/// 块级标签（br/p/div/li/tr/标题）转成换行，其余标签直接丢弃；
/// 未闭合的 `<` 当普通字符，避免扫描死循环。
pub fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        match tail.find('>') {
            Some(end) => {
                let raw_tag = &tail[1..end];
                let name = raw_tag
                    .trim()
                    .trim_start_matches('/')
                    .trim_end_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    name.as_str(),
                    "br" | "p"
                        | "div"
                        | "li"
                        | "tr"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                ) {
                    out.push('\n');
                }
                rest = &tail[end + 1..];
            }
            None => {
                out.push('<');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// 还原 HTML 实体，最多剥三层（来源偶尔会双重转义 `&amp;lt;`）
pub fn decode_entities(input: &str) -> (String, usize) {
    let mut current = input.to_string();
    let mut total = 0usize;
    for _ in 0..3 {
        let (next, hits) = decode_once(&current);
        total += hits;
        if hits == 0 || next == current {
            current = next;
            break;
        }
        current = next;
    }
    (current, total)
}

fn decode_once(input: &str) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut hits = 0usize;
    let mut rest = input;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        // 实体长度设个上限（最多 10 个字符），避免把正文里的 `&` 一路扫到很远；
        // 用 char_indices 而不是字节切片，防止切在多字节字符中间导致 panic
        let mut end = None;
        for (offset, ch) in tail.char_indices().skip(1).take(11) {
            if ch == ';' {
                end = Some(offset);
                break;
            }
        }
        if let Some(end) = end {
            let entity = &tail[1..end];
            if let Some(ch) = decode_entity(entity) {
                out.push(ch);
                hits += 1;
                rest = &tail[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &tail[1..];
    }
    out.push_str(rest);
    (out, hits)
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = entity.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                None
            }
        }
    }
}

/// 压缩空白：行内多空格并一个，连续空行最多保留一行
pub fn collapse_whitespace(input: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw_line in input.lines() {
        let line = raw_line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            if lines.last().map(|last| last.is_empty()).unwrap_or(true) {
                continue;
            }
        }
        lines.push(line);
    }
    lines.join("\n").trim().to_string()
}

/// 确定性提示：这段起始代码是否像「官方脚手架」（有签名、正文基本为空）
///
/// 只作为提示：`source` 题的最终标注由抽取/主控给出并附证据。
/// 这个函数解决的是「没有模型时也能做基本判断」，绝不替代主控判断。
pub fn starter_looks_official(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return false;
    }
    let looks_like_stub = [
        "class ",
        "int main",
        "def ",
        "func ",
        "function ",
        "public ",
        "void ",
        "int ",
    ]
    .iter()
    .any(|signature| text.contains(signature));
    if !looks_like_stub {
        return false;
    }
    let body = match text.find('{') {
        Some(index) => &text[index + 1..],
        // 无花括号的语言（Python）：跳过签名行，只看函数体
        None => {
            return text
                .lines()
                .skip(1)
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .filter(|line| !is_placeholder(line))
                .count()
                <= 1;
        }
    };
    meaningful_lines(body) <= 1
}

fn meaningful_lines(body: &str) -> usize {
    body.lines()
        .map(str::trim)
        .map(|line| line.trim_end_matches(|ch| ch == '{' || ch == '}' || ch == ';'))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !is_placeholder(line))
        .count()
}

fn is_placeholder(line: &str) -> bool {
    let line = line.trim();
    line.starts_with("return")
        || line.starts_with("throw")
        || line.starts_with("pass")
        || line.starts_with("//")
        || line.starts_with('#')
        || line.starts_with("/*")
        || line == "public:"
        || line == "private:"
        || line == "protected:"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_named_and_numeric_entities() {
        assert_eq!(decode_entities("n &lt;= N").0, "n <= N");
        assert_eq!(decode_entities("a &gt; b").0, "a > b");
        assert_eq!(decode_entities("x &#60;= y").0, "x <= y");
        assert_eq!(decode_entities("x &#x3C;= y").0, "x <= y");
        assert_eq!(decode_entities("a&amp;b").0, "a&b");
    }

    #[test]
    fn decodes_double_escaped_entities() {
        // 来源偶尔把 `&lt;` 再转义成 `&amp;lt;`，必须剥到源码
        let (decoded, hits) = decode_entities("n &amp;lt;= N");
        assert_eq!(decoded, "n <= N");
        assert!(hits >= 2);
    }

    #[test]
    fn keeps_lone_ampersand() {
        // 位运算的单个 & 不是实体，不能动
        let (decoded, hits) = decode_entities("int a = b & c;");
        assert_eq!(decoded, "int a = b & c;");
        assert_eq!(hits, 0);
    }

    #[test]
    fn strips_tags_and_keeps_paragraphs() {
        let html = "<p>第一段</p><p>第二段<br/>续行</p>";
        let text = strip_tags(html);
        assert!(text.contains("第一段"));
        assert!(text.contains("第二段"));
        assert!(text.contains("续行"));
        assert!(!text.contains("<p>"));
    }

    #[test]
    fn normalize_stem_end_to_end() {
        let raw = "<div>  请计算  n &lt;= 10  的个数 </div>\n\n\n";
        assert_eq!(normalize_stem(raw), "请计算 n <= 10 的个数");
    }

    #[test]
    fn collapses_extra_blank_lines() {
        let text = collapse_whitespace("a\n\n\n\nb\n\n");
        assert_eq!(text, "a\n\nb");
    }

    #[test]
    fn official_starter_with_empty_body_is_detected() {
        let starter = "class Solution {\npublic:\n    vector<vector<string>> groupAnagrams(vector<string>& strs) {\n    }\n};";
        assert!(starter_looks_official(starter));
    }

    #[test]
    fn filled_implementation_is_not_official() {
        let filled = "class Solution {\npublic:\n    vector<vector<string>> groupAnagrams(vector<string>& strs) {\n        unordered_map<string, vector<string>> buckets;\n        for (auto& s : strs) {\n            string key = s;\n            sort(key.begin(), key.end());\n            buckets[key].push_back(s);\n        }\n        vector<vector<string>> result;\n        for (auto& item : buckets) result.push_back(item.second);\n        return result;\n    }\n};";
        assert!(!starter_looks_official(filled));
    }

    #[test]
    fn full_program_is_not_official() {
        let program = "int main() {\n    int n;\n    scanf(\"%d\", &n);\n    printf(\"%d\", n);\n    return 0;\n}";
        assert!(!starter_looks_official(program));
    }

    #[test]
    fn python_stub_is_official() {
        assert!(starter_looks_official("def solve(self, x):\n    pass"));
        assert!(!starter_looks_official(
            "def solve(self, x):\n    total = 0\n    for i in x:\n        total += i\n    return total"
        ));
    }

    #[test]
    fn empty_starter_is_not_official() {
        assert!(!starter_looks_official("   "));
    }
}
