//! 解析结果、选区表、转换统计这些跨模块的数据结构。
//!
//! 坐标系约定：解析器给出的 bbox / 字号都是 PDF 点（pt，左上角原点、y 向下），
//! 与 MuPDF 的页面坐标一致；栅格按 200dpi（`SCALE`）换算成像素。

use std::path::PathBuf;

use image::RgbImage;
use serde::{Deserialize, Serialize};

pub const DPI: f64 = 200.0;
pub const SCALE: f64 = DPI / 72.0;     // pt → 像素
pub const OVERLAP: f64 = 0.5;          // 行 bbox 被选区覆盖多少算「在框内」

/// 兜底墨色：解析不到原文文字颜色时统一用黑色。
pub const INK_BLACK: [u8; 3] = [0, 0, 0];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectPt {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl RectPt {
    pub fn width(&self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    pub fn height(&self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    pub fn area(&self) -> f32 {
        self.width() * self.height()
    }

    pub fn intersection(&self, other: &RectPt) -> RectPt {
        RectPt {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }

    pub fn union(&self, other: &RectPt) -> RectPt {
        RectPt {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }
}

/// 一个可见字符在 PDF 里的原始几何。数学排版靠它恢复上下标：
/// 上标不是另一个字符，而是「更小的字号 + 更高的基线」。
#[derive(Clone, Copy, Debug)]
pub struct CharBox {
    pub ch: char,
    pub quad: RectPt,
    pub size: f32,
    /// 基线 y（PDF 点，左上角原点、y 向下）
    pub baseline: f32,
    /// 原文该字的墨色（RGB）。PDF 从栅格采样，docx 直接读 w:color；
    /// 取不到时是 [`INK_BLACK`]。
    pub color: [u8; 3],
}

/// 一行文字：内容、原始 bbox（pt）、字号（pt）。bbox 只覆盖第一个可见字到
/// 最后一个可见字，行首/行尾的对齐空格不计入——落笔要从可见字开始。
#[derive(Clone, Debug)]
pub struct TextLine {
    pub text: String,
    pub bbox: RectPt,
    pub size: f32,
    /// 可见字符的原始几何；普通行落笔仍用 text/bbox，公式排版用这里。
    pub chars: Vec<CharBox>,
    /// 显式标记「不能按整行重排」：含行内公式的行即使字号/基线一致，
    /// 也必须按 chars 的逐字几何落笔，否则会和源栅格里的分数线/根号横梁错位。
    /// PDF 文本层恒为 false，行为与以前完全一致。
    pub irregular: bool,
    /// 整行落笔用的墨色：取行内第一个可见字的颜色；逐字落笔时改用 CharBox 自己的色。
    pub color: [u8; 3],
}

#[derive(Clone, Debug)]
pub struct ParsedPage {
    pub width_pt: f32,
    pub height_pt: f32,
    /// 200dpi 原始页面栅格（含文字），保留区即从这里贴回/不擦除。
    pub raster: RgbImage,
    pub lines: Vec<TextLine>,
}

#[derive(Clone, Debug)]
pub struct ParsedDoc {
    pub pdf_path: PathBuf,
    pub pages: Vec<ParsedPage>,
}

/// 一页的选区（PDF 点，左上角原点）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PageRects {
    pub page: usize,
    pub rects: Vec<[f32; 4]>,
}

/// 人工框选表：正向表与逆向表互斥；禁区表独立，可与任一表同时存在。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SelectionTables {
    #[serde(default)]
    pub positive: Vec<PageRects>,
    #[serde(default)]
    pub negative: Vec<PageRects>,
    /// 错别字禁区：框内不插入脏字涂改（不影响手写/保留的判定）。
    #[serde(default)]
    pub exclude: Vec<PageRects>,
}

impl SelectionTables {
    pub fn rect_count(&self) -> usize {
        self.positive.iter().chain(self.negative.iter())
            .map(|p| p.rects.len())
            .sum()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 框内手写、框外保留；两表全空时退化为整篇手写。
    Positive,
    /// 框内保留、框外手写。
    Negative,
}

/// 两表不能同时有框；都为空时按「正选全文」处理。
pub fn resolve_mode(tables: &SelectionTables) -> crate::Result<(Mode, bool)> {
    let positive = tables.positive.iter().any(|p| !p.rects.is_empty());
    let negative = tables.negative.iter().any(|p| !p.rects.is_empty());
    match (positive, negative) {
        (true, true) => Err(crate::Error::Convert(
            "正向表和逆向表不能同时输入".to_owned(),
        )),
        (true, false) => Ok((Mode::Positive, false)),
        (false, true) => Ok((Mode::Negative, false)),
        (false, false) => Ok((Mode::Positive, true)),   // 全文手写
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ConvertStats {
    pub pages: usize,
    pub handwritten_lines: usize,
    pub kept_lines: usize,
    pub full_document: bool,
    /// 无骨架/无匹配笔画而留白的字数（去重）
    pub missing_chars: usize,
    /// 实际叠加的涂改次数（涂改关闭时为 0）
    pub noise_marks: u32,
}

/// bbox 被选区覆盖的面积比（多框按并集近似，上限 1）。
pub fn overlap_ratio_rect(bbox: RectPt, rects: &[RectPt]) -> f64 {
    let area = bbox.area() as f64;
    if area <= 0.0 || rects.is_empty() {
        return 0.0;
    }
    let mut covered = 0.0f64;
    for rect in rects {
        let hit = bbox.intersection(rect);
        covered += hit.area() as f64;
    }
    (covered / area).min(1.0)
}

/// 行 bbox 被选区覆盖的面积比。
pub fn overlap_ratio(line: &TextLine, rects: &[RectPt]) -> f64 {
    overlap_ratio_rect(line.bbox, rects)
}
