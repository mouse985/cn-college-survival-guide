//! 解析器：输入文档 → 每页栅格 + 文本行。
//!
//! 两条实现路径，按目标平台分流，互不影响：
//!   - 桌面端：Word 能打开的文档（docx / doc / rtf / odt / txt / wps）走 Word COM
//!     导出 PDF，pdf 走 MuPDF，统一由 [`pdf::parse_pdf`] 取文本层与 200dpi 栅格；
//!     docx 的文字颜色另从原文 `w:color` 直读（见 [`docx::colors`]），
//!     采样只用于 PDF 输入；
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
///
/// 几何（行位、字号、基线）来自 PDF 文本层，与 Word 的真实版面一致；
/// 颜色则回到原文：docx 的 `w:color` 精确可靠，直接按阅读顺序对齐到
/// PDF 的每一行，采样只留给 PDF 输入与对不上的行。
#[cfg(not(target_os = "android"))]
fn parse_word_input(input: &Path, work_dir: &Path, extension: &str) -> Result<ParsedDoc> {
    std::fs::create_dir_all(work_dir).map_err(|e| crate::error::io(work_dir, e))?;
    // 先把输入复制到工作目录再交给 Word：原文件常被 WPS/Word 打开占用，
    // 直接 Open 会卡在隐藏的「文件正在使用」对话框上；同时也不改动用户文件。
    // 扩展名必须保留：Word 按扩展名选转换器，.doc/.rtf/.txt 与 .docx 走不同分支。
    let local = work_dir.join(format!("input.{extension}"));
    std::fs::copy(input, &local).map_err(|e| crate::error::io(input, e))?;
    let out = work_dir.join("source.pdf");
    let result = word::to_pdf(&local, &out).and_then(|()| pdf::parse_pdf(&out));
    let mut parsed = match result {
        Ok(parsed) => parsed,
        Err(error) => {
            let _ = std::fs::remove_file(&local);
            return Err(error);
        }
    };
    if extension == "docx" {
        let stream = docx::colors::stream(&local)?;
        apply_color_stream(&mut parsed, &stream);
    }
    std::fs::remove_file(&local).map_err(|e| crate::error::io(&local, e))?;
    Ok(parsed)
}

/// 把 docx 原文颜色流对齐到 PDF 文本行的每个字符。
///
/// 两个文档同一份内容、两种顺序表示：PDF 行按 MuPDF 的块序（即阅读顺序），
/// 颜色流按 document.xml 的文档顺序，因此用一个只前进的游标顺序匹配，
/// 不会回到早前出现过的重复短语。对齐失败的行（页眉页脚、自动页码、
/// 域字段）保留采样色——几何与正文颜色仍正确，只是那一行的颜色是猜的。
#[cfg(not(target_os = "android"))]
fn apply_color_stream(doc: &mut ParsedDoc, stream: &[(char, [u8; 3])]) {
    let stream: Vec<(char, [u8; 3])> = stream
        .iter()
        .filter(|(ch, _)| !ch.is_whitespace())
        .copied()
        .collect();
    let mut cursor = 0usize;
    for page in &mut doc.pages {
        for line in &mut page.lines {
            let text: Vec<char> = line
                .text
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect();
            if text.is_empty() {
                continue;
            }
            let Some((position, skip_head, body_len)) = locate(&stream, &text, cursor) else {
                continue;
            };
            for (index, ch) in line.chars.iter_mut().enumerate() {
                let offset = index as i64 - skip_head as i64;
                if offset >= 0 && (offset as usize) < body_len {
                    ch.color = stream[position + offset as usize].1;
                }
            }
            line.color = line.chars.first().map(|ch| ch.color).unwrap_or(line.color);
            cursor = position + body_len;
        }
    }
}

/// 在颜色流里定位一行文字，返回 (命中位置, 裁掉的行首字符数, 匹配长度)。
///
/// 自动编号、页眉装饰会让 PDF 行首/行尾多出颜色流里没有的字符；
/// 首尾各允许裁掉最多 4 个字再匹配，裁掉的部分保留采样色。
#[cfg(not(target_os = "android"))]
fn locate(
    stream: &[(char, [u8; 3])],
    text: &[char],
    from: usize,
) -> Option<(usize, usize, usize)> {
    for skip_head in 0..=4usize {
        if skip_head >= text.len() {
            break;
        }
        let body = &text[skip_head..];
        for skip_tail in 0..=4usize {
            if skip_head + skip_tail >= text.len() {
                break;
            }
            let body = &body[..body.len() - skip_tail];
            if let Some(position) = find_from(stream, body, from) {
                return Some((position, skip_head, body.len()));
            }
        }
    }
    None
}

#[cfg(not(target_os = "android"))]
fn find_from(
    stream: &[(char, [u8; 3])],
    body: &[char],
    from: usize,
) -> Option<usize> {
    if body.is_empty() || stream.len() < body.len() {
        return None;
    }
    let last = stream.len() - body.len();
    for position in from.min(last + 1)..=last {
        if stream[position..position + body.len()]
            .iter()
            .map(|(ch, _)| *ch)
            .eq(body.iter().copied())
        {
            return Some(position);
        }
    }
    None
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
