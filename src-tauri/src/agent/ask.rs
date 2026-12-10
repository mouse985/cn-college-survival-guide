//! 交给智能体的一道题
//!
//! `Objective` 与 `Subjective` 共用同一个 `content`（字符串或多模态数组），
//! 区别只在「允不允许调用工具」。拆成两种而不是一个布尔，是为了让调用点
//! 一眼看出这题会不会多轮请求。
//!
//! 上下文边界：**隔离只发生在题目之间**——每题进来时新建 `messages`，
//! 不同题互不可见；同一题内部（审题结论 + 多轮工具调用）共享同一段上下文，
//! 不在中途清空。

use super::question::Deliverable;
use serde_json::Value;

pub enum Ask {
    /// 客观题：单轮请求，不注册工具
    Objective(Value),
    /// 客观题复核：先有初答候选，再带检索资料让模型确认或改判
    ///
    /// 为什么不是「先检索再作答」（pre-search）：先搜再答会把模型的注意力从
    /// 题面挪到检索结果上——对本来就会的题，这是净损失（多一次请求、多一次被
    /// 无关资料带偏的机会）。所以检索只在**已有疑点**时发生：队列先按
    /// [`Ask::objective`] 拿到初答，只有初答可疑才带着候选回来复核。
    ///
    /// `hint` 是初答候选：字母串 `C` / `ABD`，或填空题的 `甲|乙`。复核**永远
    /// 不会把有答案的题变成失败**——检索失败、模型请求失败、输出读不懂，一律
    /// 原样返回 `hint`。
    ObjectiveChecked {
        /// 题面（多模态，与 `Objective` 同构）
        content: Value,
        /// 初答候选
        hint: String,
    },
    /// 主观题：允许工具循环
    ///
    /// `judge` 是审题结论的依据，会写进系统提示：让作答侧知道「为什么这样交」，
    /// 避免判成 Word 却写了一段纯文字。它和 `content` 属于同一题的上下文，
    /// 只在题目之间隔离时被丢弃。
    Subjective {
        content: Value,
        deliverable: Deliverable,
        judge: String,
    },
}

impl Ask {
    /// 客观题
    pub fn objective(content: Value) -> Self {
        Self::Objective(content)
    }

    /// 客观题复核：`hint` 是初答候选（字母串或填空题的 `甲|乙`）
    pub fn objective_checked(content: Value, hint: String) -> Self {
        Self::ObjectiveChecked { content, hint }
    }

    /// 主观题
    pub fn subjective(content: Value, deliverable: Deliverable, judge: String) -> Self {
        Self::Subjective {
            content,
            deliverable,
            judge,
        }
    }
}
