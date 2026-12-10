//! 块级排版：段落 / 表格 / 图片 → 每页的文本行与绘制指令。
//!
//! 坐标系与 PDF 文本层一致：pt、左上角原点、y 向下。公式的「多行」不是一次排版，
//! 而是把不同基线偏移的字符拆成独立 TextLine，交给转换器按相邻碎片行合并。

use super::ast::{Align, Block, Doc, ImageRun, Inline, Paragraph, Table, TextRun};
use super::font::Font;
use super::math::{self, MBox};
use crate::model::{CharBox, RectPt, TextLine, INK_BLACK};

const LINE_FACTOR: f32 = 1.25;
const CELL_PAD_PT: f32 = 3.0;
const BORDER_PT: f32 = 0.5;
const TAB_PT: f32 = 28.35;

#[derive(Clone, Debug)]
pub enum Op {
    /// 实心矩形：高亮底色、分数线、下划线、表格边框
    Rect { rect: RectPt, color: [u8; 3] },
    Glyph {
        ch: char,
        x: f32,
        baseline: f32,
        size: f32,
        color: [u8; 3],
        bold: bool,
    },
    Image { rid: String, rect: RectPt },
}

#[derive(Clone, Debug)]
pub struct PlacedPage {
    pub width_pt: f32,
    pub height_pt: f32,
    pub lines: Vec<TextLine>,
    pub ops: Vec<Op>,
}

pub fn layout(doc: &Doc, font: &Font) -> Vec<PlacedPage> {
    let section = doc.section;
    let mut flow = Flow::new(
        font,
        section.width_pt,
        section.height_pt,
        section.margin_left,
        section.margin_top,
        section.width_pt - section.margin_left - section.margin_right,
        section.height_pt - section.margin_bottom,
    );
    flow.layout_blocks(&doc.blocks);
    let mut pages = flow.finish();
    if pages.is_empty() {
        pages.push(PlacedPage {
            width_pt: section.width_pt,
            height_pt: section.height_pt,
            lines: Vec::new(),
            ops: Vec::new(),
        });
    }
    pages
}

struct Flow<'a> {
    font: &'a Font,
    width_pt: f32,
    height_pt: f32,
    left: f32,
    top: f32,
    content_width: f32,
    bottom: f32,
    allow_break: bool,
    pages: Vec<PlacedPage>,
    current: Option<PlacedPage>,
    y: f32,
}

impl<'a> Flow<'a> {
    fn new(
        font: &'a Font,
        width_pt: f32,
        height_pt: f32,
        left: f32,
        top: f32,
        content_width: f32,
        bottom: f32,
    ) -> Self {
        Self {
            font,
            width_pt,
            height_pt,
            left,
            top,
            content_width,
            bottom,
            allow_break: true,
            pages: Vec::new(),
            current: None,
            y: top,
        }
    }

    /// 表格单元格内的子排版：单页、无限高，不触发分页。
    fn sub(font: &'a Font, width: f32) -> Self {
        Self {
            font,
            width_pt: width,
            height_pt: 1.0e7,
            left: 0.0,
            top: 0.0,
            content_width: width,
            bottom: 1.0e7,
            allow_break: false,
            pages: Vec::new(),
            current: None,
            y: 0.0,
        }
    }

    fn finish(mut self) -> Vec<PlacedPage> {
        self.flush_page();
        self.pages
    }

    fn page_mut(&mut self) -> &mut PlacedPage {
        if self.current.is_none() {
            self.current = Some(PlacedPage {
                width_pt: self.width_pt,
                height_pt: self.height_pt,
                lines: Vec::new(),
                ops: Vec::new(),
            });
            self.y = self.top;
        }
        self.current.as_mut().expect("刚创建")
    }

    fn flush_page(&mut self) {
        if let Some(page) = self.current.take() {
            if !page.lines.is_empty() || !page.ops.is_empty() {
                self.pages.push(page);
            }
        }
        self.y = self.top;
    }

    fn ensure_space(&mut self, height: f32) {
        self.page_mut();
        if self.allow_break && self.y + height > self.bottom && self.y > self.top + 0.01 {
            self.flush_page();
            self.page_mut();
        }
    }

    fn new_page(&mut self) {
        if self.allow_break {
            self.flush_page();
            self.page_mut();
        }
    }

    fn layout_blocks(&mut self, blocks: &[Block]) {
        for block in blocks {
            match block {
                Block::Paragraph(paragraph) => self.layout_paragraph(paragraph),
                Block::Table(table) => self.layout_table(table),
            }
        }
    }

    fn layout_paragraph(&mut self, paragraph: &Paragraph) {
        self.y += paragraph.space_before;
        let base_x = self.left + paragraph.indent_left;
        let max_x = self.left + self.content_width - paragraph.indent_right;
        // 首行缩进只作用于第一行；换行后回到 base_x。
        let mut builder = LineBuilder::new(base_x + paragraph.first_line);
        let spacing = paragraph.line_spacing.unwrap_or(1.0).max(0.2);

        for inline in &paragraph.inlines {
            match inline {
                Inline::Text(run) => {
                    for unit in split_units(&run.text) {
                        match unit {
                            TextUnit::Word(word) => {
                                let width = word_width(word, run, self.font);
                                if !builder.empty() && builder.x + width > max_x {
                                    self.place_line(
                                        std::mem::replace(&mut builder, LineBuilder::new(base_x)),
                                        paragraph.align,
                                        spacing,
                                    );
                                }
                                for ch in word.chars() {
                                    builder.push_char(ch, run, self.font);
                                }
                            }
                            TextUnit::Char(ch) => {
                                let width = self.font.advance_pt(ch, run.size_pt);
                                if ch.is_whitespace() {
                                    if builder.empty() {
                                        continue;
                                    }
                                    if builder.x + width > max_x {
                                        // 行尾空格直接丢弃，不单独换行
                                        continue;
                                    }
                                    builder.push_char(ch, run, self.font);
                                    continue;
                                }
                                if !builder.empty() && builder.x + width > max_x {
                                    self.place_line(
                                        std::mem::replace(&mut builder, LineBuilder::new(base_x)),
                                        paragraph.align,
                                        spacing,
                                    );
                                }
                                builder.push_char(ch, run, self.font);
                            }
                        }
                    }
                }
                Inline::Tab => {
                    builder.push_tab(self.font);
                }
                Inline::Break { page } => {
                    if !builder.empty() {
                        self.place_line(
                            std::mem::replace(&mut builder, LineBuilder::new(base_x)),
                            paragraph.align,
                            spacing,
                        );
                    }
                    if *page {
                        self.new_page();
                    } else {
                        self.advance_empty_line(self.default_size(paragraph), spacing);
                    }
                }
                Inline::Image(image) => {
                    let mut image = image.clone();
                    if image.width_pt > self.content_width && image.width_pt > 0.0 {
                        let scale = self.content_width / image.width_pt;
                        image.width_pt *= scale;
                        image.height_pt *= scale;
                    }
                    builder.push_image(image);
                }
                Inline::Math(expr) => {
                    let mbox = math::layout(expr, self.default_size(paragraph), self.font);
                    if !builder.empty() && builder.x + mbox.width > max_x {
                        self.place_line(
                            std::mem::replace(&mut builder, LineBuilder::new(base_x)),
                            paragraph.align,
                            spacing,
                        );
                    }
                    builder.push_math(mbox);
                }
            }
        }

        if !builder.empty() {
            self.place_line(builder, paragraph.align, spacing);
        } else if paragraph.inlines.is_empty() {
            self.advance_empty_line(self.default_size(paragraph), spacing);
        }
        self.y += paragraph.space_after;
    }

    fn default_size(&self, paragraph: &Paragraph) -> f32 {
        paragraph
            .inlines
            .iter()
            .find_map(|inline| match inline {
                Inline::Text(run) => Some(run.size_pt),
                _ => None,
            })
            .unwrap_or(10.5)
    }

    fn advance_empty_line(&mut self, size: f32, spacing: f32) {
        let height = size * LINE_FACTOR * spacing;
        self.ensure_space(height);
        self.y += height;
    }

    fn place_line(&mut self, mut line: LineBuilder, align: Align, spacing: f32) {
        if line.empty() {
            return;
        }
        let used = line.x - line.start_x;
        let target = match align {
            Align::Left => line.start_x,
            Align::Center => self.left + (self.content_width - used) * 0.5,
            Align::Right => self.left + self.content_width - used,
        };
        if (target - line.start_x).abs() > 0.01 {
            line.shift(target - line.start_x);
        }

        let height = (line.ascent + line.descent).max(1.0) * LINE_FACTOR * spacing;
        self.ensure_space(height);
        let baseline = self.y + line.ascent;

        let mut text_lines = Vec::new();
        let mut ops = Vec::new();
        line.build(baseline, self.font, &mut text_lines, &mut ops);

        let page = self.page_mut();
        page.lines.extend(text_lines);
        page.ops.extend(ops);
        self.y += height;
    }

    fn layout_table(&mut self, table: &Table) {
        let columns = table
            .rows
            .iter()
            .map(|row| row.cells.iter().map(|cell| cell.span).sum::<u32>())
            .max()
            .unwrap_or(0) as usize;
        if columns == 0 {
            return;
        }
        let widths = column_widths(table, columns, self.content_width);

        for row in &table.rows {
            let mut cells = Vec::new();
            let mut column = 0usize;
            for cell in &row.cells {
                let span = cell.span.max(1) as usize;
                let span = span.min(columns.saturating_sub(column).max(1));
                let start = column.min(widths.len());
                let end = (column + span).min(widths.len());
                let width = widths[start..end].iter().sum::<f32>();
                let inner = (width - 2.0 * CELL_PAD_PT).max(10.0);
                let mut sub = Flow::sub(self.font, inner);
                sub.layout_blocks(&cell.blocks);
                let cell_pages = sub.finish();
                // 子排版从 y=0 开始，行的最大 y1 就是内容高度。
                let height = cell_pages
                    .iter()
                    .flat_map(|page| page.lines.iter())
                    .map(|line| line.bbox.y1)
                    .fold(0.0f32, f32::max);
                cells.push((column, width, height, cell_pages));
                column += span;
            }

            let row_height = cells
                .iter()
                .map(|(_, _, height, _)| *height)
                .fold(0.0f32, f32::max)
                + 2.0 * CELL_PAD_PT;
            let row_height = row_height.max(12.0 + 2.0 * CELL_PAD_PT);
            self.ensure_space(row_height);
            let row_top = self.y;

            for (column, width, _height, pages) in cells {
                let offset_x = self.left
                    + widths[..column.min(widths.len())].iter().sum::<f32>()
                    + CELL_PAD_PT;
                let offset_y = row_top + CELL_PAD_PT;
                let page = self.page_mut();
                for cell_page in pages {
                    for mut line in cell_page.lines {
                        translate_line(&mut line, offset_x, offset_y);
                        page.lines.push(line);
                    }
                    for mut op in cell_page.ops {
                        translate_op(&mut op, offset_x, offset_y);
                        page.ops.push(op);
                    }
                }
                if table.borders {
                    let left = offset_x - CELL_PAD_PT;
                    push_cell_borders(page, left, row_top, width, row_height);
                }
            }
            self.y = row_top + row_height;
        }
    }
}

fn column_widths(table: &Table, columns: usize, content_width: f32) -> Vec<f32> {
    let mut widths = if table.grid_pt.len() == columns {
        table.grid_pt.clone()
    } else {
        vec![0.0; columns]
    };
    let total: f32 = widths.iter().sum();
    if total <= 0.0 {
        return vec![content_width / columns as f32; columns];
    }
    let scale = content_width / total;
    for width in &mut widths {
        *width *= scale;
    }
    widths
}

fn push_cell_borders(page: &mut PlacedPage, x: f32, y: f32, width: f32, height: f32) {
    let color = [0, 0, 0];
    // 上、下
    page.ops.push(Op::Rect {
        rect: RectPt {
            x0: x,
            y0: y,
            x1: x + width,
            y1: y + BORDER_PT,
        },
        color,
    });
    page.ops.push(Op::Rect {
        rect: RectPt {
            x0: x,
            y0: y + height - BORDER_PT,
            x1: x + width,
            y1: y + height,
        },
        color,
    });
    // 左、右
    page.ops.push(Op::Rect {
        rect: RectPt {
            x0: x,
            y0: y,
            x1: x + BORDER_PT,
            y1: y + height,
        },
        color,
    });
    page.ops.push(Op::Rect {
        rect: RectPt {
            x0: x + width - BORDER_PT,
            y0: y,
            x1: x + width,
            y1: y + height,
        },
        color,
    });
}

fn translate_line(line: &mut TextLine, dx: f32, dy: f32) {
    line.bbox = RectPt {
        x0: line.bbox.x0 + dx,
        y0: line.bbox.y0 + dy,
        x1: line.bbox.x1 + dx,
        y1: line.bbox.y1 + dy,
    };
    for ch in &mut line.chars {
        ch.quad = RectPt {
            x0: ch.quad.x0 + dx,
            y0: ch.quad.y0 + dy,
            x1: ch.quad.x1 + dx,
            y1: ch.quad.y1 + dy,
        };
        ch.baseline += dy;
    }
}

fn translate_op(op: &mut Op, dx: f32, dy: f32) {
    match op {
        Op::Rect { rect, .. } => {
            rect.x0 += dx;
            rect.y0 += dy;
            rect.x1 += dx;
            rect.y1 += dy;
        }
        Op::Glyph { x, baseline, .. } => {
            *x += dx;
            *baseline += dy;
        }
        Op::Image { rect, .. } => {
            rect.x0 += dx;
            rect.y0 += dy;
            rect.x1 += dx;
            rect.y1 += dy;
        }
    }
}

// ---------------------------------------------------------------------------
// 行构建
// ---------------------------------------------------------------------------

struct LineChar {
    ch: char,
    x: f32,
    size: f32,
    bold: bool,
    color: [u8; 3],
    highlight: Option<[u8; 3]>,
    underline: bool,
}

struct LineMath {
    x: f32,
    mbox: MBox,
}

struct LineBuilder {
    start_x: f32,
    x: f32,
    chars: Vec<LineChar>,
    maths: Vec<LineMath>,
    images: Vec<(f32, ImageRun)>,
    ascent: f32,
    descent: f32,
}

impl LineBuilder {
    fn new(start_x: f32) -> Self {
        Self {
            start_x,
            x: start_x,
            chars: Vec::new(),
            maths: Vec::new(),
            images: Vec::new(),
            ascent: 0.0,
            descent: 0.0,
        }
    }

    fn empty(&self) -> bool {
        self.chars.is_empty() && self.maths.is_empty() && self.images.is_empty()
    }

    fn push_char(&mut self, ch: char, run: &TextRun, font: &Font) {
        let advance = font.advance_pt(ch, run.size_pt);
        self.chars.push(LineChar {
            ch,
            x: self.x,
            size: run.size_pt,
            bold: run.bold,
            color: run.color,
            highlight: run.highlight,
            underline: run.underline,
        });
        self.x += advance;
        self.ascent = self.ascent.max(0.88 * run.size_pt);
        self.descent = self.descent.max(0.12 * run.size_pt);
    }

    fn push_tab(&mut self, _font: &Font) {
        let advance = TAB_PT;
        let spaces = (advance / 3.0).ceil() as usize;
        for _ in 0..spaces {
            self.chars.push(LineChar {
                ch: ' ',
                x: self.x,
                size: 10.5,
                bold: false,
                color: [0, 0, 0],
                highlight: None,
                underline: false,
            });
            self.x += 3.0;
        }
    }

    fn push_math(&mut self, mbox: MBox) {
        self.ascent = self.ascent.max(mbox.ascent());
        self.descent = self.descent.max(mbox.descent());
        let width = mbox.width;
        self.maths.push(LineMath { x: self.x, mbox });
        self.x += width;
    }

    fn push_image(&mut self, image: ImageRun) {
        self.ascent = self.ascent.max(image.height_pt);
        self.x += image.width_pt;
        self.images.push((self.x - image.width_pt, image));
    }

    fn shift(&mut self, dx: f32) {
        for ch in &mut self.chars {
            ch.x += dx;
        }
        for item in &mut self.maths {
            item.x += dx;
        }
        for item in &mut self.images {
            item.0 += dx;
        }
        self.start_x += dx;
        self.x += dx;
    }

    fn build(
        &self,
        baseline: f32,
        font: &Font,
        lines: &mut Vec<TextLine>,
        ops: &mut Vec<Op>,
    ) {
        // 1) 图片与公式规则先画（在文字下面）
        for (x, image) in &self.images {
            ops.push(Op::Image {
                rid: image.rid.clone(),
                rect: RectPt {
                    x0: *x,
                    y0: baseline - image.height_pt,
                    x1: *x + image.width_pt,
                    y1: baseline,
                },
            });
        }
        for item in &self.maths {
            for rule in &item.mbox.rules {
                ops.push(Op::Rect {
                    rect: RectPt {
                        x0: item.x + rule.x0,
                        y0: baseline + rule.dy - rule.thickness * 0.5,
                        x1: item.x + rule.x1,
                        y1: baseline + rule.dy + rule.thickness * 0.5,
                    },
                    color: [0, 0, 0],
                });
            }
        }

        // 2) 高亮与下划线
        for ch in &self.chars {
            if ch.ch.is_whitespace() {
                continue;
            }
            let advance = font.advance_pt(ch.ch, ch.size);
            if let Some(color) = ch.highlight {
                ops.push(Op::Rect {
                    rect: RectPt {
                        x0: ch.x,
                        y0: baseline - 0.88 * ch.size,
                        x1: ch.x + advance,
                        y1: baseline + 0.12 * ch.size,
                    },
                    color,
                });
            }
            if ch.underline {
                ops.push(Op::Rect {
                    rect: RectPt {
                        x0: ch.x,
                        y0: baseline + 0.1 * ch.size,
                        x1: ch.x + advance,
                        y1: baseline + 0.16 * ch.size,
                    },
                    color: ch.color,
                });
            }
        }

        // 3) 字形
        for ch in &self.chars {
            if ch.ch.is_whitespace() {
                continue;
            }
            ops.push(Op::Glyph {
                ch: ch.ch,
                x: ch.x,
                baseline,
                size: ch.size,
                color: ch.color,
                bold: ch.bold,
            });
        }
        for item in &self.maths {
            for ch in &item.mbox.chars {
                if ch.ch.is_whitespace() {
                    continue;
                }
                ops.push(Op::Glyph {
                    ch: ch.ch,
                    x: item.x + ch.x,
                    baseline: baseline + ch.dy,
                    size: ch.size,
                    color: [0, 0, 0],
                    bold: ch.bold,
                });
            }
        }

        // 4) 按基线偏移拆行：正文 0，公式的分子/分母各自成行
        let mut abs: Vec<AbsChar> = Vec::new();
        for ch in &self.chars {
            abs.push(AbsChar {
                ch: ch.ch,
                x: ch.x,
                dy: 0.0,
                size: ch.size,
                color: ch.color,
            });
        }
        for item in &self.maths {
            for ch in &item.mbox.chars {
                abs.push(AbsChar {
                    ch: ch.ch,
                    x: item.x + ch.x,
                    dy: ch.dy,
                    size: ch.size,
                    color: INK_BLACK,
                });
            }
        }
        // 含行内公式的行必须逐字落笔：字号/基线可能恰好一致，
        // 但整行重排会丢掉公式的精确位置。
        let irregular = !self.maths.is_empty();
        let mut levels: Vec<f32> = Vec::new();
        for item in &abs {
            if !levels
                .iter()
                .any(|level| (level - item.dy).abs() < 0.5)
            {
                levels.push(item.dy);
            }
        }
        levels.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        for (index, level) in levels.into_iter().enumerate() {
            let mut group: Vec<&AbsChar> = abs
                .iter()
                .filter(|item| (item.dy - level).abs() < 0.5)
                .collect();
            group.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
            let visible: Vec<&AbsChar> = group
                .iter()
                .copied()
                .filter(|item| !item.ch.is_whitespace())
                .collect();
            if visible.is_empty() {
                continue;
            }
            let mut text = String::new();
            for item in &group {
                text.push(item.ch);
            }
            let size = visible
                .iter()
                .map(|item| item.size)
                .fold(0.0f32, f32::max);
            let mut chars = Vec::with_capacity(visible.len());
            let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
            for item in &visible {
                let advance = font.advance_pt(item.ch, item.size);
                let char_baseline = baseline + item.dy;
                let quad = RectPt {
                    x0: item.x,
                    y0: char_baseline - 0.88 * item.size,
                    x1: item.x + advance,
                    y1: char_baseline + 0.12 * item.size,
                };
                x0 = x0.min(quad.x0);
                y0 = y0.min(quad.y0);
                x1 = x1.max(quad.x1);
                y1 = y1.max(quad.y1);
                chars.push(CharBox {
                    ch: item.ch,
                    quad,
                    size: item.size,
                    baseline: char_baseline,
                    color: item.color,
                });
            }
            let _ = index;
            lines.push(TextLine {
                text,
                bbox: RectPt { x0, y0, x1, y1 },
                size,
                chars,
                irregular,
                color: visible[0].color,
            });
        }
    }
}

struct AbsChar {
    ch: char,
    x: f32,
    dy: f32,
    size: f32,
    color: [u8; 3],
}

// ---------------------------------------------------------------------------
// 文本切分：ASCII 连续字母数字按词整体换行，其余按字
// ---------------------------------------------------------------------------

enum TextUnit<'a> {
    Word(&'a str),
    Char(char),
}

fn split_units(text: &str) -> Vec<TextUnit<'_>> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut units = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let (offset, ch) = chars[index];
        if is_word_char(ch) {
            let start = offset;
            let mut end = offset + ch.len_utf8();
            index += 1;
            while index < chars.len() && is_word_char(chars[index].1) {
                end = chars[index].0 + chars[index].1.len_utf8();
                index += 1;
            }
            units.push(TextUnit::Word(&text[start..end]));
        } else {
            units.push(TextUnit::Char(ch));
            index += 1;
        }
    }
    units
}

fn is_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '\''
}

fn word_width(word: &str, run: &TextRun, font: &Font) -> f32 {
    word.chars()
        .map(|ch| font.advance_pt(ch, run.size_pt))
        .sum()
}
