//! 随堂练习：取题、映射答案、交卷
//!
//! 随堂练习页（`pptTestPaper/preAddQuestion2quiz`）是服务端渲染的 HTML，
//! 题目不是 DOM 节点，而是脚本里的两个 JS 变量：
//! - `quizList` / `questionList`：题目数组，每题的 `type`、`content`、`answer`
//!   以及 `personAnswer`（本人作答）都在里面；
//! - `active`：活动信息（结束时间等）。
//!
//! 提交不是表单，而是把整份题目数组原样回传：
//! `POST /v2/apis/studentQuestion/doQuestionAnswering`，body 是 JSON 数组。
//! 因此这里保留原始 JSON，只改每题的 `personAnswer`，不重建题目对象。

use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::{WorkOption, WorkQuestion};
use scraper::{Html, Selector};
use serde_json::{Value, json};
use std::collections::HashSet;

/// 随堂练习页的 Referer：入口来自活动列表
pub const REFERER: &str = "https://mobilelearn.chaoxing.com/ppt/activeAPI/taskactivelist";

const STATUS_URL: &str = "https://mobilelearn.chaoxing.com/pptTestPaperStu/checkActiveStatus";
const SUBMIT_URL: &str =
    "https://mobilelearn.chaoxing.com/v2/apis/studentQuestion/doQuestionAnswering";

/// 一份随堂练习
pub struct QuizPaper {
    /// 原始题目数组：提交时原样回传
    pub raw: Vec<Value>,
    /// 给 AI 用的题目视图
    pub questions: Vec<WorkQuestion>,
    /// 本人已经交过（任一题有 studentAnswer）
    pub answered: bool,
}

/// 随堂练习的轻量状态：只关心本人是否已提交，不解析题目
///
/// 状态同步不能因为「某道题型暂不支持」而失败，所以这里只读原始 JSON。
pub struct QuizStatus {
    pub answered: bool,
    pub total: usize,
}

/// 拉取并解析随堂练习
pub async fn fetch_quiz(client: &ChaoxingClient, url: &str) -> Result<QuizPaper> {
    let (html, _final_url) = client.get_page_app(url, REFERER).await?;
    parse_quiz_page(&html)
}

/// 只同步「已提交 / 未提交」，不构建题目
pub async fn fetch_quiz_status(client: &ChaoxingClient, url: &str) -> Result<QuizStatus> {
    let (html, _final_url) = client.get_page_app(url, REFERER).await?;
    let raw = parse_raw_quiz(&html)?;
    let answered = is_answered(&raw);
    log_answered_sample(&raw, answered);
    Ok(QuizStatus {
        answered,
        total: raw.len(),
    })
}

/// 解析随堂练习页
pub fn parse_quiz_page(html: &str) -> Result<QuizPaper> {
    let raw = parse_raw_quiz(html)?;
    let answered = is_answered(&raw);
    log_answered_sample(&raw, answered);

    let questions = if answered {
        Vec::new()
    } else {
        let mut list = Vec::with_capacity(raw.len());
        for (index, item) in raw.iter().enumerate() {
            list.push(build_question(index, item)?);
        }
        list
    };

    Ok(QuizPaper {
        raw,
        questions,
        answered,
    })
}

/// 从页面脚本变量里取原始题目数组
fn parse_raw_quiz(html: &str) -> Result<Vec<Value>> {
    let raw_text = extract_assignment(html, &["quizList", "questionList"]).ok_or_else(|| {
        AppError::Api(format!(
            "随堂练习页里没有找到 quizList/questionList（页面 {} 字节，可能结构已变更）",
            html.len()
        ))
    })?;
    let raw: Vec<Value> = serde_json::from_str(&raw_text).map_err(|e| {
        AppError::Api(format!(
            "随堂练习题目不是合法 JSON: {e}；片段: {}",
            snippet(&raw_text)
        ))
    })?;
    if raw.is_empty() {
        return Err(AppError::Api("随堂练习里没有题目".into()));
    }
    Ok(raw)
}

fn is_answered(raw: &[Value]) -> bool {
    raw.iter().any(|q| {
        q.get("studentAnswer")
            .map(|v| !v.is_null())
            .unwrap_or(false)
    })
}

/// 已提交样本是唯一能直接看到「附件放在哪个字段」的证据：
/// APP 上传文件后，答案里会保留 objectId 和字段名。
///
/// 优先挑带 `objectid` 的样本，并把 `studentAnswer` 与 `personAnswer`
/// 完整打出来（不截断），附件记录一旦被截断就丢失字段名和 objectId。
fn log_answered_sample(raw: &[Value], answered: bool) {
    if !answered {
        return;
    }
    let submitted = |item: &(usize, &Value)| {
        item.1
            .get("studentAnswer")
            .map(|v| !v.is_null())
            .unwrap_or(false)
    };
    let has_attachment = |item: &(usize, &Value)| {
        let q = item.1;
        let student = q
            .get("studentAnswer")
            .map(|v| v.to_string())
            .unwrap_or_default();
        let person = q
            .get("personAnswer")
            .map(|v| v.to_string())
            .unwrap_or_default();
        format!("{student}{person}")
            .to_ascii_lowercase()
            .contains("objectid")
    };
    let sample = raw
        .iter()
        .enumerate()
        .filter(|item| submitted(item))
        .find(|item| has_attachment(item))
        .or_else(|| raw.iter().enumerate().find(|item| submitted(item)));
    let Some((index, item)) = sample else {
        return;
    };
    let show = |value: Option<&Value>| {
        value
            .map(|v| v.to_string())
            .unwrap_or_else(|| "null".to_string())
    };
    crate::diag::log(
        "quiz",
        &format!(
            "已提交样本 第{}题 type={} studentAnswer={} | personAnswer={}",
            index + 1,
            show(item.get("type")),
            show(item.get("studentAnswer")),
            show(item.get("personAnswer"))
        ),
    );
}

/// 把一道题的 `personAnswer` 填进原始 JSON
///
/// `answer` 是 `answer_queue::ask` 归一化后的文本：
/// 客观题是选项字母，填空题用换行分隔，主观题是正文。
///
/// `recs` 是附件记录（`name` / `objectid` / `suffix` / `type`）：
/// 随堂练习的附件和作业1不同，服务端读的是 `personAnswer.recs` 数组，
/// 把附件 iframe 拼进 `content` 只会被当正文文本。
pub fn apply_answer(
    raw: &mut Value,
    question: &WorkQuestion,
    answer: &str,
    recs: &[Value],
) -> Result<()> {
    if !recs.is_empty() && !matches!(question.kind.as_str(), "short" | "essay") {
        return Err(AppError::Api(format!(
            "随堂练习第 {} 题是 {}，不支持附件提交",
            question.index + 1,
            question.kind
        )));
    }
    let object = raw.as_object_mut().ok_or_else(|| {
        AppError::Api(format!(
            "随堂练习第 {} 题不是 JSON 对象",
            question.index + 1
        ))
    })?;
    let person = object
        .entry("personAnswer".to_string())
        .or_insert_with(|| json!({}));
    if !person.is_object() {
        *person = json!({});
    }
    let person = person.as_object_mut().expect("上面已保证是对象");

    match question.kind.as_str() {
        "single" => {
            let letter = answer
                .chars()
                .find(|c| c.is_ascii_alphabetic())
                .map(|c| c.to_ascii_uppercase())
                .ok_or_else(|| {
                    AppError::Api(format!(
                        "随堂练习第 {} 题 AI 没有给出选项字母: {answer:?}",
                        question.index + 1
                    ))
                })?;
            let value = question
                .options
                .iter()
                .find(|o| o.label.eq_ignore_ascii_case(&letter.to_string()))
                .map(|o| o.value.clone())
                .ok_or_else(|| {
                    AppError::Api(format!(
                        "随堂练习第 {} 题没有选项 {letter}",
                        question.index + 1
                    ))
                })?;
            person.insert("myoption".to_string(), json!(value));
        }
        "multiple" => {
            let selected: HashSet<char> = answer
                .to_uppercase()
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .collect();
            if selected.is_empty() {
                return Err(AppError::Api(format!(
                    "随堂练习第 {} 题 AI 没有给出多选字母: {answer:?}",
                    question.index + 1
                )));
            }
            // 按原选项顺序拼接：服务端按选项顺序核对，不按字母顺序
            let values: Vec<String> = question
                .options
                .iter()
                .filter(|o| {
                    o.label
                        .chars()
                        .next()
                        .map(|c| selected.contains(&c.to_ascii_uppercase()))
                        .unwrap_or(false)
                })
                .map(|o| o.value.clone())
                .collect();
            if values.is_empty() {
                return Err(AppError::Api(format!(
                    "随堂练习第 {} 题没有匹配到任何多选选项",
                    question.index + 1
                )));
            }
            person.insert("myoption".to_string(), json!(values.join("")));
        }
        "judge" => {
            let trimmed = answer.trim();
            let value = if question.options.iter().any(|o| o.value == trimmed) {
                trimmed.to_string()
            } else {
                judge_value(question, trimmed).unwrap_or_else(|| trimmed.to_string())
            };
            person.insert("myoption".to_string(), json!(value));
        }
        "blank" => {
            let parts: Vec<&str> = answer.split('\n').map(str::trim).collect();
            if parts.len() != question.blanks {
                return Err(AppError::Api(format!(
                    "随堂练习第 {} 题需要 {} 空，AI 给出 {} 段",
                    question.index + 1,
                    question.blanks,
                    parts.len()
                )));
            }
            let blanks: Vec<Value> = parts
                .iter()
                .map(|part| json!({ "content": part }))
                .collect();
            person.insert("blankAnswer".to_string(), json!(blanks));
        }
        // 简答 / 名词解释 / 论述 / 计算 / 口语
        "short" | "essay" => {
            if recs.is_empty() {
                // 纯文字答案：只写 content
                person.insert("content".to_string(), json!(answer.trim()));
                person
                    .entry("imgs".to_string())
                    .or_insert_with(|| json!([]));
            } else {
                // 文件答案与官方 App 一致：只交 recs，不写 content。
                // 此时 answer 是智能体对产物的摘要（「文件已生成」），写进答案
                // 既没有意义，又是明显的 AI 文字。
                person.remove("content");
                person.remove("imgs");
            }
            let list = person
                .entry("recs".to_string())
                .or_insert_with(|| json!([]));
            if !list.is_array() {
                *list = json!([]);
            }
            if let Some(arr) = list.as_array_mut() {
                arr.extend_from_slice(recs);
            }
        }
        other => {
            return Err(AppError::Api(format!(
                "随堂练习第 {} 题题型 {other} 暂不支持自动作答",
                question.index + 1
            )));
        }
    }
    Ok(())
}

/// 交卷前确认活动仍在进行
pub async fn check_active(client: &ChaoxingClient, class_id: i64, active_id: i64) -> Result<()> {
    let form = vec![
        ("classId".to_string(), class_id.to_string()),
        ("activePrimaryId".to_string(), active_id.to_string()),
        ("appType".to_string(), "15".to_string()),
    ];
    let text = client.post_form_app(STATUS_URL, &form, REFERER).await?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("随堂练习状态响应不是 JSON: {e}")))?;
    match flex_i64(json.get("status")) {
        Some(1) => Ok(()),
        Some(2) => Err(AppError::Api("随堂练习已结束，无法提交".into())),
        Some(other) => Err(AppError::Api(format!("随堂练习状态异常（status={other}）"))),
        None => Err(AppError::Api(format!(
            "随堂练习状态响应缺少 status: {}",
            snippet(&text)
        ))),
    }
}

/// 提交整份随堂练习
pub async fn submit_quiz(
    client: &ChaoxingClient,
    course_id: i64,
    class_id: i64,
    active_id: i64,
    raw: &[Value],
) -> Result<String> {
    let url = format!(
        "{SUBMIT_URL}?activeId={active_id}&courseId={course_id}&classId={class_id}\
         &DB_STRATEGY=PRIMARY_KEY&STRATEGY_PARA=activeId"
    );
    let body = serde_json::to_string(raw)
        .map_err(|e| AppError::Api(format!("随堂练习答案序列化失败: {e}")))?;
    let text = client.post_json_app(&url, &body, REFERER).await?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("随堂练习交卷响应不是 JSON: {e}")))?;
    match flex_i64(json.get("result")) {
        Some(1) => Ok(text),
        Some(other) => {
            let msg = json
                .get("msg")
                .or_else(|| json.get("errorMsg"))
                .and_then(Value::as_str)
                .unwrap_or("");
            Err(AppError::Api(format!(
                "随堂练习提交被拒绝（result={other}）: {msg}"
            )))
        }
        None => Err(AppError::Api(format!(
            "随堂练习交卷响应缺少 result: {}",
            snippet(&text)
        ))),
    }
}

fn build_question(index: usize, raw: &Value) -> Result<WorkQuestion> {
    let type_code = flex_i64(raw.get("type")).unwrap_or(0) as i32;
    let kind = kind_of(type_code);
    if kind == "other" {
        return Err(AppError::Api(format!(
            "随堂练习第 {} 题题型 {} 暂不支持自动作答",
            index + 1,
            type_code
        )));
    }

    let content = raw.get("content").and_then(Value::as_str).unwrap_or("");
    let stem = html_text(content);
    let stem = if stem.is_empty() {
        format!("第 {} 题", index + 1)
    } else {
        stem
    };

    let answers = raw.get("answer").and_then(Value::as_array);
    let mut options = Vec::new();
    if let Some(list) = answers {
        for (option_index, option) in list.iter().enumerate() {
            let label = option_label(option_index);
            let name = string_value(option.get("name"));
            let option_html = option.get("content").and_then(Value::as_str).unwrap_or("");
            let mut text = html_text(option_html);
            if text.is_empty() {
                text = if kind == "judge" {
                    // 判断题选项通常只下发 name=1/0，页面用「对/错」渲染
                    if name == "1" {
                        "对".to_string()
                    } else {
                        "错".to_string()
                    }
                } else {
                    format!("选项 {label}")
                };
            }
            options.push(WorkOption {
                label,
                text,
                value: name,
                images: images_from_html(option_html),
            });
        }
    }

    // 客观题的提交值就是选项 name；缺 name 时提交空串只会被服务端判错
    if matches!(kind.as_str(), "single" | "multiple" | "judge")
        && options.iter().any(|option| option.value.trim().is_empty())
    {
        return Err(AppError::Api(format!(
            "随堂练习第 {} 题选项缺少 name，无法自动提交",
            index + 1
        )));
    }

    let blanks = if kind == "blank" {
        answers.map(|list| list.len()).unwrap_or(1).max(1)
    } else {
        1
    };

    let qid = string_value(raw.get("id"));
    let qid = if qid.is_empty() {
        format!("quiz-{}", index + 1)
    } else {
        qid
    };

    Ok(WorkQuestion {
        qid,
        index,
        kind,
        type_code,
        label: format!("{}.", index + 1),
        stem,
        options,
        blanks,
        images: images_from_html(content),
        // 随堂练习的题干附件还没接入：这里保持空，避免把作业的附件协议带进来
        attachments: Vec::new(),
        course: None,
    })
}

fn kind_of(type_code: i32) -> String {
    match type_code {
        0 => "single",
        1 => "multiple",
        2 | 9 | 10 => "blank",
        3 | 16 => "judge",
        4 | 5 | 18 => "short",
        6 | 7 => "essay",
        _ => "other",
    }
    .to_string()
}

fn judge_value(question: &WorkQuestion, answer: &str) -> Option<String> {
    let verdict = verdict_of(answer)?;
    question
        .options
        .iter()
        .find(|option| option_verdict(option, verdict))
        .map(|option| option.value.clone())
}

fn verdict_of(text: &str) -> Option<bool> {
    let lowered = text.to_lowercase();
    if lowered.contains("错") || lowered.contains("false") || lowered.contains('×') {
        return Some(false);
    }
    if lowered.contains("对")
        || lowered.contains("正确")
        || lowered.contains("true")
        || lowered.contains('√')
    {
        return Some(true);
    }
    None
}

fn option_verdict(option: &WorkOption, verdict: bool) -> bool {
    if option.value.trim() == "1" {
        return verdict;
    }
    if option.value.trim() == "0" {
        return !verdict;
    }
    let text = option.text.trim();
    let positive = text.starts_with('对') || text.starts_with("正确") || text.starts_with('√');
    let negative = text.starts_with('错') || text.starts_with('×');
    if verdict { positive } else { negative }
}

fn option_label(index: usize) -> String {
    char::from(b'A' + (index as u8 % 26)).to_string()
}

fn string_value(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn flex_i64(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

/// 从 HTML 里抽纯文本（题干/选项），保留可读的空格
fn html_text(html: &str) -> String {
    if html.trim().is_empty() {
        return String::new();
    }
    let fragment = Html::parse_fragment(html);
    let text = fragment.root_element().text().collect::<Vec<_>>().join(" ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 抽图片地址；协议相对地址补 https，站内绝对路径补域名
fn images_from_html(html: &str) -> Vec<String> {
    if !html.contains("<img") {
        return Vec::new();
    }
    let fragment = Html::parse_fragment(html);
    let selector = Selector::parse("img[src]").expect("选择器写死");
    let mut out = Vec::new();
    for img in fragment.select(&selector) {
        let Some(src) = img
            .value()
            .attr("src")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let normalized = if src.starts_with("//") {
            format!("https:{src}")
        } else if src.starts_with('/') {
            format!("https://mobilelearn.chaoxing.com{src}")
        } else {
            src.to_string()
        };
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    out
}

/// 在 HTML 里找 `name = [...]` / `name = {...}`，返回完整的 JS 字面量
fn extract_assignment(html: &str, names: &[&str]) -> Option<String> {
    for name in names {
        let mut from = 0;
        while let Some(relative) = html[from..].find(name) {
            let index = from + relative;
            from = index + name.len();
            // 前面的字符必须是分隔符，避免匹配到 myQuizList 之类的标识符
            if index > 0 {
                let prev = html[..index].chars().next_back()?;
                if prev.is_alphanumeric() || prev == '_' {
                    continue;
                }
            }
            let rest = html[from..].trim_start();
            let Some(rest) = rest.strip_prefix('=') else {
                continue;
            };
            let rest = rest.trim_start();
            if !(rest.starts_with('[') || rest.starts_with('{')) {
                continue;
            }
            if let Some(value) = scan_balanced(rest) {
                return Some(value);
            }
        }
    }
    None
}

/// 从 `[` / `{` 开始扫描到配对的闭括号，跳过字符串里的括号
fn scan_balanced(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let open = *bytes.first()?;
    let close = match open {
        b'[' => b']',
        b'{' => b'}',
        _ => return None,
    };
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (index, &byte) in bytes.iter().enumerate() {
        if let Some(current) = quote {
            if escaped {
                escaped = false;
                continue;
            }
            if byte == b'\\' {
                escaped = true;
                continue;
            }
            if byte == current {
                quote = None;
            }
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            _ if byte == open => depth += 1,
            _ if byte == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(text[..=index].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

fn snippet(text: &str) -> String {
    text.chars().take(180).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
    <html><script>
    var quizList = [
      {"id":9001,"type":0,"content":"<p>1+1=?</p>","answer":[
        {"name":"A","content":"1","isanswer":false},
        {"name":"B","content":"2","isanswer":true}
      ],"personAnswer":{},"studentAnswer":null},
      {"id":9002,"type":1,"content":"<p>选出偶数</p>","answer":[
        {"name":"A","content":"2","isanswer":true},
        {"name":"B","content":"3","isanswer":false},
        {"name":"C","content":"4","isanswer":true}
      ],"personAnswer":{},"studentAnswer":null},
      {"id":9003,"type":16,"content":"<p>地球是圆的</p>","answer":[
        {"name":"1","content":"","isanswer":true},
        {"name":"0","content":"","isanswer":false}
      ],"personAnswer":{},"studentAnswer":null},
      {"id":9004,"type":2,"content":"<p>____ 是 capital</p>","answer":[
        {"content":"Beijing"}
      ],"personAnswer":{},"studentAnswer":null}
    ];
    var active = {"endTime":1760000000000};
    </script></html>"#;

    #[test]
    fn extracts_js_assignment_with_nested_arrays() {
        let text = extract_assignment(SAMPLE, &["quizList"]).expect("应找到 quizList");
        assert!(text.starts_with('['));
        assert!(text.ends_with(']'));
        assert!(text.contains("\"id\":9001"));
    }

    #[test]
    fn parses_types_options_and_blanks() {
        let paper = parse_quiz_page(SAMPLE).expect("样本应解析成功");
        assert!(!paper.answered);
        assert_eq!(paper.questions.len(), 4);
        assert_eq!(paper.questions[0].kind, "single");
        assert_eq!(paper.questions[0].options[1].value, "B");
        assert_eq!(paper.questions[1].kind, "multiple");
        assert_eq!(paper.questions[2].kind, "judge");
        assert_eq!(paper.questions[2].options[0].text, "对");
        assert_eq!(paper.questions[3].kind, "blank");
        assert_eq!(paper.questions[3].blanks, 1);
    }

    #[test]
    fn fills_single_multiple_judge_blank_and_short() {
        let paper = parse_quiz_page(SAMPLE).expect("样本应解析成功");
        let mut raw = paper.raw.clone();

        apply_answer(&mut raw[0], &paper.questions[0], "B", &[]).unwrap();
        assert_eq!(raw[0]["personAnswer"]["myoption"], "B");

        apply_answer(&mut raw[1], &paper.questions[1], "AC", &[]).unwrap();
        assert_eq!(raw[1]["personAnswer"]["myoption"], "AC");

        apply_answer(&mut raw[2], &paper.questions[2], "1", &[]).unwrap();
        assert_eq!(raw[2]["personAnswer"]["myoption"], "1");

        apply_answer(&mut raw[3], &paper.questions[3], "Beijing", &[]).unwrap();
        assert_eq!(
            raw[3]["personAnswer"]["blankAnswer"][0]["content"],
            "Beijing"
        );
    }

    #[test]
    fn attachment_is_written_to_recs_without_content() {
        let mut raw = serde_json::json!({
            "id": 9005,
            "type": 4,
            "content": "整理成文档提交",
            "answer": [],
            "personAnswer": {"imgs": [], "recs": []}
        });
        let question = WorkQuestion {
            qid: "9005".to_string(),
            index: 0,
            kind: "short".to_string(),
            type_code: 4,
            label: "1.".to_string(),
            stem: "整理成文档提交".to_string(),
            options: Vec::new(),
            blanks: 1,
            images: Vec::new(),
            attachments: Vec::new(),
            course: None,
        };
        let rec = serde_json::json!({
            "name": "答案文档2415010106.docx",
            "objectid": "oid-1",
            "preview": "https://pan-yz.chaoxing.com/preview/v2/showpreview_1.html",
            "size": "375520",
            "suffix": "docx",
            "thumbnail": "https://pan-yz.chaoxing.com/thumbnail/v2/origin/oid-1?type=document",
            "type": "4"
        });
        apply_answer(&mut raw, &question, "文档已生成，可以直接提交", &[rec]).unwrap();
        // 官方 App 文件题的 personAnswer 只有 recs，没有 content
        assert!(raw["personAnswer"].get("content").is_none());
        assert_eq!(raw["personAnswer"]["recs"][0]["objectid"], "oid-1");
        assert_eq!(raw["personAnswer"]["recs"][0]["type"], "4");
        assert_eq!(
            raw["personAnswer"]["recs"][0]["thumbnail"],
            "https://pan-yz.chaoxing.com/thumbnail/v2/origin/oid-1?type=document"
        );
        assert_eq!(raw["personAnswer"]["recs"][0]["size"], "375520");
    }

    #[test]
    fn short_answer_without_attachment_keeps_text_content() {
        let mut raw = serde_json::json!({
            "id": 9005,
            "type": 4,
            "content": "介绍青签",
            "answer": [],
            "personAnswer": {}
        });
        let question = WorkQuestion {
            qid: "9005".to_string(),
            index: 0,
            kind: "short".to_string(),
            type_code: 4,
            label: "1.".to_string(),
            stem: "介绍青签".to_string(),
            options: Vec::new(),
            blanks: 1,
            images: Vec::new(),
            attachments: Vec::new(),
            course: None,
        };
        apply_answer(&mut raw, &question, "青签是青海地区的民间占卜签。", &[]).unwrap();
        assert_eq!(
            raw["personAnswer"]["content"],
            "青签是青海地区的民间占卜签。"
        );
        assert_eq!(raw["personAnswer"]["recs"], serde_json::json!([]));
    }

    #[test]
    fn attachment_on_objective_question_is_rejected() {
        let mut raw = serde_json::json!({
            "id": 9006,
            "type": 0,
            "content": "单选",
            "answer": [],
            "personAnswer": {}
        });
        let question = WorkQuestion {
            qid: "9006".to_string(),
            index: 0,
            kind: "single".to_string(),
            type_code: 0,
            label: "1.".to_string(),
            stem: "单选".to_string(),
            options: Vec::new(),
            blanks: 1,
            images: Vec::new(),
            attachments: Vec::new(),
            course: None,
        };
        let rec = serde_json::json!({ "objectid": "oid-1" });
        let err = apply_answer(&mut raw, &question, "A", &[rec]).unwrap_err();
        assert!(err.to_string().contains("不支持附件提交"));
    }

    #[test]
    fn already_answered_is_detected() {
        let html = SAMPLE.replace(
            "\"personAnswer\":{},\"studentAnswer\":null",
            "\"personAnswer\":{},\"studentAnswer\":{}",
        );
        let paper = parse_quiz_page(&html).expect("样本应解析成功");
        assert!(paper.answered);
        assert!(paper.questions.is_empty());
    }
}
