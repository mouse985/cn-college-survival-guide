//! 主控指挥官：主控的过程判断点——看着做题端每一步，自主决定
//! 沉默 / 提要求 / 提前收题。
//!
//! 与 judge（判交付形态）并列。指挥官是**过程性**的：做题端每走一轮，
//! 指挥官观察一次本轮发生了什么，自由生成自然语言要求注入下一轮——
//! 像监考老师看着学生做题。指挥官只观察过程，不替学生做题；
//! 「说什么/何时说」由主控模型自主决定（提示词明确：多数步骤应沉默），
//! 不预设指令模板；解析失败一律按沉默处理——指挥失败不伤害做题主流程。

use crate::ai_store::ThinkingLevel;
use crate::api::deepseek::{DeepSeekSolver, StreamKind};
use serde_json::json;

/// 一次观察的输入：截至当前步的做题过程事实
pub struct ObserveRequest {
    /// 题面（指挥官据此判断跑偏）
    pub question_text: String,
    /// 场景上下文（课程/章节），可空
    pub scene: String,
    /// 当前步序号（1 起）
    pub step: usize,
    /// 累计工具调用次数
    pub tool_calls: usize,
    /// 已产出附件数
    pub artifacts: usize,
    /// 连续空转次数（工具成功但无增量）
    pub idle: usize,
    /// 连续工具失败次数
    pub tool_failures: usize,
    /// 上一轮输出是否被长度上限截断
    pub truncated: bool,
    /// 剩余可用指令条数
    pub instructs_left: usize,
}

/// 指挥三态
pub enum SupervisorOutcome {
    /// 不说话（多数步骤应是它）
    Silence,
    /// 向做题端提一条要求（自然语言，注入下一轮）
    Instruct(String),
    /// 极端失控：提前收题（不交半成品，走兜底/留痕）
    Finish(String),
}

/// 指挥官提示词来自技能卡 `## supervisor` 节（资产化：改口径改技能卡即可）
fn supervisor_system() -> Option<String> {
    let skill = crate::agent_next::prompt::supervisor_skill().ok()?;
    if skill.trim().is_empty() {
        return None;
    }
    Some(skill)
}

/// 主控指挥官（自持 solver；`silent()` 用于不需要指挥的场合）
pub struct ControlSupervisor<'a> {
    solver: Option<&'a DeepSeekSolver>,
}

impl<'a> ControlSupervisor<'a> {
    pub fn new(solver: &'a DeepSeekSolver) -> Self {
        Self { solver: Some(solver) }
    }

    /// 静默指挥官：不说话（自检/无模型场合）
    pub fn silent() -> Self {
        Self { solver: None }
    }
}

impl ControlSupervisor<'_> {
    /// 观察一步，产出指挥决策。任何失败按沉默处理。
    pub async fn observe(&self, req: &ObserveRequest) -> SupervisorOutcome {
        if req.instructs_left == 0 {
            return SupervisorOutcome::Silence;
        }
        let Some(system) = supervisor_system() else {
            return SupervisorOutcome::Silence;
        };
        let Some(solver) = self.solver else {
            return SupervisorOutcome::Silence;
        };
        let mut user = String::new();
        if !req.scene.trim().is_empty() {
            user.push_str(&format!("场景：{}\n", req.scene.trim()));
        }
        user.push_str(&format!(
            "题面：\n{}\n\n做题过程（第 {} 步已结束）：\n- 工具调用累计 {} 次\n- 已产出附件 {} 份\n- 连续空转 {} 次\n- 连续工具失败 {} 次\n- 上一步输出被截断：{}\n- 剩余可提要求 {} 条\n\n\
             判断：学生是否在跑偏、漏看题型约束、偏离课程语境，或该收口了还在磨蹭？\
             有明确、具体的理由才提要求；多数步骤应该沉默。",
            req.question_text.trim(),
            req.step,
            req.tool_calls,
            req.artifacts,
            req.idle,
            req.tool_failures,
            if req.truncated { "是" } else { "否" },
            req.instructs_left,
        ));
        let mut on_delta = |kind: StreamKind, text: &str| {
            let slot = match kind {
                StreamKind::Content => "model",
                StreamKind::Reasoning => "think",
            };
            crate::study_overlay::activity_stream_src("ctrl", slot, text);
        };
        let raw = match tokio::time::timeout(
            std::time::Duration::from_secs(60),
            solver.complete_short_stream(
                &system,
                &user,
                96,
                ThinkingLevel::Off,
                &mut on_delta,
            ),
        )
        .await
        {
            // 指挥官不能拖慢做题：超时/失败一律沉默
            Ok(Ok(raw)) => raw,
            _ => {
                crate::study_overlay::activity_stream_end("model", "");
                return SupervisorOutcome::Silence;
            }
        };
        crate::study_overlay::activity_stream_end("model", "");
        parse_outcome(&raw)
    }
}

/// 解析「动作|内容」两段指挥决策
///
/// 动作只认 沉默/指令/收题；解析失败一律沉默——指挥失败不伤害做题主流程。
pub fn parse_outcome(raw: &str) -> SupervisorOutcome {
    let raw = raw.trim();
    let mut parts = raw.splitn(2, '|');
    let action = parts.next().unwrap_or("").trim();
    let body = parts.next().unwrap_or("").trim();
    match action {
        "沉默" => SupervisorOutcome::Silence,
        "指令" if !body.is_empty() => SupervisorOutcome::Instruct(body.to_string()),
        "收题" if !body.is_empty() => SupervisorOutcome::Finish(body.to_string()),
        // 空输出、胡话、只有动作没有内容：全部沉默
        _ => SupervisorOutcome::Silence,
    }
}

/// 指令注入做题端对话：标记来源，让做题端知道这是主控的要求
pub fn instruct_message(text: &str) -> serde_json::Value {
    json!({
        "role": "system",
        "content": format!("[主控要求] {}", text.trim())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_three_actions() {
        assert!(matches!(parse_outcome("沉默"), SupervisorOutcome::Silence));
        match parse_outcome("指令|这是单选题，只能选一个字母") {
            SupervisorOutcome::Instruct(msg) => assert!(msg.contains("单选")),
            _ => panic!("应为 Instruct"),
        }
        match parse_outcome("收题|连续跑偏且不产出") {
            SupervisorOutcome::Finish(reason) => assert!(reason.contains("跑偏")),
            _ => panic!("应为 Finish"),
        }
    }

    #[test]
    fn malformed_outcomes_are_silence() {
        assert!(matches!(parse_outcome(""), SupervisorOutcome::Silence));
        assert!(matches!(parse_outcome("差不多"), SupervisorOutcome::Silence));
        // 指令没有内容：沉默
        assert!(matches!(parse_outcome("指令|"), SupervisorOutcome::Silence));
        // 胡话带管道：动作认不出来，沉默
        assert!(matches!(parse_outcome("差不多|随便"), SupervisorOutcome::Silence));
    }

    #[test]
    fn instruct_message_marks_source() {
        let msg = instruct_message("注意否定词");
        assert!(msg.to_string().contains("[主控要求]"));
        assert!(msg.to_string().contains("注意否定词"));
    }
}
