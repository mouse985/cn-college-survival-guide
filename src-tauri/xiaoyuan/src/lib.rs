//! 青签「校园」模块：解析器 + 转换器。
//!
//! 解析器：docx → PDF（Word COM），再从 PDF 文本层取每行的字符、bbox、字号，
//!         同时把每页栅格化成 200dpi 位图，作为转换器的输入。
//! 转换器：解析结果 + 正/反选表 → 手写稿 PDF。
//!         两表互斥；都为空时按「正选全文」处理（全文手写）。

pub mod converter;
pub mod error;
pub mod model;
pub mod parser;

pub use error::{Error, Result};

pub fn crate_name() -> &'static str {
    "xiaoyuan"
}
