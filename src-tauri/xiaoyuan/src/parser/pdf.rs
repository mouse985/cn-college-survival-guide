//! PDF → 解析结果：每页 200dpi 栅格 + 文本行（内容 / bbox / 字号）。
//!
//! 行位只来自文本层（MuPDF structured text 的字符 quad 与基线），不看横线、
//! 表格框或网格——转换器的「手写/保留」判定和落笔坐标都基于它。

use std::collections::HashMap;
use std::path::Path;

use mupdf::text_page::TextBlockType;
use mupdf::{Colorspace, Document, Matrix, TextPageFlags};
use image::RgbImage;

use crate::model::{
    to_pen_ink, CharBox, ParsedDoc, ParsedPage, RectPt, TextLine, DPI, INK_BLACK, SCALE,
};
use crate::{Error, Result};

fn pdf_error(error: mupdf::Error) -> Error {
    Error::Pdf(error.to_string())
}

pub fn parse_pdf(path: &Path) -> Result<ParsedDoc> {
    let document = Document::open(&path.to_string_lossy().to_string()).map_err(pdf_error)?;
    let scale = (DPI / 72.0) as f32;
    let matrix = Matrix::new_scale(scale, scale);
    let colorspace = Colorspace::device_rgb();

    let mut pages = Vec::new();
    for (index, page) in document.pages().map_err(pdf_error)?.enumerate() {
        let page = page.map_err(pdf_error)?;
        let bounds = page.bounds().map_err(pdf_error)?;
        let pixmap = page
            .to_pixmap(&matrix, &colorspace, false, false)
            .map_err(pdf_error)?;
        let raster = pixmap_to_rgb(&pixmap)?;

        let text_page = page
            .to_text_page(TextPageFlags::empty())
            .map_err(pdf_error)?;
        let lines = extract_lines(&text_page, &raster);

        if lines.is_empty() && index == 0 {
            return Err(Error::Parse(format!(
                "{} 的文本层为空：扫描件无法取行位",
                path.display()
            )));
        }
        pages.push(ParsedPage {
            width_pt: bounds.width(),
            height_pt: bounds.height(),
            raster,
            lines,
        });
    }

    if pages.is_empty() {
        return Err(Error::Parse(format!("{} 没有页面", path.display())));
    }
    Ok(ParsedDoc {
        pdf_path: path.to_path_buf(),
        pages,
    })
}

fn pixmap_to_rgb(pixmap: &mupdf::Pixmap) -> Result<RgbImage> {
    let width = pixmap.width() as usize;
    let height = pixmap.height() as usize;
    let components = pixmap.n() as usize;
    let stride = pixmap.stride() as usize;
    if components < 3 {
        return Err(Error::Pdf(format!(
            "渲染结果不是 RGB（{components} 通道）"
        )));
    }
    let samples = pixmap.samples();
    let mut buffer = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        let row = &samples[y * stride..y * stride + width * components];
        for x in 0..width {
            let base = x * components;
            buffer.extend_from_slice(&row[base..base + 3]);
        }
    }
    RgbImage::from_raw(width as u32, height as u32, buffer)
        .ok_or_else(|| Error::Pdf("栅格尺寸不一致".to_owned()))
}

fn extract_lines(text_page: &mupdf::TextPage, raster: &RgbImage) -> Vec<TextLine> {
    let mut lines = Vec::new();
    for block in text_page.blocks() {
        if block.r#type() != TextBlockType::Text {
            continue;
        }
        for line in block.lines() {
            let mut chars: Vec<(char, f32, mupdf::Quad, f32)> = Vec::new();
            for item in line.chars() {
                let Some(ch) = item.char() else { continue };
                chars.push((ch, item.size(), item.quad(), item.origin().y));
            }
            let visible: Vec<usize> = chars
                .iter()
                .enumerate()
                .filter(|(_, (ch, _, _, _))| !ch.is_whitespace())
                .map(|(index, _)| index)
                .collect();
            if visible.is_empty() {
                continue;
            }
            let first = visible[0];
            let last = *visible.last().unwrap();
            let text: String = chars[first..=last].iter().map(|(ch, _, _, _)| *ch).collect();
            let size = chars[first..=last]
                .iter()
                .map(|(_, size, _, _)| *size)
                .fold(0.0f32, f32::max);

            let mut x0 = f32::INFINITY;
            let mut x1 = f32::NEG_INFINITY;
            for index in &visible {
                let quad = chars[*index].2.clone();
                for point in [quad.ul, quad.ur, quad.ll, quad.lr] {
                    x0 = x0.min(point.x);
                    x1 = x1.max(point.x);
                }
            }

            let mut char_boxes = Vec::with_capacity(visible.len());
            for index in &visible {
                let (ch, size, quad, baseline) = &chars[*index];
                let qx0 = quad.ul.x.min(quad.ur.x).min(quad.ll.x).min(quad.lr.x);
                let qy0 = quad.ul.y.min(quad.ur.y).min(quad.ll.y).min(quad.lr.y);
                let qx1 = quad.ul.x.max(quad.ur.x).max(quad.ll.x).max(quad.lr.x);
                let qy1 = quad.ul.y.max(quad.ur.y).max(quad.ll.y).max(quad.lr.y);
                let box_quad = RectPt { x0: qx0, y0: qy0, x1: qx1, y1: qy1 };
                char_boxes.push(CharBox {
                    ch: *ch,
                    quad: box_quad,
                    size: *size,
                    baseline: *baseline,
                    color: ink_color(raster, box_quad),
                });
            }
            let ink = line_ink(&char_boxes);

            let bounds = line.bounds();
            lines.push(TextLine {
                text,
                bbox: RectPt {
                    x0,
                    y0: bounds.y0,
                    x1,
                    y1: bounds.y1,
                },
                size,
                chars: char_boxes,
                irregular: false,
                color: ink,
            });        }
    }
    lines
}

/// 从 200dpi 栅格里估一个字的墨色。
///
/// 文本层本身不带颜色（MuPDF 的字符结构只有几何），所以从同一位置的栅格采样：
/// 取字框内最暗的一小撮像素求均值。抗锯齿边缘会混进纸色，只取最暗的 1/10
/// 可以把混色压到最低。采样结果最后过 [`to_pen_ink`] 规范化——采样只能可靠
/// 回答「色相」，明度/饱和度被纸色稀释，交给钢笔规范兜住。
fn ink_color(raster: &RgbImage, quad: RectPt) -> [u8; 3] {
    let x0 = ((quad.x0 as f64 * SCALE).round().max(0.0) as u32).min(raster.width());
    let y0 = ((quad.y0 as f64 * SCALE).round().max(0.0) as u32).min(raster.height());
    let x1 = ((quad.x1 as f64 * SCALE).round().max(0.0) as u32).min(raster.width());
    let y1 = ((quad.y1 as f64 * SCALE).round().max(0.0) as u32).min(raster.height());
    if x1 <= x0 || y1 <= y0 {
        return INK_BLACK;
    }

    let mut pixels: Vec<(u32, [u8; 3])> = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize);
    for y in y0..y1 {
        for x in x0..x1 {
            let pixel = raster.get_pixel(x, y).0;
            pixels.push((pixel_luminance(pixel), pixel));
        }
    }
    if pixels.len() < 4 {
        return INK_BLACK;
    }
    pixels.sort_unstable_by_key(|(luminance, _)| *luminance);

    // 深色底稿（黑底白字、反相扫描）不按颜色处理：手写稿是白纸，
    // 这类页面整篇都会失真，如实退回黑色，而不是把纸色当墨色。
    if pixels[pixels.len() / 2].0 < 96 {
        return INK_BLACK;
    }

    let take = (pixels.len() / 10).max(1);
    let mut sum = [0u32; 3];
    for (_, pixel) in pixels.iter().take(take) {
        sum[0] += pixel[0] as u32;
        sum[1] += pixel[1] as u32;
        sum[2] += pixel[2] as u32;
    }
    let count = take as u32;
    let sampled = [
        (sum[0] / count) as u8,
        (sum[1] / count) as u8,
        (sum[2] / count) as u8,
    ];

    // 最暗的像素和最亮的像素几乎一样亮 = 框里没有墨，宁可黑色也不画彩色空白
    let paper = pixels[pixels.len() - 1].0;
    if paper.saturating_sub(pixel_luminance(sampled)) < 10 {
        return INK_BLACK;
    }
    to_pen_ink(sampled)
}

/// 一行的墨色：取各行字规范化后颜色的众数（量化到 16 级再计数，
/// 避免采样的微小波动把同一支笔拆成多种颜色）。
fn line_ink(chars: &[CharBox]) -> [u8; 3] {
    let mut buckets: HashMap<[u8; 3], usize> = HashMap::new();
    let mut fallback = INK_BLACK;
    let mut best = 0usize;
    for ch in chars {
        let key = [ch.color[0] & !0x0F, ch.color[1] & !0x0F, ch.color[2] & !0x0F];
        let count = buckets.entry(key).or_insert(0);
        *count += 1;
        if *count > best {
            best = *count;
            fallback = ch.color;
        }
    }
    fallback
}

fn pixel_luminance(pixel: [u8; 3]) -> u32 {
    pixel[0] as u32 * 299 + pixel[1] as u32 * 587 + pixel[2] as u32 * 114
}
