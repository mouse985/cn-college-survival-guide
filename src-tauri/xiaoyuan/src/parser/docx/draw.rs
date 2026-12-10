//! 绘制指令 → 200dpi 页面栅格。
//!
//! 栅格是转换器的「原稿」：保留区直接保留这些像素，公式横线也在这里被检测。
//! 因此文字必须真的画进位图，不能只留几何。

use image::{Rgb, RgbImage};

use super::font::Font;
use super::layout::{Op, PlacedPage};
use super::package::Package;
use crate::model::{RectPt, SCALE};
use crate::{Error, Result};

pub fn rasterize(page: &PlacedPage, font: &Font, package: &mut Package) -> Result<RgbImage> {
    let width = (page.width_pt as f64 * SCALE).round().max(1.0) as u32;
    let height = (page.height_pt as f64 * SCALE).round().max(1.0) as u32;
    let mut canvas = RgbImage::from_pixel(width, height, Rgb([255, 255, 255]));

    for op in &page.ops {
        match op {
            Op::Rect { rect, color } => fill_rect(&mut canvas, *rect, *color),
            Op::Glyph {
                ch,
                x,
                baseline,
                size,
                color,
                bold,
            } => {
                draw_glyph(
                    &mut canvas,
                    font,
                    *ch,
                    *x,
                    *baseline,
                    *size,
                    *color,
                    *bold,
                );
            }
            Op::Image { rid, rect } => {
                let bytes = package.read_media(rid)?;
                draw_image(&mut canvas, &bytes, *rect)?;
            }
        }
    }
    Ok(canvas)
}

fn fill_rect(canvas: &mut RgbImage, rect: RectPt, color: [u8; 3]) {
    let (x0, y0, x1, y1) = px_bounds(canvas, rect);
    for y in y0..y1 {
        for x in x0..x1 {
            canvas.put_pixel(x, y, Rgb(color));
        }
    }
}

fn px_bounds(canvas: &RgbImage, rect: RectPt) -> (u32, u32, u32, u32) {
    let x0 = (rect.x0 as f64 * SCALE).floor().max(0.0) as u32;
    let y0 = (rect.y0 as f64 * SCALE).floor().max(0.0) as u32;
    let x1 = (rect.x1 as f64 * SCALE).ceil().max(0.0) as u32;
    let y1 = (rect.y1 as f64 * SCALE).ceil().max(0.0) as u32;
    (
        x0.min(canvas.width()),
        y0.min(canvas.height()),
        x1.min(canvas.width()),
        y1.min(canvas.height()),
    )
}

fn draw_glyph(
    canvas: &mut RgbImage,
    font: &Font,
    ch: char,
    x_pt: f32,
    baseline_pt: f32,
    size_pt: f32,
    color: [u8; 3],
    bold: bool,
) {
    let size_px = size_pt * SCALE as f32;
    let Some(mask) = font.mask(ch, size_px) else {
        return;
    };
    let origin_x = x_pt as f64 * SCALE + mask.left as f64;
    let origin_y = baseline_pt as f64 * SCALE + mask.top as f64;

    composite_mask(canvas, &mask.alpha, mask.width, mask.height, origin_x, origin_y, color);
    if bold {
        // 加粗：同一位图再向右偏移约 0.6px 叠一次，模拟笔画变粗。
        composite_mask(
            canvas,
            &mask.alpha,
            mask.width,
            mask.height,
            origin_x + 0.6,
            origin_y,
            color,
        );
    }
}

fn composite_mask(
    canvas: &mut RgbImage,
    alpha: &[u8],
    width: u32,
    height: u32,
    origin_x: f64,
    origin_y: f64,
    color: [u8; 3],
) {
    let base_x = origin_x.round() as i64;
    let base_y = origin_y.round() as i64;
    for row in 0..height {
        let y = base_y + row as i64;
        if y < 0 || y >= canvas.height() as i64 {
            continue;
        }
        for col in 0..width {
            let x = base_x + col as i64;
            if x < 0 || x >= canvas.width() as i64 {
                continue;
            }
            let coverage = alpha[(row * width + col) as usize] as u32;
            if coverage == 0 {
                continue;
            }
            let pixel = canvas.get_pixel_mut(x as u32, y as u32);
            let inv = 255 - coverage;
            for channel in 0..3 {
                let value = (pixel[channel] as u32 * inv + color[channel] as u32 * coverage) / 255;
                pixel[channel] = value as u8;
            }
        }
    }
}

fn draw_image(canvas: &mut RgbImage, bytes: &[u8], rect: RectPt) -> Result<()> {
    let decoded = image::load_from_memory(bytes)
        .map_err(|e| Error::Parse(format!("docx 图片解码失败: {e}")))?
        .to_rgba8();

    let (x0, y0, x1, y1) = px_bounds(canvas, rect);
    if x1 <= x0 || y1 <= y0 {
        return Ok(());
    }
    let target_width = (x1 - x0) as f32;
    let target_height = (y1 - y0) as f32;
    let scale_x = target_width / decoded.width() as f32;
    let scale_y = target_height / decoded.height() as f32;

    for y in y0..y1 {
        let source_y = ((y - y0) as f32 / scale_y) as u32;
        let source_y = source_y.min(decoded.height().saturating_sub(1));
        for x in x0..x1 {
            let source_x = ((x - x0) as f32 / scale_x) as u32;
            let source_x = source_x.min(decoded.width().saturating_sub(1));
            let source = decoded.get_pixel(source_x, source_y);
            let alpha = source[3] as u32;
            if alpha == 0 {
                continue;
            }
            let pixel = canvas.get_pixel_mut(x, y);
            let inv = 255 - alpha;
            for channel in 0..3 {
                let value = (pixel[channel] as u32 * inv + source[channel] as u32 * alpha) / 255;
                pixel[channel] = value as u8;
            }
        }
    }
    Ok(())
}
