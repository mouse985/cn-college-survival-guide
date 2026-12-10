//! 主控运行器：采集 → 归一化 → 分批/逐题 → 回填
//!
//! 设计见 `docs/主控智能体-设计.md`。这里把各模块串成一条流水线：
//! - 客观题/填空题走批量快车道；
//! - 主观题严格逐题（单槽工作台）；
//! - 每道题的回填都必须回读确认；
//! - 全程写 O1~O7 观测节点，并把进度交给 `ProgressEmitter`。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::agent::{AgentAnswer, Ask, BatchItem, Deliverable, Judge, QuestionKind};
use crate::agent_next::progress::{AgentEvent, ProgressSink};
use crate::error::Result;

use super::backend::SolveBackend;
use super::batch::{self, Batch, BatchClass};
use super::gather::Gather;
use super::ir::{QuestionIR, SourceRef};
use super::monitor::{ControlEvent, Monitor, ProgressEmitter, RunSummary};
use super::prompt;
use super::schedule::{Phase, Scheduler};
use super::sink::{Answer, Sink};

/// 一次主控任务
pub struct ControlConfig {
    /// 入口名（quiz / survey / work / dom…），用于日志与进度
    pub entry: String,
    /// 题目工作区根目录；主观题每题在其下建 `q-<qid>`
    pub task_base: PathBuf,
    /// 主控取消信号
    pub cancel: Arc<AtomicBool>,
}

/// 主控智能体
///
/// 采集器与回填器用泛型而不是 trait object：`async fn` 在 trait 里不满足
/// dyn 兼容，这里用静态分发保持类型安全与零动态开销。
pub struct ControlAgent<'a, G: Gather, S: Sink, B: SolveBackend> {
    backend: &'a B,
    gather: &'a mut G,
    sink: &'a S,
    emitter: &'a dyn ProgressEmitter,
    config: ControlConfig,
    monitor: Arc<Mutex<Monitor>>,
    scheduler: Scheduler,
}

impl<'a, G: Gather, S: Sink, B: SolveBackend> ControlAgent<'a, G, S, B> {
    pub fn new(
        backend: &'a B,
        gather: &'a mut G,
        sink: &'a S,
        emitter: &'a dyn ProgressEmitter,
        config: ControlConfig,
    ) -> Self {
        let paper_id = format!("{}-{}", config.entry, crate::diag::now_ms());
        let monitor = Monitor::new(paper_id, config.entry.clone(), None);
        Self {
            backend,
            gather,
            sink,
            emitter,
            config,
            monitor: Arc::new(Mutex::new(monitor)),
            scheduler: Scheduler::new(),
        }
    }

    /// 跑完一次任务
    pub async fn run(&mut self) -> Result<RunSummary> {
        self.scheduler.advance(Phase::Gathering)?;
        self.record(ControlEvent::GatherStart {
            entry: self.config.entry.clone(),
            mode: "auto".to_string(),
        });

        let gather_started = Instant::now();
        let mut questions: Vec<QuestionIR> = Vec::new();
        while let Some(question) = self.gather.next().await? {
            match question.validate() {
                Ok(()) => {
                    self.record(ControlEvent::GatherItem {
                        qid: question.qid.clone(),
                        kind: format!("{:?}", question.kind),
                        confidence: question.confidence,
                        elapsed_ms: gather_started.elapsed().as_millis() as u64,
                    });
                    questions.push(question);
                }
                Err(reason) => self.skip_question(&question, reason).await,
            }
        }
        self.record(ControlEvent::GatherEnd {
            count: questions.len(),
            elapsed_ms: gather_started.elapsed().as_millis() as u64,
        });

        self.scheduler.advance(Phase::Normalizing)?;
        self.scheduler.advance(Phase::Batching)?;

        // 可批量的题走快车道；带附件/题干媒体的题与主观题逐题处理
        let (batchable, individual): (Vec<QuestionIR>, Vec<QuestionIR>) = questions
            .iter()
            .cloned()
            .partition(prompt::is_batchable);
        let mut seq = 1usize;
        let batches = batch::plan(&batchable, &mut seq);
        for batch in &batches {
            if self.cancel_requested() {
                break;
            }
            self.record(ControlEvent::BatchPlan {
                batch_id: batch.id.clone(),
                kind: format!("{:?}", batch.kind),
                size: batch.size(),
            });
            match batch.class() {
                BatchClass::Subjective => {
                    for qid in &batch.qids {
                        if self.cancel_requested() {
                            break;
                        }
                        if let Some(question) = find(&questions, qid) {
                            self.solve_subjective(question).await;
                        }
                    }
                }
                _ => self.solve_batch(batch, &questions).await,
            }
        }
        for question in &individual {
            if self.cancel_requested() {
                break;
            }
            if question.kind.is_subjective() {
                self.solve_subjective(question).await;
            } else {
                self.solve_single_objective(&question.qid, &questions).await;
            }
        }

        self.scheduler.advance(Phase::Finishing)?;
        let counts = {
            let guard = self.monitor.lock().unwrap_or_else(|err| err.into_inner());
            guard.summary()
        };
        // 中途取消时不做收口提交，避免交上半份答案
        if !self.cancel_requested() {
            if let Err(error) = self.sink.finish().await {
                self.record(ControlEvent::Finish {
                    total: questions.len(),
                    ok: counts.ok,
                    skipped: counts.skipped,
                    elapsed_ms: counts.elapsed_ms,
                });
                return Err(error);
            }
        }
        self.record(ControlEvent::Finish {
            total: questions.len(),
            ok: counts.ok,
            skipped: counts.skipped,
            elapsed_ms: counts.elapsed_ms,
        });
        self.scheduler.advance(Phase::Done)?;

        let guard = self.monitor.lock().unwrap_or_else(|err| err.into_inner());
        Ok(guard.summary())
    }

    fn cancel_requested(&self) -> bool {
        self.config.cancel.load(Ordering::Relaxed)
    }

    fn record(&self, event: ControlEvent) {
        let mut guard = self.monitor.lock().unwrap_or_else(|err| err.into_inner());
        guard.apply(event);
        if let Some(payload) = guard.emit_due(crate::diag::now_ms()) {
            drop(guard);
            self.emitter.emit(payload);
        }
    }

    /// 跳过一题：先让回填器补空答案（整卷提交时结构才完整），再记事件
    async fn skip_question(&mut self, question: &QuestionIR, reason: String) {
        crate::study_overlay::activity(
            "warn",
            &format!(
                "第 {} 题跳过：{}",
                question.index,
                reason.chars().take(40).collect::<String>()
            ),
        );
        if let Err(error) = self.sink.skip(question, &reason).await {
            crate::diag::log("control", &format!("跳过回填失败：{error}"));
        }
        self.record(ControlEvent::Skip {
            qid: question.qid.clone(),
            reason,
        });
    }

    /// 客观题/填空题：一次作答一批
    async fn solve_batch(&mut self, batch: &Batch, questions: &[QuestionIR]) {
        let items: Vec<BatchItem> = batch
            .qids
            .iter()
            .filter_map(|qid| find(questions, qid))
            .map(prompt::batch_item)
            .collect();
        if items.is_empty() {
            return;
        }
        self.record(ControlEvent::SolveStart {
            target: batch.id.clone(),
            kind: format!("{:?}", batch.kind),
        });
        let started = Instant::now();
        match self.backend.answer_batch(&items).await {
            Ok(answers) => {
                let chars: usize = answers.iter().map(|item| item.answer.chars().count()).sum();
                self.record(ControlEvent::SolveEnd {
                    target: batch.id.clone(),
                    exit: "ok".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    answer_chars: chars,
                    questions: answers.len(),
                });
                let answered: Vec<String> = answers.iter().map(|item| item.qid.clone()).collect();
                for answer in &answers {
                    if let Some(question) = find(questions, &answer.qid) {
                        // 批量协议用 `|` 分隔多个空，提交协议要的是换行；
                        // 在这里统一换算，各入口的 Sink 都拿到可直接提交的正文。
                        let text = if question.kind == QuestionKind::Blank {
                            answer.answer.replace('|', "\n")
                        } else {
                            answer.answer.clone()
                        };
                        self.write_one(question, text, Vec::new()).await;
                    }
                }
                // 批量里缺的题单独重问，绝不静默少交
                for item in &items {
                    if !answered.contains(&item.qid) {
                        self.solve_single_objective(&item.qid, questions).await;
                    }
                }
            }
            Err(error) => {
                self.record(ControlEvent::SolveEnd {
                    target: batch.id.clone(),
                    exit: "model_fail".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    answer_chars: 0,
                    questions: 0,
                });
                // 批量失败不等于每道题都失败：解析错误、个别题答案非法都会让
                // 整批报错。改成逐题重问，宁可多花几次请求，也不静默少交。
                crate::diag::log(
                    "control",
                    &format!("批量作答失败，改逐题重问：{error}"),
                );
                for item in &items {
                    if let Some(question) = find(questions, &item.qid) {
                        crate::diag::log(
                            "control",
                            &format!("O4 fallback q={} reason=batch_fail", question.qid),
                        );
                        self.solve_single_objective(&item.qid, questions).await;
                    }
                }
            }
        }
    }

    /// 批量缺失时的单题重问
    async fn solve_single_objective(&mut self, qid: &str, questions: &[QuestionIR]) {
        let Some(question) = find(questions, qid) else {
            return;
        };
        self.record(ControlEvent::SolveStart {
            target: qid.to_string(),
            kind: format!("{:?}", question.kind),
        });
        let task_dir = match crate::tools::reset_question_dir(&self.config.task_base, qid) {
            Ok(dir) => dir,
            Err(error) => {
                self.skip_question(question, format!("创建题目工作区失败：{error}"))
                    .await;
                return;
            }
        };
        crate::study_overlay::clear_activity();
        let content = match self.backend.content_for(question, &task_dir).await {
            Ok(content) => content,
            Err(error) => {
                self.skip_question(question, format!("题面读取失败：{error}"))
                    .await;
                return;
            }
        };
        let started = Instant::now();
        match self
            .backend
            .answer(question, Ask::Objective(content), &task_dir)
            .await
        {
            Ok(answer) => {
                self.record(ControlEvent::SolveEnd {
                    target: qid.to_string(),
                    exit: "ok".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    answer_chars: answer.text.chars().count(),
                    questions: 1,
                });
                let artifacts = artifact_paths(&answer);
                self.write_one(question, answer.text, artifacts).await;
            }
            Err(error) => {
                self.record(ControlEvent::SolveEnd {
                    target: qid.to_string(),
                    exit: "model_fail".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    answer_chars: 0,
                    questions: 0,
                });
                self.skip_question(question, format!("单题作答失败：{error}"))
                    .await;
            }
        }
    }

    /// 主观题：严格逐题
    async fn solve_subjective(&mut self, question: &QuestionIR) {
        if self.scheduler.stage(&question.qid).is_err() {
            self.skip_question(question, "工作台被占用，跳过本题".to_string())
                .await;
            return;
        }

        let task_dir = match crate::tools::reset_question_dir(&self.config.task_base, &question.qid)
        {
            Ok(dir) => dir,
            Err(error) => {
                self.finish_subjective_error(question, format!("创建题目工作区失败：{error}"))
                    .await;
                return;
            }
        };
        crate::study_overlay::clear_activity();
        let content = match self.backend.content_for(question, &task_dir).await {
            Ok(content) => content,
            Err(error) => {
                self.finish_subjective_error(question, format!("题面读取失败：{error}"))
                    .await;
                return;
            }
        };
        let judge = if question.kind == QuestionKind::Code {
            // 在线编程题的提交物就是源码，这是题面事实，不交给审题判断
            Judge {
                deliverable: Deliverable::Source,
                reason: "在线编程题，代码直接填进页面编辑器".to_string(),
                needs_native: false,
            }
        } else {
            match self.backend.judge(&content).await {
                Ok(judge) => judge,
                Err(error) => {
                    self.finish_subjective_error(question, format!("审题失败：{error}"))
                        .await;
                    return;
                }
            }
        };
        // 安卓能力边界：必须用预置库之外的 C 扩展、必须联网或起外部程序时整题跳过
        if crate::runtime::is_android() && judge.needs_native {
            self.finish_subjective_error(
                question,
                format!("需要手机端不具备的能力：{}", judge.reason),
            )
            .await;
            return;
        }

        self.record(ControlEvent::SolveStart {
            target: question.qid.clone(),
            kind: format!("{:?}", question.kind),
        });
        if let Err(error) = self.scheduler.advance(Phase::Solving) {
            self.finish_subjective_error(question, format!("状态机异常：{error}"))
                .await;
            return;
        }

        let started = Instant::now();
        let result = {
            let sink = MonitorSink {
                monitor: &self.monitor,
                emitter: self.emitter,
            };
            self.backend
                .answer_instrumented(
                    question,
                    Ask::Subjective {
                        content,
                        deliverable: judge.deliverable,
                        judge: judge.reason.clone(),
                    },
                    &task_dir,
                    &sink,
                    Some(self.config.cancel.as_ref()),
                )
                .await
        };

        match result {
            Ok(answer) => {
                self.record(ControlEvent::SolveEnd {
                    target: question.qid.clone(),
                    exit: "ok".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    answer_chars: answer.text.chars().count(),
                    questions: 1,
                });
                let mut solved = question.clone();
                solved.deliverable = judge.deliverable;
                let artifacts = artifact_paths(&answer);
                let _ = self.scheduler.advance(Phase::Verifying);
                let _ = self.scheduler.advance(Phase::Writing);
                self.write_one(&solved, answer.text, artifacts).await;
            }
            Err(error) => {
                self.record(ControlEvent::SolveEnd {
                    target: question.qid.clone(),
                    exit: "model_fail".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    answer_chars: 0,
                    questions: 0,
                });
                self.skip_question(question, error.to_string()).await;
            }
        }

        let _ = self.scheduler.release();
        let _ = self.scheduler.advance(Phase::Batching);
    }

    /// 审题/工作区失败：记录、释放工作台、回到 Batching
    async fn finish_subjective_error(&mut self, question: &QuestionIR, reason: String) {
        self.skip_question(question, reason).await;
        let _ = self.scheduler.release();
        let _ = self.scheduler.advance(Phase::Batching);
    }

    /// 回填一道题并记录结果
    async fn write_one(&mut self, question: &QuestionIR, text: String, artifacts: Vec<PathBuf>) {
        self.record(ControlEvent::WriteStart {
            qid: question.qid.clone(),
            target: target_of(&question.source),
        });
        let started = Instant::now();
        let answer = Answer { text, artifacts };
        match self.sink.write(question, &answer).await {
            Ok(report) => {
                crate::study_overlay::activity(
                    "ok",
                    &format!("第 {} 题已回填", question.index),
                );
                self.record(ControlEvent::WriteEnd {
                    qid: question.qid.clone(),
                    ok: report.ok,
                    readback_ok: report.readback_ok,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
            Err(error) => {
                self.skip_question(question, format!("回填失败：{error}"))
                    .await;
            }
        }
    }
}

/// 做题循环事件 → 日志与进度
struct MonitorSink<'a> {
    monitor: &'a Arc<Mutex<Monitor>>,
    emitter: &'a dyn ProgressEmitter,
}

impl ProgressSink for MonitorSink<'_> {
    fn on(&self, event: AgentEvent) {
        // 悬浮窗动作流：模型流式正文/思考、工具耗时、验证结果都经这一处映射
        crate::study_overlay::publish_agent_event(&event);
        if matches!(event, AgentEvent::Token { .. } | AgentEvent::Think { .. }) {
            // token 级事件只用于实时展示，不参与整卷进度统计
            return;
        }
        match event {
            AgentEvent::Token { .. } | AgentEvent::Think { .. } => {}
            AgentEvent::ModelTurn { step, elapsed_ms } => {
                crate::diag::log(
                    "control",
                    &format!("model step={step} elapsed={elapsed_ms}ms"),
                );
            }
            AgentEvent::ToolCall {
                step,
                name,
                ok,
                productive,
                elapsed_ms,
                artifacts,
                ..
            } => {
                crate::diag::log(
                    "control",
                    &format!(
                        "tool step={step} name={name} ok={ok} productive={productive} elapsed={elapsed_ms}ms artifacts={artifacts}"
                    ),
                );
            }
            AgentEvent::Verify { ok, detail } => {
                if !ok {
                    crate::diag::log("control", &format!("verify_fail {detail}"));
                }
            }
            AgentEvent::Notice { text } => {
                crate::diag::log("control", &format!("notice {text}"));
            }
        }
        let mut guard = self.monitor.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(payload) = guard.emit_due(crate::diag::now_ms()) {
            drop(guard);
            self.emitter.emit(payload);
        }
    }
}

fn find<'q>(questions: &'q [QuestionIR], qid: &str) -> Option<&'q QuestionIR> {
    questions.iter().find(|question| question.qid == qid)
}

fn target_of(source: &SourceRef) -> String {
    match source {
        SourceRef::Api { entry, .. } => entry.clone(),
        SourceRef::Dom { site, .. } => site.key().to_string(),
    }
}

fn artifact_paths(answer: &AgentAnswer) -> Vec<PathBuf> {
    answer
        .artifacts
        .iter()
        .map(|artifact| artifact.path.clone())
        .collect()
}
