//! 章节答题 / 作业任务点适配器
//!
//! 取题复用 `api::work`，回填复用 `work::submit_work`；主控负责分批与逐题调度。
//!
//! 这个入口有三件事必须原样保留，不能因为换成主控而退化：
//! - 解析歧义三态：判不出来就不写回、不重答、留痕给人工；
//! - 歧义复核：先答后查，带着候选再问一次模型，失败仍按歧义处理；
//! - 作答节奏：快速模式每题间隔 2 秒，拟人模式按题型排时间线、整卷至少一分钟。
//!
//! 章节模板没有附件上传通道，答案只取文字；有跳过题时不自动交卷。

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::agent::{AgentAnswer, AnswerAgent, Ask, BatchAnswer, BatchItem};
use crate::answer_queue::{
    summarize_response, wait_submit_note, write_ambiguous_log, Rhythm, FAST_QUESTION_GAP_SECS,
    STOP_SLICE_MS,
};
use crate::api::client::ChaoxingClient;
use crate::api::work;
use crate::diag;
use crate::error::{AppError, Result};
use crate::models::{AnswerPace, WorkQuestion};
use crate::state::AnswerQueueState;

use super::super::backend::SolveBackend;
use super::super::gather::VecGather;
use super::super::ir::QuestionIR;
use super::super::monitor::{ProgressEmitter, ProgressPayload};
use super::super::sink::{Answer, Sink, WriteReport};
use super::ir_from_work_question;

/// 一次章节答题任务需要的上下文
pub struct AnswerContext<'a> {
    pub agent: &'a AnswerAgent,
    pub client: &'a ChaoxingClient,
    pub slot: Arc<Mutex<AnswerQueueState>>,
    /// 当前作业在队列里的下标
    pub index: usize,
    pub pace: AnswerPace,
    /// 与主控共用的取消位
    pub cancel: Arc<AtomicBool>,
    /// 开始作答的时刻：节奏计划以它为原点
    pub started: Instant,
}

/// 题目 → 主控契约
pub fn build_ir(parsed: &work::ParsedWork) -> Vec<QuestionIR> {
    parsed
        .questions
        .iter()
        .map(|question| ir_from_work_question(question, "answer"))
        .collect()
}

/// 构造采集器
pub fn gather(parsed: &work::ParsedWork) -> VecGather {
    VecGather::new(build_ir(parsed))
}

/// 章节答题的做题后端
///
/// 比通用后端多做一件事：单题答案按原始题目归一化，判出歧义时可以复核一次。
pub struct AnswerBackend<'a, 'c> {
    ctx: &'c AnswerContext<'a>,
    questions: HashMap<String, WorkQuestion>,
    ambiguous: Arc<Mutex<Vec<(usize, String, String)>>>,
}

impl<'a, 'c> AnswerBackend<'a, 'c> {
    pub fn new(
        ctx: &'c AnswerContext<'a>,
        questions: &[WorkQuestion],
        ambiguous: Arc<Mutex<Vec<(usize, String, String)>>>,
    ) -> Self {
        Self {
            ctx,
            questions: questions
                .iter()
                .map(|question| (question.qid.clone(), question.clone()))
                .collect(),
            ambiguous,
        }
    }

    /// 本轮解析歧义的题（下标从 0 开始）
    pub fn ambiguous_rows(&self) -> Vec<(usize, String, String)> {
        self.ambiguous
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    fn source(&self, question: &QuestionIR) -> Result<&WorkQuestion> {
        self.questions
            .get(&question.qid)
            .ok_or_else(|| AppError::Api(format!("章节答题里找不到题 {}", question.qid)))
    }

    fn record_ambiguous(&self, source: &WorkQuestion, reason: &str, raw: &str) {
        diag::log(
            "answer",
            &format!(
                "题目 {} 解析有歧义，未写回：{reason}",
                source.qid
            ),
        );
        self.ambiguous
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push((source.index, reason.to_string(), raw.to_string()));
    }

    /// 复核一次：带着初答候选去查一轮资料，让模型自己决定改判还是维持
    ///
    /// 返回 `Some((复核后的答案原文, 本次用的候选))`；`None` = 这一次没复核。
    /// 复核请求失败也返回 `None`：复核是锦上添花，升级成整题失败是倒退。
    async fn recheck(
        &self,
        content: Value,
        question: &WorkQuestion,
        raw: &str,
        task_dir: &Path,
    ) -> Option<(String, String)> {
        let hint = work::candidate_hint(question, raw)?;
        if !work::should_recheck(&question.kind, Some(&hint), false) {
            return None;
        }
        let second = self
            .ctx
            .agent
            .answer(
                crate::agent::Ask::objective_checked(content, hint.clone()),
                task_dir,
            )
            .await
            .ok()?;
        Some((crate::agent::sanitize_model_text(&second.text), hint))
    }

    /// 归一化答案；歧义时复核一次，仍判不出来就留痕并报错
    async fn settle(
        &self,
        source: &WorkQuestion,
        answer: AgentAnswer,
        content: Option<Value>,
        task_dir: &Path,
    ) -> Result<AgentAnswer> {
        match work::normalize_answer(source, &answer.text) {
            Ok(work::Normalized::Certain(text)) => Ok(AgentAnswer {
                text,
                artifacts: answer.artifacts,
                deliverable: answer.deliverable,
            }),
            Ok(work::Normalized::Ambiguous { reason, raw }) => {
                diag::log(
                    "answer",
                    &format!(
                        "answer.ambiguous qid={} kind={} reason={reason}",
                        source.qid, source.kind
                    ),
                );
                // 有题面才谈得上复核：复核要拿同一份内容再问一次模型。
                if let Some(content) = content {
                    if let Some((text, hint)) =
                        self.recheck(content, source, &raw, task_dir).await
                    {
                        match work::normalize_answer(source, &text) {
                            Ok(work::Normalized::Certain(final_text)) => {
                                diag::log(
                                    "answer",
                                    &format!(
                                        "answer.rechecked resolved qid={} kind={} hint={hint} final={final_text}",
                                        source.qid, source.kind
                                    ),
                                );
                                return Ok(AgentAnswer {
                                    text: final_text,
                                    artifacts: answer.artifacts,
                                    deliverable: answer.deliverable,
                                });
                            }
                            Ok(work::Normalized::Ambiguous {
                                reason: again,
                                raw: raw_again,
                            }) => {
                                let detail = work::recheck_reason(&again);
                                diag::log(
                                    "answer",
                                    &format!(
                                        "answer.rechecked unresolved qid={} kind={} hint={hint} reason={again}",
                                        source.qid, source.kind
                                    ),
                                );
                                self.record_ambiguous(source, &detail, &raw_again);
                                return Err(AppError::Api(format!(
                                    "解析有歧义，未写回（{detail}）"
                                )));
                            }
                            Err(e) => {
                                let detail = work::recheck_reason(&e.to_string());
                                self.record_ambiguous(source, &detail, &text);
                                return Err(AppError::Api(format!(
                                    "解析有歧义，未写回（{detail}）"
                                )));
                            }
                        }
                    }
                }
                self.record_ambiguous(source, &reason, &raw);
                Err(AppError::Api(format!(
                    "解析有歧义，未写回（{reason}）"
                )))
            }
            Err(e) => Err(AppError::Api(e.to_string())),
        }
    }
}

impl SolveBackend for AnswerBackend<'_, '_> {
    async fn answer_batch(&self, items: &[BatchItem]) -> Result<Vec<BatchAnswer>> {
        self.ctx.agent.answer_batch(items).await
    }

    async fn answer(
        &self,
        question: &QuestionIR,
        ask: Ask,
        task_dir: &Path,
    ) -> Result<AgentAnswer> {
        let source = self.source(question)?;
        let content = match &ask {
            Ask::Objective(content) | Ask::ObjectiveChecked { content, .. } => {
                Some(content.clone())
            }
            Ask::Subjective { .. } => None,
        };
        let answer = self.ctx.agent.answer(ask, task_dir).await?;
        self.settle(source, answer, content, task_dir).await
    }

    async fn answer_instrumented(
        &self,
        question: &QuestionIR,
        ask: Ask,
        task_dir: &Path,
        sink: &dyn crate::agent_next::progress::ProgressSink,
        cancel: Option<&AtomicBool>,
        supervisor: Option<&crate::agent_next::supervisor::ControlSupervisor<'_>>,
    ) -> Result<AgentAnswer> {
        let source = self.source(question)?;
        let answer = self
            .ctx
            .agent
            .answer_instrumented(ask, task_dir, sink, cancel, supervisor)
            .await?;
        // 主观题也要过同一套清洗：简答原样保留，编程题去 Markdown 围栏
        self.settle(source, answer, None, task_dir).await
    }

    async fn content_for(&self, question: &QuestionIR, task_dir: &Path) -> Result<Value> {
        let source = self.source(question)?;
        self.ctx
            .agent
            .solver()
            .content_for(self.ctx.client, source, task_dir)
            .await
    }
}

/// 章节答题的回填器
///
/// 逐题收集文字答案，收口时一次 `submit_work`。节奏也放在这里：
/// 回填是「一题落地」的节点，服务端观察到的时间线由它决定。
pub struct AnswerSink<'a, 'c> {
    ctx: &'c AnswerContext<'a>,
    parsed: &'c work::ParsedWork,
    page: &'c work::WorkPage,
    answers: Mutex<BTreeMap<String, String>>,
    skipped: Mutex<usize>,
    rhythm: Option<Rhythm>,
}

impl<'a, 'c> AnswerSink<'a, 'c> {
    pub fn new(
        ctx: &'c AnswerContext<'a>,
        parsed: &'c work::ParsedWork,
        page: &'c work::WorkPage,
    ) -> Self {
        let rhythm = match ctx.pace {
            AnswerPace::Human => Some(Rhythm::plan(&parsed.questions)),
            AnswerPace::Fast => None,
        };
        Self {
            ctx,
            parsed,
            page,
            answers: Mutex::new(BTreeMap::new()),
            skipped: Mutex::new(0),
            rhythm,
        }
    }

    pub fn skipped(&self) -> usize {
        *self.skipped.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// 手动确认后立即提交（有跳过题时由外层调用）
    pub async fn submit_now(&self) -> Result<()> {
        if self.ctx.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.submit().await
    }

    async fn submit(&self) -> Result<()> {
        let answers = {
            let guard = self.answers.lock().unwrap_or_else(|err| err.into_inner());
            guard.clone()
        };
        let body = work::submit_work(
            self.ctx.client,
            self.parsed,
            &answers,
            &self.page.user_id,
            self.page,
        )
        .await?;
        let mut state = self
            .ctx
            .slot
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let item = &mut state.items[self.ctx.index];
        // 交卷成功 = 这个任务点完成，status 是前端与悬浮窗的完成标记
        item.status = crate::models::AnswerStatus::Done;
        item.answered = self.parsed.questions.len();
        item.error = None;
        item.note = None;
        item.score = summarize_response(&body);
        item.updated_at = crate::store::now_unix();
        Ok(())
    }

    /// 等到 `started` 之后的第 `mark` 秒；返回 false 表示等待期间用户按了停止
    async fn wait_mark(&self, mark: f64) -> bool {
        let target = Duration::from_secs_f64(mark);
        let elapsed = self.ctx.started.elapsed();
        if elapsed >= target {
            return !self.ctx.cancel.load(Ordering::Relaxed);
        }
        let mut left = target - elapsed;
        let slice = Duration::from_millis(STOP_SLICE_MS);
        while !left.is_zero() {
            if self.ctx.cancel.load(Ordering::Relaxed) {
                return false;
            }
            let step = left.min(slice);
            tokio::time::sleep(step).await;
            left -= step;
        }
        !self.ctx.cancel.load(Ordering::Relaxed)
    }

    /// 一道题落地后的节奏等待
    async fn pace_after(&self, question: &QuestionIR) {
        match (&self.rhythm, self.ctx.pace) {
            (Some(rhythm), AnswerPace::Human) => {
                // QuestionIR.index 从 1 开始，节奏表从 0 开始
                if let Some(mark) = rhythm.mark(question.index.saturating_sub(1)) {
                    let _ = self.wait_mark(mark).await;
                }
            }
            (None, AnswerPace::Fast) => {
                // 快速模式：每题之间固定间隔，与改造前的行为一致
                self.sleep_unless_cancelled(Duration::from_secs(FAST_QUESTION_GAP_SECS))
                    .await;
            }
            _ => {}
        }
    }

    async fn sleep_unless_cancelled(&self, total: Duration) -> bool {
        let mut left = total;
        let slice = Duration::from_millis(STOP_SLICE_MS);
        while !left.is_zero() {
            if self.ctx.cancel.load(Ordering::Relaxed) {
                return false;
            }
            let step = left.min(slice);
            tokio::time::sleep(step).await;
            left -= step;
        }
        !self.ctx.cancel.load(Ordering::Relaxed)
    }

    fn set_note(&self, note: Option<&str>) {
        let mut state = self
            .ctx
            .slot
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let item = &mut state.items[self.ctx.index];
        item.note = note.map(str::to_string);
        item.updated_at = crate::store::now_unix();
    }
}

impl Sink for AnswerSink<'_, '_> {
    async fn write(&self, question: &QuestionIR, answer: &Answer) -> Result<WriteReport> {
        // 章节模板没有附件/图片上传通道：产物只记日志，答案取文字
        if !answer.artifacts.is_empty() {
            let paths: Vec<String> = answer
                .artifacts
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            diag::log(
                "answer",
                &format!(
                    "题目 {} 生成了附件，但当前模板没有上传通道: {}",
                    question.qid,
                    paths.join(", ")
                ),
            );
            return Err(AppError::Api(format!(
                "题目 {} 生成了附件（{}），但章节答题没有附件上传通道；请改用作业/考试或随堂练习入口",
                question.qid,
                paths.join(", ")
            )));
        }
        let count = {
            let mut answers = self
                .answers
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            answers.insert(question.qid.clone(), answer.text.clone());
            answers.len()
        };
        {
            let mut state = self
                .ctx
                .slot
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            let item = &mut state.items[self.ctx.index];
            item.answered = count;
            item.total = self.parsed.questions.len();
            item.updated_at = crate::store::now_unix();
        }
        self.pace_after(question).await;
        Ok(WriteReport {
            ok: true,
            readback_ok: true,
            detail: String::new(),
        })
    }

    async fn skip(&self, question: &QuestionIR, reason: &str) -> Result<()> {
        {
            let mut skipped = self
                .skipped
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            *skipped += 1;
        }
        diag::log(
            "answer",
            &format!("题目 {} 跳过：{reason}", question.qid),
        );
        // 少答几题也不能缩短整卷时长：节奏按原题量排
        self.pace_after(question).await;
        Ok(())
    }

    async fn finish(&self) -> Result<()> {
        if self.skipped() > 0 {
            // 有跳过题不自动交卷，交由外层等待用户确认
            return Ok(());
        }
        if let Some(mark) = self.rhythm.as_ref().and_then(Rhythm::last) {
            // 最后一题答完还要压住到整卷下限才能交卷，这段时间一个请求都不发。
            // 不告诉用户「在等」，界面就只是静止不动，看起来像卡死。
            self.set_note(Some("等待交卷（拟人节奏）"));
            if !self.wait_mark(mark).await {
                self.set_note(None);
                return Ok(());
            }
            self.set_note(None);
        }
        self.submit().await
    }
}

/// 进度出口：把主控阶段写回队列状态，供前端轮询
pub struct SlotEmitter {
    slot: Arc<Mutex<AnswerQueueState>>,
    index: usize,
}

impl SlotEmitter {
    pub fn new(slot: Arc<Mutex<AnswerQueueState>>, index: usize) -> Self {
        Self { slot, index }
    }
}

impl ProgressEmitter for SlotEmitter {
    fn emit(&self, payload: ProgressPayload) {
        let mut state = self.slot.lock().unwrap_or_else(|err| err.into_inner());
        state.current_index = Some(self.index);
        if let Some(total) = payload.total {
            state.items[self.index].total = total;
        }
        // 已答题数只认回填成功的题：跳过不计入
        state.items[self.index].answered = payload.ok;
        state.items[self.index].updated_at = crate::store::now_unix();
    }
}

/// 「等待手动提交」的文案（三分支：手机端做不了 / 解析歧义 / 两者都有）
pub fn manual_note(skipped: usize, ambiguous: usize) -> String {
    wait_submit_note(skipped, ambiguous)
}

/// 写作业级歧义留痕
pub fn write_ambiguous(path: &Path, rows: &[(usize, String, String)]) {
    write_ambiguous_log(path, rows);
}
