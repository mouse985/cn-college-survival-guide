//! 问卷适配器
//!
//! 问卷题量少、提交不可撤销：逐题收集答案，收口时整份提交。
//! 有跳过题时不自动提交，与旧队列行为一致。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::agent::AnswerAgent;
use crate::api::client::ChaoxingClient;
use crate::api::survey;
use crate::error::{AppError, Result};
use crate::models::SurveyPaper;
use crate::state::SurveyQueueState;

use super::super::gather::VecGather;
use super::super::ir::QuestionIR;
use super::super::monitor::{ProgressEmitter, ProgressPayload};
use super::super::sink::{Answer, Sink, WriteReport};
use super::ir_from_work_question;

/// 一次问卷任务需要的上下文
pub struct SurveyContext<'a> {
    pub agent: &'a AnswerAgent,
    pub client: &'a ChaoxingClient,
    pub slot: Arc<Mutex<SurveyQueueState>>,
}

/// 题目 → 主控契约
pub fn build_ir(paper: &SurveyPaper) -> Vec<QuestionIR> {
    paper
        .questions
        .iter()
        .map(|question| ir_from_work_question(question, "survey"))
        .collect()
}

/// 构造采集器
pub fn gather(paper: &SurveyPaper) -> VecGather {
    VecGather::new(build_ir(paper))
}

/// 构造做题后端
pub fn backend<'a, 'c>(
    ctx: &'a SurveyContext<'c>,
    paper: &'c SurveyPaper,
) -> super::work_backend::WorkBackend<'c, 'c> {
    super::work_backend::WorkBackend::new(ctx.agent, ctx.client, &paper.questions)
}

/// 问卷回填器：逐题收集，收口整份提交
pub struct SurveySink<'a, 'c> {
    ctx: &'c SurveyContext<'a>,
    paper: &'c SurveyPaper,
    answers: Mutex<BTreeMap<String, String>>,
    skipped: Mutex<usize>,
}

impl<'a, 'c> SurveySink<'a, 'c> {
    pub fn new(ctx: &'c SurveyContext<'a>, paper: &'c SurveyPaper) -> Self {
        Self {
            ctx,
            paper,
            answers: Mutex::new(BTreeMap::new()),
            skipped: Mutex::new(0),
        }
    }

    pub fn skipped(&self) -> usize {
        *self.skipped.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// 手动确认后立即提交（有跳过题时由外层调用）
    pub async fn submit_now(&self) -> Result<()> {
        let answers = {
            let guard = self.answers.lock().unwrap_or_else(|err| err.into_inner());
            guard.clone()
        };
        survey::submit_paper(self.ctx.client, self.paper, &answers).await?;
        self.ctx
            .slot
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .submitted = true;
        Ok(())
    }
}

impl Sink for SurveySink<'_, '_> {
    async fn write(&self, question: &QuestionIR, answer: &Answer) -> Result<WriteReport> {
        if !answer.artifacts.is_empty() {
            return Err(AppError::Api(format!(
                "题 {} 生成了附件，但问卷没有附件上传通道",
                question.qid
            )));
        }
        {
            let mut answers = self.answers.lock().unwrap_or_else(|err| err.into_inner());
            answers.insert(question.qid.clone(), answer.text.clone());
        }
        let count = {
            let answers = self.answers.lock().unwrap_or_else(|err| err.into_inner());
            answers.len()
        };
        let mut state = self
            .ctx
            .slot
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        state.answered = count;
        state.current_index = Some(question.index.saturating_sub(1));
        Ok(WriteReport {
            ok: true,
            readback_ok: true,
            detail: String::new(),
        })
    }

    async fn skip(&self, question: &QuestionIR, _reason: &str) -> Result<()> {
        let mut skipped = self.skipped.lock().unwrap_or_else(|err| err.into_inner());
        *skipped += 1;
        let total = *skipped;
        let mut state = self
            .ctx
            .slot
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        state.skipped = total;
        state.current_index = Some(question.index.saturating_sub(1));
        Ok(())
    }

    async fn finish(&self) -> Result<()> {
        if self.skipped() > 0 {
            return Ok(());
        }
        self.submit_now().await
    }
}

/// 进度出口：只回写题数与已完成数（问卷状态没有阶段字段）
pub struct SlotEmitter {
    slot: Arc<Mutex<SurveyQueueState>>,
}

impl SlotEmitter {
    pub fn new(slot: Arc<Mutex<SurveyQueueState>>) -> Self {
        Self { slot }
    }
}

impl ProgressEmitter for SlotEmitter {
    fn emit(&self, payload: ProgressPayload) {
        let mut state = self.slot.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(total) = payload.total {
            state.total = total;
        }
        state.answered = payload.done;
    }
}
