//! 审题结论类型
//!
//! 判定已迁到主控（`control::judge` 的 `ControlJudge`）：提示词、标签表
//! （含 source / project）、严格映射纪律都在那边。这里只保留跨层共享的
//! 结论类型——主控判完，做题端只消费形状。

use super::question::Deliverable;

/// 审题结论：交付形态 + 模型给的一句依据
///
/// 依据会原样带进作答上下文，让做题时知道「为什么这样交」，
/// 避免审题判成 Word、作答却又写了一段纯文字。
/// 简答/论述的**作答结构**不走判定：平台评分模板是常量，
/// 固定写在技能卡 `skills/answer.md` 的 text 节里。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judge {
    pub deliverable: Deliverable,
    pub reason: String,
    /// 这道题是否必须用手机端预置之外的库、或必须联网/起外部程序
    ///
    /// 只有安卓用它做「整题跳过」；桌面端解析后忽略。
    pub needs_native: bool,
}
