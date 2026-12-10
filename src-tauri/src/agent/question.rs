//! 统一题目视图
//!
//! 平台解析出的题（学习通 `WorkQuestion`、人才呀 `RenCaiYaHomeworkQuestion`）
//! 都先归一成这里的形状，智能体只看这一层，不再关心题目从哪个平台来。
//!
//! 这里不做任何取题或提交动作——那两件事分别属于平台适配层。

/// 题型
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionKind {
    Single,
    Multiple,
    Judge,
    Blank,
    Short,
    Term,
    Essay,
    Matching,
    /// 在线编程题：页面自带代码编辑器，提交物就是贴进编辑器的源码
    Code,
    Other,
}

impl QuestionKind {
    /// 学习通 `WorkQuestion.kind` 的字符串形式（single/multiple/judge/blank/short/...）
    pub fn from_kind_str(kind: &str) -> Self {
        match kind {
            "single" => Self::Single,
            "multiple" => Self::Multiple,
            "judge" => Self::Judge,
            "blank" => Self::Blank,
            "short" => Self::Short,
            "term" => Self::Term,
            "essay" => Self::Essay,
            "matching" => Self::Matching,
            "code" => Self::Code,
            _ => Self::Other,
        }
    }

    /// 只有简答类才启用工具循环
    ///
    /// 客观题（选择/判断/填空/连线）继续走单轮补全：多轮工具只会增加耗时与
    /// token，还会让「只输出选项字母」的约束变松。
    ///
    /// 在线编程题也走这条：它要的是完整源码而不是选项字母，同样需要
    /// 系统提示（口吻、交付要求），只是交付形态固定为源码、不给任何工具。
    pub fn is_subjective(&self) -> bool {
        matches!(self, Self::Short | Self::Term | Self::Essay | Self::Code)
    }
}

/// 题干要求的交付形态
///
/// 由模型「审题」判定（见 `classify`），不再用关键词猜：题干写法千变万化，
/// 关键词漏判会让该交文件的题只交了一段文字。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deliverable {
    /// 直接交文字
    Text,
    /// 交 Word 文档
    Document,
    /// 交图片（要图就是要截图）
    Image,
    /// 先出图，再把图组合进 Word 一起交（数据分析、统计图）
    DocumentWithImage,
    /// 跑程序，交代码和运行结果的截图
    CodeRun,
    /// 跑程序，把代码与运行结果截图整理进 Word
    ///
    /// 和 `CodeRun` 的区别只在最终提交物：`CodeRun` 交一张截图，
    /// 这里交的是把截图插进正文的 Word。判错方向就会交出错误形态。
    DocumentCode,
    /// 交「代码工程 + 报告」两件套
    ///
    /// 博思的主观作业/实验报告/项目报告要的是上传文件：老师给一份要求文档，
    /// 学生交代码和报告。`write_file` 把每个源文件写进产物目录，`run_python`
    /// 真跑入口拿到运行输出，`code_shot` 出代码与终端截图并插进 Word 报告；
    /// 输出口把源码打成一个 zip 连同报告一起上传。
    Project,
    /// 只交可运行源码
    ///
    /// 在线编程题（页面自带代码编辑器）用的形态：不要截图、不要 Word、
    /// 也不要本地执行结果——把代码原样贴进编辑器，由用户自己运行验证。
    /// 和 `CodeRun` 的区别就在这：那边要「跑完截个图」，这边一次工具都不调。
    Source,
}

impl Deliverable {
    /// 记为短标记，写日志与调试用
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Document => "document",
            Self::Image => "image",
            Self::DocumentWithImage => "document_image",
            Self::CodeRun => "code",
            Self::DocumentCode => "document_code",
            Self::Project => "project",
            Self::Source => "source",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_short_answer_kinds_are_subjective() {
        for kind in ["single", "multiple", "judge", "blank", "matching", "other"] {
            assert!(
                !QuestionKind::from_kind_str(kind).is_subjective(),
                "{kind} 不应走工具循环"
            );
        }
        for kind in ["short", "term", "essay", "code"] {
            assert!(
                QuestionKind::from_kind_str(kind).is_subjective(),
                "{kind} 应走工具循环"
            );
        }
    }

    #[test]
    fn deliverable_labels_are_stable() {
        // 日志与前端都按这几个短标记对齐，改名会打断排查
        assert_eq!(Deliverable::Text.label(), "text");
        assert_eq!(Deliverable::Document.label(), "document");
        assert_eq!(Deliverable::Image.label(), "image");
        assert_eq!(Deliverable::DocumentWithImage.label(), "document_image");
        assert_eq!(Deliverable::CodeRun.label(), "code");
        assert_eq!(Deliverable::DocumentCode.label(), "document_code");
        assert_eq!(Deliverable::Project.label(), "project");
        assert_eq!(Deliverable::Source.label(), "source");
    }
}
