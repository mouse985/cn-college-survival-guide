//! 客观题批量作答
//!
//! 主控的「快车道」：单选/多选/判断按批提交，一次补全拿回一批答案。
//! 填空题同样走这里，但由主控限制每批至多 5 题。
//!
//! 约束：
//! - 题目按题号编号，答案必须按题号返回，缺一即视为该题失败（由主控单题重问）；
//! - 选项答案必须落在原始选项 id 集合内，否则拒绝，绝不猜测；
//! - 提示词为纯文本，不使用 Markdown 符号，避免浪费 token。

use crate::ai_store::ThinkingLevel;
use crate::error::{AppError, Result};

use super::question::QuestionKind;

/// 批量中的一道题
#[derive(Clone, Debug)]
pub struct BatchItem {
    /// 题目稳定标识，答案按它回填
    pub qid: String,
    pub kind: QuestionKind,
    pub stem: String,
    /// 选项 (id, 文字)；非选择题为空
    pub options: Vec<(String, String)>,
    /// 填空数量（填空题有效）
    pub blanks: usize,
}

/// 批量中的一道答案
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchAnswer {
    pub qid: String,
    pub answer: String,
}

/// 批量作答的系统提示
///
/// 纯文本、无排版符号：每多一个符号都是 token，且模型偶尔会把符号当正文抄回来。
pub const BATCH_SYSTEM: &str = "你是批量作答客观题的助手。只输出答案，每行一题，格式为 题号|答案。\n\
选择题写选项字母，多选把字母连写，例如 ABD。\n\
判断题写 对 或 错。\n\
填空题多个空按顺序用 | 分隔，例如 甲|乙。\n\
多选题纪律：先在心里对每个选项逐一判断「它答的是不是题问的这一项」，\
再把所有符合条件的字母连写；孤立看正确但与题问不符的选项不要选；\
符合条件的选项不要漏——多选漏选和错选同样扣分。\n\
不要输出任何解释、标题或排版符号，不要重复题干。";

/// 批量作答的 token 上限：按题量给，留足多选与填空
///
/// 思考内容也计进 `max_tokens`：开了档位还按 128~1024 给，模型会把预算全花在
/// 推理上，正文为空，批量直接判失败。所以非 Off 档额外留 4096。
pub fn batch_max_tokens(count: usize, level: ThinkingLevel) -> u32 {
    let base = (count as u32)
        .saturating_mul(16)
        .saturating_add(64)
        .clamp(128, 1024);
    match level {
        ThinkingLevel::Off => base,
        _ => base.saturating_add(4096).min(8192),
    }
}

/// 把一批题渲染成纯文本题面
pub fn render(items: &[BatchItem]) -> String {
    let mut out = String::new();
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{}. {}", index + 1, item.stem.trim()));
        for (id, text) in &item.options {
            out.push('\n');
            out.push_str(id);
            out.push('.');
            out.push_str(text.trim());
        }
    }
    out
}

/// 解析批量答案
///
/// 只接受 `题号|答案` 行；题号必须落在 1..=items.len()，答案必须通过题型校验。
/// 缺失的题不在这里补，由主控决定单题重问。
pub fn parse(raw: &str, items: &[BatchItem]) -> Result<Vec<BatchAnswer>> {
    let mut answers: Vec<BatchAnswer> = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((number, answer)) = line.split_once('|') else {
            return Err(AppError::Api(format!("批量答案行格式不对：{line}")));
        };
        let number: usize = number
            .trim()
            .parse()
            .map_err(|_| AppError::Api(format!("批量答案题号不是数字：{line}")))?;
        if number == 0 || number > items.len() {
            return Err(AppError::Api(format!(
                "批量答案题号越界：{number}（本批 {} 题）",
                items.len()
            )));
        }
        let item = &items[number - 1];
        if answers.iter().any(|done| done.qid == item.qid) {
            return Err(AppError::Api(format!("题 {} 出现了两次答案", item.qid)));
        }
        let answer = normalize_answer(&item.kind, &item.options, item.blanks, answer.trim())
            .map_err(|reason| AppError::Api(format!("题 {} 答案无效：{reason}", item.qid)))?;
        answers.push(BatchAnswer {
            qid: item.qid.clone(),
            answer,
        });
    }
    Ok(answers)
}

/// 按题型校验并规范化答案
fn normalize_answer(
    kind: &QuestionKind,
    options: &[(String, String)],
    blanks: usize,
    answer: &str,
) -> std::result::Result<String, String> {
    if answer.trim().is_empty() {
        return Err("答案为空".to_string());
    }
    match kind {
        QuestionKind::Single | QuestionKind::Multiple => {
            let letters = collect_option_ids(answer);
            if letters.is_empty() {
                // 模型回了选项正文而不是字母：按唯一匹配换算成选项 id。
                // 精确相等优先，其次唯一包含；命中多个按歧义报错，绝不猜。
                let trimmed = answer.trim();
                if let Some((id, _)) = options
                    .iter()
                    .find(|(_, text)| text.trim() == trimmed)
                {
                    return Ok(id.clone());
                }
                let hits: Vec<&str> = options
                    .iter()
                    .filter(|(_, text)| {
                        let text = text.trim();
                        !text.is_empty() && trimmed.contains(text)
                    })
                    .map(|(id, _)| id.as_str())
                    .collect();
                return match hits.as_slice() {
                    [only] => Ok((*only).to_string()),
                    [] => Err("没有识别到选项".to_string()),
                    _ => Err(format!("答案对应多个选项，无法判定：{}", hits.join("/"))),
                };
            }
            let upper = letters.to_ascii_uppercase();
            let mut seen = Vec::new();
            for ch in upper.chars() {
                let id = ch.to_string();
                if !options.iter().any(|(option_id, _)| option_id.eq_ignore_ascii_case(&id)) {
                    return Err(format!("选项 {ch} 不在本题选项内"));
                }
                if seen.contains(&ch) {
                    return Err(format!("选项 {ch} 重复"));
                }
                seen.push(ch);
            }
            if *kind == QuestionKind::Single && seen.len() != 1 {
                return Err("单选题只能有一个选项".to_string());
            }
            Ok(seen.into_iter().collect())
        }
        QuestionKind::Judge => {
            let value = answer.trim();
            // 选项 id 就是提交值（学习通的 val-param）：模型直接回 id 时原样收
            if let Some((id, _)) = options
                .iter()
                .find(|(id, _)| id.eq_ignore_ascii_case(value))
            {
                return Ok(id.clone());
            }
            let verdict = judge_verdict(value)
                .ok_or_else(|| format!("无法识别的判断答案：{value}"))?;
            // 页面没有下发选项：退回学习通标准值
            if options.is_empty() {
                return Ok(if verdict { "对" } else { "错" }.to_string());
            }
            // 有选项就落到选项 id（即 val-param），绝不把「对/错」当提交值
            judge_option_id(options, verdict).ok_or_else(|| {
                format!(
                    "判断题没有与「{}」对应的选项",
                    if verdict { "对" } else { "错" }
                )
            })
        }
        QuestionKind::Blank => {
            let parts: Vec<&str> = answer.split('|').map(str::trim).collect();
            if blanks > 0 && parts.len() != blanks {
                return Err(format!("空位数为 {blanks}，答案给了 {} 个", parts.len()));
            }
            if parts.iter().any(|part| part.is_empty()) {
                return Err("存在空的填空答案".to_string());
            }
            Ok(parts.join("|"))
        }
        _ => Ok(answer.trim().to_string()),
    }
}

/// 从答案里取出选项字母：容忍 A、B / A,B / a b 这类写法
///
/// 只收 ASCII 字母数字：中文正文留给「按选项文字匹配」那条路，
/// 否则「方案」会被当成两个选项 id 而报出误导性的错误。
fn collect_option_ids(answer: &str) -> String {
    answer
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect()
}

/// 判断答案 → 正误
fn judge_verdict(answer: &str) -> Option<bool> {
    let value = answer.trim().to_ascii_lowercase();
    match value.as_str() {
        "对" | "正确" | "是的" | "t" | "true" | "√" | "yes" => Some(true),
        "错" | "错误" | "不对" | "否" | "f" | "false" | "×" | "no" => Some(false),
        _ => None,
    }
}

/// 正误 → 选项 id（选项 id 就是平台的提交值）
fn judge_option_id(options: &[(String, String)], verdict: bool) -> Option<String> {
    options
        .iter()
        .find(|(id, text)| {
            let id = id.trim().to_ascii_lowercase();
            let by_id = match (verdict, id.as_str()) {
                (true, "true" | "1" | "t" | "yes") => true,
                (false, "false" | "0" | "f" | "no") => true,
                _ => false,
            };
            if by_id {
                return true;
            }
            let text = text.trim();
            if verdict {
                text.starts_with('对') || text.starts_with("正确") || text.starts_with('√')
            } else {
                text.starts_with('错') || text.starts_with('×')
            }
        })
        .map(|(id, _)| id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn single(qid: &str) -> BatchItem {
        BatchItem {
            qid: qid.to_string(),
            kind: QuestionKind::Single,
            stem: "下列说法正确的是".to_string(),
            options: vec![
                ("A".to_string(), "甲".to_string()),
                ("B".to_string(), "乙".to_string()),
            ],
            blanks: 0,
        }
    }

    #[test]
    fn renders_plain_text_without_markdown() {
        let text = render(&[single("q1")]);
        assert!(text.contains("1. 下列说法正确的是"));
        assert!(text.contains("A.甲"));
        assert!(!text.contains('*'));
        assert!(!text.contains('`'));
        assert!(!text.contains('#'));
    }

    #[test]
    fn parses_indexed_answers() {
        let items = vec![single("q1"), single("q2")];
        let answers = parse("1|A\n2|B", &items).unwrap();
        assert_eq!(answers[0].qid, "q1");
        assert_eq!(answers[0].answer, "A");
        assert_eq!(answers[1].qid, "q2");
    }

    #[test]
    fn tolerates_separators_in_choice_answers() {
        let items = vec![BatchItem {
            qid: "q1".to_string(),
            kind: QuestionKind::Multiple,
            stem: "多选".to_string(),
            options: vec![
                ("A".to_string(), "甲".to_string()),
                ("B".to_string(), "乙".to_string()),
                ("C".to_string(), "丙".to_string()),
            ],
            blanks: 0,
        }];
        let answers = parse("1|A、C", &items).unwrap();
        assert_eq!(answers[0].answer, "AC");
    }

    #[test]
    fn accepts_option_text_when_unique() {
        let items = vec![single("q1")];
        let answers = parse("1|乙", &items).unwrap();
        assert_eq!(answers[0].answer, "B");
    }

    #[test]
    fn rejects_ambiguous_option_text() {
        let items = vec![BatchItem {
            qid: "q1".to_string(),
            kind: QuestionKind::Single,
            stem: "多选".to_string(),
            options: vec![
                ("A".to_string(), "甲方案".to_string()),
                ("B".to_string(), "甲方案补充".to_string()),
            ],
            blanks: 0,
        }];
        assert!(parse("1|方案", &items).is_err());
    }

    #[test]
    fn rejects_option_outside_the_question() {
        let items = vec![single("q1")];
        assert!(parse("1|D", &items).is_err());
    }

    #[test]
    fn rejects_multiple_choices_for_single_question() {
        let items = vec![single("q1")];
        assert!(parse("1|AB", &items).is_err());
    }

    #[test]
    fn rejects_duplicate_question_answers() {
        let items = vec![single("q1")];
        assert!(parse("1|A\n1|B", &items).is_err());
    }

    #[test]
    fn rejects_out_of_range_index() {
        let items = vec![single("q1")];
        assert!(parse("2|A", &items).is_err());
        assert!(parse("0|A", &items).is_err());
    }

    #[test]
    fn blank_answer_count_must_match() {
        let items = vec![BatchItem {
            qid: "q1".to_string(),
            kind: QuestionKind::Blank,
            stem: "填空".to_string(),
            options: Vec::new(),
            blanks: 2,
        }];
        assert!(parse("1|甲|乙", &items).is_ok());
        assert!(parse("1|甲", &items).is_err());
    }

    #[test]
    fn judge_accepts_chinese_and_letters() {
        let items = vec![BatchItem {
            qid: "q1".to_string(),
            kind: QuestionKind::Judge,
            stem: "判断".to_string(),
            options: Vec::new(),
            blanks: 0,
        }];
        assert_eq!(parse("1|正确", &items).unwrap()[0].answer, "对");
        assert_eq!(parse("1|F", &items).unwrap()[0].answer, "错");
        assert!(parse("1|也许", &items).is_err());
    }

    #[test]
    fn judge_answer_maps_to_option_id() {
        // 判断题的选项 id 是平台 val-param（true/false），模型回「对/错」必须换算
        let items = vec![BatchItem {
            qid: "q1".to_string(),
            kind: QuestionKind::Judge,
            stem: "判断".to_string(),
            options: vec![
                ("true".to_string(), "正确".to_string()),
                ("false".to_string(), "错误".to_string()),
            ],
            blanks: 0,
        }];
        assert_eq!(parse("1|对", &items).unwrap()[0].answer, "true");
        assert_eq!(parse("1|错误", &items).unwrap()[0].answer, "false");
        assert_eq!(parse("1|false", &items).unwrap()[0].answer, "false");
        assert!(parse("1|也许", &items).is_err());
    }
}
