//! 博思作业适配器（客观题）
//!
//! 主观作业（交文件）仍走原专用流程：它只有「一份作业」，交付物是代码工程 +
//! Word，附件下载/打包/上传都是平台特有协议，套不进题目流水线，也没有收益。
//!
//! 客观作业题目来自 `RenCaiYaClient`，提交值必须是选项的 `orderNum`，
//! 所以回填时统一走 `map_homework_answer`，不自己拼。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::agent::{AgentAnswer, AnswerAgent, Ask, BatchAnswer, BatchItem, Judge};
use crate::agent_next::progress::ProgressSink;
use crate::api::rencaiya::{homework_prompt, map_homework_answer, RenCaiYaClient};
use crate::error::{AppError, Result};
use crate::models::{HomeworkStatus, RenCaiYaHomeworkQuestion};
use crate::state::HomeworkQueueState;
use crate::store::now_unix;

use super::super::backend::SolveBackend;
use super::super::gather::VecGather;
use super::super::ir::{OptionIR, QuestionIR, QuestionMeta, SourceRef};
use super::super::monitor::{ProgressEmitter, ProgressPayload};
use super::super::sink::{Answer, Sink, WriteReport};

/// 一次客观作业任务需要的上下文
pub struct HomeworkContext<'a> {
    pub agent: &'a AnswerAgent,
    pub client: &'a RenCaiYaClient,
    pub slot: Arc<Mutex<HomeworkQueueState>>,
    pub stu_homework_id: String,
}

/// 题号字母：平台按数组位置展示 A/B/C，提交时再用 `orderNum`
fn letter_of(index: usize) -> char {
    (b'A' + (index as u8 % 26)) as char
}

/// 题型编码 → 主控题型
///
/// 判断题按单选处理：平台提交接口只认选项字母，`map_homework_answer`
/// 也不接受「对/错」。选项内容本身写的是正确/错误，模型不会答错。
fn kind_of(style: i32) -> crate::agent::QuestionKind {
    match style {
        2 | 4 => crate::agent::QuestionKind::Single,
        3 => crate::agent::QuestionKind::Multiple,
        _ => crate::agent::QuestionKind::Other,
    }
}

/// 平台题目 → 主控契约
pub fn build_ir(questions: &[RenCaiYaHomeworkQuestion]) -> Vec<QuestionIR> {
    questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let options = question
                .options
                .iter()
                .enumerate()
                .filter_map(|(position, option)| {
                    OptionIR::new(
                        letter_of(position).to_string(),
                        &option.content,
                        "",
                    )
                    .ok()
                })
                .collect();
            QuestionIR {
                qid: question.question_id.to_string(),
                index: index + 1,
                kind: kind_of(question.style),
                deliverable: crate::agent::Deliverable::Text,
                stem: question.content.clone(),
                stem_media: Vec::new(),
                options,
                blanks: 0,
                starter: None,
                attachments: Vec::new(),
                source: SourceRef::Api {
                    entry: "homework".to_string(),
                    path: format!("questions[{index}]"),
                },
                confidence: 1.0,
                batchable: true,
                meta: QuestionMeta::default(),
            }
        })
        .collect()
}

/// 构造采集器
pub fn gather(questions: &[RenCaiYaHomeworkQuestion]) -> VecGather {
    VecGather::new(build_ir(questions))
}

/// 做题后端
pub struct HomeworkBackend<'a, 'c> {
    ctx: &'c HomeworkContext<'a>,
    questions: HashMap<String, RenCaiYaHomeworkQuestion>,
}

impl<'a, 'c> HomeworkBackend<'a, 'c> {
    pub fn new(ctx: &'c HomeworkContext<'a>, questions: &[RenCaiYaHomeworkQuestion]) -> Self {
        Self {
            ctx,
            questions: questions
                .iter()
                .map(|question| (question.question_id.to_string(), question.clone()))
                .collect(),
        }
    }
}

impl SolveBackend for HomeworkBackend<'_, '_> {
    async fn judge(&self, content: &Value) -> Result<Judge> {
        self.ctx.agent.judge(content).await
    }

    async fn answer_batch(&self, items: &[BatchItem]) -> Result<Vec<BatchAnswer>> {
        self.ctx.agent.answer_batch(items).await
    }

    async fn answer(
        &self,
        _question: &QuestionIR,
        ask: Ask,
        task_dir: &std::path::Path,
    ) -> Result<AgentAnswer> {
        self.ctx.agent.answer(ask, task_dir).await
    }

    async fn answer_instrumented(
        &self,
        _question: &QuestionIR,
        ask: Ask,
        task_dir: &std::path::Path,
        sink: &dyn ProgressSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<AgentAnswer> {
        self.ctx
            .agent
            .answer_instrumented(ask, task_dir, sink, cancel)
            .await
    }

    async fn content_for(
        &self,
        question: &QuestionIR,
        _task_dir: &std::path::Path,
    ) -> Result<Value> {
        let source = self.questions.get(&question.qid).ok_or_else(|| {
            AppError::Api(format!("作业里找不到题 {}", question.qid))
        })?;
        Ok(Value::String(homework_prompt(source)))
    }
}

/// 客观作业回填器：逐题映射成平台提交值，收口一次提交
pub struct HomeworkSink<'a, 'c> {
    ctx: &'c HomeworkContext<'a>,
    questions: HashMap<String, RenCaiYaHomeworkQuestion>,
    skipped: Mutex<usize>,
}

impl<'a, 'c> HomeworkSink<'a, 'c> {
    pub fn new(ctx: &'c HomeworkContext<'a>, questions: &[RenCaiYaHomeworkQuestion]) -> Self {
        Self {
            ctx,
            questions: questions
                .iter()
                .map(|question| (question.question_id.to_string(), question.clone()))
                .collect(),
            skipped: Mutex::new(0),
        }
    }

    pub fn skipped(&self) -> usize {
        *self.skipped.lock().unwrap_or_else(|err| err.into_inner())
    }
}

impl Sink for HomeworkSink<'_, '_> {
    async fn write(&self, question: &QuestionIR, answer: &Answer) -> Result<WriteReport> {
        if !answer.artifacts.is_empty() {
            return Err(AppError::Api(format!(
                "客观作业题 {} 不该产生附件",
                question.qid
            )));
        }
        let source = self.questions.get(&question.qid).ok_or_else(|| {
            AppError::Api(format!("作业里找不到题 {}", question.qid))
        })?;
        let mapped = map_homework_answer(source, &answer.text)?;
        {
            let mut state = self
                .ctx
                .slot
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            state.answered += 1;
            state.answers.push(mapped);
            state.updated_at = now_unix();
        }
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
            // 有题没做完就不提交，由上层报错
            return Ok(());
        }
        let pairs: Vec<(i64, String)> = {
            let state = self
                .ctx
                .slot
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            state
                .answers
                .iter()
                .map(|answer| (answer.question_id, answer.value.clone()))
                .collect()
        };
        self.ctx
            .client
            .commit_homework(&self.ctx.stu_homework_id, &pairs)
            .await?;
        let mut state = self
            .ctx
            .slot
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        state.submitted = true;
        state.status = HomeworkStatus::Done;
        state.updated_at = now_unix();
        Ok(())
    }
}

/// 进度出口
pub struct SlotEmitter {
    slot: Arc<Mutex<HomeworkQueueState>>,
}

impl SlotEmitter {
    pub fn new(slot: Arc<Mutex<HomeworkQueueState>>) -> Self {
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
        state.stage = "AI 作答中".to_string();
        state.updated_at = now_unix();
    }
}
