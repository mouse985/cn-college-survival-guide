//! 主控自持审题：主控自己看题面与附件清单，判断这道题要交什么
//!
//! 与做题端 `agent::classify` 的关系：判定纪律同源（标签严格映射、认不出来
//! 直接报错、判定对象是"最终提交物"），但这里多出两件事：
//! 1. 标签表多了 `source` 与 `project`——在线编程题（源码贴进页面编辑器）
//!    和"代码工程+报告"两件套以前是 runner 写死的，现在交给模型按题面事实判；
//! 2. 判定输入带附件清单与题型事实：题目说"根据附件完成"而附件为空时，
//!    依据里要如实说明，做题端不许编造材料。
//!
//! 这里不经过 `SolveBackend`：主控是判断的主体，做题智能体只消费结论。

#![allow(async_fn_in_trait)]

use crate::agent::{Deliverable, Judge, QuestionKind};
use crate::ai_store::ThinkingLevel;
use crate::api::deepseek::{DeepSeekSolver, StreamKind};
use crate::control::ir::{AttachmentKind, QuestionIR};
use crate::error::{AppError, Result};
use serde_json::Value;

/// 审题提示：判定交付形态
///
/// 判定纪律与 agent::classify 同源（标签严格映射、认不出来直接报错、
/// 判定对象是「最终提交物」），标签表含 `source` 与 `project`——在线编程题
/// 和"代码工程+报告"两件套以前是 runner 写死的，现在交给模型按题面事实判。
///
/// **简答/论述的作答结构不在这里判**：平台评分模板是常量（每个对象的
/// 核心特性：定义原理→优势→不足→适用场景，对比题两对象各半再总结区别），
/// 固定模板写在技能卡 `skills/answer.md` 的 text 节里，不走判定——
/// 题型分叉只会让模型找到跳过某几块的借口。
const JUDGE_SYSTEM: &str = "读题，判断老师要求交什么。只回一行：标签|依据|能否手机完成
标签只能从这个表里原样取一个：
text 题干没要求交文件，直接作答
document 只交 Word/文档/报告，内容是文字
document_image 交 Word，正文里要放数据分析图、统计图或实验结果图
document_code 交 Word，正文里要放代码和运行结果的截图
code 只交代码与运行结果的截图，不要 Word
image 只交图片、作图、海报、流程图，和程序运行无关
source 题目在页面里自带代码编辑器，要求把源码写进编辑器提交，不要截图不要 Word
project 交代码工程加报告两件套（源码文件加 Word 报告一起上传）
判定顺序（必须按这个顺序）：
1. 先定最终提交物：题目要求把源码写进页面代码编辑器 → source；要 Word/文档/报告 → document 系列；要代码工程加报告 → project；要截图/图片 → code 或 image；没要求 → text。
2. 交 Word 时再看正文放什么：数据分析图 → document_image；代码与运行结果 → document_code；只有文字 → document。
3. 只交截图且内容来自程序运行 → code；与程序无关的作图 → image。
4. 同一题既说交截图又说交 Word 时，选 Word 那一类，截图只是正文素材。
依据用不超过 12 个字概括题干要求的提交物；题干没提提交物就写「无提交要求，直接作答」；
只看题干对提交物的要求，不按知识点猜：题里出现 Word、图片、代码这些词不算要求，
要写明「提交/上传/整理成/截图」这类动作才算。
「把……整理成 Word/文档」等同于「提交 Word」，不要因为没说「提交」两个字就判成 text。
参照这些例子，标签必须与之一致：
「介绍青签，并整理成word提交」→ document
「把代码和运行结果截图整理到word提交」→ document_code
「提交代码和运行结果截图」→ code
「分析这批销售数据并画图，整理成报告提交」→ document_image
「谈谈你对贪心算法的理解」→ text
「在下方编辑器中完成函数并提交」→ source
第三段只写 yes 或 no：看题干有没有点名 pandas、numpy、matplotlib、Pillow 之外的库
（scipy、sklearn、statsmodels、requests、tensorflow、pulp、openpyxl 等），
或要求联网下载数据，或要求调用外部程序（SPSS、Excel、浏览器、数据库客户端）。
只要题干点名了这四个库之外的库，即使它只是「做个 t 检验」「拟合一条曲线」，也必须写 yes：
手机端预置的只有 pandas、numpy、matplotlib、Pillow，其它库都装不上。
三项都没有才写 no。题目难不难不影响这一段，不要因为题难就写 yes，
也不要因为「这题本身能算」就忽略题干点名的库。
例：「用 scipy 完成单样本 t 检验」→ yes；「用 pandas 算出季度合计」→ no。";

/// 既要标签又要依据与手机可行性，64 个 token 与做题端审题同额度
const JUDGE_MAX_TOKENS: u32 = 64;

/// 题型的判定输入说明：这是来源给的结构化事实，不是主控的猜测
pub(crate) fn kind_note(kind: QuestionKind) -> &'static str {
    match kind {
        QuestionKind::Code => "code（页面自带代码编辑器，源码写进编辑器提交）",
        QuestionKind::Single => "single（单选题）",
        QuestionKind::Multiple => "multiple（多选题）",
        QuestionKind::Judge => "judge（判断题）",
        QuestionKind::Blank => "blank（填空题）",
        QuestionKind::Matching => "matching（连线题）",
        QuestionKind::Short => "short（简答题）",
        QuestionKind::Term => "term（名词解释）",
        QuestionKind::Essay => "essay（论述题）",
        QuestionKind::Other => "other",
    }
}

/// 判定输入的题面文本：多模态数组只取文字段（同做题端审题口径）
///
/// 附件清单、题型事实追加在题面之后，不参与 1200 字截断——
/// 「根据附件完成」这类要求经常写在题干尾部，提前截会丢。
fn judge_text(content: &Value, question: &QuestionIR) -> String {
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    };
    let mut out = String::new();
    // 场景事实：课程语境影响「这道题该交什么」（实验课常要报告，理论课常只要文字）
    if let Some(course) = question.meta.course.as_deref().filter(|c| !c.trim().is_empty()) {
        out.push_str("场景：");
        out.push_str(course.trim());
        out.push('\n');
    }
    out.push_str("题型：");
    out.push_str(kind_note(question.kind));
    out.push_str("\n题面：\n");
    out.push_str(&text.chars().take(1200).collect::<String>());
    if !question.attachments.is_empty() {
        out.push_str("\n主控已备齐的附件：");
        for attachment in &question.attachments {
            let kind = match attachment.kind {
                AttachmentKind::Image => "图片",
                AttachmentKind::Document => "文档",
                AttachmentKind::Data => "数据文件",
                AttachmentKind::Other => "文件",
            };
            out.push_str(&format!(" {}（{}）", attachment.name, kind));
        }
    } else if question.stem_media.is_empty() {
        out.push_str("\n主控未找到任何附件或图片。");
    }
    out
}

/// 主控审题能力：真实实现是 [`ControlJudge`]，自检/回放用 [`FixedJudge`]
pub trait JudgeFlow {
    async fn judge(&self, content: &Value, question: &QuestionIR) -> Result<Judge>;
}

/// 主控审题器
///
/// 档位固定 Off：审题和整页抽取一样是「几十 token 的短判定」，思考会把
/// 输出预算吃光导致三段格式截断；判定质量靠提示词纪律（判定顺序、例句、
/// 严格映射）保证，不靠思考深度。
pub struct ControlJudge<'a> {
    solver: &'a DeepSeekSolver,
}

impl<'a> ControlJudge<'a> {
    pub fn new(solver: &'a DeepSeekSolver) -> Self {
        Self { solver }
    }

    /// 判定一道题的交付形态
    ///
    /// 请求失败、标签认不出来都直接报错：审题没有可信结论时，选技能卡、
    /// 选工具、选提交通道无从谈起，不能拿默认值糊过去。
    async fn judge_model(&self, content: &Value, question: &QuestionIR) -> Result<Judge> {
        let t0 = crate::diag::now_ms();
        let user = judge_text(content, question);
        // 流式：与做题端审题同待遇，判定过程进悬浮窗；来源标记「主控」
        let mut on_delta = |kind: StreamKind, text: &str| {
            let slot = match kind {
                StreamKind::Content => "model",
                StreamKind::Reasoning => "think",
            };
            crate::study_overlay::activity_stream_src("ctrl", slot, text);
        };
        let raw = match self
            .solver
            .complete_short_stream(
                JUDGE_SYSTEM,
                &user,
                JUDGE_MAX_TOKENS,
                ThinkingLevel::Off,
                &mut on_delta,
            )
            .await
        {
            Ok(raw) => raw,
            Err(error) => {
                crate::diag::log(
                    "control",
                    &format!(
                        "[lat] 审题失败 {}ms 题={}：{error}",
                        crate::diag::now_ms() - t0,
                        question.qid
                    ),
                );
                return Err(error);
            }
        };
        crate::study_overlay::activity_stream_end("model", "");
        let out = parse_judge(&raw);
        crate::diag::log(
            "control",
            &format!(
                "[lat] 审题 {}ms 题={} 交付={}",
                crate::diag::now_ms() - t0,
                question.qid,
                out.as_ref()
                    .map(|j| format!("{:?}", j.deliverable))
                    .unwrap_or_else(|_| "解析失败".into())
            ),
        );
        out
    }
}

impl JudgeFlow for ControlJudge<'_> {
    async fn judge(&self, content: &Value, question: &QuestionIR) -> Result<Judge> {
        self.judge_model(content, question).await
    }
}

/// 固定结论的审题器：主控自检与回放用，不接模型
#[derive(Clone, Debug)]
pub struct FixedJudge {
    pub deliverable: Deliverable,
    pub reason: String,
    pub needs_native: bool,
}

impl JudgeFlow for FixedJudge {
    async fn judge(&self, _content: &Value, _question: &QuestionIR) -> Result<Judge> {
        Ok(Judge {
            deliverable: self.deliverable,
            reason: self.reason.clone(),
            needs_native: self.needs_native,
        })
    }
}

/// 解析「标签|依据|能否手机完成」，标签表比做题端多 source 与 project
///
/// 三段缺一不可；认不出来直接报错，不猜同义词、不看中文。
pub fn parse_judge(raw: &str) -> Result<Judge> {
    let mut parts = raw.splitn(3, '|');
    let head = parts.next().unwrap_or("");
    let reason = parts.next();
    let flag = parts.next();
    let (Some(reason), Some(flag)) = (reason, flag) else {
        return Err(AppError::Api(format!(
            "主控审题回复缺少字段（需要 标签|依据|能否手机完成）: {raw:?}"
        )));
    };
    Ok(Judge {
        deliverable: parse_label(head)?,
        reason: reason.trim().chars().take(40).collect(),
        needs_native: parse_native_flag(flag)?,
    })
}

fn parse_native_flag(raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "yes" => Ok(true),
        "no" => Ok(false),
        other => Err(AppError::Api(format!(
            "主控审题的能否手机完成位无法识别: {other:?}，只接受 yes/no"
        ))),
    }
}

/// 标签严格映射：八个标签，其余一律报错
fn parse_label(raw: &str) -> Result<Deliverable> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "text" => Ok(Deliverable::Text),
        "document" => Ok(Deliverable::Document),
        "image" => Ok(Deliverable::Image),
        "document_image" => Ok(Deliverable::DocumentWithImage),
        "code" => Ok(Deliverable::CodeRun),
        "document_code" => Ok(Deliverable::DocumentCode),
        "source" => Ok(Deliverable::Source),
        "project" => Ok(Deliverable::Project),
        other => Err(AppError::Api(format!(
            "主控审题回复无法识别: {other:?}，只接受 \
             text/document/image/document_image/code/document_code/source/project"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ir::{Attachment, AttachmentKind, QuestionMeta, SourceRef};
    use std::path::PathBuf;

    fn question(kind: QuestionKind) -> QuestionIR {
        QuestionIR {
            qid: "q1".to_string(),
            index: 1,
            kind,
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
            batchable: false,
            meta: QuestionMeta::default(),
        }
    }

    #[test]
    fn maps_all_eight_labels() {
        assert_eq!(parse_label("text").unwrap(), Deliverable::Text);
        assert_eq!(parse_label("document").unwrap(), Deliverable::Document);
        assert_eq!(parse_label("image").unwrap(), Deliverable::Image);
        assert_eq!(
            parse_label("document_image").unwrap(),
            Deliverable::DocumentWithImage
        );
        assert_eq!(parse_label("code").unwrap(), Deliverable::CodeRun);
        assert_eq!(parse_label("document_code").unwrap(), Deliverable::DocumentCode);
        assert_eq!(parse_label("source").unwrap(), Deliverable::Source);
        assert_eq!(parse_label("project").unwrap(), Deliverable::Project);
        // 只容忍首尾空白与大小写
        assert_eq!(parse_label(" SOURCE\n").unwrap(), Deliverable::Source);
    }

    #[test]
    fn rejects_unknown_labels() {
        for raw in ["", "源码", "sourcecode", "抱歉，我无法判断"] {
            assert!(parse_label(raw).is_err(), "{raw:?} 不应被当成有效标签");
        }
    }

    #[test]
    fn parses_judge_with_reason_and_native_flag() {
        let judge = parse_judge("source|源码贴进编辑器|no").unwrap();
        assert_eq!(judge.deliverable, Deliverable::Source);
        assert_eq!(judge.reason, "源码贴进编辑器");
        assert!(!judge.needs_native);

        // 三段缺一不可
        assert!(parse_judge("source").is_err());
        assert!(parse_judge("source|源码").is_err());
        assert!(parse_judge("text|直接作答|maybe").is_err());
    }

    #[test]
    fn judge_input_carries_kind_and_attachments() {
        let mut ir = question(QuestionKind::Essay);
        ir.attachments = vec![Attachment {
            name: "销售数据.xlsx".to_string(),
            path: PathBuf::from("q-1/销售数据.xlsx"),
            kind: AttachmentKind::Data,
            source_url: "objectId=abc".to_string(),
        }];
        let text = judge_text(&serde_json::json!("根据附件分析并整理成报告提交"), &ir);
        assert!(text.contains("essay"), "题型事实必须进入判定输入");
        assert!(text.contains("销售数据.xlsx"), "附件清单必须进入判定输入");
        assert!(text.contains("根据附件分析"), "题面正文必须进入判定输入");

        // 没有附件时要如实说明，不给模型想象空间
        let text = judge_text(&serde_json::json!("根据附件完成分析"), &question(QuestionKind::Essay));
        assert!(text.contains("未找到任何附件"), "缺附件必须明示");
    }

    #[test]
    fn multimodal_content_keeps_text_only() {
        let content = serde_json::json!([
            {"type": "text", "text": "请把结果整理成 Word 提交"},
            {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}
        ]);
        let text = judge_text(&content, &question(QuestionKind::Essay));
        assert!(text.contains("Word"));
        assert!(!text.contains("image_url"), "图片部分不应进入审题文本");
    }

    #[test]
    fn code_kind_note_points_at_editor() {
        assert!(kind_note(QuestionKind::Code).contains("编辑器"));
    }
}
