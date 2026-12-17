//! 附件供给：主控把题目要求的材料下载落盘，并填进题目契约
//!
//! 职责边界：主控是唯一接触原始接口的角色，附件的下载自然也在主控侧完成。
//! 供给完成后，`QuestionIR.attachments` 描述的是「已经拿到的材料」，
//! 主控审题（`control::judge`）据此判断、做题端据此读文件——做题端
//! 只答不取。失败的处理原则：日志留痕 + 题面注明 + 置为不可批量，
//! 绝不静默少一份材料。

#![allow(async_fn_in_trait)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use crate::api::client::ChaoxingClient;
use crate::api::doc::attachment_extract;
use crate::control::ir::{Attachment, AttachmentKind, QuestionIR};
use crate::error::Result;
use crate::models::WorkQuestion;

/// 附件供给能力
pub trait AttachmentProvisioner {
    /// 把一题的材料备齐：下载落盘 `task_dir`，把结果写回 `question.attachments`
    ///
    /// 单份附件失败不整题失败：留痕后继续供给其余材料。
    async fn provide(&self, question: &mut QuestionIR, task_dir: &Path) -> Result<()>;
}

/// 什么都不供给：纯文本批与回放/自检用
pub struct NoopProvisioner;

impl AttachmentProvisioner for NoopProvisioner {
    async fn provide(&self, _question: &mut QuestionIR, _task_dir: &Path) -> Result<()> {
        Ok(())
    }
}

/// 接口入口的供给器：学习通登录态下载 + 文档抽取
///
/// `sources` 是采集阶段留下的原始题目（`WorkQuestion.attachments` 带着云盘
/// objectId）；供给按 qid 对齐，找不到来源的题视为没有材料，直接放行。
pub struct ChaoxingProvisioner<'c> {
    client: &'c ChaoxingClient,
    /// 原始题目登记表；增量采集时调用方通过 `add_question`（&self + 内部锁）
    /// 继续登记——主控持有供给器的引用后调用方仍能喂题
    sources: Mutex<HashMap<String, WorkQuestion>>,
}

impl<'c> ChaoxingProvisioner<'c> {
    pub fn new(client: &'c ChaoxingClient, questions: &[WorkQuestion]) -> Self {
        Self {
            client,
            sources: Mutex::new(
                questions
                    .iter()
                    .map(|question| (question.qid.clone(), question.clone()))
                    .collect(),
            ),
        }
    }

    /// 增量登记：逐页/逐题采集的入口每拿到一题就登记进来
    pub fn add_question(&self, question: &WorkQuestion) {
        self.sources
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(question.qid.clone(), question.clone());
    }
}

impl AttachmentProvisioner for ChaoxingProvisioner<'_> {
    async fn provide(&self, question: &mut QuestionIR, task_dir: &Path) -> Result<()> {
        let Some(source) = self
            .sources
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&question.qid)
            .cloned()
        else {
            return Ok(());
        };
        if source.attachments.is_empty() {
            return Ok(());
        }

        let mut attachments = Vec::with_capacity(source.attachments.len());
        let mut failures = Vec::new();
        let mut bodies: Vec<(String, String)> = Vec::new();
        let mut data_files: Vec<String> = Vec::new();
        let total_t0 = crate::diag::now_ms();
        for att in &source.attachments {
            let att_t0 = crate::diag::now_ms();
            let att_name = att.name.clone();
            match attachment_extract(self.client, att, task_dir).await {
                Ok(extracted) => {
                    let kind = if crate::api::doc::is_data_file(&att.suffix) {
                        AttachmentKind::Data
                    } else {
                        AttachmentKind::from_name(&format!("a.{}", att.suffix))
                    };
                    let path = extracted
                        .data_path
                        .or(extracted.file_path)
                        .unwrap_or_else(|| task_dir.join(&extracted.name));
                    if !extracted.text.trim().is_empty() {
                        bodies.push((extracted.name.clone(), extracted.text.clone()));
                    }
                    if kind == AttachmentKind::Data {
                        data_files.push(extracted.name.clone());
                    }
                    attachments.push(Attachment::new(
                        extracted.name,
                        path,
                        kind,
                        att.href
                            .clone()
                            .unwrap_or_else(|| format!("objectId={}", att.object_id)),
                    ));
                    crate::diag::log(
                        "control",
                        &format!(
                            "[lat] 附件 {}「{}」{}ms",
                            question.qid,
                            att_name,
                            crate::diag::now_ms() - att_t0
                        ),
                    );
                }
                Err(error) => {
                    crate::diag::log(
                        "control",
                        &format!(
                            "题 {} 附件「{}」供给失败（{}ms）：{error}",
                            question.qid,
                            att.name,
                            crate::diag::now_ms() - att_t0
                        ),
                    );
                    failures.push(format!("{}（{error}）", att.name));
                }
            }
        }
        crate::diag::log(
            "control",
            &format!(
                "[lat] 供给 {} 共{}份 失败{} 总{}ms",
                question.qid,
                attachments.len(),
                failures.len(),
                crate::diag::now_ms() - total_t0
            ),
        );

        // 失败留痕：题面注明、置为不可批量；材料少了绝不静默
        if !failures.is_empty() {
            question.batchable = false;
            question
                .stem
                .push_str(&format!("\n[附件获取失败] {}", failures.join("；")));
        }
        question.attachments = attachments;
        if !apply_material(question, &bodies, &data_files) {
            return Err(crate::error::AppError::Api(format!(
                "题 {} 的附件里没有可读正文（{}）",
                question.qid,
                data_files.join("、")
            )));
        }
        Ok(())
    }
}

/// 附件正文拼进题面的字数上限
const MATERIAL_CHARS: usize = 8_000;

/// 把附件内容变成题面：题目在附件里时，模型只看附件清单是答不了题的。
///
/// 返回题面最终是否非空。只有数据文件、既无正文也无图片时返回 false，
/// 由调用方按「不可作答」处理——不硬编一份题面让模型猜。
fn apply_material(
    question: &mut QuestionIR,
    bodies: &[(String, String)],
    data: &[String],
) -> bool {
    let list = {
        let mut parts: Vec<String> = bodies
            .iter()
            .map(|(name, _)| format!("{name}（已抽取正文）"))
            .collect();
        parts.extend(data.iter().map(|name| format!("{name}（数据文件，可直接读取）")));
        parts.join("；")
    };

    if !question.stem.trim().is_empty() {
        if !list.is_empty() {
            question.stem.push_str(&format!("\n[附件] {list}"));
        }
        return true;
    }

    if bodies.is_empty() {
        if question
            .attachments
            .iter()
            .any(|att| att.kind == AttachmentKind::Image)
        {
            question.stem = format!("（本题题目在附件图片中，请查看附件）\n[附件] {list}");
            return true;
        }
        return false;
    }

    let mut stem = String::from("（本题题目在附件中，以下为附件正文）");
    let mut used = 0usize;
    for (name, text) in bodies {
        let room = MATERIAL_CHARS.saturating_sub(used);
        if room == 0 {
            stem.push_str("\n（题目正文过长，其余附件未拼入）");
            break;
        }
        let clipped: String = text.chars().take(room).collect();
        let clipped_len = clipped.chars().count();
        used += clipped_len;
        stem.push_str(&format!("\n【{name}】\n{clipped}"));
        if clipped_len < text.chars().count() {
            stem.push_str("\n（正文过长，已截断）");
        }
    }
    if !list.is_empty() {
        stem.push_str(&format!("\n[附件] {list}"));
    }
    question.stem = stem;
    crate::diag::log(
        "control",
        &format!("[lat] 供给 {} 拼入附件正文 {used} 字", question.qid),
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ir::{QuestionMeta, SourceRef};
    use crate::agent::{Deliverable, QuestionKind};

    fn question() -> QuestionIR {
        QuestionIR {
            qid: "q1".to_string(),
            index: 1,
            kind: QuestionKind::Essay,
            deliverable: Deliverable::Text,
            stem: "题干".to_string(),
            stem_media: Vec::new(),
            options: Vec::new(),
            blanks: 0,
            starter: None,
            attachments: Vec::new(),
            source: SourceRef::Api {
                entry: "work".to_string(),
                path: "questions[0]".to_string(),
            },
            confidence: 1.0,
            batchable: true,
            meta: QuestionMeta::default(),
        }
    }

    #[tokio::test]
    async fn noop_provisioner_changes_nothing() {
        let mut question = question();
        NoopProvisioner
            .provide(&mut question, std::path::Path::new("unused"))
            .await
            .unwrap();
        assert!(question.attachments.is_empty());
        assert!(question.batchable);
    }
}
