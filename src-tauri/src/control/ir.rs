//! 主控层的题目契约
//!
//! 这是主控与做题智能体之间**唯一**的数据形状：主控负责把它填干净，做题端只认它。
//! 设计见 `docs/主控智能体-设计.md` 第 3 节。
//!
//! 不变式：
//! - `OptionIR` 的 `option_id` 与 `text` 一经构造不可修改——回填只认原始选项 id，
//!   任何重排或同义改写都会导致错选；
//! - 可修改的只有 [`QuestionIR::apply`] 允许的几项（题型、交付形态、题干清洗、
//!   脚手架官方性、置信度）。

use std::path::PathBuf;

use crate::agent::{Deliverable, QuestionKind};

/// 题目来源站点
///
/// 平台属性在采集阶段就已确定，随 `SourceRef` 一路带到回填层：
/// 回填协议的平台特例（例如 Unicode 转义屏蔽）必须按站点判定，
/// 不能再靠「语言」这种间接线索猜。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Site {
    /// 人才呀：判题服务会把源码二次当 HTML 处理，需要写回时做 Unicode 转义屏蔽
    RenCaiYa,
    LeetCode,
    NowCoder,
    /// 学习通
    Chaoxing,
    Other(String),
}

impl Site {
    /// 稳定短名，写日志与做开关用
    pub fn key(&self) -> &str {
        match self {
            Site::RenCaiYa => "rencaiya",
            Site::LeetCode => "leetcode",
            Site::NowCoder => "nowcoder",
            Site::Chaoxing => "chaoxing",
            Site::Other(name) => name,
        }
    }

    /// 写回时是否需要把 `<` `>` `&` 写成 Unicode 转义
    ///
    /// 只有人才呀的判题服务会在编译前把源码当 HTML 过一遍；其余站点
    /// （力扣 monaco、牛客、学习通）都是纯文本写入，转义字面会留在编辑器里
    /// 导致编译失败。这条判定必须按站点，不按语言。
    pub fn needs_unicode_shield(&self) -> bool {
        matches!(self, Site::RenCaiYa)
    }
}

/// 题目来源证据
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceRef {
    /// 接口返回：记录入口与字段路径
    Api { entry: String, path: String },
    /// 页面 DOM：记录 ref 与站点
    Dom {
        site: Site,
        block_ref: String,
        control_ref: String,
        option_refs: Vec<String>,
        upload_ref: String,
    },
}

impl SourceRef {
    /// 来源站点（接口来源没有站点属性）
    pub fn site(&self) -> Option<&Site> {
        match self {
            SourceRef::Api { .. } => None,
            SourceRef::Dom { site, .. } => Some(site),
        }
    }

    /// 写回时是否需要 Unicode 转义屏蔽
    pub fn needs_unicode_shield(&self) -> bool {
        self.site().map(Site::needs_unicode_shield).unwrap_or(false)
    }
}

/// 题干内嵌媒体（图片/公式截图），已落盘
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Media {
    pub path: PathBuf,
    /// 该媒体在题干中的位置说明（如「第 2 段配图」），给人看
    pub note: String,
}

/// 附件类型
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    Document,
    Data,
    Other,
}

impl AttachmentKind {
    /// 按文件名后缀判断附件类型
    pub fn from_name(name: &str) -> Self {
        let ext = name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" => Self::Image,
            "doc" | "docx" | "pdf" | "txt" | "md" => Self::Document,
            "csv" | "xls" | "xlsx" | "json" => Self::Data,
            _ => Self::Other,
        }
    }
}

/// 题目附件（主控供给阶段已下载到该题工作区）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub path: PathBuf,
    pub kind: AttachmentKind,
    /// 下载来源（页面链接，或 objectId 标记），排查与追溯用
    pub source_url: String,
}

impl Attachment {
    /// 主控供给阶段构造；做题端与模型没有写入口
    pub fn new(
        name: impl Into<String>,
        path: PathBuf,
        kind: AttachmentKind,
        source_url: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            path,
            kind,
            source_url: source_url.into(),
        }
    }
}

/// 客观题选项
///
/// 字段私有且没有 setter：选项 id 与文本在构造后不可变。回填层只允许读取，
/// 这是防止「模型或主控改写选项导致错选」的结构性约束。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionIR {
    option_id: String,
    text: String,
    input_ref: String,
}

impl OptionIR {
    pub fn new(
        option_id: impl Into<String>,
        text: impl Into<String>,
        input_ref: impl Into<String>,
    ) -> Result<Self, String> {
        let option_id = option_id.into();
        if option_id.trim().is_empty() {
            return Err("选项 id 不能为空".to_string());
        }
        Ok(Self {
            option_id,
            text: text.into(),
            input_ref: input_ref.into(),
        })
    }

    /// 原始选项 id（A/B/C 或接口 id），回填必须用它
    pub fn option_id(&self) -> &str {
        &self.option_id
    }

    /// 选项文字（只读）
    pub fn text(&self) -> &str {
        &self.text
    }

    /// 页面原生控件的 ref（接口来源为空）
    pub fn input_ref(&self) -> &str {
        &self.input_ref
    }
}

/// 起始代码（编程题脚手架）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StarterCode {
    text: String,
    is_official: bool,
    evidence: String,
}

impl StarterCode {
    pub fn new(text: impl Into<String>, is_official: bool, evidence: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_official,
            evidence: evidence.into(),
        }
    }

    /// 脚手架原文（只读）
    pub fn text(&self) -> &str {
        &self.text
    }

    /// 是否是官方判题约定（而不是历史作答残留）
    pub fn is_official(&self) -> bool {
        self.is_official
    }

    /// 判定依据，随题目一起交给做题端
    pub fn evidence(&self) -> &str {
        &self.evidence
    }

    /// 只能由主控层内部修正，且必须同时给出依据
    pub(crate) fn set_official(&mut self, is_official: bool, evidence: impl Into<String>) {
        self.is_official = is_official;
        self.evidence = evidence.into();
    }
}

/// 题目附加信息
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuestionMeta {
    /// 分值（来源提供才有）
    pub score: Option<f32>,
    /// 所属大题/章节
    pub section: Option<String>,
    /// 场景事实（课程名/章节/页面标题）：主控采集，注入审题、质检、做题题面
    pub course: Option<String>,
}

/// 归一化后的题目
///
/// 主控与做题智能体之间的唯一数据形状。字段可读；修改必须走 [`QuestionIR::apply`]，
/// 选项不可修改（见 [`OptionIR`]）。
#[derive(Clone, Debug, PartialEq)]
pub struct QuestionIR {
    /// 稳定标识：来源 id 优先，没有则用卷内序号
    pub qid: String,
    /// 卷内序号，从 1 开始
    pub index: usize,
    /// 题型
    pub kind: QuestionKind,
    /// 交付形态（由审题得出）
    pub deliverable: Deliverable,
    /// 清洗后的题干纯文本
    pub stem: String,
    /// 题干内嵌媒体（已落盘）
    pub stem_media: Vec<Media>,
    /// 客观题选项；顺序即页面顺序
    pub options: Vec<OptionIR>,
    /// 填空数量（`kind == Blank` 时有效）
    pub blanks: usize,
    /// 起始代码（编程题）
    pub starter: Option<StarterCode>,
    /// 附件（已下载到本地）
    pub attachments: Vec<Attachment>,
    /// 来源证据
    pub source: SourceRef,
    /// 抽取置信度 0.0~1.0
    pub confidence: f32,
    /// 是否允许批量作答
    ///
    /// 带附件、题干图片的题必须单独处理（批量题面只渲染纯文本，会让模型
    /// 看不到真正的内容），由采集适配器显式置 false。
    pub batchable: bool,
    /// 分值等附加信息
    pub meta: QuestionMeta,
}

/// 主控允许的字段修正
///
/// 刻意没有「改选项」「改附件」这类变体：这些字段要么必须与来源严格一致，
/// 要么由归一化阶段生成，不给运行时的模型改写入口。
#[derive(Clone, Debug)]
pub enum Patch {
    Kind(QuestionKind),
    Deliverable(Deliverable),
    /// 只允许清洗（去标签、压空白），不允许语义改写
    Stem(String),
    StarterOfficial { is_official: bool, evidence: String },
    Confidence(f32),
}

impl QuestionIR {
    /// 结构校验：缺字段、选项重复、题型与选项数量不符都在这里拦下
    ///
    /// 校验失败直接报错，不做「补默认值」这类降级——坏数据进入做题端只会
    /// 产出更坏的答案。
    pub fn validate(&self) -> Result<(), String> {
        if self.qid.trim().is_empty() {
            return Err("题目 qid 为空".to_string());
        }
        if self.index == 0 {
            return Err(format!("题 {} 的卷内序号必须从 1 开始", self.qid));
        }
        if self.stem.trim().is_empty() && self.attachments.is_empty() {
            return Err(format!("题 {} 的题干为空", self.qid));
        }
        if !(0.0..=1.0).contains(&self.confidence) {
            return Err(format!(
                "题 {} 的置信度 {} 不在 0~1 之间",
                self.qid, self.confidence
            ));
        }
        match self.kind {
            QuestionKind::Single | QuestionKind::Multiple => {
                if self.options.len() < 2 {
                    return Err(format!(
                        "题 {} 是选择题，但只有 {} 个选项",
                        self.qid,
                        self.options.len()
                    ));
                }
            }
            QuestionKind::Blank => {
                if self.blanks == 0 {
                    return Err(format!("题 {} 是填空题，但空位数为 0", self.qid));
                }
            }
            _ => {}
        }
        let mut seen: Vec<&str> = Vec::with_capacity(self.options.len());
        for option in &self.options {
            if seen.contains(&option.option_id()) {
                return Err(format!(
                    "题 {} 的选项 id 重复：{}",
                    self.qid,
                    option.option_id()
                ));
            }
            seen.push(option.option_id());
        }
        Ok(())
    }

    /// 应用一次允许的修正
    pub fn apply(&mut self, patch: Patch) -> Result<(), String> {
        match patch {
            Patch::Kind(kind) => {
                if matches!(kind, QuestionKind::Single | QuestionKind::Multiple)
                    && self.options.len() < 2
                {
                    return Err(format!(
                        "题 {} 改为 {:?} 需要至少 2 个选项，当前 {} 个",
                        self.qid,
                        kind,
                        self.options.len()
                    ));
                }
                self.kind = kind;
            }
            Patch::Deliverable(deliverable) => self.deliverable = deliverable,
            Patch::Stem(stem) => {
                let cleaned = stem.trim();
                if cleaned.is_empty() {
                    return Err(format!("题 {} 的题干不能置空", self.qid));
                }
                self.stem = cleaned.to_string();
            }
            Patch::StarterOfficial {
                is_official,
                evidence,
            } => {
                let starter = self
                    .starter
                    .as_mut()
                    .ok_or_else(|| format!("题 {} 没有起始代码，不能标注官方性", self.qid))?;
                starter.set_official(is_official, evidence);
            }
            Patch::Confidence(confidence) => {
                if !(0.0..=1.0).contains(&confidence) {
                    return Err(format!(
                        "题 {} 的置信度必须在 0~1 之间，收到 {}",
                        self.qid, confidence
                    ));
                }
                self.confidence = confidence;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(id: &str, text: &str) -> OptionIR {
        OptionIR::new(id, text, "").unwrap()
    }

    fn sample(kind: QuestionKind, options: Vec<OptionIR>) -> QuestionIR {
        QuestionIR {
            qid: "q1".to_string(),
            index: 1,
            kind,
            deliverable: Deliverable::Text,
            stem: "题干".to_string(),
            stem_media: Vec::new(),
            options,
            blanks: if kind == QuestionKind::Blank { 1 } else { 0 },
            starter: None,
            attachments: Vec::new(),
            source: SourceRef::Api {
                entry: "quiz".to_string(),
                path: "quizList[0]".to_string(),
            },
            confidence: 0.9,
            batchable: true,
            meta: QuestionMeta::default(),
        }
    }

    #[test]
    fn valid_choice_passes() {
        let ir = sample(
            QuestionKind::Single,
            vec![option("A", "甲"), option("B", "乙")],
        );
        assert!(ir.validate().is_ok());
    }

    #[test]
    fn empty_stem_passes_only_with_attachments() {
        let mut ir = sample(QuestionKind::Subjective, Vec::new());
        ir.stem = String::new();
        assert!(ir.validate().is_err());
        ir.attachments.push(Attachment::new(
            "题目.docx".to_string(),
            std::path::PathBuf::from("q-1/题目.docx"),
            AttachmentKind::Document,
            "objectId=1".to_string(),
        ));
        assert!(ir.validate().is_ok());
    }

    #[test]
    fn choice_needs_two_options() {
        let ir = sample(QuestionKind::Single, vec![option("A", "甲")]);
        assert!(ir.validate().is_err());
    }

    #[test]
    fn blank_needs_blank_count() {
        let mut ir = sample(QuestionKind::Blank, Vec::new());
        ir.blanks = 0;
        assert!(ir.validate().is_err());
        ir.blanks = 2;
        assert!(ir.validate().is_ok());
    }

    #[test]
    fn duplicate_option_ids_are_rejected() {
        let ir = sample(
            QuestionKind::Multiple,
            vec![option("A", "甲"), option("A", "乙")],
        );
        assert!(ir.validate().is_err());
    }

    #[test]
    fn option_fields_are_read_only() {
        // 只有 getter，没有 setter：构造后无法改写 id 与文本
        let opt = option("A", "甲");
        assert_eq!(opt.option_id(), "A");
        assert_eq!(opt.text(), "甲");
        // `OptionIR::new` 拒绝空 id
        assert!(OptionIR::new("  ", "甲", "").is_err());
    }

    #[test]
    fn patch_cannot_move_kind_without_enough_options() {
        let mut ir = sample(QuestionKind::Blank, Vec::new());
        assert!(ir.apply(Patch::Kind(QuestionKind::Single)).is_err());
        assert_eq!(ir.kind, QuestionKind::Blank);
    }

    #[test]
    fn patch_stem_rejects_empty_and_trims() {
        let mut ir = sample(QuestionKind::Single, vec![option("A", "甲"), option("B", "乙")]);
        assert!(ir.apply(Patch::Stem("   ".to_string())).is_err());
        ir.apply(Patch::Stem("  清洗后的题干  ".to_string())).unwrap();
        assert_eq!(ir.stem, "清洗后的题干");
    }

    #[test]
    fn starter_official_requires_existing_starter() {
        let mut ir = sample(QuestionKind::Code, Vec::new());
        assert!(ir
            .apply(Patch::StarterOfficial {
                is_official: true,
                evidence: "签名与题面一致".to_string(),
            })
            .is_err());
        ir.starter = Some(StarterCode::new("class Solution {};", false, "历史残留"));
        ir.apply(Patch::StarterOfficial {
            is_official: true,
            evidence: "签名与题面一致且实现为空".to_string(),
        })
        .unwrap();
        assert!(ir.starter.unwrap().is_official());
    }

    #[test]
    fn confidence_out_of_range_is_rejected() {
        let mut ir = sample(QuestionKind::Single, vec![option("A", "甲"), option("B", "乙")]);
        assert!(ir.apply(Patch::Confidence(1.2)).is_err());
        ir.apply(Patch::Confidence(0.5)).unwrap();
        assert_eq!(ir.confidence, 0.5);
    }

    #[test]
    fn unicode_shield_is_site_specific() {
        assert!(Site::RenCaiYa.needs_unicode_shield());
        assert!(!Site::LeetCode.needs_unicode_shield());
        assert!(!Site::NowCoder.needs_unicode_shield());
        assert!(!Site::Chaoxing.needs_unicode_shield());
        let api = SourceRef::Api {
            entry: "quiz".to_string(),
            path: "quizList[0]".to_string(),
        };
        assert!(!api.needs_unicode_shield());
    }

    #[test]
    fn attachment_kind_by_extension() {
        assert_eq!(AttachmentKind::from_name("a.PNG"), AttachmentKind::Image);
        assert_eq!(AttachmentKind::from_name("report.docx"), AttachmentKind::Document);
        assert_eq!(AttachmentKind::from_name("data.csv"), AttachmentKind::Data);
        assert_eq!(AttachmentKind::from_name("a.bin"), AttachmentKind::Other);
    }

    #[test]
    fn attachment_records_source() {
        let attachment = Attachment::new("报告.docx", PathBuf::from("q-1/报告.docx"), AttachmentKind::Document, "objectId=abc");
        assert_eq!(attachment.name, "报告.docx");
        assert_eq!(attachment.source_url, "objectId=abc");
    }
}
