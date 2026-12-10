//! 接口入口共用的做题后端
//!
//! 章节答题、问卷、作业、随堂练习的题目都是 `WorkQuestion`，做题能力完全一致：
//! 审题、批量作答、单题作答、内容构造（含附件解析）。区别只在回填协议，
//! 所以后端收敛成这一份，各入口只写自己的 Sink。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde_json::Value;

use crate::agent::{AgentAnswer, AnswerAgent, Ask, BatchAnswer, BatchItem, Judge};
use crate::agent_next::progress::ProgressSink;
use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::WorkQuestion;

use super::super::backend::SolveBackend;
use super::super::ir::QuestionIR;

/// 基于 `WorkQuestion` 的做题后端
pub struct WorkBackend<'a, 'c> {
    agent: &'a AnswerAgent,
    client: &'c ChaoxingClient,
    questions: HashMap<String, WorkQuestion>,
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
            questions: questions
                .iter()
                .map(|question| (question.qid.clone(), question.clone()))
                .collect(),
        }
    }
}

impl SolveBackend for WorkBackend<'_, '_> {
    async fn judge(&self, content: &Value) -> Result<Judge> {
        self.agent.judge(content).await
    }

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
    ) -> Result<AgentAnswer> {
        self.agent
            .answer_instrumented(ask, task_dir, sink, cancel)
            .await
    }

    async fn content_for(&self, question: &QuestionIR, task_dir: &Path) -> Result<Value> {
        let source = self
            .questions
            .get(&question.qid)
            .ok_or_else(|| AppError::Api(format!("找不到题 {}", question.qid)))?;
        self.agent
            .solver()
            .content_for(self.client, source, task_dir)
            .await
    }
}
