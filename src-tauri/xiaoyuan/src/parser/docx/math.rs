//! OMML → 逐字几何。
//!
//! 输出不是语义树，而是「每个字符放在哪、多大、基线偏移多少」+「分数线/根号横梁」，
//! 与 PDF 文本层的形态一致：转换器靠字号变小、基线偏移识别上下标，靠栅格里的
//! 暗色横段识别分数线。

use super::ast::{MathExpr, MathRun};
use super::font::Font;

#[derive(Clone, Debug)]
pub struct MChar {
    pub ch: char,
    pub x: f32,
    /// 相对公式基线的偏移（pt，y 向下）
    pub dy: f32,
    pub size: f32,
    pub bold: bool,
}

#[derive(Clone, Debug)]
pub struct MRule {
    pub x0: f32,
    pub x1: f32,
    pub dy: f32,
    pub thickness: f32,
}

#[derive(Clone, Debug, Default)]
pub struct MBox {
    pub width: f32,
    pub chars: Vec<MChar>,
    pub rules: Vec<MRule>,
}

impl MBox {
    pub fn ascent(&self) -> f32 {
        let mut ascent = 0.0f32;
        for item in &self.chars {
            ascent = ascent.max(0.88 * item.size - item.dy);
        }
        for rule in &self.rules {
            ascent = ascent.max(-rule.dy + rule.thickness * 0.5);
        }
        ascent
    }

    pub fn descent(&self) -> f32 {
        let mut descent = 0.0f32;
        for item in &self.chars {
            descent = descent.max(0.12 * item.size + item.dy);
        }
        for rule in &self.rules {
            descent = descent.max(rule.dy + rule.thickness * 0.5);
        }
        descent
    }

    pub fn height(&self) -> f32 {
        self.ascent() + self.descent()
    }

    fn shift(&mut self, dx: f32, dy: f32) {
        for item in &mut self.chars {
            item.x += dx;
            item.dy += dy;
        }
        for rule in &mut self.rules {
            rule.x0 += dx;
            rule.x1 += dx;
            rule.dy += dy;
        }
    }
}

/// 顶层入口：`size` 是正文公式字号（pt）。
pub fn layout(expr: &MathExpr, size: f32, font: &Font) -> MBox {
    layout_expr(expr, size.max(1.0), 0, font)
}

fn layout_expr(expr: &MathExpr, size: f32, frac_level: u32, font: &Font) -> MBox {
    match expr {
        MathExpr::Row(items) => {
            let boxes = items
                .iter()
                .map(|item| layout_expr(item, size, frac_level, font))
                .collect();
            hcat(boxes, 0.0)
        }
        MathExpr::Run(run) => run_box(run, size, font),
        MathExpr::Frac { num, den, bar } => {
            let child_size = if frac_level == 0 { size } else { size * 0.7 };
            let mut num = layout_expr(num, child_size, frac_level + 1, font);
            let mut den = layout_expr(den, child_size, frac_level + 1, font);

            let thickness = 0.055 * size;
            let gap = 0.15 * size;
            let axis = -0.28 * size;
            let bar_h = if *bar { thickness } else { 0.0 };
            let num_h = num.height();
            let den_h = den.height();
            let total = num_h + gap + bar_h + gap + den_h;
            let top = axis - total * 0.5;
            let width = num.width.max(den.width);

            let num_dy = top + num.ascent();
            let den_dy = top + num_h + gap + bar_h + gap + den.ascent();
            let num_dx = (width - num.width) * 0.5;
            let den_dx = (width - den.width) * 0.5;
            num.shift(num_dx, num_dy);
            den.shift(den_dx, den_dy);

            let mut chars = Vec::new();
            chars.extend(num.chars);
            chars.extend(den.chars);
            let mut rules = Vec::new();
            if *bar {
                rules.push(MRule {
                    x0: 0.0,
                    x1: width,
                    dy: top + num_h + gap + thickness * 0.5,
                    thickness,
                });
            }
            MBox {
                width,
                chars,
                rules,
            }
        }
        MathExpr::Script { base, sub, sup } => {
            let mut base = layout_expr(base, size, frac_level, font);
            let base_width = base.width;
            let script_size = size * 0.7;
            let mut chars = Vec::new();
            let mut rules = Vec::new();
            chars.append(&mut base.chars);
            rules.append(&mut base.rules);

            let mut script_width = 0.0f32;
            if let Some(sup) = sup {
                let mut sup = layout_expr(sup, script_size, frac_level, font);
                script_width = script_width.max(sup.width);
                sup.shift(base_width + 0.04 * size, -0.42 * size);
                chars.extend(sup.chars);
                rules.extend(sup.rules);
            }
            if let Some(sub) = sub {
                let mut sub = layout_expr(sub, script_size, frac_level, font);
                script_width = script_width.max(sub.width);
                sub.shift(base_width + 0.04 * size, 0.18 * size);
                chars.extend(sub.chars);
                rules.extend(sub.rules);
            }
            let width = base_width
                + if script_width > 0.0 {
                    script_width + 0.04 * size
                } else {
                    0.0
                };
            MBox {
                width,
                chars,
                rules,
            }
        }
        MathExpr::Radical { degree, body } => {
            let mut body = layout_expr(body, size, frac_level, font);
            let body_ascent = body.ascent();
            let body_height = body.height();
            let rad_size = (body_height * 0.92).max(size);
            let radical_adv = font.advance_pt('√', rad_size);

            let mut chars = Vec::new();
            let mut rules = Vec::new();
            let mut indent = 0.0f32;
            if let Some(degree) = degree {
                let mut degree = layout_expr(degree, size * 0.7, frac_level, font);
                indent = degree.width * 0.4;
                degree.shift(0.0, -body_ascent - 0.62 * size);
                chars.extend(degree.chars);
                rules.extend(degree.rules);
            }
            chars.push(MChar {
                ch: '√',
                x: indent,
                dy: -body_ascent + 0.88 * rad_size,
                size: rad_size,
                bold: false,
            });
            let body_x = indent + radical_adv;
            body.shift(body_x, 0.0);
            let width = body_x + body.width;
            chars.extend(body.chars);
            rules.extend(body.rules);
            rules.push(MRule {
                x0: body_x,
                x1: width,
                dy: -body_ascent - 0.02 * size,
                thickness: 0.05 * size,
            });
            MBox {
                width,
                chars,
                rules,
            }
        }
        MathExpr::Nary {
            chr,
            sub,
            sup,
            body,
        } => {
            let mut body = layout_expr(body, size, frac_level, font);
            let body_height = body.height();
            let op_size = (body_height * 0.95).max(size * 1.15);
            let op_adv = font.advance_pt(*chr, op_size);
            let script_size = size * 0.7;
            let script_x = op_adv * 0.92;

            let mut chars = vec![MChar {
                ch: *chr,
                x: 0.0,
                dy: 0.0,
                size: op_size,
                bold: false,
            }];
            let mut rules = Vec::new();
            let mut script_width = 0.0f32;
            if let Some(sup) = sup {
                let mut sup = layout_expr(sup, script_size, frac_level, font);
                script_width = script_width.max(sup.width);
                sup.shift(script_x, -0.45 * size);
                chars.extend(sup.chars);
                rules.extend(sup.rules);
            }
            if let Some(sub) = sub {
                let mut sub = layout_expr(sub, script_size, frac_level, font);
                script_width = script_width.max(sub.width);
                sub.shift(script_x, 0.28 * size);
                chars.extend(sub.chars);
                rules.extend(sub.rules);
            }
            let body_x = script_x + script_width + 0.06 * size;
            body.shift(body_x, 0.0);
            let width = body_x + body.width;
            chars.extend(body.chars);
            rules.extend(body.rules);
            MBox {
                width,
                chars,
                rules,
            }
        }
        MathExpr::Delim { open, close, parts } => {
            let mut inner = Vec::with_capacity(parts.len() * 2);
            for (index, part) in parts.iter().enumerate() {
                if index > 0 {
                    inner.push(MathExpr::Run(MathRun {
                        text: "|".to_owned(),
                        scale: 1.0,
                        italic: false,
                        bold: false,
                        upright: true,
                    }));
                }
                inner.push(part.clone());
            }
            let mut body = layout_expr(&MathExpr::Row(inner), size, frac_level, font);
            let body_height = body.height();
            let delim_size = (body_height * 0.95).max(size);
            let open_adv = if *open == '\0' {
                0.0
            } else {
                font.advance_pt(*open, delim_size)
            };
            let close_adv = if *close == '\0' {
                0.0
            } else {
                font.advance_pt(*close, delim_size)
            };

            let mut chars = Vec::new();
            let mut rules = Vec::new();
            if *open != '\0' {
                chars.push(MChar {
                    ch: *open,
                    x: 0.0,
                    dy: 0.0,
                    size: delim_size,
                    bold: false,
                });
            }
            body.shift(open_adv, 0.0);
            let width = open_adv + body.width + close_adv;
            chars.extend(body.chars);
            rules.extend(body.rules);
            if *close != '\0' {
                chars.push(MChar {
                    ch: *close,
                    x: width - close_adv,
                    dy: 0.0,
                    size: delim_size,
                    bold: false,
                });
            }
            MBox {
                width,
                chars,
                rules,
            }
        }
        MathExpr::Matrix(rows) => {
            let cell_size = size * 0.9;
            let mut grid: Vec<Vec<MBox>> = Vec::with_capacity(rows.len());
            for row in rows {
                grid.push(
                    row.iter()
                        .map(|cell| layout_expr(cell, cell_size, frac_level, font))
                        .collect(),
                );
            }
            if grid.is_empty() {
                return MBox::default();
            }
            let columns = grid.iter().map(|row| row.len()).max().unwrap_or(0);
            let mut col_widths = vec![0.0f32; columns];
            for row in &grid {
                for (index, cell) in row.iter().enumerate() {
                    col_widths[index] = col_widths[index].max(cell.width);
                }
            }
            let col_gap = 0.6 * size;
            let row_gap = 0.35 * size;
            let mut row_heights = Vec::with_capacity(grid.len());
            for row in &grid {
                let height = row
                    .iter()
                    .map(|cell| cell.ascent() + cell.descent())
                    .fold(0.0f32, f32::max);
                row_heights.push(height);
            }
            let total_width = col_widths.iter().sum::<f32>()
                + col_gap * (columns.saturating_sub(1)) as f32;
            let total_height = row_heights.iter().sum::<f32>()
                + row_gap * (grid.len().saturating_sub(1)) as f32;

            let mut chars = Vec::new();
            let mut rules = Vec::new();
            let mut y = -0.28 * size - total_height * 0.5;
            for (row_index, row) in grid.into_iter().enumerate() {
                let mut x = 0.0;
                for (col_index, mut cell) in row.into_iter().enumerate() {
                    let col_width = col_widths[col_index];
                    let ascent = cell.ascent();
                    let descent = cell.descent();
                    let baseline =
                        y + (row_heights[row_index] - ascent - descent) * 0.5 + ascent;
                    let dx = x + (col_width - cell.width) * 0.5;
                    cell.shift(dx, baseline);
                    chars.extend(cell.chars);
                    rules.extend(cell.rules);
                    x += col_width + col_gap;
                }
                y += row_heights[row_index] + row_gap;
            }
            MBox {
                width: total_width,
                chars,
                rules,
            }
        }
        MathExpr::Accent { chr, body } => {
            let mut body = layout_expr(body, size, frac_level, font);
            let accent_size = size * 0.9;
            let accent_adv = font.advance_pt(*chr, accent_size);
            let width = body.width.max(accent_adv);
            let body_dx = (width - body.width) * 0.5;
            let accent_dy = -body.ascent() - 0.35 * size;
            body.shift(body_dx, 0.0);
            let mut chars = body.chars;
            let rules = body.rules;
            chars.push(MChar {
                ch: *chr,
                x: (width - accent_adv) * 0.5,
                dy: accent_dy,
                size: accent_size,
                bold: false,
            });
            MBox {
                width,
                chars,
                rules,
            }
        }
        MathExpr::Bar { top, body } => {
            let mut body = layout_expr(body, size, frac_level, font);
            let width = body.width;
            let thickness = 0.05 * size;
            let dy = if *top {
                -body.ascent() - 0.08 * size
            } else {
                body.descent() + 0.08 * size
            };
            body.rules.push(MRule {
                x0: 0.0,
                x1: width,
                dy,
                thickness,
            });
            MBox {
                width,
                chars: body.chars,
                rules: body.rules,
            }
        }
        MathExpr::Func { name, arg } => {
            let mut name = layout_expr(name, size, frac_level, font);
            let mut arg = layout_expr(arg, size, frac_level, font);
            let gap = 0.06 * size;
            let name_width = name.width;
            let width = name_width + gap + arg.width;
            arg.shift(name_width + gap, 0.0);
            let mut chars = std::mem::take(&mut name.chars);
            let mut rules = std::mem::take(&mut name.rules);
            chars.extend(arg.chars);
            rules.extend(arg.rules);
            MBox {
                width,
                chars,
                rules,
            }
        }
        MathExpr::Limit { above, base, limit } => {
            let mut base = layout_expr(base, size, frac_level, font);
            let mut limit = layout_expr(limit, size * 0.7, frac_level, font);
            let width = base.width.max(limit.width);
            let base_dx = (width - base.width) * 0.5;
            let limit_dx = (width - limit.width) * 0.5;
            let dy = if *above {
                -base.ascent() - 0.12 * size - limit.descent()
            } else {
                base.descent() + 0.12 * size + limit.ascent()
            };
            base.shift(base_dx, 0.0);
            limit.shift(limit_dx, dy);
            let mut chars = base.chars;
            let mut rules = base.rules;
            chars.extend(limit.chars);
            rules.extend(limit.rules);
            MBox {
                width,
                chars,
                rules,
            }
        }
        MathExpr::EqArr(parts) => {
            let boxes: Vec<MBox> = parts
                .iter()
                .map(|part| layout_expr(part, size, frac_level, font))
                .collect();
            if boxes.is_empty() {
                return MBox::default();
            }
            let width = boxes.iter().map(|item| item.width).fold(0.0f32, f32::max);
            let gap = 0.25 * size;
            let mut chars = Vec::new();
            let mut rules = Vec::new();
            let mut baseline = 0.0f32;
            for mut item in boxes {
                let ascent = item.ascent();
                let descent = item.descent();
                item.shift(0.0, baseline);
                baseline += ascent + descent + gap;
                chars.extend(item.chars);
                rules.extend(item.rules);
            }
            MBox {
                width,
                chars,
                rules,
            }
        }
    }
}

fn run_box(run: &MathRun, size: f32, font: &Font) -> MBox {
    let size = size * run.scale;
    let mut chars = Vec::new();
    let mut x = 0.0f32;
    for ch in run.text.chars() {
        if ch.is_whitespace() {
            x += font.advance_pt(' ', size);
            continue;
        }
        chars.push(MChar {
            ch,
            x,
            dy: 0.0,
            size,
            bold: run.bold,
        });
        x += font.advance_pt(ch, size);
    }
    MBox {
        width: x,
        chars,
        rules: Vec::new(),
    }
}

fn hcat(boxes: Vec<MBox>, gap: f32) -> MBox {
    let count = boxes.len();
    let mut width = 0.0f32;
    let mut chars = Vec::new();
    let mut rules = Vec::new();
    for (index, mut item) in boxes.into_iter().enumerate() {
        item.shift(width, 0.0);
        width += item.width;
        chars.extend(item.chars);
        rules.extend(item.rules);
        if index + 1 < count {
            width += gap;
        }
    }
    MBox {
        width,
        chars,
        rules,
    }
}
