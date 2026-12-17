//! 业务适配器
//!
//! 每个入口一个适配器，只做三件事：把平台题目转成 `QuestionIR`、把做题能力
//! 接到 `SolveBackend`、把答案按平台协议回填。调度与批次策略全部复用主控层，
//! 不在适配器里复制循环。

pub mod answer;
pub mod homework;
pub mod quiz;
pub mod rencaiya;
pub mod survey;
pub mod work;
pub mod work_backend;

use crate::agent::QuestionKind;
use crate::models::WorkQuestion;

use super::ir::{Attachment, OptionIR, QuestionIR, QuestionMeta, SourceRef};

/// 平台题目 → 主控契约
///
/// 接口入口的题目已经是结构化的，`confidence` 固定为 1；带题干图片或附件的题
/// 不允许批量（批量题面只渲染纯文本，模型会看不到真正的内容）。
pub fn ir_from_work_question(question: &WorkQuestion, entry: &str) -> QuestionIR {
    let options = question
        .options
        .iter()
        .filter_map(|option| {
            // 判断题的提交值是页面 val-param（true/false），不是选项字母：
            // 选项 id 必须直接取它，批量答案写回时才能原样提交。
            let id = if question.kind == "judge" && !option.value.trim().is_empty() {
                option.value.trim().to_string()
            } else if option.label.trim().is_empty() {
                option.value.clone()
            } else {
                option.label.clone()
            };
            OptionIR::new(id, &option.text, "").ok()
        })
        .collect();
    QuestionIR {
        qid: question.qid.clone(),
        index: question.index + 1,
        kind: QuestionKind::from_kind_str(&question.kind),
        deliverable: crate::agent::Deliverable::Text,
        stem: question.stem.clone(),
        stem_media: Vec::new(),
        options,
        blanks: question.blanks,
        starter: None,
        // 附件由各入口的 `content_for` 下载解析，这里不预先落盘
        attachments: Vec::<Attachment>::new(),
        source: SourceRef::Api {
            entry: entry.to_string(),
            path: format!("questions[{}]", question.index),
        },
        confidence: 1.0,
        batchable: question.images.is_empty() && question.attachments.is_empty(),
        meta: QuestionMeta {
            course: question.course.clone(),
            ..QuestionMeta::default()
        },
    }
}
