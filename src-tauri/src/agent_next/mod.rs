//! 下一代做题智能体（并行开发，未接入业务）
//!
//! 与 `crate::agent` 完全隔离：业务代码在验收前不引用本模块，唯一调用方是
//! 评测入口 `examples/agent_eval.rs`，因此新增/修改本模块不会改变 APP 的任何行为。
//! 全部模块通过考评后，再用 `agent_next::engine::run` 替换
//! `agent::AnswerAgent::answer_with_tools`。
//!
//! 模块与考评计划（`docs/做题智能体-分模块开发与考评计划.md`）一一对应：
//!
//! | 模块 | 文件 | 职责 |
//! |---|---|---|
//! | 阶段 0 | [`solver`] / [`trajectory`] | 模型可注入、轨迹事件流 |
//! | M1 | [`prompt`] | 上下文装配 |
//! | M2 | [`context`] | 压缩与进度笔记 |
//! | M3 | [`tooling`] | 工具面与回执 |
//! | M4/M6 | [`engine`] | 循环、里程碑、deadline |
//! | M5 | [`verify`] | 结构与形态验证 |
//! | M7 | [`report`] / [`trajectory`] | 单题诊断 |
//!
//! M8（沙箱与运行时）通过 [`prompt`] 的环境约束与 [`engine`] 的产物目录检查落地。

pub mod context;
pub mod engine;
/// 真实模型 / 真实运行时联调（桌面评测用）
///
/// 依赖桌面 CPython 子进程（`tools::python_runner` 在 Android 上被 cfg 排除），
/// 因此 Android 目标不编译本模块；它不属于 APP 运行路径。
#[cfg(not(target_os = "android"))]
pub mod live;
pub mod prompt;
pub mod progress;
pub mod report;
pub mod solver;
pub mod tooling;
pub mod trajectory;
pub mod verify;

use serde_json::{Value, json};

use crate::api::deepseek::ChatTurn;

pub use engine::{budget, deadline, run};
/// 评测入口需要构造回放档位与空学生信息，这里重新导出，避免把私有模块暴露出去
pub use crate::ai_store::ThinkingLevel;
pub use crate::models::StudentProfile;
/// 提示词装配的平台开关；评测入口的 M1 快照也要用
pub use crate::runtime::Platform;

/// 模型输出的统一清洗：思考块 → 伪协议标记 → 答案围栏
///
/// 与旧实现同一口径，但这里独立一份：新智能体验收前不能依赖旧模块的私有实现，
/// 替换时两边可以逐条对比（见考评计划 M1「提示词条目 ↔ 代码执行点」）。
pub(crate) fn sanitize(text: &str) -> String {
    let mut cleaned = text.to_string();
    for tag in ["think", "analysis", "reasoning"] {
        cleaned = strip_reasoning_block(&cleaned, tag);
    }
    let cleaned = strip_protocol_markup(&cleaned);
    unwrap_answer_fence(&cleaned).trim().to_string()
}

/// 剔掉模型输出里的工具调用协议标记（DSML）
///
/// 附件产出后我们会关掉 `tools`，模型仍可能把调用写成文本协议。那是内部协议，
/// 不能进学生答案：标记之前是有效正文，从标记处截断。
fn strip_protocol_markup(text: &str) -> String {
    const MARKERS: [&str; 3] = ["｜｜DSML", "<|DSML|", "<｜｜DSML"];
    let cut = MARKERS
        .iter()
        .filter_map(|marker| text.find(marker))
        .min()
        .unwrap_or(text.len());
    let head = &text[..cut];
    head.trim_end_matches(|c: char| c == '<' || c == '/' || c.is_whitespace())
        .to_string()
}

/// 删掉某一种思考标签包起来的整段内容；标签名必须精确匹配
fn strip_reasoning_block(text: &str, tag: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let boundary = |after: &str| match after.chars().next() {
        Some('>') => true,
        Some(c) => c.is_whitespace(),
        None => false,
    };
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find('<') {
        let at = cursor + rel;
        if let Some(after) = lower[at..].strip_prefix(close.as_str()) {
            if boundary(after) {
                out.push_str(&text[cursor..at]);
                cursor = match after.find('>') {
                    Some(gt) => at + close.len() + gt + 1,
                    None => lower.len(),
                };
                continue;
            }
        }
        if let Some(after) = lower[at..].strip_prefix(open.as_str()) {
            if boundary(after) {
                out.push_str(&text[cursor..at]);
                let Some(gt) = after.find('>') else {
                    return out;
                };
                let body_start = at + open.len() + gt + 1;
                match lower[body_start..].find(&close) {
                    Some(rel_close) => {
                        let close_at = body_start + rel_close;
                        cursor = match lower[close_at + close.len()..].find('>') {
                            Some(gt) => close_at + close.len() + gt + 1,
                            None => lower.len(),
                        };
                    }
                    None => return out,
                }
                continue;
            }
        }
        let end = text[at..]
            .chars()
            .next()
            .map_or(text.len(), |c| at + c.len_utf8());
        out.push_str(&text[cursor..end]);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// 去掉整段答案外面的 ```answer / ```text 围栏；```rust 这类正文围栏要留着
fn unwrap_answer_fence(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let Some((info, body)) = rest.split_once('\n') else {
        return trimmed;
    };
    if !matches!(
        info.trim().to_ascii_lowercase().as_str(),
        "" | "answer" | "text" | "txt"
    ) {
        return trimmed;
    }
    body.trim_end()
        .strip_suffix("```")
        .map_or(trimmed, |inner| inner.trim())
}

/// 回填 assistant 轮次：必须原样带回 `reasoning_content`
///
/// 思考模式下服务端强制校验历史里的 assistant 消息，少这个字段下一轮直接 400。
pub(crate) fn echo(turn: &ChatTurn, content: &str) -> Value {
    let mut message = turn.raw_message.clone();
    match message.as_object_mut() {
        Some(map) => {
            map.insert("content".to_string(), json!(content));
            message
        }
        None => json!({ "role": "assistant", "content": content }),
    }
}
