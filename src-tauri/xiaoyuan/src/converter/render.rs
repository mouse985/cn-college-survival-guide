//! 逐行落笔：判定手写/保留，手写行先擦掉原字再按 bbox 写字，保留行动都不动。
//! 涂改在落笔时插入：选中一个字时，先写一个「同字的脏字」（已带涂改痕迹），
//! 再写正确的字，形成“写错了、划掉、改成正确的”效果。

use std::collections::{HashMap, HashSet};

use image::{GrayImage, Rgb, RgbImage};

use crate::converter::glyph::{Glyph, GlyphStore};
use crate::converter::math::{self, MathBlock, MathItem};
use crate::converter::noise::{DirtStore, NoiseParams};
use crate::converter::vectors;
use crate::model::{
    overlap_ratio, overlap_ratio_rect, resolve_mode, CharBox, ConvertStats, Mode, PageRects,
    ParsedDoc, ParsedPage, RectPt, SelectionTables, TextLine, OVERLAP, SCALE,
};
use crate::Result;

const DESCEND: f64 = 0.12;      // 基线在行 bbox 底部往上收（CJK 下缘留白）
const CJK_ADV: f64 = 1.05;      // 汉字步进（em）
const ASCII_ADV: f64 = 0.55;    // 数字/字母步进：学号 10 位 ≈ 0.55em
const SPACE_ADV: f64 = 0.5;     // 空格推进量（em）
const SEED: u64 = 20251126;     // 与 Python 实验同种子，抖动序列可复现

pub struct RenderedPage {
    pub width_pt: f32,
    pub height_pt: f32,
    pub image: RgbImage,
}

pub fn render_document(
    parsed: &ParsedDoc,
    tables: &SelectionTables,
    glyphs: &mut GlyphStore,
    noise: &NoiseParams,
    dirt: &mut DirtStore,
) -> Result<(Vec<RenderedPage>, ConvertStats)> {
    let (mode, full_document) = resolve_mode(tables)?;
    let mut rng = Rng::new(SEED);
    let mut stats = ConvertStats {
        pages: parsed.pages.len(),
        full_document,
        ..Default::default()
    };

    // 公式碎片按“区域原地处理”：不重排，只把相邻碎片行合并成一组，
    // 整组擦除后按源 quad/基线逐字落笔，并把组内检测到的横线重画成手写横线。
    let formula_groups: Vec<Vec<Vec<usize>>> =
        parsed.pages.iter().map(group_formula_lines).collect();

    // 涂改规划：只挑「会被手写」且「脏字库里有同字」的字符，整篇一次性抽好。
    // 这样落笔阶段不再反复判断，插入位置也固定可复现。
    let (mark_plan, total_marks) = if noise.active() {
        if dirt.is_empty() {
            return Err(crate::Error::Convert(
                "涂改频率大于 0，但涂改字库为空：先运行 python build_dirt_library.py 生成 dirt/，或把涂改频率调为 0"
                    .into(),
            ));
        }
        let plan = plan_marks(
            parsed,
            &formula_groups,
            tables,
            mode,
            full_document,
            glyphs,
            dirt,
            noise.frequency,
            &mut rng,
        )?;
        let total: usize = plan.values().map(|slots| slots.len()).sum();
        (plan, total)
    } else {
        (HashMap::new(), 0)
    };

    // 缺字不中断整篇：渲染时把缺字区域用纸色盖掉，宁可留白也不露出原稿。
    // 缺失数量由 GlyphStore 统计，最后写进 stats.missing_chars。

    let mut rendered = Vec::with_capacity(parsed.pages.len());

    for (index, page) in parsed.pages.iter().enumerate() {
        let mut canvas = page.raster.clone();
        let rects = rects_for(tables, mode, index + 1);
        let mut handled: HashSet<usize> = HashSet::new();

        // 公式组整组判定、整组擦除，但字符仍按源位置落笔，不做结构重排。
        for group in &formula_groups[index] {
            let mut bbox = page.lines[group[0]].bbox;
            for &line_index in &group[1..] {
                bbox = bbox.union(&page.lines[line_index].bbox);
            }
            let handwrite = if full_document {
                true
            } else {
                let ratio = overlap_ratio_rect(bbox, &rects);
                match mode {
                    Mode::Positive => ratio >= OVERLAP,
                    Mode::Negative => ratio < OVERLAP,
                }
            };
            if handwrite {
                draw_formula_group(
                    &mut canvas,
                    &page.raster,
                    page,
                    group,
                    glyphs,
                    &mut rng,
                    noise,
                )?;
                stats.handwritten_lines += group.len();
            } else {
                stats.kept_lines += group.len();
            }
            for &line_index in group {
                handled.insert(line_index);
            }
        }

        for (line_index, line) in page.lines.iter().enumerate() {
            if handled.contains(&line_index) {
                continue;
            }
            let handwrite = if full_document {
                true
            } else {
                let ratio = overlap_ratio(line, &rects);
                match mode {
                    Mode::Positive => ratio >= OVERLAP,
                    Mode::Negative => ratio < OVERLAP,
                }
            };
            if !handwrite {
                stats.kept_lines += 1;
                continue;
            }
            // 整行空白：不擦不画，按保留处理
            if line.text.trim().is_empty() {
                stats.kept_lines += 1;
                continue;
            }
            // 含上下标或大运算符的行按原稿逐字几何落笔：
            // 大运算符的墨迹能到 2.5em，MuPDF 的字框只有 1em，不能整行重排。
            if is_irregular_line(line) {
                draw_line_by_chars(&mut canvas, line, glyphs, &mut rng, noise)?;
            } else {
                erase_line(&mut canvas, line);
                let marked = mark_plan.get(&(index, line_index)).map(|slots| slots.as_slice());
                draw_line(&mut canvas, line, glyphs, &mut rng, noise, marked, dirt)?;
            }
            stats.handwritten_lines += 1;        }

        rendered.push(RenderedPage {
            width_pt: page.width_pt,
            height_pt: page.height_pt,
            image: canvas,
        });
    }

    stats.noise_marks = total_marks as u32;
    stats.missing_chars = glyphs.missing_count();
    Ok((rendered, stats))
}

/// 整篇挑出要插入脏字的位置：返回 (页, 行) → 字符序号列表。
fn plan_marks(
    parsed: &ParsedDoc,
    formula_groups: &[Vec<Vec<usize>>],
    tables: &SelectionTables,
    mode: Mode,
    full_document: bool,
    glyphs: &mut GlyphStore,
    dirt: &DirtStore,
    frequency: u32,
    rng: &mut Rng,
) -> Result<HashMap<(usize, usize), Vec<usize>>> {
    let mut math_lines: HashSet<(usize, usize)> = HashSet::new();
    for (page_index, groups) in formula_groups.iter().enumerate() {
        for group in groups {
            for &line_index in group {
                math_lines.insert((page_index, line_index));
            }
        }
    }

    let mut candidates: Vec<(usize, usize, usize)> = Vec::new();
    for (page_index, page) in parsed.pages.iter().enumerate() {
        let rects = rects_for(tables, mode, page_index + 1);
        for (line_index, line) in page.lines.iter().enumerate() {
            if math_lines.contains(&(page_index, line_index)) {
                continue;
            }
            // 逐字几何落笔的行不插涂改：标记会按文本序号算，和逐字符位置对不上。
            if is_irregular_line(line) {
                continue;
            }
            if !is_handwritten(line, &rects, mode, full_document) {
                continue;
            }
            let text = line.text.trim();
            if text.is_empty() {
                continue;
            }
            for (char_index, ch) in text.chars().enumerate() {
                if ch.is_whitespace() || !dirt.contains(ch) {
                    continue;
                }
                // 向量符号是运行时算出来的，没有脏字/光栅字形，不参与涂改。
                if vectors::has(ch) {
                    continue;
                }
                // 顺手预热字形缓存，顺便排除渲染不出来的字
                let _ = glyphs.glyph(ch)?;
                if glyphs.is_missing(ch) {
                    continue;
                }
                candidates.push((page_index, line_index, char_index));
            }
        }
    }

    // 不放回随机抽样：swap_remove 保证每次取到的位置不同
    let take = (frequency as usize).min(candidates.len());
    let mut chosen = Vec::with_capacity(take);
    for _ in 0..take {
        let index = ((rng.unit() * candidates.len() as f64) as usize)
            .min(candidates.len() - 1);
        chosen.push(candidates.swap_remove(index));
    }

    let mut plan: HashMap<(usize, usize), Vec<usize>> = HashMap::new();
    for (page, line, char_index) in chosen {
        plan.entry((page, line)).or_default().push(char_index);
    }
    for slots in plan.values_mut() {
        slots.sort_unstable();
    }

    // 第二遍：按落笔后的真实位置过滤「错别字禁区」内的标记。
    // 位置要按插入脏字后的步进算，和 draw_line 的口径保持一致。
    for ((page_index, line_index), slots) in plan.iter_mut() {
        let exclude = rects_of(&tables.exclude, page_index + 1);
        if exclude.is_empty() {
            continue;
        }
        let line = &parsed.pages[*page_index].lines[*line_index];
        let text = line.text.trim();
        let mut units = 0.0;
        for (char_index, ch) in text.chars().enumerate() {
            units += advance(ch, 1.0);
            if slots.binary_search(&char_index).is_ok() {
                units += advance(ch, 1.0);
            }
        }
        let width_pt = line.bbox.width() as f64;
        let size_pt = line.size as f64;
        // 注意：禁区坐标是 PDF 点，这里也必须用点，不能混用像素
        let size = if units > 0.0 {
            size_pt.min(width_pt / units)
        } else {
            size_pt
        };
        let mut cursor = line.bbox.x0 as f64;
        let mut kept = Vec::with_capacity(slots.len());
        for (char_index, ch) in text.chars().enumerate() {
            let step = advance(ch, size);
            if slots.binary_search(&char_index).is_ok() {
                // 脏字占用「正确字」前面那一个格子
                let slot = RectPt {
                    x0: cursor as f32,
                    y0: line.bbox.y0,
                    x1: (cursor + step) as f32,
                    y1: line.bbox.y1,
                };
                let blocked = exclude.iter().any(|rect| {
                    let hit = slot.intersection(rect);
                    hit.x1 > hit.x0 && hit.y1 > hit.y0
                });
                if !blocked {
                    kept.push(char_index);
                    cursor += step;
                }
            }
            cursor += step;
        }
        *slots = kept;
    }
    plan.retain(|_, slots| !slots.is_empty());
    Ok(plan)
}

fn is_handwritten(
    line: &TextLine,
    rects: &[RectPt],
    mode: Mode,
    full_document: bool,
) -> bool {
    if full_document {
        return true;
    }
    let ratio = overlap_ratio(line, rects);
    match mode {
        Mode::Positive => ratio >= OVERLAP,
        Mode::Negative => ratio < OVERLAP,
    }
}

fn rects_for(tables: &SelectionTables, mode: Mode, page: usize) -> Vec<RectPt> {
    let source = match mode {
        Mode::Positive => &tables.positive,
        Mode::Negative => &tables.negative,
    };
    rects_of(source, page)
}

fn rects_of(entries: &[PageRects], page: usize) -> Vec<RectPt> {
    let mut rects = Vec::new();
    for entry in entries.iter().filter(|entry| entry.page == page) {
        for rect in &entry.rects {
            rects.push(RectPt {
                x0: rect[0].min(rect[2]),
                y0: rect[1].min(rect[3]),
                x1: rect[0].max(rect[2]),
                y1: rect[1].max(rect[3]),
            });
        }
    }
    rects
}

/// 行 bbox 的像素范围（左右各留 1px，夹在画布内）。
fn line_px_bounds(canvas: &RgbImage, line: &TextLine) -> (i64, i64, i64, i64) {
    rect_px_bounds(canvas, line.bbox)
}

fn rect_px_bounds(canvas: &RgbImage, rect: RectPt) -> (i64, i64, i64, i64) {
    let x0 = ((rect.x0 as f64 * SCALE).floor() as i64 - 1).max(0);
    let y0 = ((rect.y0 as f64 * SCALE).floor() as i64 - 1).max(0);
    let x1 = ((rect.x1 as f64 * SCALE).ceil() as i64 + 1).min(canvas.width() as i64);
    let y1 = ((rect.y1 as f64 * SCALE).ceil() as i64 + 1).min(canvas.height() as i64);
    (x0, y0, x1, y1)
}

/// 大运算符：墨迹高度通常远超字框，需要按原稿墨迹框缩放。
fn is_big_operator(ch: char) -> bool {
    vectors::is_big_operator(ch) || is_big_operator_char(ch)
}

/// 光栅字库仍保留的大运算符；向量符号由 vectors::is_big_operator 判断。
fn is_big_operator_char(ch: char) -> bool {
    matches!(ch, '∑' | 'Σ' | '∏')
}

/// 行里只要出现上下标或大运算符，就不能按整行纯文本重排。
fn is_irregular_line(line: &TextLine) -> bool {
    if line.chars.is_empty() {
        return false;
    }
    // docx 纯 Rust 排版时显式标记：含行内公式的行必须逐字落笔，
    // 否则整行重排会和源栅格里的分数线/根号横梁错位。
    if line.irregular {
        return true;
    }
    let size = line.size.max(1.0);
    let expected = line.bbox.y1 - 0.12 * size;
    line.chars.iter().any(|ch| {
        is_big_operator(ch.ch)
            || ch.size < size * 0.9
            || (ch.baseline - expected).abs() > 0.2 * size
    })
}

/// 在源栅格里量一个字符的真实墨迹框；窗口收到字框附近，避免吃到邻字。
fn ink_box_for(canvas: &RgbImage, ch: &CharBox) -> Option<RectPt> {
    let em = ch.size.max(1.0) as f64 * SCALE;
    let x0 = ((ch.quad.x0 as f64 * SCALE) - 0.28 * em).floor().max(0.0) as i64;
    let x1 = ((ch.quad.x1 as f64 * SCALE) + 0.28 * em)
        .ceil()
        .min(canvas.width() as f64 - 1.0) as i64;
    let y0 = ((ch.quad.y0 as f64 * SCALE) - 0.9 * em).floor().max(0.0) as i64;
    let y1 = ((ch.quad.y1 as f64 * SCALE) + 0.9 * em)
        .ceil()
        .min(canvas.height() as f64 - 1.0) as i64;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
    // 只认“长横段”的行：大运算符的上下横线够长，下面的下标 i 只有几像素，
    // 按长段过滤可以把 i 从运算符墨迹框里排除掉，避免重绘时把 i 盖住。
    let min_run = ((0.28 * em).round() as i64).max(6);
    for y in y0..=y1 {
        let mut run = 0i64;
        let mut best_run = 0i64;
        let mut row_min = i64::MAX;
        let mut row_max = i64::MIN;
        for x in x0..=x1 {
            let pixel = canvas.get_pixel(x as u32, y as u32);
            let luminance =
                pixel[0] as u32 * 299 + pixel[1] as u32 * 587 + pixel[2] as u32 * 114;
            if luminance < 150_000 {
                run += 1;
                best_run = best_run.max(run);
                row_min = row_min.min(x);
                row_max = row_max.max(x);
            } else {
                run = 0;
            }
        }
        if best_run >= min_run {
            min_x = min_x.min(row_min);
            max_x = max_x.max(row_max);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
    }
    if min_x > max_x || min_y > max_y {
        return None;
    }
    Some(RectPt {
        x0: min_x as f32 / SCALE as f32,
        y0: min_y as f32 / SCALE as f32,
        x1: (max_x + 1) as f32 / SCALE as f32,
        y1: (max_y + 1) as f32 / SCALE as f32,
    })
}

/// 字形 alpha 的墨迹上下行（位图坐标）。
fn glyph_ink_rows(glyph: &Glyph) -> Option<(u32, u32)> {
    let width = glyph.width as usize;
    let mut top = None;
    let mut bottom = 0;
    for y in 0..glyph.height as usize {
        let row = &glyph.alpha[y * width..(y + 1) * width];
        if row.iter().any(|&alpha| alpha > 16) {
            top.get_or_insert(y as u32);
            bottom = y as u32;
        }
    }
    top.map(|top| (top, bottom))
}

fn draw_line_by_chars(
    canvas: &mut RgbImage,
    line: &TextLine,
    glyphs: &mut GlyphStore,
    rng: &mut Rng,
    noise: &NoiseParams,
) -> Result<()> {
    // 先量：大运算符的擦除框和缩放框都来自原稿墨迹，不是字框。
    let mut rects: Vec<RectPt> = Vec::new();
    let mut operator_boxes: Vec<Option<RectPt>> = vec![None; line.chars.len()];
    for (index, ch) in line.chars.iter().enumerate() {
        if ch.ch.is_whitespace() {
            continue;
        }
        let mut rect = ch.quad;
        if is_big_operator(ch.ch) {
            if let Some(ink) = ink_box_for(canvas, ch) {
                rect = rect.union(&ink);
                operator_boxes[index] = Some(ink);
            }
        }
        rects.push(rect);
    }
    if rects.is_empty() {
        return Ok(());
    }
    let mut erase = rects[0];
    for rect in &rects[1..] {
        erase = erase.union(rect);
    }
    let pad = 0.08 * line.size;
    erase_rect(
        canvas,
        RectPt {
            x0: erase.x0 - pad,
            y0: erase.y0 - pad,
            x1: erase.x1 + pad,
            y1: erase.y1 + pad,
        },
    );

    // 再逐字按原稿几何落笔：字号、基线、字框都取 MuPDF 的逐字符数据。
    for (index, ch) in line.chars.iter().enumerate() {
        if ch.ch.is_whitespace() {
            continue;
        }
        if vectors::has(ch.ch) {
            if let Some(ink) = operator_boxes[index] {
                draw_vector_fitted(canvas, ch.ch, ink, rng, ch.color);
            } else {
                draw_vector_baseline(canvas, ch.ch, ch, rng, ch.color);
            }
            continue;
        }
        let glyph = glyphs.glyph(ch.ch)?;
        if glyphs.is_missing(ch.ch) {
            let rect = operator_boxes[index].unwrap_or(ch.quad);
            cover_rect(canvas, rect, ch.size);
            continue;
        }
        if let Some(ink) = operator_boxes[index] {
            draw_operator(canvas, &glyph, ch, ink, noise, rng, ch.color);
        } else {
            let size = ch.size.max(1.0) as f64 * SCALE;
            let slot = (ch.quad.width().max(0.5) as f64) * SCALE;
            let x = ch.quad.x0 as f64 * SCALE;
            let baseline = ch.baseline as f64 * SCALE;
            draw_glyph(
                canvas, &glyph, x, slot, baseline, size, noise, rng, None, ch.color,
            );
        }
    }
    Ok(())
}

/// 把字形缩放到原稿墨迹框：高度对齐，中心和墨迹中心重合。
fn draw_operator(
    canvas: &mut RgbImage,
    glyph: &Glyph,
    ch: &CharBox,
    ink: RectPt,
    noise: &NoiseParams,
    rng: &mut Rng,
    color: [u8; 3],
) {
    let Some((top, bottom)) = glyph_ink_rows(glyph) else {
        return;
    };
    let span = (bottom - top + 1) as f64;
    let target_height = (ink.y1 - ink.y0) as f64 * SCALE;
    if span <= 0.0 || target_height <= 0.0 {
        return;
    }
    let size = target_height * glyph.anchor as f64 / span;
    let scale = size / glyph.anchor as f64;
    // 横向用字框中心，避免墨迹窗口吃到右边的括号把位置带偏。
    let center_x = ((ch.quad.x0 + ch.quad.x1) as f64 * 0.5) * SCALE;
    let center_y = ((ink.y0 + ink.y1) as f64 * 0.5) * SCALE;
    // 位图里墨迹中线距基线的高度：(anchor - top) - span / 2
    let baseline = center_y + (glyph.anchor as f64 - top as f64 - span * 0.5) * scale;
    let slot = target_height;
    let x = center_x - slot * 0.5;
    draw_glyph(canvas, glyph, x, slot, baseline, size, noise, rng, None, color);
}

/// 用纸色（局部背景）盖住一个区域；缺字时用它替代原稿。
fn cover_rect(canvas: &mut RgbImage, rect: RectPt, size: f32) {
    let pad = 0.08 * size;
    erase_rect(
        canvas,
        RectPt {
            x0: rect.x0 - pad,
            y0: rect.y0 - pad,
            x1: rect.x1 + pad,
            y1: rect.y1 + pad,
        },
    );
}

fn erase_line(canvas: &mut RgbImage, line: &TextLine) {
    erase_rect(canvas, line.bbox);
}

fn erase_rect(canvas: &mut RgbImage, rect: RectPt) {
    let (x0, y0, x1, y1) = rect_px_bounds(canvas, rect);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    // 先按列从“非墨迹像素”估计局部背景色，再把暗像素（原稿墨迹及其抗锯齿）
    // 替换成这个背景色。这样高亮底色、纸张纹理不会被整块覆盖掉。
    // 先估计整块的主背景色（出现次数最多的亮色）。不能只用“每列中位色”：
    // 穿过印刷竖笔的列，中位色会被抗锯齿灰污染，擦完就会留下一根根灰竖线。
    let global = mode_background(canvas, x0, y0, x1, y1);
    let global_luminance = pixel_luminance(global) as f32;

    for x in x0..x1 {
        let mut column: Vec<Rgb<u8>> = Vec::new();
        for y in y0..y1 {
            let pixel = *canvas.get_pixel(x as u32, y as u32);
            if pixel_luminance(pixel) > 120 {
                column.push(pixel);
            }
        }
        let background = median_color(&mut column)
            .filter(|color| pixel_luminance(*color) as f32 >= global_luminance * 0.85)
            .unwrap_or(global);
        let cutoff = pixel_luminance(background) as f32 * 0.9;
        for y in y0..y1 {
            let pixel = *canvas.get_pixel(x as u32, y as u32);
            if (pixel_luminance(pixel) as f32) < cutoff {
                canvas.put_pixel(x as u32, y as u32, background);
            }
        }
    }
}

/// 矩形内出现次数最多的“亮色”，作为整块主背景；忽略全黑/深色桶。
fn mode_background(canvas: &RgbImage, x0: i64, y0: i64, x1: i64, y1: i64) -> Rgb<u8> {
    let mut buckets: HashMap<[u8; 3], (u64, u64, u64, u64)> = HashMap::new();
    for y in y0..y1 {
        for x in x0..x1 {
            let pixel = *canvas.get_pixel(x as u32, y as u32);
            if pixel_luminance(pixel) < 120 {
                continue;
            }
            let key = [pixel[0] / 16, pixel[1] / 16, pixel[2] / 16];
            let entry = buckets.entry(key).or_insert((0, 0, 0, 0));
            entry.0 += 1;
            entry.1 += pixel[0] as u64;
            entry.2 += pixel[1] as u64;
            entry.3 += pixel[2] as u64;
        }
    }
    buckets
        .values()
        .max_by_key(|entry| entry.0)
        .map(|entry| {
            let count = entry.0.max(1);
            Rgb([
                (entry.1 / count) as u8,
                (entry.2 / count) as u8,
                (entry.3 / count) as u8,
            ])
        })
        .unwrap_or(Rgb([255, 255, 255]))
}

fn median_color(samples: &mut Vec<Rgb<u8>>) -> Option<Rgb<u8>> {
    if samples.is_empty() {
        return None;
    }
    samples.sort_unstable_by_key(|pixel| pixel_luminance(*pixel));
    Some(samples[samples.len() / 2])
}

fn pixel_luminance(pixel: Rgb<u8>) -> u32 {
    pixel[0] as u32 * 299 + pixel[1] as u32 * 587 + pixel[2] as u32 * 114
}

fn advance(ch: char, size: f64) -> f64 {
    if ch.is_whitespace() {
        size * SPACE_ADV
    } else if ch.is_ascii() {
        size * ASCII_ADV
    } else {
        size * CJK_ADV
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_line(
    canvas: &mut RgbImage,
    line: &TextLine,
    glyphs: &mut GlyphStore,
    rng: &mut Rng,
    noise: &NoiseParams,
    marked: Option<&[usize]>,
    dirt: &mut DirtStore,
) -> Result<()> {
    let text = line.text.trim();
    if text.is_empty() {
        return Ok(());
    }
    let marked = marked.unwrap_or(&[]);
    let width_px = (line.bbox.x1 - line.bbox.x0) as f64 * SCALE;
    let size_pt_px = line.size as f64 * SCALE;
    // 脏字是「额外插入」的一个字：被标记的字符要多占一个步进。
    // units 变大后 size 会略缩，整行仍能放进原来的行宽，不越界。
    let mut units = 0.0;
    for (char_index, ch) in text.chars().enumerate() {
        units += advance(ch, 1.0);
        if marked.binary_search(&char_index).is_ok() {
            units += advance(ch, 1.0);
        }
    }
    let size = if units > 0.0 && text.chars().count() > 2 {
        size_pt_px.min(width_px / units)
    } else {
        // 单字/双字公式碎片（如下限 i）的行框是墨迹宽度，不是步进宽度，
        // 按行框缩字会把 8pt 压成 5pt，细到发灰；这类碎片保持源字号。
        size_pt_px
    };
    let baseline = line.bbox.y1 as f64 * SCALE - size * DESCEND;
    let mut cursor = line.bbox.x0 as f64 * SCALE;
    // 逐字自己的墨色：chars 与 text 的非空白字符按序一一对应。
    // 行色（众数）只做兜底，正常情况下同一行也允许混色（如红笔批注混在黑字行）。
    let char_colors: Vec<[u8; 3]> = line.chars.iter().map(|c| c.color).collect();
    let mut visible_index = 0usize;

    for (char_index, ch) in text.chars().enumerate() {
        let step = advance(ch, size);
        if !ch.is_whitespace() {
            let ink = char_colors
                .get(visible_index)
                .copied()
                .unwrap_or(line.color);
            visible_index += 1;
            // 先写「写错的同字」：脏字库里已经带好 7~8 道涂改痕迹
            if marked.binary_search(&char_index).is_ok() {
                if let Some(dirty) = dirt.glyph(ch)? {
                    // 涂改痕迹只允许落在脏字自己的格子里，不能糊到后面的正确字
                    let clip = (
                        cursor.floor() as i64,
                        (cursor + step).ceil() as i64,
                    );
                    draw_glyph(
                        canvas,
                        &dirty,
                        cursor,
                        step,
                        baseline,
                        size,
                        noise,
                        rng,
                        Some(clip),
                        ink,
                    );
                }
                cursor += step;
            }
            // 向量符号：运行时算折线，按当前槽位落笔，不走光栅字形。
            if vectors::has(ch) {
                draw_vector_in_slot(canvas, ch, cursor, baseline, size, step, rng, ink);
                cursor += step;
                continue;
            }
            // 再写正确的字：错字 + 正确字并排，就是「划掉重写」的样子
            let glyph = glyphs.glyph(ch)?;
            if glyphs.is_missing(ch) {
                // 缺字：用纸色盖住该字的槽位，宁可留白也不贴回原稿
                cover_rect(
                    canvas,
                    RectPt {
                        x0: (cursor / SCALE) as f32,
                        y0: ((baseline - size * 1.1) / SCALE) as f32,
                        x1: ((cursor + step) / SCALE) as f32,
                        y1: ((baseline + size * 0.35) / SCALE) as f32,
                    },
                    line.size,
                );
            } else {
                draw_glyph(
                    canvas, &glyph, cursor, step, baseline, size, noise, rng, None, ink,
                );
            }
        }
        cursor += step;
    }
    Ok(())
}

/// 公式块：按实验的盒模型重排，再复用 draw_glyph 落每个字形。
fn line_max_size(line: &TextLine) -> f32 {
    line.chars
        .iter()
        .map(|ch| ch.size)
        .fold(line.size, f32::max)
        .max(1.0)
}

/// 把相邻的公式碎片行并成一组：要求空格/短行、上下相邻或重叠、横向有交集。
fn group_formula_lines(page: &ParsedPage) -> Vec<Vec<usize>> {
    let mut assigned = vec![false; page.lines.len()];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    if page.lines.is_empty() {
        return groups;
    }

    for seed in 0..page.lines.len() {
        if assigned[seed] {
            continue;
        }
        let line = &page.lines[seed];
        if line.chars.is_empty() || line.chars.len() > 24 || !is_irregular_line(line) {
            continue;
        }

        let mut indices = vec![seed];
        assigned[seed] = true;
        let mut bbox = line.bbox;
        let mut size = line_max_size(line);
        let mut changed = true;
        while changed {
            changed = false;
            let first = *indices.iter().min().unwrap();
            let last = *indices.iter().max().unwrap();
            let from = first.saturating_sub(3);
            let to = (last + 3).min(page.lines.len() - 1);
            for candidate in from..=to {
                if assigned[candidate] {
                    continue;
                }
                let other = &page.lines[candidate];
                if other.chars.is_empty() || other.chars.len() > 24 {
                    continue;
                }
                let vgap = if other.bbox.y0 > bbox.y1 {
                    other.bbox.y0 - bbox.y1
                } else if bbox.y0 > other.bbox.y1 {
                    bbox.y0 - other.bbox.y1
                } else {
                    0.0
                };
                let hgap = if other.bbox.x0 > bbox.x1 {
                    other.bbox.x0 - bbox.x1
                } else if bbox.x0 > other.bbox.x1 {
                    bbox.x0 - other.bbox.x1
                } else {
                    0.0
                };
                if vgap > 0.8 * size || hgap > 1.0 * size {
                    continue;
                }
                indices.push(candidate);
                assigned[candidate] = true;
                bbox = bbox.union(&other.bbox);
                size = size.max(line_max_size(other));
                changed = true;
            }
        }

        if indices.len() >= 2 {
            indices.sort_unstable();
            groups.push(indices);
        } else {
            assigned[seed] = false;
        }
    }
    groups
}

/// 公式组：整组擦除一次，然后按源 quad/基线逐字落笔；组内检测到的横线重画成手写横线。
fn draw_formula_group(
    canvas: &mut RgbImage,
    source: &RgbImage,
    page: &ParsedPage,
    group: &[usize],
    glyphs: &mut GlyphStore,
    rng: &mut Rng,
    noise: &NoiseParams,
) -> Result<()> {
    let mut bbox = page.lines[group[0]].bbox;
    let mut size = line_max_size(&page.lines[group[0]]);
    // 公式组的横线与符号统一用该组第一行的墨色；逐字落笔时仍以每个字自己的色为准。
    let group_ink = page.lines[group[0]].color;
    for &line_index in &group[1..] {
        bbox = bbox.union(&page.lines[line_index].bbox);
        size = size.max(line_max_size(&page.lines[line_index]));
    }
    let pad = 0.15 * size;
    let region = RectPt {
        x0: bbox.x0 - pad,
        y0: bbox.y0 - pad,
        x1: bbox.x1 + pad,
        y1: bbox.y1 + pad,
    };

    // 大运算符的墨迹框必须在擦除前从源栅格量出来。
    let mut operators: HashMap<(usize, usize), RectPt> = HashMap::new();
    for &line_index in group {
        for (char_index, ch) in page.lines[line_index].chars.iter().enumerate() {
            if is_big_operator(ch.ch) {
                if let Some(ink) = ink_box_for(source, ch) {
                    operators.insert((line_index, char_index), ink);
                }
            }
        }
    }

    // 公式组里所有字符的 quad：落在字符框内的横笔画属于字形本身，交回位字库。
    let glyph_boxes: Vec<RectPt> = group
        .iter()
        .flat_map(|&line_index| page.lines[line_index].chars.iter())
        .filter(|ch| !ch.ch.is_whitespace())
        .map(|ch| ch.quad)
        .collect();
    let operator_boxes: Vec<RectPt> = operators.values().copied().collect();
    let rules = detect_formula_rules(source, region, size, &operator_boxes, &glyph_boxes);
    erase_rect(canvas, region);
    for (x0, x1, y, thickness) in rules {
        draw_rule_with_taper(
            canvas,
            x0,
            x1,
            y,
            thickness,
            vectors::rule_taper() as f64,
            rng,
            group_ink,
        );
    }

    for &line_index in group {
        for (char_index, ch) in page.lines[line_index].chars.iter().enumerate() {
            if ch.ch.is_whitespace() {
                continue;
            }
            if vectors::has(ch.ch) {
                if let Some(ink) = operators.get(&(line_index, char_index)) {
                    draw_vector_fitted(canvas, ch.ch, *ink, rng, ch.color);
                } else {
                    draw_vector_baseline(canvas, ch.ch, ch, rng, ch.color);
                }
                continue;
            }
            let glyph = glyphs.glyph(ch.ch)?;
            if glyphs.is_missing(ch.ch) {
                continue;
            }
            if let Some(ink) = operators.get(&(line_index, char_index)) {
                draw_operator(canvas, &glyph, ch, *ink, noise, rng, ch.color);
                continue;
            }
            let size = ch.size.max(1.0) as f64 * SCALE;
            let slot = ch.quad.width().max(0.5) as f64 * SCALE;
            let x = ch.quad.x0 as f64 * SCALE;
            let baseline = ch.baseline as f64 * SCALE;
            draw_glyph(
                canvas, &glyph, x, slot, baseline, size, noise, rng, None, ch.color,
            );
        }
    }
    Ok(())
}

/// 一条待确认的横线：宽度只取它自己最长的一行，不与相邻符号合并。
struct RuleCandidate {
    x0: i64,
    x1: i64,
    top: i64,
    bottom: i64,
}

/// 在源栅格里找公式组自己的横线（分数线、根号横梁）。
///
/// 每个暗段独立成线：同一基线上的多条分数线互不影响；
/// 落在大运算符墨迹框或任意字符框内的横笔画不算分数线，仍由位字库画。
fn detect_formula_rules(
    source: &RgbImage,
    region: RectPt,
    size: f32,
    operators: &[RectPt],
    glyph_boxes: &[RectPt],
) -> Vec<(f64, f64, f64, f64)> {
    let (x0, y0, x1, y1) = rect_px_bounds(source, region);
    if x1 <= x0 || y1 <= y0 {
        return Vec::new();
    }
    // 局部阈值：只要求横线长度至少 0.5em；不再按整个公式组宽度放大。
    let min_len = ((size as f64 * SCALE * 0.5).max(6.0)) as i64;
    let max_thickness = (0.2 * size as f64 * SCALE).max(2.0);

    // 逐行取出全部足够长的暗段，再按“上下相邻且横向重叠”合并成独立横线。
    // 不能只取每行最长的一段：同一基线上的两条分数线会互相挤掉。
    let mut active: Vec<RuleCandidate> = Vec::new();
    let mut finished: Vec<RuleCandidate> = Vec::new();
    for y in y0..y1 {
        let runs = row_dark_runs(source, y, x0, x1, min_len);
        let mut next: Vec<RuleCandidate> = Vec::new();
        for (run_x0, run_x1) in runs {
            let run_len = run_x1 - run_x0;
            let mut hit: Option<usize> = None;
            let mut hit_overlap = 0;
            for (index, cand) in active.iter().enumerate() {
                if cand.bottom != y - 1 {
                    continue;
                }
                let overlap = (run_x1.min(cand.x1) - run_x0.max(cand.x0)).max(0);
                let need = (run_len.min(cand.x1 - cand.x0) as f64 * 0.6) as i64;
                if overlap >= need.max(1) && overlap > hit_overlap {
                    hit = Some(index);
                    hit_overlap = overlap;
                }
            }
            if let Some(index) = hit {
                let mut cand = active.remove(index);
                cand.bottom = y;
                // 宽度取该横线自己最长的一行，避免把左右相邻的笔画并进来。
                if run_len > cand.x1 - cand.x0 {
                    cand.x0 = run_x0;
                    cand.x1 = run_x1;
                }
                next.push(cand);
            } else {
                next.push(RuleCandidate {
                    x0: run_x0,
                    x1: run_x1,
                    top: y,
                    bottom: y,
                });
            }
        }
        // 本行没有延续的候选到此结束，不再向下生长。
        finished.append(&mut active);
        active = next;
    }
    finished.append(&mut active);

    let mut rules = Vec::new();
    for cand in finished {
        let thickness = (cand.bottom - cand.top + 1) as f64;
        if thickness > max_thickness {
            continue;
        }
        let center_x = (cand.x0 + cand.x1) as f64 * 0.5 / SCALE as f64;
        let center_y = (cand.top + cand.bottom) as f64 * 0.5 / SCALE as f64;
        // Σ/∫/∏ 自身的横笔画不能当成分数线。
        let inside_operator = operators.iter().any(|operator| {
            center_x >= operator.x0 as f64
                && center_x <= operator.x1 as f64
                && center_y >= operator.y0 as f64
                && center_y <= operator.y1 as f64
        });
        // 落在字符框内的是字形笔画（=、减号、字母横笔），不越界改写成矢量横线。
        let inside_glyph = glyph_boxes.iter().any(|quad| {
            center_x >= quad.x0 as f64
                && center_x <= quad.x1 as f64
                && center_y >= quad.y0 as f64
                && center_y <= quad.y1 as f64
        });
        if inside_operator || inside_glyph {
            continue;
        }
        rules.push((
            cand.x0 as f64,
            cand.x1 as f64,
            (cand.top + cand.bottom) as f64 * 0.5,
            thickness,
        ));
        if rules.len() >= 16 {
            break;
        }
    }
    rules
}

/// 一行里所有长度达标的暗段，各自独立返回；不挑最长，避免互相挤掉。
fn row_dark_runs(
    image: &RgbImage,
    y: i64,
    x0: i64,
    x1: i64,
    min_len: i64,
) -> Vec<(i64, i64)> {
    let mut runs = Vec::new();
    let mut run = 0i64;
    let mut start = x0;
    for x in x0..x1 {
        let pixel = image.get_pixel(x as u32, y as u32);
        let luminance =
            pixel[0] as u32 * 299 + pixel[1] as u32 * 587 + pixel[2] as u32 * 114;
        if luminance < 150_000 {
            if run == 0 {
                start = x;
            }
            run += 1;
        } else {
            if run >= min_len {
                runs.push((start, x));
            }
            run = 0;
        }
    }
    if run >= min_len {
        runs.push((start, x1));
    }
    runs
}

#[allow(dead_code)]
fn draw_math(
    canvas: &mut RgbImage,
    block: &MathBlock,
    glyphs: &mut GlyphStore,
    rng: &mut Rng,
    noise: &NoiseParams,
) -> Result<()> {
    let layout = math::layout(&block.node, 1.0);
    let em_px = block.size as f64 * SCALE;
    let layout_width_px = layout.width as f64 * em_px;
    let bar_center_px = ((block.bar.x0 + block.bar.x1) as f64 * 0.5) * SCALE;
    // 公式块前面可能带 “M_sem = 1 −” 标签，这时整体布局中心不再等于分式中心。
    // 用最长的一条分数线（就是分式横线）对齐原稿横线中心，标签自然向左延伸。
    let rule_center_em = layout
        .items
        .iter()
        .filter_map(|item| match item {
            MathItem::Rule(rule) => Some(((rule.x0 + rule.x1) * 0.5, rule.x1 - rule.x0)),
            _ => None,
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(center, _)| center);
    let offset_x = match rule_center_em {
        Some(center) => bar_center_px - center as f64 * em_px,
        None => bar_center_px - layout_width_px * 0.5,
    };
    let offset_y = block.bar.y as f64 * SCALE + math::AXIS as f64 * em_px;

    let (x0, x1, y0, y1) = math::bounds(&layout);
    let left = offset_x + x0 as f64 * em_px;
    let right = offset_x + x1 as f64 * em_px;
    let top = offset_y - y1 as f64 * em_px;
    let bottom = offset_y - y0 as f64 * em_px;
    // 这里的 left/right/top/bottom 是像素；erase_rect 收的是 pt，必须除回 SCALE。
    let erase_left = left.min(block.bbox.x0 as f64 * SCALE);
    let erase_top = top.min(block.bbox.y0 as f64 * SCALE);
    let erase_right = right.max(block.bbox.x1 as f64 * SCALE);
    let erase_bottom = bottom.max(block.bbox.y1 as f64 * SCALE);
    erase_rect(
        canvas,
        RectPt {
            x0: (erase_left / SCALE) as f32,
            y0: (erase_top / SCALE) as f32,
            x1: (erase_right / SCALE) as f32,
            y1: (erase_bottom / SCALE) as f32,
        },
    );

    for item in &layout.items {
        match item {
            MathItem::Glyph(item) => {
                let glyph = glyphs.glyph(item.ch)?;
                if glyphs.is_missing(item.ch) {
                    // 缺字：整块擦除已经把原字盖成纸色，这里直接跳过
                    continue;
                }
                let size = item.size as f64 * em_px;
                let slot = item.adv as f64 * size;
                let x = offset_x + item.x as f64 * em_px;
                // 括号要围绕分数线居中，而不是按所在前缀/分母的基线落笔，
                // 否则 “(” 会被抬到分子高度、“)” 被压到分母高度。
                let baseline = if is_delimiter(item.ch) {
                    ink_center_row(&glyph)
                        .map(|center| {
                            let scale = size / glyph.anchor as f64;
                            block.bar.y as f64 * SCALE
                                - (center - glyph.anchor as f64) * scale
                        })
                        .unwrap_or(offset_y - item.y as f64 * em_px)
                } else {
                    offset_y - item.y as f64 * em_px
                };
                draw_glyph(
                    canvas,
                    &glyph,
                    x,
                    slot,
                    baseline,
                    size,
                    noise,
                    rng,
                    None,
                    block.color,
                );
            }
            MathItem::Rule(rule) => {
                draw_rule(
                    canvas,
                    offset_x + rule.x0 as f64 * em_px,
                    offset_x + rule.x1 as f64 * em_px,
                    offset_y - rule.y as f64 * em_px,
                    rule.thickness as f64 * em_px,
                    rng,
                    block.color,
                );
            }
        }
    }
    Ok(())
}

/// 公式里的定界符：这些字形不按基线排版，而是让墨迹中心对齐数学轴。
fn is_delimiter(ch: char) -> bool {
    matches!(ch, '(' | ')' | '[' | ']' | '{' | '}' | '|')
}

/// 字形墨迹在母版里的竖直中心行；没有墨迹返回 None。
fn ink_center_row(glyph: &Glyph) -> Option<f64> {
    let width = glyph.width as usize;
    let mut top = None;
    let mut bottom = None;
    for y in 0..glyph.height as usize {
        let row = &glyph.alpha[y * width..(y + 1) * width];
        if row.iter().any(|alpha| *alpha > 8) {
            if top.is_none() {
                top = Some(y as f64);
            }
            bottom = Some(y as f64);
        }
    }
    match (top, bottom) {
        (Some(top), Some(bottom)) => Some((top + bottom) * 0.5),
        _ => None,
    }
}

fn draw_vector_fitted(canvas: &mut RgbImage, ch: char, ink: RectPt, rng: &mut Rng, color: [u8; 3]) {
    let Some(strokes) = vectors::strokes(ch) else {
        return;
    };
    let Some((min_x, max_x, min_y, max_y)) = vectors::bounds(&strokes) else {
        return;
    };
    let target_height = (ink.y1 - ink.y0) as f64 * SCALE;
    if target_height <= 0.0 || max_y - min_y <= 0.0 {
        return;
    }
    let scale = target_height / (max_y - min_y) as f64;
    let center_x = (ink.x0 + ink.x1) as f64 * 0.5 * SCALE;
    let center_y = (ink.y0 + ink.y1) as f64 * 0.5 * SCALE;
    let origin_x = center_x - (min_x + max_x) as f64 * 0.5 * scale;
    let origin_y = center_y + (min_y + max_y) as f64 * 0.5 * scale;
    draw_vector_strokes(canvas, &strokes, origin_x, origin_y, scale, rng, color);
}

fn draw_vector_baseline(
    canvas: &mut RgbImage,
    ch: char,
    ch_box: &CharBox,
    rng: &mut Rng,
    color: [u8; 3],
) {
    let Some(strokes) = vectors::strokes(ch) else {
        return;
    };
    let Some((min_x, max_x, _, _)) = vectors::bounds(&strokes) else {
        return;
    };
    let scale = ch_box.size.max(1.0) as f64 * SCALE;
    let center_x = (ch_box.quad.x0 + ch_box.quad.x1) as f64 * 0.5 * SCALE;
    let baseline = ch_box.baseline as f64 * SCALE;
    let origin_x = center_x - (min_x + max_x) as f64 * 0.5 * scale;
    draw_vector_strokes(canvas, &strokes, origin_x, baseline, scale, rng, color);
}

#[allow(clippy::too_many_arguments)]
fn draw_vector_in_slot(
    canvas: &mut RgbImage,
    ch: char,
    cursor: f64,
    baseline: f64,
    size: f64,
    step: f64,
    rng: &mut Rng,
    color: [u8; 3],
) {
    let Some(strokes) = vectors::strokes(ch) else {
        return;
    };
    let Some((min_x, max_x, _, _)) = vectors::bounds(&strokes) else {
        return;
    };
    let center_x = cursor + step * 0.5;
    let origin_x = center_x - (min_x + max_x) as f64 * 0.5 * size;
    draw_vector_strokes(canvas, &strokes, origin_x, baseline, size, rng, color);
}

fn draw_vector_strokes(
    canvas: &mut RgbImage,
    strokes: &[vectors::Stroke],
    origin_x: f64,
    origin_y: f64,
    scale: f64,
    rng: &mut Rng,
    color: [u8; 3],
) {
    for stroke in strokes {
        if stroke.points.len() < 2 {
            continue;
        }
        let points: Vec<(f64, f64)> = stroke
            .points
            .iter()
            .map(|&(x, y)| {
                (
                    origin_x + x as f64 * scale,
                    origin_y - y as f64 * scale,
                )
            })
            .collect();
        let width = (stroke.width as f64 * scale).max(0.8);
        stroke_polyline(canvas, &points, width, stroke.taper as f64, rng, color);
    }
}

fn stroke_polyline(
    canvas: &mut RgbImage,
    points: &[(f64, f64)],
    width: f64,
    taper_amount: f64,
    rng: &mut Rng,
    ink: [u8; 3],
) {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(x, y) in points {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let pad = width * 0.75 + 2.0;
    let bx0 = ((min_x - pad).floor() as i64).max(0);
    let by0 = ((min_y - pad).floor() as i64).max(0);
    let bx1 = ((max_x + pad).ceil() as i64).min(canvas.width() as i64);
    let by1 = ((max_y + pad).ceil() as i64).min(canvas.height() as i64);
    if bx1 <= bx0 || by1 <= by0 {
        return;
    }
    let w = (bx1 - bx0) as usize;
    let h = (by1 - by0) as usize;
    let mut alpha = vec![0u8; w * h];

    let mut total = 0.0;
    for pair in points.windows(2) {
        total += (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
    }
    if total <= 0.01 {
        return;
    }

    let mut walked = 0.0;
    for pair in points.windows(2) {
        let (ax, ay) = pair[0];
        let (bx, by) = pair[1];
        let length = (bx - ax).hypot(by - ay);
        if length <= 0.01 {
            continue;
        }
        let steps = (length / 0.4).ceil().max(1.0) as usize;
        for step in 0..=steps {
            let t = step as f64 / steps as f64;
            let x = ax + (bx - ax) * t;
            let y = ay + (by - ay) * t + rng.uniform(-0.25, 0.25);
            let u = ((walked + length * t) / total).clamp(0.0, 1.0);
            let taper = (1.0 - taper_amount)
                + taper_amount * (u * std::f64::consts::PI).sin();
            let radius = (width * 0.5 * taper).max(0.55);
            let px0 = ((x - radius - 1.0).floor() as i64).max(bx0);
            let px1 = ((x + radius + 1.0).ceil() as i64).min(bx1);
            let py0 = ((y - radius - 1.0).floor() as i64).max(by0);
            let py1 = ((y + radius + 1.0).ceil() as i64).min(by1);
            for py in py0..py1 {
                for px in px0..px1 {
                    let distance = (px as f64 + 0.5 - x).hypot(py as f64 + 0.5 - y);
                    let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
                    if coverage <= 0.0 {
                        continue;
                    }
                    let value = (coverage * 255.0) as u8;
                    let slot = ((py - by0) as usize) * w + (px - bx0) as usize;
                    if value > alpha[slot] {
                        alpha[slot] = value;
                    }
                }
            }
        }
        walked += length;
    }
    composite(
        canvas,
        &alpha,
        w as u32,
        h as u32,
        bx0,
        by0,
        (i64::MIN, i64::MAX),
        ink,
    );
}

/// 分数线：中段略粗、两端收锋的变宽笔画，走和字形相同的 composite 上墨。
fn draw_rule(
    canvas: &mut RgbImage,
    x0: f64,
    x1: f64,
    y: f64,
    thickness: f64,
    rng: &mut Rng,
    ink: [u8; 3],
) {
    draw_rule_with_taper(canvas, x0, x1, y, thickness, 0.38, rng, ink);
}

#[allow(clippy::too_many_arguments)]
fn draw_rule_with_taper(
    canvas: &mut RgbImage,
    x0: f64,
    x1: f64,
    y: f64,
    thickness: f64,
    taper_amount: f64,
    rng: &mut Rng,
    ink: [u8; 3],
) {
    let width = ((x1 - x0).round() as i64).max(1);
    let height = ((thickness * 2.5).round() as i64).max(3);
    let mut alpha = vec![0u8; (width * height) as usize];
    for ix in 0..width {
        let t = if width > 1 {
            ix as f64 / (width - 1) as f64
        } else {
            0.5
        };
        let taper = (1.0 - taper_amount)
            + taper_amount * (t * std::f64::consts::PI).sin();
        let wobble = (t * std::f64::consts::PI * 3.0).sin() * 0.35
            + rng.uniform(-0.12, 0.12);
        let half = (thickness * 0.5 * taper).max(0.55);
        for iy in 0..height {
            let dy = (iy as f64 + 0.5 - height as f64 * 0.5) - wobble;
            let coverage = (half - dy.abs() + 0.5).clamp(0.0, 1.0);
            alpha[(iy * width + ix) as usize] = (coverage * 255.0) as u8;
        }
    }
    composite(
        canvas,
        &alpha,
        width as u32,
        height as u32,
        x0.round() as i64,
        (y - height as f64 * 0.5).round() as i64,
        (i64::MIN, i64::MAX),
        ink,
    );
}

/// 整齐度 → 抖动幅度：0=整齐（±1.2° / ±0.8px / ±3%），1=凌乱（±8° / ±4px / ±8%）。
fn jitter(neatness: f64) -> (f64, f64, f64) {
    (
        1.2 + 6.8 * neatness,   // 角度半幅（°）
        0.8 + 3.2 * neatness,   // 位移半幅（px）
        0.03 + 0.05 * neatness, // 缩放抖动半幅
    )
}

/// 落一个字：整齐度抖动 + 墨色/浸蚀/压力处理，再合成到画布。
#[allow(clippy::too_many_arguments)]
fn draw_glyph(
    canvas: &mut RgbImage,
    glyph: &Glyph,
    x: f64,
    slot: f64,
    baseline: f64,
    size: f64,
    noise: &NoiseParams,
    rng: &mut Rng,
    clip_x: Option<(i64, i64)>,
    ink: [u8; 3],
) {
    let neatness = noise.neatness.clamp(0.0, 1.0) as f64;
    let (angle_half, offset_half, scale_half) = jitter(neatness);
    let scale = size / glyph.anchor as f64 * rng.uniform(1.0 - scale_half, 1.0 + scale_half);
    let height = ((glyph.height as f64 * scale).round() as u32).max(1);
    let width = ((glyph.width as f64 * height as f64 / glyph.height as f64).round() as u32).max(1);
    let mut resized = resize_alpha(glyph, width, height);
    // 对比度压墨色、浸蚀加细碎墨线；都在旋转前做
    apply_contrast(&mut resized, noise.contrast as f64);
    bleed_alpha(&mut resized, width as usize, height as usize, noise.bleed as f64, rng);
    let angle = rng.uniform(-angle_half, angle_half);
    let (rotated, rotated_w, rotated_h) = rotate_alpha(&resized, width, height, angle);
    let anchor_y = ((glyph.anchor as f64 * scale).round() as u32).min(rotated_h);

    let px = (x + (slot - rotated_w as f64) / 2.0 + rng.uniform(-offset_half, offset_half)).round() as i64;
    let py = (baseline - anchor_y as f64 + rng.uniform(-offset_half, offset_half)).round() as i64;
    if rotated_h < 2 || rotated_w < 2 {
        return;
    }
    let clip = clip_x.unwrap_or((i64::MIN, i64::MAX));
    composite(canvas, &rotated, rotated_w, rotated_h, px, py, clip, ink);
}

/// 对比度：0 保持原样；越高抗锯齿边缘越实，墨色越重。
fn apply_contrast(alpha: &mut [u8], contrast: f64) {
    let contrast = contrast.clamp(0.0, 1.0);
    if contrast <= 0.0 {
        return;
    }
    let gamma = 1.0 - 0.65 * contrast;
    let mut table = [0u8; 256];
    for (value, slot) in table.iter_mut().enumerate() {
        let normalized = value as f64 / 255.0;
        *slot = (255.0 * normalized.powf(gamma)).round().clamp(0.0, 255.0) as u8;
    }
    for pixel in alpha.iter_mut() {
        *pixel = table[*pixel as usize];
    }
}

/// 墨水浸蚀：在字缘外侧随机渗出细碎墨线；strength 0 不渗。
fn bleed_alpha(alpha: &mut [u8], width: usize, height: usize, strength: f64, rng: &mut Rng) {
    let strength = strength.clamp(0.0, 1.0);
    if strength <= 0.0 || width < 3 || height < 3 {
        return;
    }
    let source = alpha.to_vec();
    let probability = 0.02 + 0.12 * strength;
    let directions = [
        (-1i64, 0i64),
        (1, 0),
        (0, -1),
        (0, 1),
        (-1, -1),
        (1, -1),
        (-1, 1),
        (1, 1),
    ];
    for y in 0..height as i64 {
        for x in 0..width as i64 {
            let ink = source[(y as usize) * width + x as usize];
            if ink < 24 || rng.unit() >= probability {
                continue;
            }
            let pick =
                ((rng.unit() * directions.len() as f64) as usize).min(directions.len() - 1);
            let (dx, dy) = directions[pick];
            let nx = x + dx;
            let ny = y + dy;
            if nx < 0 || ny < 0 || nx >= width as i64 || ny >= height as i64 {
                continue;
            }
            let index = (ny as usize) * width + nx as usize;
            // 只往空白处渗，不把字身整体涂粗
            if source[index] >= 16 {
                continue;
            }
            // 渗出的墨点必须够黑，否则会在白纸上留下灰色脏点
            let ink_strength =
                (170.0 + 85.0 * strength * rng.uniform(0.5, 1.0)).min(255.0) as u8;
            if ink_strength > alpha[index] {
                alpha[index] = ink_strength;
            }
        }
    }
}

fn resize_alpha(glyph: &Glyph, width: u32, height: u32) -> Vec<u8> {
    if glyph.width == width && glyph.height == height {
        return glyph.alpha.clone();
    }
    let gray: GrayImage = GrayImage::from_raw(glyph.width, glyph.height, glyph.alpha.clone())
        .expect("字形 alpha 尺寸与声明不一致");
    image::imageops::resize(&gray, width, height, image::imageops::FilterType::Lanczos3)
        .into_raw()
}

fn rotate_alpha(
    source: &[u8],
    width: u32,
    height: u32,
    degrees: f64,
) -> (Vec<u8>, u32, u32) {
    let radians = degrees.to_radians();
    let (sin, cos) = radians.sin_cos();
    let new_w = (width as f64 * cos.abs() + height as f64 * sin.abs())
        .ceil()
        .max(1.0) as u32;
    let new_h = (width as f64 * sin.abs() + height as f64 * cos.abs())
        .ceil()
        .max(1.0) as u32;
    let mut out = vec![0u8; (new_w * new_h) as usize];

    let cx = width as f64 / 2.0;
    let cy = height as f64 / 2.0;
    let ncx = new_w as f64 / 2.0;
    let ncy = new_h as f64 / 2.0;
    for y in 0..new_h {
        for x in 0..new_w {
            let dx = x as f64 + 0.5 - ncx;
            let dy = y as f64 + 0.5 - ncy;
            let sx = dx * cos + dy * sin + cx - 0.5;
            let sy = -dx * sin + dy * cos + cy - 0.5;
            out[(y * new_w + x) as usize] =
                bilinear(source, width as usize, height as usize, sx, sy);
        }
    }
    (out, new_w, new_h)
}

fn bilinear(source: &[u8], width: usize, height: usize, x: f64, y: f64) -> u8 {
    if x < 0.0 || y < 0.0 || x > (width - 1) as f64 || y > (height - 1) as f64 {
        return 0;
    }
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let p00 = source[y0 * width + x0] as f64;
    let p10 = source[y0 * width + x1] as f64;
    let p01 = source[y1 * width + x0] as f64;
    let p11 = source[y1 * width + x1] as f64;
    let top = p00 * (1.0 - fx) + p10 * fx;
    let bottom = p01 * (1.0 - fx) + p11 * fx;
    (top * (1.0 - fy) + bottom * fy).round() as u8
}

/// 合成墨迹：`clip` 限定横向可写入的像素范围（脏字用，涂改不越出自己那一格）。
fn composite(
    canvas: &mut RgbImage,
    alpha: &[u8],
    width: u32,
    height: u32,
    left: i64,
    top: i64,
    clip: (i64, i64),
    ink: [u8; 3],
) {
    let canvas_w = canvas.width() as i64;
    let canvas_h = canvas.height() as i64;
    for y in 0..height as i64 {
        let dy = top + y;
        if dy < 0 || dy >= canvas_h {
            continue;
        }
        for x in 0..width as i64 {
            let dx = left + x;
            if dx < 0 || dx >= canvas_w || dx < clip.0 || dx >= clip.1 {
                continue;
            }
            let a = alpha[(y as u32 * width + x as u32) as usize] as f32 / 255.0;
            if a <= 0.0 {
                continue;
            }
            // 正常 alpha 混合：黑色墨就退化成原来的「按覆盖率压暗纸色」
            let paper = 1.0 - a;
            let pixel = canvas.get_pixel_mut(dx as u32, dy as u32);
            for channel in 0..3 {
                let base = pixel[channel] as f32 * paper;
                pixel[channel] = (base + ink[channel] as f32 * a).round() as u8;
            }
        }
    }
}

/// xorshift64*：只要确定性，不追求密码学质量。
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn uniform(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.unit()
    }
}
