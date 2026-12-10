//! 作业/考试（整卷模板）适配器
//!
//! 只接整卷模板：题目在一个 form 里、一次提交。单页模式（逐题翻页、带图片/附件
//! 上传）协议完全不同，继续走原实现。
//!
//! 整卷模板没有附件通道，答案只取文字；有跳过题时不自动交卷。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::agent::AnswerAgent;
use crate::api::client::ChaoxingClient;
use crate::api::work;
use crate::error::{AppError, Result};
use crate::state::WorkQueueState;

use super::super::gather::VecGather;
use super::super::ir::QuestionIR;
use super::super::monitor::{ProgressEmitter, ProgressPayload};
use super::super::sink::{Answer, Sink, WriteReport};
use super::{ir_from_work_question, work_backend::WorkBackend};

/// 一次整卷作业需要的上下文
pub struct WorkContext<'a> {
    pub agent: &'a AnswerAgent,
    pub client: &'a ChaoxingClient,
    pub slot: Arc<Mutex<WorkQueueState>>,
    /// 当前作业在队列里的下标
    pub index: usize,
}

/// 题目 → 主控契约
pub fn build_ir(parsed: &work::ParsedWork) -> Vec<QuestionIR> {
    parsed
        .questions
        .iter()
        .map(|question| ir_from_work_question(question, "work"))
        .collect()
}

/// 构造采集器
pub fn gather(parsed: &work::ParsedWork) -> VecGather {
    VecGather::new(build_ir(parsed))
}

/// 构造做题后端
pub fn backend<'a, 'c>(
    ctx: &'a WorkContext<'c>,
    parsed: &'c work::ParsedWork,
) -> WorkBackend<'c, 'c> {
    WorkBackend::new(ctx.agent, ctx.client, &parsed.questions)
}

/// 整卷回填器：逐题收集文字答案，收口一次提交
pub struct WorkSink<'a, 'c> {
    ctx: &'c WorkContext<'a>,
    parsed: &'c work::ParsedWork,
    page: &'c work::WorkPage,
    answers: Mutex<BTreeMap<String, String>>,
    skipped: Mutex<usize>,
}

impl<'a, 'c> WorkSink<'a, 'c> {
    pub fn new(
        ctx: &'c WorkContext<'a>,
        parsed: &'c work::ParsedWork,
        page: &'c work::WorkPage,
    ) -> Self {
        Self {
            ctx,
            parsed,
            page,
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
        work::submit_work_form(self.ctx.client, self.parsed, &answers, self.page).await?;
        let mut state = self
            .ctx
            .slot
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        state.items[self.ctx.index].submitted = true;
        Ok(())
    }
}

impl Sink for WorkSink<'_, '_> {
    async fn write(&self, question: &QuestionIR, answer: &Answer) -> Result<WriteReport> {
        if !answer.artifacts.is_empty() {
            return Err(AppError::Api(format!(
                "整卷作业题 {} 不该产生附件",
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
        state.items[self.ctx.index].answered = count;
        Ok(WriteReport {
            ok: true,
            readback_ok: true,
            detail: String::new(),
        })
    }

    async fn skip(&self, _question: &QuestionIR, _reason: &str) -> Result<()> {
        let mut skipped = self.skipped.lock().unwrap_or_else(|err| err.into_inner());
        *skipped += 1;
        Ok(())
    }

    async fn finish(&self) -> Result<()> {
        if self.skipped() > 0 {
            return Ok(());
        }
        self.submit_now().await
    }
}

/// 进度出口
pub struct SlotEmitter {
    slot: Arc<Mutex<WorkQueueState>>,
    index: usize,
}

impl SlotEmitter {
    pub fn new(slot: Arc<Mutex<WorkQueueState>>, index: usize) -> Self {
        Self { slot, index }
    }
}

impl ProgressEmitter for SlotEmitter {
    fn emit(&self, payload: ProgressPayload) {
        let mut state = self.slot.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(total) = payload.total {
            state.items[self.index].questions = total;
        }
        state.items[self.index].answered = payload.done;
    }
}
