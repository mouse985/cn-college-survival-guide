//! 解析器：输入文档 → 每页栅格 + 文本行。
//!
//! 两条实现路径，按目标平台分流，互不影响：
//!   - 桌面端：Word 能打开的文档（docx / doc / rtf / odt / txt / wps）走 Word COM
//!     导出 PDF，pdf 走 MuPDF，统一由 [`pdf::parse_pdf`] 取文本层与 200dpi 栅格；
//!   - 安卓端：没有 Word COM，也不能用 mupdf-sys 的 make 构建，docx 由本 crate
//!     的纯 Rust 解析器 [`docx`] 直接排版并栅格化；PDF 输入暂不支持。

pub mod bundle;
pub mod docx;
#[cfg(not(target_os = "android"))]
pub mod pdf;
#[cfg(not(target_os = "android"))]
pub mod word;

use std::path::Path;

use crate::model::ParsedDoc;
use crate::{Error, Result};

pub use bundle::ParsedBundle;

/// Word COM 能打开并另存为 PDF 的输入格式（桌面端）。
#[cfg(not(target_os = "android"))]
const WORD_INPUTS: &[&str] = &["docx", "doc", "rtf", "odt", "txt", "wps"];

#[cfg(not(target_os = "android"))]
const SUPPORTED_NOTE: &str = "只接受 docx / doc / rtf / odt / txt / wps / pdf";

#[cfg(target_os = "android")]
const SUPPORTED_NOTE: &str = "安卓端只接受 docx";

pub fn parse(input: &Path, work_dir: &Path) -> Result<ParsedDoc> {
    let extension = input
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match extension.as_str() {
        "pdf" => parse_pdf_input(input),
        "docx" => parse_docx_input(input, work_dir),
        #[cfg(not(target_os = "android"))]
        other if WORD_INPUTS.contains(&other) => parse_word_input(input, work_dir, other),
        other => Err(Error::Parse(format!(
            "不支持的输入格式 .{other}（{SUPPORTED_NOTE}）"
        ))),
    }
}

#[cfg(not(target_os = "android"))]
fn parse_pdf_input(input: &Path) -> Result<ParsedDoc> {
    pdf::parse_pdf(input)
}

#[cfg(target_os = "android")]
fn parse_pdf_input(_input: &Path) -> Result<ParsedDoc> {
    Err(Error::Parse(
        "安卓端暂不支持 PDF 输入：请先用 Word 把文档另存为 docx 再导入".to_owned(),
    ))
}

#[cfg(not(target_os = "android"))]
fn parse_docx_input(input: &Path, work_dir: &Path) -> Result<ParsedDoc> {
    parse_word_input(input, work_dir, "docx")
}

#[cfg(target_os = "android")]
fn parse_docx_input(input: &Path, work_dir: &Path) -> Result<ParsedDoc> {
    docx::parse_docx(input, work_dir)
}

/// 桌面端：任意 Word 可打开的文档 → 复制到工作目录 → Word 另存 PDF → MuPDF 解析。
#[cfg(not(target_os = "android"))]
fn parse_word_input(input: &Path, work_dir: &Path, extension: &str) -> Result<ParsedDoc> {
    std::fs::create_dir_all(work_dir).map_err(|e| crate::error::io(work_dir, e))?;
    // 先把输入复制到工作目录再交给 Word：原文件常被 WPS/Word 打开占用，
    // 直接 Open 会卡在隐藏的「文件正在使用」对话框上；同时也不改动用户文件。
    // 扩展名必须保留：Word 按扩展名选转换器，.doc/.rtf/.txt 与 .docx 走不同分支。
    let local = work_dir.join(format!("input.{extension}"));
    std::fs::copy(input, &local).map_err(|e| crate::error::io(input, e))?;
    let out = work_dir.join("source.pdf");
    let outcome = word::to_pdf(&local, &out).and_then(|()| pdf::parse_pdf(&out));
    // 无论成败都清理临时副本：Word 已经退出，任务目录里不留输入文件
    if let Err(error) = std::fs::remove_file(&local) {
        if outcome.is_ok() {
            return Err(crate::error::io(&local, error));
        }
    }
    outcome
}

#[cfg(target_os = "android")]
fn parse_word_input(_input: &Path, _work_dir: &Path, extension: &str) -> Result<ParsedDoc> {
    Err(Error::Parse(format!(
        "安卓端只支持 docx：.{extension} 请先用 Word 另存为 .docx"
    )))
}

/// 解析并落盘成转换器的输入形态（PDF + 页面栅格 + 行位 JSON）。
pub fn parse_document(input: &Path, out_dir: &Path) -> Result<ParsedBundle> {
    ParsedBundle::parse(input, out_dir)
}
