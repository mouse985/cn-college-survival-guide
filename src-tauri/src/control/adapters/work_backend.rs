//! 接口入口共用的做题后端
//!
//! 章节答题、问卷、作业、随堂练习的题目都是 `WorkQuestion`，做题能力完全一致：
//! 审题、批量作答、单题作答、内容构造（含附件解析）。区别只在回填协议，
//! 所以后端收敛成这一份，各入口只写自己的 Sink。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde_json::Value;

use crate::agent::{AgentAnswer, AnswerAgent, Ask, BatchAnswer, BatchItem};
use crate::agent_next::progress::ProgressSink;
use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::WorkQuestion;

use super::super::backend::SolveBackend;
use super::super::ir::QuestionIR;

/// 基于 `WorkQuestion` 的做题后端
///
/// 审题不在后端契约里：交付形态由主控的 `control::judge` 判定。
pub struct WorkBackend<'a, 'c> {
    agent: &'a AnswerAgent,
    client: &'c ChaoxingClient,
    /// 原始题目登记表；驱动模式逐页喂题，用锁支持增量登记
    questions: std::sync::Mutex<HashMap<String, WorkQuestion>>,
}

impl<'a, 'c> WorkBackend<'a, 'c> {
    pub fn new(
        agent: &'a AnswerAgent,
        client: &'c ChaoxingClient,
        questions: &[WorkQuestion],
    ) -> Self {
        Self {
            agent,
            client,
            questions: std::sync::Mutex::new(
                questions
                    .iter()
                    .map(|question| (question.qid.clone(), question.clone()))
                    .collect(),
            ),
        }
    }

    /// 增量喂题：逐页/逐题采集的入口每拿到一题就登记进来
    ///
    /// `&self`：驱动模式下 ControlAgent 持有本后端的共享引用，
    /// 登记靠内部锁，不改引用关系。
    pub fn add_question(&self, question: &WorkQuestion) {
        self.questions
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(question.qid.clone(), question.clone());
    }
}

impl SolveBackend for WorkBackend<'_, '_> {
    async fn answer_batch(&self, items: &[BatchItem]) -> Result<Vec<BatchAnswer>> {
        self.agent.answer_batch(items).await
    }

    async fn answer(
        &self,
        _question: &QuestionIR,
        ask: Ask,
        task_dir: &Path,
    ) -> Result<AgentAnswer> {
        self.agent.answer(ask, task_dir).await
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
        self.agent
            .answer_instrumented(ask, task_dir, sink, cancel, supervisor)
            .await
    }

    async fn content_for(&self, question: &QuestionIR, task_dir: &Path) -> Result<Value> {
        let source = self
            .questions
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&question.qid)
            .cloned()
            .ok_or_else(|| AppError::Api(format!("找不到题 {}", question.qid)))?;
        self.agent
            .solver()
            .content_for(self.client, &source, task_dir)
            .await
    }
}
