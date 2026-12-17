//! 纯 Rust 的 docx 解析：安卓端没有 Word COM，也不能构建 mupdf-sys。
//!
//! 流程：
//!   zip 解包 → document.xml → 中间表示 → 块级排版 → 200dpi 栅格
//! 产物形态与 [`super::pdf::parse_pdf`] 完全一致（每页栅格 + TextLine/CharBox），
//! 转换器不需要区分输入来源。

pub mod ast;
pub mod colors;
pub mod draw;
pub mod font;
pub mod layout;
pub mod math;
pub mod package;
pub mod read;
pub mod xml;

use std::path::Path;

use crate::converter::output::{write_pdf, OutPage};
use crate::model::{ParsedDoc, ParsedPage};
use crate::Result;

pub fn parse_docx(input: &Path, work_dir: &Path) -> Result<ParsedDoc> {
    let mut package = package::Package::open(input)?;
    let document_xml = package.read_string("word/document.xml")?;
    let root = xml::parse(&document_xml)?;
    let document = read::read_document(&root)?;

    let font = font::Font::load()?;
    let pages = layout::layout(&document, &font);

    let mut parsed_pages = Vec::with_capacity(pages.len());
    for page in &pages {
        let raster = draw::rasterize(page, &font, &mut package)?;
        parsed_pages.push(ParsedPage {
            width_pt: page.width_pt,
            height_pt: page.height_pt,
            raster,
            lines: page.lines.clone(),
        });
    }

    // bundle 要求目录里有 source.pdf；这里把栅格页写回去，保持与桌面端同一套产物。
    // 该文件只用于 bundle 自洽与预览，转换器实际吃的是内存里的栅格与行位。
    std::fs::create_dir_all(work_dir).map_err(|e| crate::error::io(work_dir, e))?;
    let pdf_path = work_dir.join("source.pdf");
    {
        let out: Vec<OutPage<'_>> = parsed_pages
            .iter()
            .map(|page| OutPage {
                width_pt: page.width_pt,
                height_pt: page.height_pt,
                image: &page.raster,
            })
            .collect();
        write_pdf(&out, &pdf_path)?;
    }

    Ok(ParsedDoc {
        pdf_path,
        pages: parsed_pages,
    })
}
