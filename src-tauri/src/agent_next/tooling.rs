//! M3：工具面
//!
//! 工具本身仍由 `crate::agent::ToolBox` 执行（那段代码与循环无关，先复用，替换时再迁）。
//! 这一层只做两件事：
//! 1. 把回执包装成「可执行的下一步」——`next` 字段只描述能力，不描述答案；
//! 2. 联网门槛：题干没有外部事实线索就不把网页工具发给模型。
//!
//! 工具数量不增加：每多一个定义，每道题都要付固定 token，还会提高误选概率。

// 本模块只用泛型参数调用（不做 `dyn ToolHost`），auto trait 约束不需要在 trait 上声明
#![allow(async_fn_in_trait)]

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::agent::{Artifact, ArtifactKind, Deliverable, ToolBox, ToolOutcome};
use crate::error::{AppError, Result};

/// 一道题最多允许几次联网工具调用
///
/// 只约束联网这一个外部资源：它延迟波动大、结果不可控，是唯一可能把题目带偏的工具。
/// 其余工具不设次数配额，由模型按「本题要交什么」自己调度。
pub const WEB_CALL_BUDGET: usize = 5;

/// 调用指纹归一化：把连续空白压成一个空格
///
/// 绕过「相同参数」去重最常见的方式就是改缩进、换行；归一化之后这些变体算同一次调用。
pub fn normalize_arguments(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

const WEB_TOOLS: [&str; 4] = ["web_search", "web_open", "web_fetch", "web_extract"];

/// 主循环需要的工具能力
pub trait ToolHost {
    /// 本题可用的工具声明；不按交付形态裁剪，由模型自己选
    fn definitions(&self) -> Vec<Value>;

    /// 执行一个工具；`arguments` 是模型给的 JSON 文本
    async fn run(&self, name: &str, arguments: &str, task_dir: &Path) -> Result<ToolOutcome>;
}

/// 生产实现：直接委托给现有工具层
pub struct RealToolHost {
    inner: ToolBox,
}

impl RealToolHost {
    pub fn new() -> Self {
        Self {
            inner: ToolBox::new(),
        }
    }
}

impl ToolHost for RealToolHost {
    fn definitions(&self) -> Vec<Value> {
        self.inner.definitions_all()
    }

    async fn run(&self, name: &str, arguments: &str, task_dir: &Path) -> Result<ToolOutcome> {
        self.inner.run(name, arguments, task_dir).await
    }
}

/// 回执加 `next`：让模型不用推理就知道下一步能做什么
///
/// 只在成功回执上加；失败回执已经带了错误原因，再给建议会把注意力从「修错」挪走。
pub fn enrich_receipt(tool: &str, deliverable: Deliverable, receipt: String) -> String {
    let Ok(mut value) = serde_json::from_str::<Value>(&receipt) else {
        return receipt;
    };
    let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if !ok || value.get("next").is_some() {
        return receipt;
    }
    let Some(hint) = next_hint(tool, deliverable) else {
        return receipt;
    };
    if let Some(map) = value.as_object_mut() {
        map.insert("next".to_string(), json!(hint));
    }
    value.to_string()
}

fn next_hint(tool: &str, deliverable: Deliverable) -> Option<&'static str> {
    match (tool, deliverable) {
        ("write_file", Deliverable::Project) => {
            Some("继续写下一个源文件；文件写齐后用 run_python 跑入口脚本")
        }
        ("run_python", Deliverable::DocumentWithImage) => {
            Some("把 figures 里的图片用 ![说明](绝对路径) 写进正文，再调 markdown_to_docx")
        }
        ("run_python", Deliverable::DocumentCode | Deliverable::Project) => {
            Some("有 figures 就写进正文；接着调 code_shot 生成代码截图和终端运行结果截图")
        }
        ("run_python", Deliverable::Image | Deliverable::CodeRun) => {
            Some("需要截图就调 code_shot（代码题）或 render_html_png（作图题）")
        }
        ("run_python", Deliverable::Document) => {
            Some("把统计结果写进正文，再调 markdown_to_docx")
        }
        ("code_shot", Deliverable::DocumentCode | Deliverable::Project) => {
            Some("把 code 与 terminal 两张截图用 ![说明](绝对路径) 写进正文，再调 markdown_to_docx")
        }
        _ => None,
    }
}

/// 是不是网页工具
pub fn is_web_tool(name: &str) -> bool {
    WEB_TOOLS.contains(&name)
}

/// 一份工具定义是不是网页工具
pub fn is_web_definition(def: &Value) -> bool {
    def.pointer("/function/name")
        .and_then(Value::as_str)
        .map(is_web_tool)
        .unwrap_or(false)
}

/// 这道题值不值得联网
///
/// 默认不给：模型对「要不要查资料」几乎没有判断力，给了工具就会搜。
/// 只有题干里出现明确的外部事实线索才放开。
pub fn web_wanted(question: &str) -> bool {
    const HINTS: [&str; 20] = [
        "根据资料",
        "根据文献",
        "参考文献",
        "查阅",
        "文献",
        "最新",
        "截至",
        "截止",
        "官网",
        "链接",
        "网址",
        "网页",
        "搜索",
        "哪一年",
        "哪一届",
        "首次",
        "起源于",
        "发布于",
        "版本号",
        "标准号",
    ];
    if HINTS.iter().any(|hint| question.contains(hint)) {
        return true;
    }
    let lower = question.to_lowercase();
    if lower.contains("http://") || lower.contains("https://") || lower.contains("www.") {
        return true;
    }
    // 四位数年份（1800~2099）
    let mut run = String::new();
    for ch in question.chars() {
        if ch.is_ascii_digit() {
            run.push(ch);
        } else {
            if run.len() == 4 {
                if let Ok(year) = run.parse::<u32>() {
                    if (1800..=2099).contains(&year) {
                        return true;
                    }
                }
            }
            run.clear();
        }
    }
    if run.len() == 4 {
        if let Ok(year) = run.parse::<u32>() {
            if (1800..=2099).contains(&year) {
                return true;
            }
        }
    }
    // 全大写缩写（HTTP、TCP、API）：技术术语才可能需要核对
    //
    // 不再按「连续三个英文字母」判断：真机数据里「整理成 Word」「用 Python」
    // 都会命中，导致常识题连搜 3 次、把配额和轮数烧光。
    let mut token = String::new();
    for ch in question.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_alphabetic() {
            token.push(ch);
        } else {
            let upper = token.len() >= 3
                && token.len() <= 5
                && token.chars().all(|c| c.is_ascii_uppercase());
            if upper {
                return true;
            }
            token.clear();
        }
    }
    false
}

/// 回放用的一次工具结果
#[derive(Clone, Debug)]
pub struct ReplayToolResult {
    /// 原样回填给模型的回执（JSON 文本）
    pub content: String,
    pub artifacts: Vec<ReplayArtifact>,
}

#[derive(Clone, Debug)]
pub struct ReplayArtifact {
    pub kind: ArtifactKind,
    pub name: String,
    pub provisional: bool,
    /// Word 里嵌入的图片数量：回放要能通过结构检查，必须造一份真实的 docx 压缩包
    pub media: usize,
}

/// 评测实现：工具不真的执行，按脚本返回回执并落空文件
///
/// 阶段 0 要的是「循环可复现」，不是「工具正确性」：工具由旧实现负责，
/// 这里只保证产物路径、文件存在与回执结构可预测。
pub struct ReplayToolHost {
    results: Mutex<VecDeque<ReplayToolResult>>,
    definitions: ToolBox,
}

impl ReplayToolHost {
    pub fn new(results: Vec<ReplayToolResult>) -> Self {
        Self {
            results: Mutex::new(results.into()),
            definitions: ToolBox::new(),
        }
    }

    /// 从 fixture 的 `tool_results` 数组构造
    pub fn from_json(value: Option<&Value>) -> Result<Self> {
        let mut parsed = Vec::new();
        if let Some(list) = value.and_then(Value::as_array) {
            for item in list {
                let content = item
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("{\"ok\":true}")
                    .to_string();
                let mut artifacts = Vec::new();
                if let Some(items) = item.get("artifacts").and_then(Value::as_array) {
                    for artifact in items {
                        let kind = match artifact
                            .get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or("png")
                        {
                            "docx" => ArtifactKind::Docx,
                            "source" => ArtifactKind::Source,
                            other if other == "png" => ArtifactKind::Png,
                            other => {
                                return Err(AppError::Api(format!(
                                    "回放产物 kind 不认识: {other}"
                                )));
                            }
                        };
                        artifacts.push(ReplayArtifact {
                            kind,
                            name: artifact
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("artifact.png")
                                .to_string(),
                            provisional: artifact
                                .get("provisional")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            media: artifact
                                .get("media")
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as usize,
                        });
                    }
                }
                parsed.push(ReplayToolResult {
                    content,
                    artifacts,
                });
            }
        }
        Ok(Self::new(parsed))
    }
}

impl ToolHost for ReplayToolHost {
    fn definitions(&self) -> Vec<Value> {
        self.definitions.definitions_all()
    }

    async fn run(&self, name: &str, _arguments: &str, task_dir: &Path) -> Result<ToolOutcome> {
        let result = {
            let mut guard = self
                .results
                .lock()
                .map_err(|_| AppError::Api("回放工具队列被污染（Mutex poisoned）".into()))?;
            guard.pop_front()
        };
        let result = result.ok_or_else(|| {
            AppError::Api(format!("回放工具结果已用尽：{name} 没有对应的 fixture"))
        })?;
        let mut artifacts = Vec::new();
        for spec in result.artifacts {
            let path = task_dir.join(&spec.name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    AppError::Api(format!("回放产物目录创建失败 {}: {e}", parent.display()))
                })?;
            }
            match spec.kind {
                ArtifactKind::Docx => write_docx_stub(&path, spec.media)?,
                _ => std::fs::write(&path, b"replay")
                    .map_err(|e| AppError::Api(format!("回放产物写入失败 {}: {e}", path.display())))?,
            }
            artifacts.push(Artifact {
                kind: spec.kind,
                path,
                provisional: spec.provisional,
            });
        }
        Ok(ToolOutcome {
            content: result.content,
            artifacts,
        })
    }
}

/// 造一份能被结构检查读懂的 docx：`word/media/*` 数量与 fixture 一致
fn write_docx_stub(path: &Path, media: usize) -> Result<()> {
    let file = std::fs::File::create(path)
        .map_err(|e| AppError::Api(format!("回放 docx 创建失败 {}: {e}", path.display())))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    for index in 0..media {
        zip.start_file(format!("word/media/image{}.png", index + 1), options)
            .map_err(|e| AppError::Api(format!("回放 docx 写入失败: {e}")))?;
        std::io::Write::write_all(&mut zip, b"png")
            .map_err(|e| AppError::Api(format!("回放 docx 写入失败: {e}")))?;
    }
    zip.start_file("word/document.xml", options)
        .map_err(|e| AppError::Api(format!("回放 docx 写入失败: {e}")))?;
    std::io::Write::write_all(&mut zip, b"<w/>")
        .map_err(|e| AppError::Api(format!("回放 docx 写入失败: {e}")))?;
    zip.finish()
        .map_err(|e| AppError::Api(format!("回放 docx 收尾失败: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 联网门槛：默认不给网页工具，只有题干带外部事实线索才放开
    ///
    /// 真机事故的题干就在这里：「【简答题】介绍青签」被模型当成需要检索，
    /// 连搜 5 轮 10 次，把轮数预算花光还没写答案。
    #[test]
    fn web_wanted_only_for_external_facts() {
        // 常识题 / 主观题：不联网
        assert!(!web_wanted("【简答题】介绍青签"));
        assert!(!web_wanted("请谈谈你对工匠精神的理解"));
        assert!(!web_wanted("把下面这句话整理成 Word"));
        assert!(!web_wanted(""));
        // 外部事实线索：年份、术语缩写、链接、检索措辞
        assert!(web_wanted("《民法典》是哪一年颁布的？"));
        assert!(web_wanted("HTTP 与 HTTPS 的区别是什么"));
        assert!(web_wanted("请参考 https://example.com/doc 的说明"));
        assert!(web_wanted("根据文献，说明该现象的成因"));
        assert!(web_wanted("截至最新版本，Rust 的 edition 有几个"));
        // 四位数字但不是年份：不触发
        assert!(!web_wanted("订单号 1234 对应的金额是多少"));
    }

    /// 配额与门槛都靠名字判定，名字写错就等于没拦
    #[test]
    fn web_tool_names_are_recognised() {
        for name in WEB_TOOLS {
            assert!(is_web_tool(name), "{name} 应被识别为网页工具");
            let def = json!({"type": "function", "function": {"name": name}});
            assert!(is_web_definition(&def), "{name} 的定义应被识别");
        }
        assert!(!is_web_tool("run_python"));
        assert!(!is_web_definition(
            &json!({"type": "function", "function": {"name": "run_python"}})
        ));
        assert!(WEB_CALL_BUDGET >= 1 && WEB_CALL_BUDGET <= 8, "配额要能兜底也要够用");
    }
}
