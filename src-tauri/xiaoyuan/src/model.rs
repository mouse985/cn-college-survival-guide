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

/// 把栅格采样出的文字颜色规范化成「钢笔墨水色」。
///
/// 采样只能可靠回答「色相」：抗锯齿把黑字冲成灰（最暗像素也有 150 左右）、
/// 把彩字冲淡（红字采成粉红），明度与饱和度全被纸色稀释。因此低饱和
/// （灰阶）一律归纯黑；彩色保色相、饱和度 ≥0.75、明度压进 0.35~0.68。
/// 只服务 PDF 输入与 docx 对不齐行的兜底采样；docx 主路径直读 w:color
/// 原色，不过这里。
pub fn to_pen_ink(rgb: [u8; 3]) -> [u8; 3] {
    let max = rgb.iter().max().copied().unwrap_or(0) as f32;
    let min = rgb.iter().min().copied().unwrap_or(0) as f32;
    if max <= 0.0 {
        return INK_BLACK;
    }
    let value = max / 255.0;
    let saturation = (max - min) / max;
    // 灰阶（含被抗锯齿冲淡的黑字、灰字、深浅墨）统一归黑：色相无意义
    if saturation < 0.22 {
        return INK_BLACK;
    }

    let delta = max - min;
    let hue = if (max - rgb[0] as f32).abs() < f32::EPSILON {
        ((rgb[1] as f32 - rgb[2] as f32) / delta).rem_euclid(6.0)
    } else if (max - rgb[1] as f32).abs() < f32::EPSILON {
        (rgb[2] as f32 - rgb[0] as f32) / delta + 2.0
    } else {
        (rgb[0] as f32 - rgb[1] as f32) / delta + 4.0
    };

    let (r, g, b) = hsv_to_rgb(hue * 60.0 / 360.0, saturation.max(0.75), value.clamp(0.35, 0.68));
    [r, g, b]
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let sextant = (h * 6.0).floor() as i32;
    let fraction = h * 6.0 - sextant as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - fraction * s);
    let t = v * (1.0 - (1.0 - fraction) * s);
    let (r, g, b) = match sextant.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    (
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    )
}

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
