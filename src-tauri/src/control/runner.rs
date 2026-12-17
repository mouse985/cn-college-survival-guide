//! 主控运行器：采集 → 归一化 → 分批/逐题 → 回填
//!
//! 设计见 `docs/主控智能体-设计.md`。这里把各模块串成一条流水线：
//! - 客观题/填空题走批量快车道；
//! - 主观题严格逐题（单槽工作台）；
//! - 每道题的回填都必须回读确认；
//! - 全程写 O1~O7 观测节点，并把进度交给 `ProgressEmitter`。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::agent::{AgentAnswer, Ask, BatchItem, Deliverable, QuestionKind};
use crate::agent_next::progress::{AgentEvent, ProgressSink};
use crate::api::work;
use crate::error::Result;
use crate::models::WorkQuestion;

use super::backend::SolveBackend;
use super::batch::{self, Batch, BatchClass};
use super::gather::Gather;
use super::ir::{QuestionIR, SourceRef};
use super::judge::JudgeFlow;
use super::monitor::{ControlEvent, Monitor, ProgressEmitter, RunSummary};
use super::provision::AttachmentProvisioner;
use super::prompt;
use super::schedule::{Phase, Scheduler};
use super::sink::{Answer, Sink};

/// 驱动模式的一题结论
///
/// 页面导航、逐页暂存、重试节奏由调用方（输入口适配器）控制，主控只回答
/// 「这一题判成什么、答成什么、能不能交」。歧义在这里已按旧逐题链路的
/// 语义折叠成 `Skipped`（原因带「歧义」契约字样，前端按它认待人工）。
pub enum DrivenVerdict {
    Answered(AgentAnswer),
    Skipped { reason: String },
}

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
pub struct ControlAgent<'a, P: AttachmentProvisioner, J: JudgeFlow, G: Gather, S: Sink, B: SolveBackend> {
    backend: &'a B,
    /// 主控自持审题：交付形态由这里判定，不经过做题智能体
    judge: J,
    /// 主控指挥官：做题循环内每步观察，自主沉默/提要求/提前收题
    supervisor: &'a crate::agent_next::supervisor::ControlSupervisor<'a>,
    /// 主控供给：附件下载落盘并填进题目契约；供给器方法都只需共享引用，
    /// 增量采集时调用方仍可通过内部锁继续登记
    provision: &'a P,
    gather: &'a mut G,
    sink: &'a S,
    emitter: &'a dyn ProgressEmitter,
    config: ControlConfig,
    /// 供给阶段已创建的题目工作区（qid → 目录）：solve 阶段复用，
    /// 不能再 reset——那会把供给好的附件清掉
    task_dirs: HashMap<String, PathBuf>,
    monitor: Arc<Mutex<Monitor>>,
    scheduler: Scheduler,
}

impl<'a, P: AttachmentProvisioner, J: JudgeFlow, G: Gather, S: Sink, B: SolveBackend>
    ControlAgent<'a, P, J, G, S, B>
{
    pub fn new(
        backend: &'a B,
        judge: J,
        supervisor: &'a crate::agent_next::supervisor::ControlSupervisor<'a>,
        provision: &'a P,
        gather: &'a mut G,
        sink: &'a S,
        emitter: &'a dyn ProgressEmitter,
        config: ControlConfig,
    ) -> Self {
        let paper_id = format!("{}-{}", config.entry, crate::diag::now_ms());
        let monitor = Monitor::new(paper_id, config.entry.clone(), None);
        Self {
            backend,
            judge,
            supervisor,
            provision,
            gather,
            sink,
            emitter,
            config,
            task_dirs: HashMap::new(),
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
        crate::diag::log(
            "control",
            &format!(
                "[lat] 取题 {} 题 {}ms",
                questions.len(),
                gather_started.elapsed().as_millis()
            ),
        );

        // 主控供给：逐题把附件下载落盘并填进题目契约。批量纯文本题
        // 不需要材料，跳过；供给过的目录记下来，solve 阶段直接复用。
        let provision_started = Instant::now();
        for question in questions.iter_mut() {
            if prompt::is_batchable(question) {
                continue;
            }
            let task_dir = match crate::tools::reset_question_dir(
                &self.config.task_base,
                &question.qid,
            ) {
                Ok(dir) => dir,
                Err(error) => {
                    self.skip_question(question, format!("创建题目工作区失败：{error}"))
                        .await;
                    continue;
                }
            };
            if let Err(error) = self.provision.provide(question, &task_dir).await {
                self.skip_question(question, format!("附件供给失败：{error}"))
                    .await;
                continue;
            }
            self.task_dirs.insert(question.qid.clone(), task_dir);
        }
        crate::diag::log(
            "control",
            &format!("[lat] 供给阶段 {}ms", provision_started.elapsed().as_millis()),
        );
        let solve_started = Instant::now();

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

        crate::diag::log(
            "control",
            &format!("[lat] 作答阶段 {}ms", solve_started.elapsed().as_millis()),
        );
        self.scheduler.advance(Phase::Finishing)?;
        let counts = {
            let guard = self.monitor.lock().unwrap_or_else(|err| err.into_inner());
            guard.summary()
        };
        // 中途取消时不做收口提交，避免交上半份答案
        let finish_started = Instant::now();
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
        crate::diag::log(
            "control",
            &format!("[lat] 收口提交 {}ms", finish_started.elapsed().as_millis()),
        );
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
        // 主控事实只进监控与诊断日志，不上悬浮窗对话流（那里只有模型流与工具回执）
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
        // 供给阶段已建过的目录直接复用：再 reset 会把附件清掉
        let cached = self.task_dirs.get(qid).cloned();
        let task_dir = match cached {
            Some(dir) => dir,
            None => match crate::tools::reset_question_dir(&self.config.task_base, qid) {
                Ok(dir) => dir,
                Err(error) => {
                    self.skip_question(question, format!("创建题目工作区失败：{error}"))
                        .await;
                    return;
                }
            },
        };
        // 只清对话流：主控的动作签（取卷/分批）是整份卷子的事实，跨题保留
        crate::study_overlay::clear_activity_blocks();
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

        // 供给阶段已建过的目录直接复用：再 reset 会把附件清掉
        let cached = self.task_dirs.get(&question.qid).cloned();
        let task_dir = match cached {
            Some(dir) => dir,
            None => match crate::tools::reset_question_dir(&self.config.task_base, &question.qid)
            {
                Ok(dir) => dir,
                Err(error) => {
                    self.finish_subjective_error(question, format!("创建题目工作区失败：{error}"))
                        .await;
                    return;
                }
            },
        };
        // 只清对话流：主控的动作签（取卷/分批）是整份卷子的事实，跨题保留
        crate::study_overlay::clear_activity_blocks();
        let content = match self.backend.content_for(question, &task_dir).await {
            Ok(content) => content,
            Err(error) => {
                self.finish_subjective_error(question, format!("题面读取失败：{error}"))
                    .await;
                return;
            }
        };
        // 交付形态由主控自持审题判定：输入题面 + 附件清单 + 题型事实，
        // 模型按「最终提交物」判断。没有题型写死的分支——在线编程题
        // 交源码也是模型按题面事实（编辑器、提交要求）判出来的。
        let judge = match self.judge.judge(&content, question).await {
            Ok(judge) => judge,
            Err(error) => {
                self.finish_subjective_error(question, format!("审题失败：{error}"))
                    .await;
                return;
            }
        };
        // 安卓能力边界：必须用预置库之外的 C 扩展、必须联网或起外部程序时整题跳过
        if crate::host::is_android() && judge.needs_native {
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
                    Some(self.supervisor),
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

    /// 驱动模式：调用方逐题喂题（增量采集 / 交互重试场景）
    ///
    /// 每题走完整主控流水线：校验 → 工作区 → 题面（含附件下载抽取）→
    /// 主控自持审题 → 做题 → 归一化与歧义复核。页面导航、逐页暂存、
    /// 重试节奏由调用方控制；主控保证「每题怎么判、怎么答、答案是否可交」。
    /// 每次调用都开干净的工作区：同一题重做不继承上一轮的产物。
    pub async fn solve_driven(&mut self, question: &WorkQuestion) -> Result<DrivenVerdict> {
        let mut ir = super::adapters::ir_from_work_question(question, &self.config.entry);
        if let Err(reason) = ir.validate() {
            return Ok(DrivenVerdict::Skipped { reason });
        }
        // 新题目：清掉上一题的对话流，让悬浮窗从这一题的真实输出重新开始
        crate::study_overlay::clear_activity();
        let task_dir = crate::tools::reset_question_dir(&self.config.task_base, &question.qid)?;
        // 主控供给：附件先落盘并填进题目契约——审题与作答看到的都是完整材料，
        // 与批量路径（run() 的供给阶段）同一套供给器，下载只发生在这一个地方。
        if let Err(error) = self.provision.provide(&mut ir, &task_dir).await {
            return Ok(DrivenVerdict::Skipped {
                reason: format!("附件供给失败：{error}"),
            });
        }
        let content = match self.backend.content_for(&ir, &task_dir).await {
            Ok(content) => content,
            Err(error) => {
                return Ok(DrivenVerdict::Skipped {
                    reason: format!("题面读取失败：{error}"),
                });
            }
        };
        self.record(ControlEvent::SolveStart {
            target: question.qid.clone(),
            kind: format!("{:?}", ir.kind),
        });
        let started = Instant::now();
        // 复核要用同一份题面：随后 Ask 会把它拿走，克隆成本可忽略
        let recheck_content = content.clone();
        // 主观题的审题结论要带给质检闸：重答时用同一份交付形态与依据
        let mut subjective_shape: Option<(Deliverable, String)> = None;

        let ask = if ir.kind.is_subjective() {
            // 主控自持审题：判定输入带题型事实与附件清单
            let judge = match self.judge.judge(&content, &ir).await {
                Ok(judge) => judge,
                Err(error) => {
                    self.record_driven_end(&question.qid, "model_fail", started, 0);
                    return Ok(DrivenVerdict::Skipped {
                        reason: format!("审题失败：{error}"),
                    });
                }
            };
            // 安卓端能力边界：整题跳过
            if crate::host::is_android() && judge.needs_native {
                crate::study_overlay::activity("warn", "本题超出手机端能力，已跳过");
                self.record_driven_end(&question.qid, "skipped", started, 0);
                return Ok(DrivenVerdict::Skipped {
                    reason: format!("需要手机端不具备的能力：{}", judge.reason),
                });
            }
            let deliverable = judge.deliverable;
            // 结论全量落日志：运行后直接可核
            crate::diag::log(
                "control",
                &format!(
                    "题 {} 交付形态: {} 依据: {}",
                    question.qid,
                    deliverable.label(),
                    judge.reason
                ),
            );
            Ask::Subjective {
                content,
                deliverable,
                judge: judge.reason.clone(),
            }
        } else {
            Ask::Objective(content)
        };

        let answer = if ir.kind.is_subjective() {
            let sink = MonitorSink {
                monitor: &self.monitor,
                emitter: self.emitter,
            };
            self.backend
                .answer_instrumented(
                    &ir,
                    ask,
                    &task_dir,
                    &sink,
                    Some(self.config.cancel.as_ref()),
                    Some(self.supervisor),
                )
                .await
        } else {
            self.backend.answer(&ir, ask, &task_dir).await
        };
        let mut answer = match answer {
            Ok(answer) => answer,
            Err(error) => {
                self.record_driven_end(&question.qid, "model_fail", started, 0);
                return Ok(DrivenVerdict::Skipped {
                    reason: error.to_string(),
                });
            }
        };
        self.record_driven_end(&question.qid, "ok", started, answer.text.chars().count());

        // 归一化三态：Certain 可交；Err 是「这一轮什么都没给」的失败；
        // Ambiguous 走复核，仍歧义才按「歧义=跳过」的契约交人工
        match work::normalize_answer(question, &answer.text) {
            Ok(work::Normalized::Certain(text)) => {
                return Ok(DrivenVerdict::Answered(AgentAnswer {
                    text,
                    artifacts: answer.artifacts,
                    deliverable: answer.deliverable,
                }));
            }
            Ok(work::Normalized::Ambiguous { reason, raw }) => {
                crate::diag::log(
                    "control",
                    &format!(
                        "answer.ambiguous qid={} kind={} reason={reason}",
                        question.qid, question.kind
                    ),
                );
                self.resolve_ambiguous(question, &ir, recheck_content, &task_dir, reason, raw)
                    .await
            }
            Err(error) => Ok(DrivenVerdict::Skipped {
                reason: error.to_string(),
            }),
        }
    }

    /// 歧义复核：有候选才查一次资料；查完仍歧义就按契约折叠成 Skipped
    async fn resolve_ambiguous(
        &mut self,
        question: &WorkQuestion,
        ir: &QuestionIR,
        content: serde_json::Value,
        task_dir: &std::path::Path,
        reason: String,
        raw: String,
    ) -> Result<DrivenVerdict> {
        let skipped = |reason: String, raw: String| {
            DrivenVerdict::Skipped {
                reason: format!(
                    "解析有歧义，未写回（{reason}；原始输出：{}）",
                    work::brief_chars(&raw, 80)
                ),
            }
        };
        let Some(hint) = work::candidate_hint(question, &raw) else {
            return Ok(skipped(reason, raw));
        };
        if !work::should_recheck(&question.kind, Some(&hint), false) {
            return Ok(skipped(reason, raw));
        }
        let second = self
            .backend
            .answer(
                ir,
                crate::agent::Ask::objective_checked(content, hint.clone()),
                task_dir,
            )
            .await;
        match second {
            Ok(second) => match work::normalize_answer(question, &second.text) {
                Ok(work::Normalized::Certain(final_text)) => {
                    crate::diag::log(
                        "control",
                        &format!(
                            "answer.rechecked resolved qid={} hint={hint} final={final_text}",
                            question.qid
                        ),
                    );
                    Ok(DrivenVerdict::Answered(AgentAnswer {
                        text: final_text,
                        artifacts: second.artifacts,
                        deliverable: second.deliverable,
                    }))
                }
                Ok(work::Normalized::Ambiguous {
                    reason: again,
                    raw: raw_again,
                }) => {
                    crate::diag::log(
                        "control",
                        &format!(
                            "answer.rechecked unresolved qid={} hint={hint} reason={again}",
                            question.qid
                        ),
                    );
                    Ok(skipped(work::recheck_reason(&again), raw_again))
                }
                Err(error) => {
                    crate::diag::log(
                        "control",
                        &format!(
                            "answer.rechecked unresolved qid={} hint={hint} reason={error}",
                            question.qid
                        ),
                    );
                    Ok(skipped(work::recheck_reason(&error.to_string()), raw))
                }
            },
            // 复核失败等于没复核：原来的歧义照样交给人工
            Err(error) => {
                crate::diag::log(
                    "control",
                    &format!(
                        "answer.rechecked skipped qid={} hint={hint} reason={error}",
                        question.qid
                    ),
                );
                Ok(skipped(reason, raw))
            }
        }
    }

    fn record_driven_end(&self, qid: &str, exit: &str, started: Instant, answer_chars: usize) {
        self.record(ControlEvent::SolveEnd {
            target: qid.to_string(),
            exit: exit.to_string(),
            elapsed_ms: started.elapsed().as_millis() as u64,
            answer_chars,
            questions: 1,
        });
    }

    /// 驱动模式的作答步：题面由调用方供给（页面拼装），主控递给唯一的做题后端
    ///
    /// 认证页这类交互流程的判定与自审节奏在输入口手里（self_audit / tiebreak /
    /// decide_fill），主控不越权判定；这里只保证「作答只发生在一个地方」。
    pub async fn answer_driven(
        &self,
        question: &WorkQuestion,
        ask: Ask,
        task_dir: &std::path::Path,
    ) -> Result<AgentAnswer> {
        let ir = super::adapters::ir_from_work_question(question, &self.config.entry);
        self.backend.answer(&ir, ask, task_dir).await
    }

    /// 质检复核：带着初答候选去查一轮资料，让做题后端自己决定改判还是维持
    ///
    /// 返回 `Some((复核后的答案原文, 本次用的候选))`；`None` = 这一次没复核
    /// （没有候选 / 主观题）。复核请求本身失败也返回 `None`：
    /// 复核是锦上添花，把它升级成「整题失败」是纯粹的倒退。
    pub async fn recheck_driven(
        &self,
        question: &WorkQuestion,
        content: serde_json::Value,
        raw: &str,
        task_dir: &std::path::Path,
    ) -> Option<(String, String)> {
        let hint = work::candidate_hint(question, raw)?;
        if !work::should_recheck(&question.kind, Some(&hint), false) {
            return None;
        }
        let ir = super::adapters::ir_from_work_question(question, &self.config.entry);
        let second = self
            .backend
            .answer(
                &ir,
                crate::agent::Ask::objective_checked(content, hint.clone()),
                task_dir,
            )
            .await
            .ok()?;
        Some((crate::agent::sanitize_model_text(&second.text), hint))
    }

    /// 质检取题面：完整题面（含附件抽取）由主控从题目契约构造
    pub async fn content_driven(
        &self,
        question: &WorkQuestion,
        task_dir: &std::path::Path,
    ) -> Result<serde_json::Value> {
        let ir = super::adapters::ir_from_work_question(question, &self.config.entry);
        self.backend.content_for(&ir, task_dir).await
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
                crate::diag::log(
                    "control",
                    &format!(
                        "[lat] 回填 {} {}ms ok={} 回读={}",
                        question.qid,
                        started.elapsed().as_millis(),
                        report.ok,
                        report.readback_ok
                    ),
                );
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
