//! 页面抽取：把网页正文变成结构化题目
//!
//! 只用于 DOM 入口。接口入口本身就是结构化 JSON，不需要模型参与。
//!
//! 约束：
//! - 提示词为纯文本，不使用 Markdown 符号，省 token；
//! - 输出只接受 JSON（结构必须可校验），解析失败直接报错，不猜；
//! - 逐题构建失败记入 `skipped`，由主控记录原因，绝不静默丢弃。

#![allow(async_fn_in_trait)]

use serde::Deserialize;

use crate::agent::QuestionKind;
use crate::api::deepseek::DeepSeekSolver;
use crate::error::{AppError, Result};

use super::ir::{
    Media, OptionIR, QuestionIR, QuestionMeta, Site, SourceRef, StarterCode,
};
use super::normalize;

/// 页面快照：主控只依赖这段纯文本，不关心 DOM 结构
#[derive(Clone, Debug)]
pub struct PageSnapshot {
    pub site: Site,
    pub url: String,
    pub title: String,
    /// 页面正文（已去掉脚本样式）
    pub text: String,
}

/// 抽取器
pub trait Extractor {
    async fn extract(&self, snapshot: &PageSnapshot) -> Result<ExtractReport>;
}

/// 抽取结果
#[derive(Clone, Debug, Default)]
pub struct ExtractReport {
    pub questions: Vec<QuestionIR>,
    /// 无法构建的题：序号 + 原因
    pub skipped: Vec<(usize, String)>,
}

/// 抽取系统提示
///
/// 纯文本：不用列表符号、不用加粗，减少无意义 token。
pub const EXTRACT_SYSTEM: &str = "你在从网页正文里抽取题目。正文可能混有导航、广告、评论和按钮文字，只抽真正的题目。\n\
只输出 JSON，不要解释，不要使用任何排版符号。\n\
格式为 {\"questions\":[{\"index\":1,\"kind\":\"single\",\"stem\":\"题干\",\"options\":[{\"id\":\"A\",\"text\":\"甲\"}],\"blanks\":0,\"starter\":\"\",\"starter_official\":false,\"confidence\":0.9}]}\n\
kind 只能是 single multiple judge blank short term essay matching code other 之一。\n\
题干保留公式与换行，去掉页眉页脚、按钮文字和评论区。\n\
代码编辑器里的起始代码放进 starter，若它只有签名没有实现则 starter_official 为 true。\n\
没有题目时输出 {\"questions\":[]}。";

/// 抽取 token 上限：按正文长度给，避免长页面被截断
pub fn extract_max_tokens(page_chars: usize) -> u32 {
    let estimate = (page_chars as u32) / 3;
    estimate.clamp(512, 4096)
}

/// 基于模型的抽取器
pub struct LlmExtractor<'a> {
    solver: &'a DeepSeekSolver,
}

impl<'a> LlmExtractor<'a> {
    pub fn new(solver: &'a DeepSeekSolver) -> Self {
        Self { solver }
    }
}

impl Extractor for LlmExtractor<'_> {
    async fn extract(&self, snapshot: &PageSnapshot) -> Result<ExtractReport> {
        let user = format!(
            "标题：{}\n网址：{}\n正文：\n{}",
            snapshot.title, snapshot.url, snapshot.text
        );
        // 流式：整卷抽取是主控侧最长的短调用，逐字进悬浮窗并标记「主控」来源
        let mut on_delta = |kind: crate::api::deepseek::StreamKind, text: &str| {
            let slot = match kind {
                crate::api::deepseek::StreamKind::Content => "model",
                crate::api::deepseek::StreamKind::Reasoning => "think",
            };
            crate::study_overlay::activity_stream_src("ctrl", slot, text);
        };
        let raw = self
            .solver
            .complete_short_stream(
                EXTRACT_SYSTEM,
                &user,
                extract_max_tokens(snapshot.text.chars().count()),
                // 整页抽取属于「取题」，不是作答：思考会挤占 JSON 输出预算
                crate::ai_store::ThinkingLevel::Off,
                &mut on_delta,
            )
            .await?;
        crate::study_overlay::activity_stream_end("model", "");
        build_report(&raw, snapshot)
    }
}

#[derive(Debug, Deserialize)]
struct RawEnvelope {
    #[serde(default)]
    questions: Vec<RawQuestion>,
}

#[derive(Debug, Deserialize)]
struct RawQuestion {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    stem: Option<String>,
    #[serde(default)]
    options: Vec<RawOption>,
    #[serde(default)]
    blanks: usize,
    #[serde(default)]
    starter: String,
    #[serde(default)]
    starter_official: bool,
    #[serde(default)]
    confidence: Option<f32>,
}

#[derive(Debug, Deserialize)]
struct RawOption {
    id: String,
    text: String,
}

/// 解析模型输出并构建题目
///
/// 公开给自检入口，便于不接模型也能验证解析与校验。
pub fn build_report(raw: &str, snapshot: &PageSnapshot) -> Result<ExtractReport> {
    let json_text = strip_fence(raw);
    let envelope: RawEnvelope = serde_json::from_str(json_text)
        .map_err(|e| AppError::Api(format!("抽取结果不是合法 JSON：{e}；原文：{json_text}")))?;

    let mut report = ExtractReport::default();
    for (position, raw_question) in envelope.questions.into_iter().enumerate() {
        let index = raw_question.index.unwrap_or(position + 1);
        match build_question(raw_question, index, snapshot) {
            Ok(question) => report.questions.push(question),
            Err(reason) => report.skipped.push((index, reason)),
        }
    }
    Ok(report)
}

fn build_question(
    raw: RawQuestion,
    index: usize,
    snapshot: &PageSnapshot,
) -> std::result::Result<QuestionIR, String> {
    let stem = normalize::normalize_stem(raw.stem.as_deref().unwrap_or(""));
    if stem.is_empty() {
        return Err("题干为空".to_string());
    }
    let kind = QuestionKind::from_kind_str(raw.kind.as_deref().unwrap_or("other"));
    let mut options = Vec::with_capacity(raw.options.len());
    for option in raw.options {
        options.push(
            OptionIR::new(option.id, normalize::normalize_stem(&option.text), "")
                .map_err(|reason| format!("选项无效：{reason}"))?,
        );
    }
    let starter = if raw.starter.trim().is_empty() {
        None
    } else {
        let official = raw.starter_official || normalize::starter_looks_official(&raw.starter);
        Some(StarterCode::new(
            raw.starter,
            official,
            if official {
                "起始代码只有签名或空实现，按官方脚手架使用"
            } else {
                "起始代码包含实现内容，按历史作答处理"
            },
        ))
    };
    let question = QuestionIR {
        qid: format!("dom-{index}"),
        index,
        kind,
        // 交付形态由主控审题决定，抽取阶段不猜
        deliverable: crate::agent::Deliverable::Text,
        stem,
        stem_media: Vec::<Media>::new(),
        options,
        blanks: raw.blanks,
        starter,
        attachments: Vec::new(),
        source: SourceRef::Dom {
            site: snapshot.site.clone(),
            block_ref: String::new(),
            control_ref: String::new(),
            option_refs: Vec::new(),
            upload_ref: String::new(),
        },
        confidence: raw.confidence.unwrap_or(0.5).clamp(0.0, 1.0),
        batchable: true,
        meta: QuestionMeta::default(),
    };
    question.validate()?;
    Ok(question)
}

/// 去掉模型偶尔包在外面的代码围栏
fn strip_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(start) = trimmed.find('{') else {
        return trimmed;
    };
    let Some(end) = trimmed.rfind('}') else {
        return trimmed;
    };
    if end < start {
        return trimmed;
    }
    &trimmed[start..=end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> PageSnapshot {
        PageSnapshot {
            site: Site::LeetCode,
            url: "https://example.com/q".to_string(),
            title: "两数之和".to_string(),
            text: "题目正文".to_string(),
        }
    }

    #[test]
    fn parses_single_choice() {
        let raw = r#"{"questions":[{"index":1,"kind":"single","stem":"下列说法正确的是","options":[{"id":"A","text":"甲"},{"id":"B","text":"乙"}],"confidence":0.92}]}"#;
        let report = build_report(raw, &snapshot()).unwrap();
        assert_eq!(report.questions.len(), 1);
        let question = &report.questions[0];
        assert_eq!(question.kind, QuestionKind::Single);
        assert_eq!(question.options.len(), 2);
        assert_eq!(question.qid, "dom-1");
        assert!((question.confidence - 0.92).abs() < 0.001);
    }

    #[test]
    fn strips_code_fence() {
        let raw = "```json\n{\"questions\":[]}\n```";
        let report = build_report(raw, &snapshot()).unwrap();
        assert!(report.questions.is_empty());
    }

    #[test]
    fn invalid_question_is_skipped_with_reason() {
        let raw = r#"{"questions":[{"index":2,"kind":"single","stem":"只有选项没给全","options":[{"id":"A","text":"甲"}]}]}"#;
        let report = build_report(raw, &snapshot()).unwrap();
        assert!(report.questions.is_empty());
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].0, 2);
        assert!(report.skipped[0].1.contains("选项"));
    }

    #[test]
    fn starter_official_is_detected_from_content() {
        let raw = r#"{"questions":[{"index":1,"kind":"code","stem":"补全函数","starter":"class Solution {\npublic:\n    int f(int x) {\n    }\n};"}]}"#;
        let report = build_report(raw, &snapshot()).unwrap();
        assert!(report.questions[0].starter.as_ref().unwrap().is_official());
    }

    #[test]
    fn malformed_json_is_an_error() {
        assert!(build_report("这不是 JSON", &snapshot()).is_err());
    }
}
