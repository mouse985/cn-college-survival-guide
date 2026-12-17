//! 做题后端抽象
//!
//! 主控只依赖这组能力，不直接绑死 `AnswerAgent`：
//! - 生产实现是唯一的做题智能体；
//! - 自检/回放可以用内存实现，不接模型也能验证调度与回填流程。

#![allow(async_fn_in_trait)]

use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde_json::Value;

use crate::agent::{AgentAnswer, AnswerAgent, Ask, BatchAnswer, BatchItem};
use crate::agent_next::progress::ProgressSink;
use crate::error::Result;

use super::ir::QuestionIR;

/// 做题后端
///
/// 交付形态判断不在后端契约里：主控用自己的审题器（`control::judge`）
/// 判定，做题后端只管答题。
pub trait SolveBackend {
    /// 客观题批量作答
    async fn answer_batch(&self, items: &[BatchItem]) -> Result<Vec<BatchAnswer>>;
    /// 单题作答
    ///
    /// 带上 `question` 是有意的：单题链路的答案需要按**原始题目**做归一化
    /// （选项集合、填空数量都在题目里），封装成通用 `Ask` 之后就丢掉了。
    async fn answer(
        &self,
        question: &QuestionIR,
        ask: Ask,
        task_dir: &Path,
    ) -> Result<AgentAnswer>;
    /// 带观测与取消的作答（主观题）
    ///
    /// `supervisor` 由主控传入：做题循环内主控可观察并提要求（None = 无指挥）。
    async fn answer_instrumented(
        &self,
        question: &QuestionIR,
        ask: Ask,
        task_dir: &Path,
        sink: &dyn ProgressSink,
        cancel: Option<&AtomicBool>,
        supervisor: Option<&crate::agent_next::supervisor::ControlSupervisor<'_>>,
    ) -> Result<AgentAnswer>;
    /// 构造做题内容
    ///
    /// 默认由控制层按 IR 渲染；业务适配器可以覆盖它，用原平台的附件解析
    /// （随堂练习会下载并拆出 Word/PDF 里的题目）。
    async fn content_for(&self, question: &QuestionIR, task_dir: &Path) -> Result<Value>;
}

impl SolveBackend for AnswerAgent {
    async fn answer_batch(&self, items: &[BatchItem]) -> Result<Vec<BatchAnswer>> {
        AnswerAgent::answer_batch(self, items).await
    }

    async fn answer(
        &self,
        _question: &QuestionIR,
        ask: Ask,
        task_dir: &Path,
    ) -> Result<AgentAnswer> {
        AnswerAgent::answer(self, ask, task_dir).await
    }

    async fn answer_instrumented(
        &self,
        _question: &QuestionIR,
        ask: Ask,
        task_dir: &Path,
        sink: &dyn ProgressSink,
        cancel: Option<&AtomicBool>,
        supervisor: Option<&crate::agent_next::supervisor::ControlSupervisor<'_>>,
    ) -> Result<AgentAnswer> {
        AnswerAgent::answer_instrumented(self, ask, task_dir, sink, cancel, supervisor).await
    }

    async fn content_for(&self, question: &QuestionIR, _task_dir: &Path) -> Result<Value> {
        Ok(super::prompt::content(question))
    }
}
