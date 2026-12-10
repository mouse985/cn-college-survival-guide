//! 审题：先问模型「这道题要交什么」，再按交付物选 SKILL 与工具
//!
//! 一次极短的补全（`max_tokens=64`），回「标签|依据」。判定完全在模型侧：
//! 题干写法没有穷举，「整理成 word」「以附件形式上传」「截个图发我」都能落到
//! 同一类，本地再写关键词表只会和模型抢判定权。这里只做一件事——把模型回的
//! 标签严格映射成枚举，认不出来就报错，绝不替它猜。

use super::question::Deliverable;
use crate::ai_store::ThinkingLevel;
use crate::api::deepseek::DeepSeekSolver;
use crate::error::{AppError, Result};
use serde_json::Value;

/// 审题结论：交付形态 + 模型给的一句依据
///
/// 依据会原样带进作答上下文，让做题时知道「为什么这样交」，
/// 避免审题判成 Word、作答却又写了一段纯文字。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judge {
    pub deliverable: Deliverable,
    pub reason: String,
    /// 这道题是否必须用手机端预置之外的库、或必须联网/起外部程序
    ///
    /// 只有安卓用它做「整题跳过」；桌面端解析后忽略。
    pub needs_native: bool,
}

/// 审题提示：六类各一句定义，要求回「标签|依据」
///
/// 标签必须是这六个英文串之一：解析端只认这六个，模型换写法会直接失败。
/// 判定对象是「最终提交物」，不是知识点：一道讲图表分析的主观题，
/// 没说交文件就是 text。
///
/// 之前只有五个标签，导致「把代码和运行结果截图整理进 Word」这类题
/// 只能在 code 与 document_image 之间二选一，实测全被判成 code，
/// 最后只交了一张截图——提交形态整个错掉。所以这里把最终提交物
/// 拆成「截图」和「Word」两个维度，并要求按 Word 优先。
const CLASSIFY_SYSTEM: &str = "读题，判断老师要求交什么。只回一行：标签|依据|能否手机完成
标签只能从这个表里原样取一个：
text 题干没要求交文件，直接作答
document 只交 Word/文档/报告，内容是文字
document_image 交 Word，正文里要放数据分析图、统计图或实验结果图
document_code 交 Word，正文里要放代码和运行结果的截图
code 只交代码与运行结果的截图，不要 Word
image 只交图片、作图、海报、流程图，和程序运行无关
判定顺序（必须按这个顺序）：
1. 先定最终提交物：要 Word/文档/报告 → document 系列；要截图/图片 → code 或 image；没要求 → text。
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
第三段只写 yes 或 no：看题干有没有点名 pandas、numpy、matplotlib、Pillow 之外的库
（scipy、sklearn、statsmodels、requests、tensorflow、pulp、openpyxl 等），
或要求联网下载数据，或要求调用外部程序（SPSS、Excel、浏览器、数据库客户端）。
只要题干点名了这四个库之外的库，即使它只是「做个 t 检验」「拟合一条曲线」，也必须写 yes：
手机端预置的只有 pandas、numpy、matplotlib、Pillow，其它库都装不上。
三项都没有才写 no。题目难不难不影响这一段，不要因为题难就写 yes，
也不要因为「这题本身能算」就忽略题干点名的库。
例：「用 scipy 完成单样本 t 检验」→ yes；「用 pandas 算出季度合计」→ no。";

/// 既要标签又要一句依据，16 个 token 会被截断而丢掉依据
const CLASSIFY_MAX_TOKENS: u32 = 64;

/// 读题：把题面（题干 + 选项 + 分值等）压成模型能读的纯文本
///
/// `content_for` 造出来的可能是多模态数组（文字 + 题面图片），审题只用文字部分：
/// 选项里的「以附件形式提交」这类要求比图片更关键，而图片会白烧 token。
fn read_text(content: &Value) -> String {
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    };
    // 题干偶有超长材料题，审题只看前 1200 字足够判断交付形态
    text.chars().take(1200).collect()
}

/// 让模型读题并判定交付形态
///
/// 请求失败、回的内容不属于五个标签，都直接往上抛：审题没有可信结论时，
/// 后面选技能卡、选工具、选提交通道全都无从谈起，不能拿一个默认值糊过去。
pub async fn classify(
    solver: &DeepSeekSolver,
    content: &Value,
    level: ThinkingLevel,
) -> Result<Judge> {
    let raw = solver
        .complete_short(
            CLASSIFY_SYSTEM,
            &read_text(content),
            CLASSIFY_MAX_TOKENS,
            level,
        )
        .await?;
    parse_judge(&raw)
}

/// 解析「标签|依据|能否手机完成」
///
/// 只认 `text / document / image / document_image / code / document_code` 六个标签。
/// 不猜同义词、不看中文：模型判成什么就是什么，判不出来是提示词的错，
/// 必须在日志里暴露原始回复而不是退化成文字题。
///
/// 三段缺一不可。旧的两段格式直接报错，不猜默认值——宁可这一题失败，
/// 也不能让「需要 scipy 的题」被当成手机能做然后交一份假答案。
pub fn parse_judge(raw: &str) -> Result<Judge> {
    let mut parts = raw.splitn(3, '|');
    let head = parts.next().unwrap_or("");
    let reason = parts.next();
    let flag = parts.next();
    let (Some(reason), Some(flag)) = (reason, flag) else {
        return Err(AppError::Api(format!(
            "审题回复缺少字段（需要 标签|依据|能否手机完成）: {raw:?}"
        )));
    };
    Ok(Judge {
        deliverable: parse_label(head)?,
        reason: reason.trim().chars().take(40).collect(),
        needs_native: parse_native_flag(flag)?,
    })
}

/// 第三段只接受 yes / no，大小写与首尾空白视为格式抖动
fn parse_native_flag(raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "yes" => Ok(true),
        "no" => Ok(false),
        other => Err(AppError::Api(format!(
            "审题回复能否手机完成位无法识别: {other:?}，只接受 yes/no"
        ))),
    }
}

/// 标签的严格映射
///
/// 只容忍首尾空白与大小写——这两项不是「另一种说法」，只是模型输出格式的抖动。
fn parse_label(raw: &str) -> Result<Deliverable> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "text" => Ok(Deliverable::Text),
        "document" => Ok(Deliverable::Document),
        "image" => Ok(Deliverable::Image),
        "document_image" => Ok(Deliverable::DocumentWithImage),
        "code" => Ok(Deliverable::CodeRun),
        "document_code" => Ok(Deliverable::DocumentCode),
        other => Err(AppError::Api(format!(
            "审题回复无法识别: {other:?}，只接受 text/document/image/document_image/code/document_code"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_the_five_labels() {
        assert_eq!(parse_label("text").unwrap(), Deliverable::Text);
        assert_eq!(parse_label("document").unwrap(), Deliverable::Document);
        assert_eq!(parse_label("image").unwrap(), Deliverable::Image);
        assert_eq!(
            parse_label("document_image").unwrap(),
            Deliverable::DocumentWithImage
        );
        assert_eq!(parse_label("code").unwrap(), Deliverable::CodeRun);
        assert_eq!(
            parse_label("document_code").unwrap(),
            Deliverable::DocumentCode
        );
        // 只容忍首尾空白与大小写：这是模型输出格式的抖动，不是另一种说法
        assert_eq!(parse_label(" DOCUMENT\n").unwrap(), Deliverable::Document);
    }

    /// 认不出来就报错：退化成 text 会让 Word/图片题静默交一段文字
    #[test]
    fn rejects_unknown_labels() {
        for raw in [
            "",
            "图片",
            "documentimage",
            "选 document_image 这个",
            "抱歉，我无法判断",
        ] {
            assert!(parse_label(raw).is_err(), "{raw:?} 不应被当成有效标签");
        }
    }

    /// 审题要带依据与能否手机完成：三段缺一不可
    #[test]
    fn parses_judge_with_reason() {
        let judge = parse_judge("document|要求提交 Word 文档|no").unwrap();
        assert_eq!(judge.deliverable, Deliverable::Document);
        assert_eq!(judge.reason, "要求提交 Word 文档");
        assert!(!judge.needs_native);

        let judge = parse_judge("image|需要交截图| YES \n").unwrap();
        assert_eq!(judge.deliverable, Deliverable::Image);
        assert!(judge.needs_native);

        // 两段是旧格式：不猜默认值，直接失败
        assert!(parse_judge("text").is_err());
        assert!(parse_judge("document|要求提交 Word 文档").is_err());
        // 第三段不是 yes/no 也要失败
        assert!(parse_judge("text|直接作答|maybe").is_err());
    }

    /// 读题：多模态内容只取文字部分，且不能超长
    #[test]
    fn reads_text_part_of_content() {
        let content = serde_json::json!([
            {"type": "text", "text": "请把结果整理成 Word 提交"},
            {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}
        ]);
        let text = read_text(&content);
        assert!(text.contains("Word"));
        assert!(!text.contains("image_url"), "图片部分不应进入审题文本");

        let long = serde_json::json!("字".repeat(5000));
        assert_eq!(read_text(&long).chars().count(), 1200);
    }
}
