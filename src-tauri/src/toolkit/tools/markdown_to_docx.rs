//! Markdown 文本排成学术版式 Word 文档。

use std::path::PathBuf;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "markdown_to_docx";

const DOCX_MIN_CHARS: usize = 200;

pub const DESC: ToolDesc = ToolDesc {
    name: NAME,
    group: "convert",
    definition,
    run: Some(run),
    run_async: None,
    needs: Needs::FILE,
};

pub fn definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": NAME,
            "description": "把 Markdown 排成学术版式的 Word（A4、页脚页码）：正文宋体小四、1.5 倍行距、首行缩进两字符、两端对齐；# 黑体三号居中、## 黑体四号、### 黑体小四；图题表题五号居中，表格转三线表。支持 ![说明](图片绝对路径) 插图。markdown 必须是能直接提交的完整正文（至少 200 字），一次写全；不要先传占位词再补，也不要自己加空格缩进或加粗。只接 Markdown 文本，不接文件路径。",
            "parameters": {
                "type": "object",
                "properties": {
                    "markdown": { "type": "string", "description": "文档正文" },
                    "file_name": { "type": "string", "description": "文件名，可省略" }
                },
                "required": ["markdown"]
            }
        }
    })
}

pub fn run(host: &ToolHost, args: &serde_json::Value) -> crate::error::Result<Outcome> {
    let dir = host.work_dir()?.clone();
    let markdown = args
        .get("markdown")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if markdown.trim().is_empty() {
        return Err(AppError::Api("markdown_to_docx 缺少 markdown 参数".into()));
    }
    let chars = markdown.chars().filter(|c| !c.is_whitespace()).count();
    if chars < DOCX_MIN_CHARS {
        return Err(AppError::Api(format!(
            "markdown 正文只有 {chars} 个字，不是能提交的报告正文。\
             请把完整正文一次写进 markdown 参数（# 章节、## 小节、![](图片路径) 插图）再调用一次，\
             不要用占位词。"
        )));
    }
    let raw = args
        .get("file_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let name = if raw.is_empty() {
        format!("doc-{}.docx", crate::store::now_unix())
    } else {
        safe_docx_name(raw)
    };
    let out = dir.join(name);
    let report = crate::tools::document::markdown_to_docx(markdown, Some(&dir), &out)?;
    let content = serde_json::json!({
        "ok": true,
        "file": report.path,
        "bytes": report.bytes,
        "paragraphs": report.paragraphs,
        "images": report.images,
    })
    .to_string();
    let mut outcome = Outcome::text(content);
    outcome.artifacts.push(PathBuf::from(&report.path));
    Ok(outcome)
}

fn safe_docx_name(raw: &str) -> String {
    let name = crate::tools::safe_file_name(raw)
        .unwrap_or_else(|_| format!("doc-{}.docx", crate::store::now_unix()));
    if name.to_ascii_lowercase().ends_with(".docx") {
        name
    } else {
        format!("{name}.docx")
    }
}
