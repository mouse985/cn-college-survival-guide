//! 题目渲染
//!
//! 把 `QuestionIR` 变成做题智能体能读的纯文本。刻意不用 Markdown：
//! 每多一个符号都是 token，而且模型偶尔会把符号当正文抄进答案。

use serde_json::Value;

use crate::agent::{BatchItem, Deliverable};

use super::ir::QuestionIR;

/// 渲染成纯文本题面
pub fn render_question(ir: &QuestionIR) -> String {
    let mut out = String::new();
    // 场景事实（课程/章节/页面标题）：做题端、审题、指挥官共用同一份中性事实
    if let Some(course) = ir.meta.course.as_deref().filter(|c| !c.trim().is_empty()) {
        out.push_str(course.trim());
        out.push_str("\n\n");
    }
    out.push_str(&ir.stem);
    for media in &ir.stem_media {
        out.push('\n');
        out.push_str("[图片] ");
        out.push_str(&media.path.display().to_string());
        if !media.note.trim().is_empty() {
            out.push(' ');
            out.push_str(&media.note);
        }
    }
    for option in &ir.options {
        out.push('\n');
        out.push_str(option.option_id());
        out.push('.');
        out.push_str(option.text());
    }
    for attachment in &ir.attachments {
        out.push('\n');
        out.push_str("[附件] ");
        out.push_str(&attachment.name);
        out.push_str(" 路径 ");
        out.push_str(&attachment.path.display().to_string());
    }
    if let Some(starter) = &ir.starter {
        out.push('\n');
        out.push_str(if starter.is_official() {
            "[起始代码 官方脚手架]"
        } else {
            "[起始代码 历史作答]"
        });
        out.push('\n');
        out.push_str(starter.text());
    }
    out
}

/// 渲染成做题智能体接受的 content
pub fn content(ir: &QuestionIR) -> Value {
    Value::String(render_question(ir))
}

/// 转成批量作答的一项
pub fn batch_item(ir: &QuestionIR) -> BatchItem {
    BatchItem {
        qid: ir.qid.clone(),
        kind: ir.kind,
        stem: ir.stem.clone(),
        options: ir
            .options
            .iter()
            .map(|option| (option.option_id().to_string(), option.text().to_string()))
            .collect(),
        blanks: ir.blanks,
    }
}

/// 客观题的交付形态固定为文字
pub fn objective_deliverable() -> Deliverable {
    Deliverable::Text
}

/// 这道题是否走批量快车道
///
/// 主观题必须逐题；带附件或题干媒体的题也不能批量——批量题面只渲染纯文本，
/// 会让模型看不到真正的题目内容。
pub fn is_batchable(ir: &QuestionIR) -> bool {
    ir.batchable && !ir.kind.is_subjective() && ir.attachments.is_empty() && ir.stem_media.is_empty()
}
