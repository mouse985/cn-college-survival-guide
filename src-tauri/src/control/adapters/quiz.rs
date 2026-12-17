//! 随堂练习适配器
//!
//! 取题复用 `api::quiz`，回填复用 `quiz::apply_answer` 与整份 `submit_quiz`；
//! 主控只负责分批、逐题调度与回读记录。
//!
//! 与旧队列的差异只有一处：客观题按批作答，主观题仍逐题。其余行为
//! （有跳过题不自动提交、附件走 pan-yz 上传）保持不变。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::agent::{AnswerAgent, Ask, BatchAnswer, BatchItem};
use crate::api::client::ChaoxingClient;
use crate::api::{quiz, work};
use crate::error::{AppError, Result};
use crate::models::{QuizQueueAnswer, WorkQuestion};
use crate::state::QuizQueueState;

use super::super::backend::SolveBackend;
use super::super::gather::VecGather;
use super::super::ir::{OptionIR, QuestionIR, QuestionMeta, SourceRef};
use super::super::monitor::{ProgressEmitter, ProgressPayload};
use super::super::sink::{Answer, Sink, WriteReport};

/// 一次随堂练习任务需要的上下文
pub struct QuizContext<'a> {
    pub agent: &'a AnswerAgent,
    pub client: &'a ChaoxingClient,
    pub slot: Arc<Mutex<QuizQueueState>>,
    pub course_id: i64,
    pub class_id: i64,
    pub active_id: i64,
}

/// 把随堂练习题目转成主控契约
pub fn build_ir(paper: &quiz::QuizPaper) -> Vec<QuestionIR> {
    paper
        .questions
        .iter()
        .map(|question| {
            let options = question
                .options
                .iter()
                .filter_map(|option| {
                    // 判断题按 val-param 提交（true/false），id 直接用它
                    let id = if question.kind == "judge" && !option.value.trim().is_empty() {
                        option.value.trim().to_string()
                    } else if option.label.trim().is_empty() {
                        option.value.clone()
                    } else {
                        option.label.clone()
                    };
                    OptionIR::new(id, &option.text, "").ok()
                })
                .collect();
            QuestionIR {
                qid: question.qid.clone(),
                index: question.index + 1,
                kind: crate::agent::QuestionKind::from_kind_str(&question.kind),
                deliverable: crate::agent::Deliverable::Text,
                stem: question.stem.clone(),
                stem_media: Vec::new(),
                options,
                blanks: question.blanks,
                starter: None,
                attachments: Vec::new(),
                source: SourceRef::Api {
                    entry: "quiz".to_string(),
                    path: format!("quizList[{}]", question.index),
                },
                confidence: 1.0,
                // 带题干图片或附件的题必须逐题，批量题面看不到真实内容
                batchable: question.images.is_empty() && question.attachments.is_empty(),
                meta: QuestionMeta::default(),
            }
        })
        .collect()
}

/// 做题后端：内容构造走原平台的附件解析
pub struct QuizBackend<'a, 'c> {
    ctx: &'c QuizContext<'a>,
    questions: HashMap<String, WorkQuestion>,
}

impl<'a, 'c> QuizBackend<'a, 'c> {
    pub fn new(ctx: &'c QuizContext<'a>, paper: &quiz::QuizPaper) -> Self {
        Self {
            ctx,
            questions: index_questions(&paper.questions),
        }
    }
}

impl SolveBackend for QuizBackend<'_, '_> {
    async fn answer_batch(&self, items: &[BatchItem]) -> Result<Vec<BatchAnswer>> {
        self.ctx.agent.answer_batch(items).await
    }

    async fn answer(
        &self,
        _question: &QuestionIR,
        ask: Ask,
        task_dir: &std::path::Path,
    ) -> Result<crate::agent::AgentAnswer> {
        self.ctx.agent.answer(ask, task_dir).await
    }

    async fn answer_instrumented(
        &self,
        _question: &QuestionIR,
        ask: Ask,
        task_dir: &std::path::Path,
        sink: &dyn crate::agent_next::progress::ProgressSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        supervisor: Option<&crate::agent_next::supervisor::ControlSupervisor<'_>>,
    ) -> Result<crate::agent::AgentAnswer> {
        self.ctx
            .agent
            .answer_instrumented(ask, task_dir, sink, cancel, supervisor)
            .await
    }

    async fn content_for(
        &self,
        question: &QuestionIR,
        task_dir: &std::path::Path,
    ) -> Result<Value> {
        let source = self.questions.get(&question.qid).ok_or_else(|| {
            AppError::Api(format!("随堂练习里找不到题 {}", question.qid))
        })?;
        self.ctx
            .agent
            .solver()
            .content_for(self.ctx.client, source, task_dir)
            .await
    }
}

/// 随堂练习的回填器
///
/// 逐题写入原始 JSON，收口时整份提交。`readback_ok` 只表示本地 JSON 写入成功：
/// 服务端要等整份提交后才会回显。
pub struct QuizSink<'a, 'c> {
    ctx: &'c QuizContext<'a>,
    questions: HashMap<String, WorkQuestion>,
    raw: Mutex<Vec<Value>>,
    written: Mutex<usize>,
    skipped: Mutex<usize>,
    submitted: Mutex<Option<String>>,
}

impl<'a, 'c> QuizSink<'a, 'c> {
    pub fn new(ctx: &'c QuizContext<'a>, paper: &quiz::QuizPaper) -> Self {
        Self {
            ctx,
            questions: index_questions(&paper.questions),
            raw: Mutex::new(paper.raw.clone()),
            written: Mutex::new(0),
            skipped: Mutex::new(0),
            submitted: Mutex::new(None),
        }
    }

    /// 跳过题数（大于 0 时不自动提交）
    pub fn skipped(&self) -> usize {
        *self.skipped.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub fn submitted(&self) -> Option<String> {
        self.submitted
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    /// 手动确认后立即提交（有跳过题时由外层调用）
    pub async fn submit_now(&self) -> Result<String> {
        quiz::check_active(self.ctx.client, self.ctx.class_id, self.ctx.active_id).await?;
        self.update_slot(|state| {
            state.stage = "submitting".to_string();
            state.message = "正在提交…".to_string();
        });
        let raw = {
            let guard = self.raw.lock().unwrap_or_else(|err| err.into_inner());
            guard.clone()
        };
        let message = quiz::submit_quiz(
            self.ctx.client,
            self.ctx.course_id,
            self.ctx.class_id,
            self.ctx.active_id,
            &raw,
        )
        .await?;
        *self.submitted.lock().unwrap_or_else(|err| err.into_inner()) = Some(message.clone());
        {
            let mut state = self.ctx.slot.lock().unwrap_or_else(|err| err.into_inner());
            state.submitted = true;
            state.stage = "done".to_string();
            state.message = message.clone();
        }
        Ok(message)
    }

    fn update_slot<F: FnOnce(&mut QuizQueueState)>(&self, update: F) {
        let mut state = self.ctx.slot.lock().unwrap_or_else(|err| err.into_inner());
        update(&mut state);
    }
}

impl Sink for QuizSink<'_, '_> {
    async fn write(&self, question: &QuestionIR, answer: &Answer) -> Result<WriteReport> {
        let source = self.questions.get(&question.qid).ok_or_else(|| {
            AppError::Api(format!("随堂练习里找不到题 {}", question.qid))
        })?;

        // 附件走 pan-yz，回执里有 recs 需要的 preview/thumbnail 签名地址
        let mut recs = Vec::new();
        for artifact in &answer.artifacts {
            let uploaded = work::upload_answer_file(self.ctx.client, artifact).await?;
            let is_image = matches!(
                uploaded.file_type.as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
            );
            if !is_image && (uploaded.preview.is_empty() || uploaded.thumbnail.is_empty()) {
                return Err(AppError::Api(format!(
                    "题 {} 附件上传回执缺少 preview/thumbnail，无法生成文档附件卡片",
                    question.qid
                )));
            }
            recs.push(json!({
                "name": uploaded.file_name,
                "objectid": uploaded.object_id,
                "preview": uploaded.preview,
                "size": uploaded.size,
                "suffix": uploaded.file_type,
                "thumbnail": uploaded.thumbnail,
                "type": if is_image { "1" } else { "4" },
            }));
        }

        // 附件即答案：有附件时答题框留空，避免同一份内容交两遍。
        // 填空题的多空分隔已由主控统一换算成换行。
        let submit_text = if answer.artifacts.is_empty() {
            answer.text.clone()
        } else {
            String::new()
        };
        {
            let mut raw = self.raw.lock().unwrap_or_else(|err| err.into_inner());
            quiz::apply_answer(&mut raw[source.index], source, &submit_text, &recs)?;
        }
        {
            let mut written = self.written.lock().unwrap_or_else(|err| err.into_inner());
            *written += 1;
            let count = *written;
            self.update_slot(|state| {
                state.answered = count;
                state.current_index = Some(source.index);
                state.stage = "answered".to_string();
                state.message = if recs.is_empty() {
                    format!("第 {} 题：{}", source.index + 1, answer.text)
                } else {
                    format!("第 {} 题：已提交附件 {} 个", source.index + 1, recs.len())
                };
                state.answers.push(QuizQueueAnswer {
                    index: source.index,
                    kind: source.kind.clone(),
                    stem: source.stem.clone(),
                    answer: answer.text.clone(),
                });
            });
        }
        Ok(WriteReport {
            ok: true,
            readback_ok: true,
            detail: String::new(),
        })
    }

    async fn skip(&self, question: &QuestionIR, reason: &str) -> Result<()> {
        if let Some(source) = self.questions.get(&question.qid) {
            let mut raw = self.raw.lock().unwrap_or_else(|err| err.into_inner());
            // 只给能接受空答案的题型补空：简答留空正文、填空按空位数补行；
            // 选择/判断留空由服务端按未作答处理，硬写非法值会让整份提交失败。
            match source.kind.as_str() {
                "short" | "essay" => {
                    let _ = quiz::apply_answer(&mut raw[source.index], source, "", &[]);
                }
                "blank" => {
                    let blank = vec![""; source.blanks].join("\n");
                    let _ = quiz::apply_answer(&mut raw[source.index], source, &blank, &[]);
                }
                _ => {}
            }
        }
        let mut skipped = self.skipped.lock().unwrap_or_else(|err| err.into_inner());
        *skipped += 1;
        let total_skipped = *skipped;
        self.update_slot(|state| {
            state.skipped = total_skipped;
            state.current_index = Some(question.index.saturating_sub(1));
            state.message = format!("第 {} 题跳过：{reason}", question.index);
        });
        Ok(())
    }

    async fn finish(&self) -> Result<()> {
        if self.skipped() > 0 {
            // 有跳过题不自动提交，交由外层等待用户确认
            return Ok(());
        }
        self.submit_now().await.map(|_| ())
    }
}

/// 进度出口：把主控阶段写回队列状态，供前端轮询
pub struct SlotEmitter {
    slot: Arc<Mutex<QuizQueueState>>,
}

impl SlotEmitter {
    pub fn new(slot: Arc<Mutex<QuizQueueState>>) -> Self {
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
        state.stage = match payload.phase.as_str() {
            "gathering" | "normalizing" | "batching" => "status",
            "solving" => "question",
            "writing" => "answered",
            "finishing" | "done" => "done",
            other => other,
        }
        .to_string();
        if !payload.last_reason.is_empty() {
            state.message = payload.last_reason;
        }
    }
}

/// 构造采集器
pub fn gather(paper: &quiz::QuizPaper) -> VecGather {
    VecGather::new(build_ir(paper))
}

fn index_questions(questions: &[WorkQuestion]) -> HashMap<String, WorkQuestion> {
    questions
        .iter()
        .map(|question| (question.qid.clone(), question.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::WorkOption;

    fn question(index: usize, kind: &str) -> WorkQuestion {
        WorkQuestion {
            qid: format!("q{index}"),
            index,
            kind: kind.to_string(),
            type_code: 1,
            label: format!("{}.", index + 1),
            stem: "题干".to_string(),
            options: vec![
                WorkOption {
                    label: "A".to_string(),
                    text: "甲".to_string(),
                    value: "A".to_string(),
                    images: Vec::new(),
                },
                WorkOption {
                    label: "B".to_string(),
                    text: "乙".to_string(),
                    value: "B".to_string(),
                    images: Vec::new(),
                },
            ],
            blanks: 0,
            images: Vec::new(),
            attachments: Vec::new(),
            course: None,
        }
    }

    fn paper(questions: Vec<WorkQuestion>) -> quiz::QuizPaper {
        quiz::QuizPaper {
            raw: vec![serde_json::json!({}); questions.len()],
            questions,
            answered: false,
        }
    }

    #[test]
    fn maps_choice_question() {
        let paper = paper(vec![question(0, "single")]);
        let ir = build_ir(&paper);
        assert_eq!(ir.len(), 1);
        assert_eq!(ir[0].kind, crate::agent::QuestionKind::Single);
        assert_eq!(ir[0].index, 1);
        assert_eq!(ir[0].options.len(), 2);
        assert_eq!(ir[0].options[0].option_id(), "A");
        assert!(ir[0].batchable);
    }

    #[test]
    fn question_with_images_is_not_batchable() {
        let mut source = question(0, "single");
        source.images.push("https://example.com/a.png".to_string());
        let ir = build_ir(&paper(vec![source]));
        assert!(!ir[0].batchable);
    }

    #[test]
    fn blank_keeps_blank_count() {
        let mut source = question(0, "blank");
        source.blanks = 2;
        source.options.clear();
        let ir = build_ir(&paper(vec![source]));
        assert_eq!(ir[0].blanks, 2);
        assert_eq!(ir[0].kind, crate::agent::QuestionKind::Blank);
    }
}
