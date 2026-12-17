//! docx 原始颜色流：按文档顺序抽取每个字符的 `w:color`。
//!
//! 桌面端 docx → Word 转 PDF 后，几何来自 PDF 文本层（版面与真实打印一致），
//! 但 PDF 文本层不带颜色。颜色必须回到原文：docx 的每个 run 都带
//! `w:rPr/w:color`（未写即 auto = 黑色），这里把 document.xml 按阅读顺序
//! 拍平成「字符 → 颜色」的流，供 [`super::super::parse_word_input`]
//! 对齐到 PDF 的每一行。表格、嵌套段落都按文档顺序递归，w:tab / w:br
//! 不产生字符（对齐时空白本来就被跳过）。

use std::path::Path;

use super::package::Package;
use super::read::parse_hex_color;
use super::xml::{self, XNode};
use crate::Result;

pub fn stream(input: &Path) -> Result<Vec<(char, [u8; 3])>> {
    let mut package = Package::open(input)?;
    let document_xml = package.read_string("word/document.xml")?;
    let root = xml::parse(&document_xml)?;

    let mut out = Vec::new();
    walk(&root, [0, 0, 0], &mut out);
    Ok(out)
}

fn walk(node: &XNode, color: [u8; 3], out: &mut Vec<(char, [u8; 3])>) {
    // run 自带的 rPr 决定它的文字颜色；没有 w:color 沿用外层（auto = 黑）
    if node.name == "w:r" {
        let run_color = node
            .child("w:rPr")
            .and_then(|props| props.child("w:color"))
            .and_then(|value| value.attr("w:val"))
            .and_then(parse_hex_color)
            .unwrap_or(color);
        for child in &node.children {
            walk(child, run_color, out);
        }
        return;
    }
    if node.name == "w:t" {
        out.extend(node.text.chars().map(|ch| (ch, color)));
        return;
    }
    for child in &node.children {
        walk(child, color, out);
    }
}
