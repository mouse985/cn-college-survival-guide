//! 数学公式：从字符几何识别分式/上下标，按实验里的盒模型重新排版。
//!
//! 字形仍然来自 `GlyphStore`，这里只负责「结构 + 坐标 + 分数线」；
//! 不引入公式字体，也不把原稿贴回。

use image::RgbImage;

use crate::model::{CharBox, ParsedPage, RectPt, TextLine, INK_BLACK, SCALE};

pub const SCRIPT: f32 = 0.60;      // 上下标字号
pub const SHIFT: f32 = 0.42;       // 上标抬升（相对当前字号）
pub const SUB_SHIFT: f32 = 0.22;   // 下标下沉（相对当前字号）
pub const AXIS: f32 = 0.27;        // 数学轴高度
pub const RULE: f32 = 0.024;       // 分数线厚度
pub const GAP: f32 = 0.10;         // 分子/分母与分数线的间隙
pub const PAD: f32 = 0.10;         // 分数线左右外伸
pub const FRAC_SCALE: f32 = 0.92;  // 分子/分母相对当前字号

/// 一个字符的排版度量，单位是 em。
#[derive(Clone, Copy, Debug)]
pub struct MathGlyph {
    pub ch: char,
    pub adv: f32,
    pub height: f32,
    pub depth: f32,
}

#[derive(Clone, Debug)]
pub enum MathNode {
    Glyph(MathGlyph),
    Row(Vec<MathNode>),
    Sup(Box<MathNode>, Box<MathNode>),
    Sub(Box<MathNode>, Box<MathNode>),
    /// 同一基字上同时挂上标和下标：C 的 shoe 与 x。
    Scripts(Box<MathNode>, Box<MathNode>, Box<MathNode>),
    Frac(Box<MathNode>, Box<MathNode>),
    Space(f32),
}

#[derive(Clone, Copy, Debug)]
pub struct RuleSegment {
    pub x0: f32,
    pub x1: f32,
    pub y: f32,
    pub thickness: f32,
}

#[derive(Clone, Debug)]
pub struct MathBlock {
    /// 原稿里公式块的并集，单位 pt。
    pub bbox: RectPt,
    pub node: MathNode,
    /// 主字号，单位 pt。
    pub size: f32,
    /// 原稿里的分式横线，用来对齐数学轴。
    pub bar: RuleSegment,
    /// 这块公式占用的文本行；普通落笔要跳过这些行。
    pub line_indices: Vec<usize>,
    /// 整块公式的墨色：取标签/分子的第一个字，缺省黑色。
    pub color: [u8; 3],
}

#[derive(Clone, Copy, Debug)]
pub struct MathItemGlyph {
    pub ch: char,
    pub adv: f32,
    pub height: f32,
    pub depth: f32,
    pub x: f32,
    pub y: f32,
    pub size: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct MathItemRule {
    pub x0: f32,
    pub x1: f32,
    pub y: f32,
    pub thickness: f32,
}

#[derive(Clone, Debug)]
pub enum MathItem {
    Glyph(MathItemGlyph),
    Rule(MathItemRule),
}

#[derive(Clone, Debug, Default)]
pub struct MathBox {
    pub width: f32,
    pub height: f32,
    pub depth: f32,
    pub items: Vec<MathItem>,
}

/// 在页面里找「两条基线 + 中间一条横线」的分式块。
pub fn detect_blocks(page: &ParsedPage) -> Vec<MathBlock> {
    let mut order: Vec<usize> = (0..page.lines.len())
        .filter(|&index| !page.lines[index].chars.is_empty())
        .collect();
    order.sort_by(|&a, &b| {
        line_baseline(&page.lines[a])
            .partial_cmp(&line_baseline(&page.lines[b]))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut used = vec![false; page.lines.len()];
    let mut blocks = Vec::new();

    for oi in 0..order.len() {
        let upper_index = order[oi];
        if used[upper_index] {
            continue;
        }
        let upper = &page.lines[upper_index];
        let ub = line_baseline(upper);
        let upper_size = line_size(upper);
        if upper_size <= 0.0 {
            continue;
        }

        // 同一组上下行里可能有「只有上标的窄行」参与配对；选横线最长的一对，
        // 避免拿窄行当分子/分母，把公式左右截断。
        let mut best: Option<(f32, usize, RuleSegment)> = None;
        for oj in (oi + 1)..order.len() {
            let lower_index = order[oj];
            if used[lower_index] {
                continue;
            }
            let lower = &page.lines[lower_index];
            let size = upper_size.max(line_size(lower));
            if size <= 0.0 {
                continue;
            }
            let lb = line_baseline(lower);
            if lb - ub > 3.0 * size {
                break;
            }
            // 分子行可能带 “ax =” 标签，标签下标会把整行最大基线拉低，
            // 所以这里只排除几乎同基线的行，不再用 0.6×字号卡下限。
            if lb - ub < 0.1 * size || !x_overlap(upper, lower) {
                continue;
            }
            let Some(bar) = find_bar(&page.raster, upper, lower, size) else {
                continue;
            };
            // 大运算符（Σ/∫/∏）自己的上下横也会被 find_bar 当成“分数线”。
            // 这种横线落在同一个字形的 x 范围内，必须排除，否则会把
            // “Σ + 下标”误判成分式，导致原字没擦净又画一条假分数线。
            if bar_inside_operator(&bar, upper, size) || bar_inside_operator(&bar, lower, size) {
                continue;
            }
            // 分母行通常就是分式本身，用它和横线做中心对齐；分子行可能带 “ax =” 标签，
            // 不能拿整行中心判断。
            let bar_center = (bar.x0 + bar.x1) * 0.5;
            let lower_center = (lower.bbox.x0 + lower.bbox.x1) * 0.5;
            if (bar_center - lower_center).abs() > 1.0 * size {
                continue;
            }
            let score = (bar.x1 - bar.x0).max(upper.bbox.width().min(lower.bbox.width()));
            if best.map_or(true, |(best_score, _, _)| score > best_score) {
                best = Some((score, lower_index, bar));
            }
        }

        let Some((_, lower_index, bar)) = best else {
            continue;
        };
        let lower = &page.lines[lower_index];
        let size = upper_size.max(line_size(lower));

        let margin = 0.25 * size;
        let mut numerator: Vec<CharBox> = Vec::new();
        let mut denominator: Vec<CharBox> = Vec::new();
        let mut line_indices = vec![upper_index, lower_index];

        // 分式左侧的标签（如 “M_sem = 1 −” 或 “C_x^shoe =”）：可能横跨多行，
        // 例如 C 和下标 x 在一行、上标 shoe 和等号在另一行。把这些字符一起
        // 收进公式块并重排，整段公式才会被整体擦除、整体手写。
        let prefix_chars = {
            let mut chars: Vec<CharBox> = Vec::new();
            for (index, line) in page.lines.iter().enumerate() {
                if index == lower_index || line.chars.is_empty() || used[index] {
                    continue;
                }
                for ch in line.chars.iter().copied() {
                    if ch.quad.x1 > bar.x0 + 0.02 * size {
                        continue;
                    }
                    // 同一条公式行的竖向窗口：上面放宽到 1.6em 收上标，
                    // 下面放到 1.2em 收主基线和它的下标；分母行按行号单独排除。
                    if bar.y - ch.baseline > 1.6 * size {
                        continue;
                    }
                    if ch.baseline - bar.y > 1.2 * size {
                        continue;
                    }
                    chars.push(ch);
                }
            }
            sort_chars(&mut chars);
            // 一条行里可能并排两个公式（“σx = ..., σy = ...”）。前缀不能越过
            // 分隔逗号/分号，否则后一个公式块会把前一个整段吞进来重画。
            let mut stop_x = f32::MIN;
            for ch in &chars {
                if matches!(ch.ch, ',' | '，' | ';' | '；') {
                    stop_x = stop_x.max(ch.quad.x1);
                }
            }
            if stop_x > f32::MIN {
                chars.retain(|ch| ch.quad.x0 > stop_x);
            }
            // 从横线往左收，遇到超过 1.2em 的空档就停，避免把同行的其他正文卷进来。
            let mut keep_from = chars.len();
            let mut prev_x1: Option<f32> = None;
            for (position, ch) in chars.iter().enumerate().rev() {
                if let Some(prev) = prev_x1 {
                    if prev - ch.quad.x1 > 1.2 * size {
                        keep_from = position + 1;
                        break;
                    }
                }
                prev_x1 = Some(ch.quad.x1);
                keep_from = position;
            }
            let chars = chars[keep_from.min(chars.len())..].to_vec();
            // 没有等号就不是 “公式标签”，宁可不动，也不把普通正文误当公式排版。
            if chars.iter().any(|ch| ch.ch == '=') {
                chars
            } else {
                Vec::new()
            }
        };

        // 前缀可能跨行（C 和下标 x 在一行、上标 shoe 和等号在另一行），
        // 这些行也必须标记为已处理，否则正常落笔会把它们再画一遍。
        for ch in &prefix_chars {
            if let Some((index, _)) = page.lines.iter().enumerate().find(|(_, line)| {
                line.chars.iter().any(|c| {
                    c.ch == ch.ch && c.quad.x0 == ch.quad.x0 && c.quad.y0 == ch.quad.y0
                })
            }) {
                if index != lower_index {
                    line_indices.push(index);
                }
            }
        }

        for (index, line) in page.lines.iter().enumerate() {
            if line.chars.is_empty() || used[index] {
                continue;
            }
            // 同一行里可能同时有 “ax =” 标签和分子；必须按字符基线分，
            // 不能按整行基线分。
            let mut num_here: Vec<CharBox> = Vec::new();
            let mut den_here: Vec<CharBox> = Vec::new();
            for ch in line.chars.iter().copied() {
                if ch.quad.x1 < bar.x0 - margin || ch.quad.x0 > bar.x1 + margin {
                    continue;
                }
                // 标签字符已经单独收进 prefix，不能再当分子/分母。
                if index == upper_index && ch.quad.x1 <= bar.x0 + 0.02 * size {
                    continue;
                }
                if ch.baseline < bar.y - 0.05 * size {
                    if bar.y - ch.baseline <= 1.5 * size {
                        num_here.push(ch);
                    }
                } else if ch.baseline > bar.y + 0.05 * size {
                    if ch.baseline - bar.y <= 1.5 * size {
                        den_here.push(ch);
                    }
                }
            }
            if num_here.is_empty() && den_here.is_empty() {
                continue;
            }
            numerator.extend(num_here);
            denominator.extend(den_here);
            line_indices.push(index);
        }

        if numerator.is_empty() || denominator.is_empty() {
            continue;
        }

        let mut block_bbox = RectPt {
            x0: bar.x0,
            y0: bar.y - bar.thickness * 0.5,
            x1: bar.x1,
            y1: bar.y + bar.thickness * 0.5,
        };
        // 标签、分子、分母都要进 block bbox，擦除和覆盖率判定才覆盖整段公式。
        for ch in prefix_chars
            .iter()
            .chain(numerator.iter())
            .chain(denominator.iter())
        {
            block_bbox = block_bbox.union(&ch.quad);
        }
        let block_size = prefix_chars
            .iter()
            .chain(numerator.iter())
            .chain(denominator.iter())
            .map(|ch| ch.size)
            .fold(0.0f32, f32::max)
            .max(1.0);

        sort_chars(&mut numerator);
        sort_chars(&mut denominator);
        let Some(num_node) = build_node(&mut numerator) else {
            continue;
        };
        let Some(den_node) = build_node(&mut denominator) else {
            continue;
        };
        let frac = MathNode::Frac(Box::new(num_node), Box::new(den_node));
        // 墨色要在 prefix_chars 被移进节点之前取
        let color = prefix_chars
            .first()
            .or_else(|| numerator.first())
            .map(|ch| ch.color)
            .unwrap_or(INK_BLACK);
        let node = if prefix_chars.is_empty() {
            frac
        } else {
            let mut prefix = prefix_chars;
            let Some(prefix_node) = build_node(&mut prefix) else {
                continue;
            };
            MathNode::Row(vec![prefix_node, frac])
        };

        line_indices.sort_unstable();
        line_indices.dedup();
        for &index in &line_indices {
            used[index] = true;
        }
        blocks.push(MathBlock {
            bbox: block_bbox,
            node,
            size: block_size,
            bar,
            line_indices,
            color,
        });
    }

    blocks
}

fn is_big_operator_char(ch: char) -> bool {
    matches!(ch, '∑' | 'Σ' | '∫' | '∬' | '∭' | '∮' | '∏')
}

/// 自带横线的字形：大运算符的上下横、等号、减号。它们都能被 find_bar
/// 误认成分数线，必须按字形范围排除。
fn is_rule_glyph(ch: char) -> bool {
    is_big_operator_char(ch) || matches!(ch, '=' | '-' | '−' | '—' | '_')
}

/// 横线是否落在某个自带横线的字形范围内（即字形自带的横，不是分数线）。
fn bar_inside_operator(bar: &RuleSegment, line: &TextLine, size: f32) -> bool {
    line.chars.iter().any(|ch| {
        is_rule_glyph(ch.ch)
            && bar.x0 >= ch.quad.x0 - 0.2 * size
            && bar.x1 <= ch.quad.x1 + 0.2 * size
    })
}

fn line_baseline(line: &TextLine) -> f32 {
    line.chars
        .iter()
        .map(|ch| ch.baseline)
        .fold(line.bbox.y1, f32::max)
}

fn line_size(line: &TextLine) -> f32 {
    line.chars.iter().map(|ch| ch.size).fold(line.size, f32::max)
}

fn x_overlap(upper: &TextLine, lower: &TextLine) -> bool {
    let x0 = upper.bbox.x0.max(lower.bbox.x0);
    let x1 = upper.bbox.x1.min(lower.bbox.x1);
    let width = upper.bbox.width().min(lower.bbox.width());
    x1 - x0 > (width * 0.25).max(1.0)
}

/// 在两条基线之间找一条连续的暗横线。
fn find_bar(
    raster: &RgbImage,
    upper: &TextLine,
    lower: &TextLine,
    size: f32,
) -> Option<RuleSegment> {
    // 分式横线可能比分子和分母都宽，必须扫两行的并集并留一点余量；
    // 只扫分子行会在 “h/Γ” 这种窄分子上把横线右端截掉，直接找不到分式。
    let pad = 0.3 * size;
    let x0 = upper.bbox.x0.min(lower.bbox.x0) - pad;
    let x1 = upper.bbox.x1.max(lower.bbox.x1) + pad;
    if x1 - x0 < 4.0 {
        return None;
    }
    // 不能从基线开始扫：Word 的公式行会把 ax 标签和分子放在同一行里，
    // 行的最大基线可能正好压在横线上。直接扫两行的完整纵向范围。
    let y_start = ((upper.bbox.y0 as f64 * SCALE).ceil() as i64 + 1).max(0);
    let y_end = ((lower.bbox.y1 as f64 * SCALE).floor() as i64 - 1)
        .min(raster.height() as i64 - 1);
    if y_end <= y_start {
        return None;
    }
    let px0 = ((x0 as f64 * SCALE).ceil() as i64).max(0);
    let px1 = ((x1 as f64 * SCALE).floor() as i64).min(raster.width() as i64);
    if px1 - px0 < 12 {
        return None;
    }
    // 单字符分式的横线只有 0.6em 左右宽，不能按分母宽度的 60% 取；
    // 取 35% 并保底 10px，既能看到短横线，也不会把普通文字笔画当分数线。
    let lower_width_px = (lower.bbox.width() as f64 * SCALE).max(1.0);
    let min_run = ((lower_width_px * 0.35) as i64).max(10);

    // 一行里可能同时有分数线、等号、根号横梁；不能只挑“最长”，
    // 否则旁边的等号/文字横笔会被当成横线。用分母行中心做锚，
    // 只接受与分母中心对齐的候选，再取最长的一条。
    let lower_center = (lower.bbox.x0 + lower.bbox.x1) as f64 * 0.5 * SCALE;
    let tolerance = size as f64 * SCALE;
    let mut best: Option<(i64, i64, i64, i64)> = None;
    for y in y_start..=y_end {
        let (run, rx0, rx1) = row_best(raster, y, px0, px1);
        if run < min_run {
            continue;
        }
        let center = (rx0 + rx1) as f64 * 0.5;
        if (center - lower_center).abs() > tolerance {
            continue;
        }
        if best.map_or(true, |(best_run, _, _, _)| run > best_run) {
            best = Some((run, y, rx0, rx1));
        }
    }
    let (_, y, bar_x0, bar_x1) = best?;

    let mut top = y;
    while top > y_start && row_best(raster, top - 1, px0, px1).0 >= min_run {
        top -= 1;
    }
    let mut bottom = y;
    while bottom < y_end && row_best(raster, bottom + 1, px0, px1).0 >= min_run {
        bottom += 1;
    }
    let thickness = (bottom - top + 1) as f32 / SCALE as f32;
    if thickness > 0.18 * size {
        return None;
    }

    Some(RuleSegment {
        x0: bar_x0 as f32 / SCALE as f32,
        x1: bar_x1 as f32 / SCALE as f32,
        y: ((top + bottom) as f32 * 0.5) / SCALE as f32,
        thickness,
    })
}

/// 一行里最长暗像素段的 (长度, 起点, 终点)，终点不含。
fn row_best(raster: &RgbImage, y: i64, x0: i64, x1: i64) -> (i64, i64, i64) {
    let mut run = 0i64;
    let mut best = 0i64;
    let mut best_start = x0;
    let mut best_end = x0;
    for x in x0..x1 {
        let pixel = raster.get_pixel(x as u32, y as u32);
        let luminance =
            pixel[0] as u32 * 299 + pixel[1] as u32 * 587 + pixel[2] as u32 * 114;
        if luminance < 150_000 {
            run += 1;
            if run > best {
                best = run;
                best_end = x + 1;
                best_start = best_end - best;
            }
        } else {
            run = 0;
        }
    }
    (best, best_start, best_end)
}

fn sort_chars(chars: &mut [CharBox]) {
    chars.sort_by(|a, b| {
        a.quad
            .x0
            .partial_cmp(&b.quad.x0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.size
                    .partial_cmp(&a.size)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
}

fn build_node(chars: &mut Vec<CharBox>) -> Option<MathNode> {
    if chars.is_empty() {
        return None;
    }
    sort_chars(chars);
    let size = chars.iter().map(|ch| ch.size).fold(0.0f32, f32::max);
    if size <= 0.0 {
        return None;
    }
    let nodes = build_level(chars, size);
    if nodes.is_empty() {
        None
    } else if nodes.len() == 1 {
        nodes.into_iter().next()
    } else {
        Some(MathNode::Row(nodes))
    }
}

/// 同一层里按字号识别脚本：更小的连续字符是前一段基字的上下标。
fn build_script(chars: &[CharBox]) -> Option<MathNode> {
    if chars.is_empty() {
        return None;
    }
    let size = chars.iter().map(|c| c.size).fold(0.0f32, f32::max);
    if size <= 0.0 {
        return None;
    }
    let mut nodes = build_level_inner(chars, size, true);
    if nodes.is_empty() {
        None
    } else if nodes.len() == 1 {
        nodes.pop()
    } else {
        Some(MathNode::Row(nodes))
    }
}

fn build_level(chars: &[CharBox], level_size: f32) -> Vec<MathNode> {
    build_level_inner(chars, level_size, false)
}

fn build_level_inner(chars: &[CharBox], level_size: f32, compact: bool) -> Vec<MathNode> {
    let mut out: Vec<MathNode> = Vec::new();
    let mut i = 0usize;
    let mut base_start = 0usize;
    let mut last_x1: Option<f32> = None;

    while i < chars.len() {
        let ch = &chars[i];
        if ch.size < level_size * 0.85 {
            let start = i;
            while i < chars.len() && chars[i].size < level_size * 0.85 {
                i += 1;
            }
            let run = &chars[start..i];
            if run.is_empty() {
                continue;
            }
            let run_size = run.iter().map(|c| c.size).fold(0.0f32, f32::max);
            if run_size <= 0.0 {
                continue;
            }
            let ref_baseline = if start > 0 {
                chars[start - 1].baseline
            } else {
                run[0].baseline
            };
            // 小字里可能同时有上标和下标（C 的 shoe 和 x）。必须按基线拆开，
            // 不能拿整段平均基线判断，否则会把上下标压成一串平排小字。
            let sup_run: Vec<CharBox> = run
                .iter()
                .copied()
                .filter(|c| c.baseline < ref_baseline - 0.10 * level_size)
                .collect();
            let sub_run: Vec<CharBox> = run
                .iter()
                .copied()
                .filter(|c| c.baseline > ref_baseline + 0.10 * level_size)
                .collect();
            let mid_run: Vec<CharBox> = run
                .iter()
                .copied()
                .filter(|c| (c.baseline - ref_baseline).abs() <= 0.10 * level_size)
                .collect();
            let sup_node = build_script(&sup_run);
            let sub_node = build_script(&sub_run);

            let base_nodes: Vec<MathNode> = out.split_off(base_start);
            if base_nodes.is_empty() {
                if let Some(node) = sup_node {
                    out.push(node);
                }
                if let Some(node) = sub_node {
                    out.push(node);
                }
            } else {
                let base = if base_nodes.len() == 1 {
                    base_nodes.into_iter().next().unwrap()
                } else {
                    MathNode::Row(base_nodes)
                };
                match (sup_node, sub_node) {
                    (Some(sup), Some(sub)) => {
                        out.push(MathNode::Scripts(Box::new(base), Box::new(sup), Box::new(sub)))
                    }
                    (Some(sup), None) => {
                        out.push(MathNode::Sup(Box::new(base), Box::new(sup)))
                    }
                    (None, Some(sub)) => {
                        out.push(MathNode::Sub(Box::new(base), Box::new(sub)))
                    }
                    (None, None) => out.push(base),
                }
            }
            if !mid_run.is_empty() {
                out.extend(build_level_inner(&mid_run, run_size, compact));
                last_x1 = mid_run.last().map(|c| c.quad.x1);
            }
            base_start = out.len();
            last_x1 = run.last().map(|c| c.quad.x1);
            continue;
        }

        if !compact {
            if let Some(prev) = last_x1 {
                let gap = ch.quad.x0 - prev;
                if gap > 0.08 * level_size && gap < 0.6 * level_size {
                    out.push(MathNode::Space(gap / level_size));
                }
            }
        }

        if ch.size > 0.0 {
            out.push(MathNode::Glyph(MathGlyph {
                ch: normalize_char(ch.ch),
                adv: (ch.quad.width() / ch.size).clamp(0.15, 1.5),
                height: ((ch.baseline - ch.quad.y0) / ch.size).clamp(0.0, 1.5),
                depth: ((ch.quad.y1 - ch.baseline) / ch.size).clamp(0.0, 0.8),
            }));
        }
        last_x1 = Some(ch.quad.x1);
        i += 1;
    }

    out
}

pub fn normalize_char(ch: char) -> char {
    match ch {
        // Word 公式里的点乘有多种码位，字库只收 U+00B7。
        '\u{22C5}' | '\u{2219}' => '·',
        _ => ch,
    }
}

pub fn layout(node: &MathNode, size: f32) -> MathBox {
    match node {
        MathNode::Glyph(glyph) => MathBox {
            width: glyph.adv * size,
            height: glyph.height * size,
            depth: glyph.depth * size,
            items: vec![MathItem::Glyph(MathItemGlyph {
                ch: glyph.ch,
                adv: glyph.adv,
                height: glyph.height,
                depth: glyph.depth,
                x: 0.0,
                y: 0.0,
                size,
            })],
        },
        MathNode::Space(width) => MathBox {
            width: *width * size,
            height: 0.0,
            depth: 0.0,
            items: Vec::new(),
        },
        MathNode::Row(children) => {
            let mut x = 0.0;
            let mut height = 0.0f32;
            let mut depth = 0.0f32;
            let mut items = Vec::new();
            for child in children {
                let child_box = layout(child, size);
                items.extend(shift_items(&child_box.items, x, 0.0));
                x += child_box.width;
                height = height.max(child_box.height);
                depth = depth.max(child_box.depth);
            }
            MathBox { width: x, height, depth, items }
        }
        MathNode::Sup(base, sup) => {
            let base_box = layout(base, size);
            let sup_box = layout(sup, size * SCRIPT);
            let shift = SHIFT * size;
            let mut items = base_box.items.clone();
            items.extend(shift_items(&sup_box.items, base_box.width, shift));
            MathBox {
                width: base_box.width.max(base_box.width + sup_box.width),
                height: base_box.height.max(shift + sup_box.height),
                depth: base_box.depth,
                items,
            }
        }
        MathNode::Sub(base, sub) => {
            let base_box = layout(base, size);
            let sub_box = layout(sub, size * SCRIPT);
            let shift = -SUB_SHIFT * size;
            let mut items = base_box.items.clone();
            items.extend(shift_items(&sub_box.items, base_box.width, shift));
            MathBox {
                width: base_box.width.max(base_box.width + sub_box.width),
                height: base_box.height,
                depth: base_box.depth.max(-shift + sub_box.depth),
                items,
            }
        }
        MathNode::Scripts(base, sup, sub) => {
            let base_box = layout(base, size);
            let sup_box = layout(sup, size * SCRIPT);
            let sub_box = layout(sub, size * SCRIPT);
            let up = SHIFT * size;
            let down = -SUB_SHIFT * size;
            let mut items = base_box.items.clone();
            items.extend(shift_items(&sup_box.items, base_box.width, up));
            items.extend(shift_items(&sub_box.items, base_box.width, down));
            MathBox {
                width: base_box.width + sup_box.width.max(sub_box.width),
                height: base_box.height.max(up + sup_box.height),
                depth: base_box.depth.max(-down + sub_box.depth),
                items,
            }
        }
        MathNode::Frac(num, den) => {
            let sub_size = size * FRAC_SCALE;
            let num_box = layout(num, sub_size);
            let den_box = layout(den, sub_size);
            let width = num_box.width.max(den_box.width) + 2.0 * PAD * size;
            let thick = RULE * size;
            let axis = AXIS * size;
            let num_base = axis + GAP * size + num_box.depth;
            let den_top = axis - GAP * size - thick * 0.5;
            let den_base = den_top - den_box.height;
            let mut items = shift_items(
                &num_box.items,
                (width - num_box.width) * 0.5,
                num_base,
            );
            items.extend(shift_items(
                &den_box.items,
                (width - den_box.width) * 0.5,
                den_base,
            ));
            items.push(MathItem::Rule(MathItemRule {
                x0: 0.0,
                x1: width,
                y: axis,
                thickness: thick,
            }));
            MathBox {
                width,
                height: num_base + num_box.height,
                depth: den_box.height + den_box.depth - den_top,
                items,
            }
        }
    }
}

fn shift_items(items: &[MathItem], dx: f32, dy: f32) -> Vec<MathItem> {
    items
        .iter()
        .map(|item| match item {
            MathItem::Glyph(glyph) => MathItem::Glyph(MathItemGlyph {
                x: glyph.x + dx,
                y: glyph.y + dy,
                ..*glyph
            }),
            MathItem::Rule(rule) => MathItem::Rule(MathItemRule {
                x0: rule.x0 + dx,
                x1: rule.x1 + dx,
                y: rule.y + dy,
                ..*rule
            }),
        })
        .collect()
}

/// 盒子在 em 坐标下的 (x0, x1, y0, y1)，y 向上。
pub fn bounds(boxed: &MathBox) -> (f32, f32, f32, f32) {
    let mut x0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y0 = f32::INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for item in &boxed.items {
        match item {
            MathItem::Glyph(glyph) => {
                x0 = x0.min(glyph.x);
                x1 = x1.max(glyph.x + glyph.adv * glyph.size);
                y0 = y0.min(glyph.y - glyph.depth * glyph.size);
                y1 = y1.max(glyph.y + glyph.height * glyph.size);
            }
            MathItem::Rule(rule) => {
                x0 = x0.min(rule.x0);
                x1 = x1.max(rule.x1);
                y0 = y0.min(rule.y - rule.thickness * 0.5);
                y1 = y1.max(rule.y + rule.thickness * 0.5);
            }
        }
    }
    if !x0.is_finite() {
        (0.0, boxed.width, -boxed.depth, boxed.height)
    } else {
        (x0, x1, y0, y1)
    }
}
