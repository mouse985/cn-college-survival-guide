//! Markdown → Word
//!
//! 版式按学术论文的常规排版要求，但**只管格式，不管内容结构**：
//! 不生成封面/摘要/参考文献，也不要求正文按论文的章节体例组织。
//! - 正文：宋体小四（12pt），1.5 倍行距，首行缩进 2 字符，两端对齐，段前段后 0；
//! - 标题：黑体分级——一级三号（16pt）居中，二级四号（14pt）左对齐，
//!   三级小四（12pt）左对齐；标题与下段同页，不使用 `w:b` 加粗属性；
//! - 图表：图题/表题五号（10.5pt）宋体居中，表题在表上、图题在图下；
//!   表格内容五号，Markdown 表格渲染成学术「三线表」；
//! - 页脚居中页码，A4 纸，页边距按 Word 常规（上下 2.54cm，左右 3.17cm）。
//!
//! 为什么每个 run 都显式写一遍字体和颜色：
//! `styles.xml` 的 `docDefaults` 只是兜底，Word 打开时若 run 上没有显式属性，
//! 部分模板/主题会把 `w:eastAsia` 换成主题字体（等线、Calibri），颜色也可能
//! 继承主题色。只设默认值无法保证「一定是宋体/黑体」。
//!
//! 正文与表格仍保持纯黑、不使用加粗/斜体/其他颜色；层级只靠黑体与字号区分。
//! 这既满足学术版式，又不会把 `**加粗**` 这类 Markdown 标记带进正文。

use crate::error::{AppError, Result};
use docx_rs::{
    AlignmentType, BreakType, Docx, Footer, LineSpacing, LineSpacingType, PageMargin, PageNum,
    Paragraph, Pic, Run, RunFonts, SpecialIndentType, Table, TableAlignmentType, TableBorders,
    TableCell, TableCellBorder, TableCellBorderPosition, TableCellBorders, TableRow, VAlignType,
    WidthType,
};
use pulldown_cmark::{Alignment, Event, Options, Parser, Tag, TagEnd};
use std::io::Cursor;
use std::path::{Path, PathBuf};

/// 正文字体：宋体（Word 里中文字体靠 `w:eastAsia` 生效，只写 ascii 不够）
pub const FONT_NAME: &str = "宋体";
/// 标题字体：黑体。仿宋/黑体是学术版式里区分层级的常规做法
pub const FONT_HEADING: &str = "黑体";
/// 小四 = 12pt。OOXML 的 `w:sz` 单位是半磅，所以是 24
pub const SIZE_HALF_POINTS: usize = 24;
/// 三号 = 16pt（一级标题）
const SIZE_HEADING1: usize = 32;
/// 四号 = 14pt（二级标题）
const SIZE_HEADING2: usize = 28;
/// 五号 = 10.5pt（图表题注、表格内容、页码）
const SIZE_SMALL: usize = 21;
/// 纯黑。不写 `auto`：auto 会跟随主题/反色
pub const TEXT_COLOR: &str = "000000";

/// 96 DPI 下 1 像素 = 9525 EMU（OOXML 图片尺寸单位）
const EMU_PER_PX: u32 = 9_525;
/// A4 去掉左右页边距后的可用宽度：6 英寸
const MAX_IMAGE_WIDTH_EMU: u32 = 5_486_400;

/// 正文首行缩进 2 字符：12pt 汉字宽 240 twips，两字 480
const FIRST_LINE_INDENT_TWIPS: i32 = 480;
/// 1.5 倍行距（OOXML 里单倍是 240）
const LINE_SPACING_ONE_HALF: i32 = 360;
/// 单倍行距
const LINE_SPACING_SINGLE: i32 = 240;
/// A4 去左右页边距后的可用宽度：11906 - 1800 - 1800 = 8306 twips
const USABLE_WIDTH_TWIPS: usize = 8_306;
/// 三线表的粗线（顶线/底线）1.5 磅。OOXML 的 border size 单位是 1/8 磅
const TABLE_BORDER_THICK: usize = 12;
/// 三线表的细线（表头下横线）0.75 磅
const TABLE_BORDER_THIN: usize = 6;
/// 表格单列最小宽度，太窄会把字挤成竖排
const TABLE_MIN_COL_TWIPS: usize = 600;

/// 生成结果：把「写了多少东西」如实回报，便于流水线校验内容没被吞掉
#[derive(Debug, serde::Serialize)]
pub struct DocxReport {
    pub path: String,
    pub bytes: u64,
    pub paragraphs: usize,
    pub images: usize,
    pub tables: usize,
    pub chars: usize,
}

/// 段落内的一个片段
enum Inline {
    /// 正文文本（可能含 `\n`，渲染时拆成换行）
    Text(String),
    /// 强制换行
    Break,
    /// 已转码为 PNG 的图片
    Image {
        png: Vec<u8>,
        width_px: u32,
        height_px: u32,
    },
}

/// 段落的版式角色
#[derive(Clone, Copy, PartialEq, Eq)]
enum ParaStyle {
    /// 一级标题：黑体三号、居中
    Heading1,
    /// 二级标题：黑体四号、左对齐
    Heading2,
    /// 三级标题：黑体小四、左对齐
    Heading3,
    /// 四级及以下标题：黑体小四、左对齐
    Heading4,
    /// 正文：宋体小四、两端对齐、首行缩进 2 字符
    Body,
    /// 列表项：不缩进
    ListItem,
    /// 代码块：五号、单倍行距、不缩进
    Code,
    /// 图表标题（「表 1 …」「图 3-2 …」）：五号、居中、不缩进
    Caption,
    /// 图片独占一段：居中、不缩进
    Figure,
    /// 表格单元格：五号、单倍行距、不缩进、按表格对齐
    Cell,
}

/// 表格：对齐方式（来自 Markdown 的 `:--:` 之类）+ 逐行逐格的片段
struct TableData {
    aligns: Vec<Alignment>,
    rows: Vec<TableRowData>,
}

struct TableRowData {
    /// 表头行：需要在单元格底部加一条细横线（三线表的第三线）
    header: bool,
    cells: Vec<Vec<Inline>>,
}

/// 文档中的一个块
enum Block {
    Paragraph { inlines: Vec<Inline>, style: ParaStyle },
    Table(TableData),
}

/// 统计量：字符数与图片数
#[derive(Default)]
struct Stats {
    chars: usize,
    images: usize,
}

/// 把 Markdown 转成 docx，写到 `out`
///
/// `base_dir` 用于解析 Markdown 里的相对图片路径；绝对路径不受它影响。
pub fn markdown_to_docx(markdown: &str, base_dir: Option<&Path>, out: &Path) -> Result<DocxReport> {
    let blocks = parse_blocks(markdown, base_dir)?;

    let mut docx = Docx::new()
        .default_fonts(font())
        .default_size(SIZE_HALF_POINTS)
        // A4：11906 x 16838 twips
        .page_size(11_906, 16_838)
        .page_margin(PageMargin {
            top: 1_440,
            left: 1_800,
            bottom: 1_440,
            right: 1_800,
            header: 851,
            footer: 992,
            gutter: 0,
        })
        // 页脚居中页码：学术作业的常规，缺了会显得像草稿
        .footer(
            Footer::new().add_paragraph(
                Paragraph::new()
                    .align(AlignmentType::Center)
                    .add_page_num(PageNum::new()),
            ),
        );

    let mut paragraphs = 0usize;
    let mut tables = 0usize;
    let mut stats = Stats::default();

    for mut block in blocks {
        // 图表标题脱离正文版式：居中、不缩进
        if let Block::Paragraph { inlines, style } = &mut block {
            if matches!(*style, ParaStyle::Body) && is_caption(inlines) {
                *style = ParaStyle::Caption;
            }
        }
        match block {
            Block::Paragraph { inlines, style } => {
                if let Some(para) = build_paragraph(inlines, style, &mut stats) {
                    docx = docx.add_paragraph(para);
                    paragraphs += 1;
                }
            }
            Block::Table(data) => {
                if let Some(table) = build_table(data, &mut stats) {
                    docx = docx.add_table(table);
                    tables += 1;
                }
            }
        }
    }

    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", parent.display())))?;
    }
    let file = std::fs::File::create(out)
        .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", out.display())))?;
    docx.build()
        .pack(file)
        .map_err(|e| AppError::Io(format!("写入 {} 失败: {e}", out.display())))?;
    // 文档属性里的作者默认是 "unknown"，重新打包时清掉
    neutralize_core_props(out)?;

    let bytes = std::fs::metadata(out)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", out.display())))?
        .len();

    Ok(DocxReport {
        path: out.to_string_lossy().to_string(),
        bytes,
        paragraphs,
        images: stats.images,
        tables,
        chars: stats.chars,
    })
}

/// 清掉文档属性里的生成器痕迹
///
/// docx-rs 没有公开的 creator 设置项，`docProps/core.xml` 里固定写 `unknown`。
/// 交上去的文档带一个 "unknown 作者" 比留空更像机器产物，所以重新打包一次
/// 把那一处清成空值（其余条目按原压缩方式逐条复制，不改内容）。
fn neutralize_core_props(path: &Path) -> Result<()> {
    use std::io::{Read, Write};

    let file = std::fs::File::open(path)
        .map_err(|e| AppError::Io(format!("打开 {} 失败: {e}", path.display())))?;
    let mut src = zip::ZipArchive::new(file)
        .map_err(|e| AppError::Io(format!("解包 {} 失败: {e}", path.display())))?;
    let tmp = path.with_extension("docx.tmp");
    let out = std::fs::File::create(&tmp)
        .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", tmp.display())))?;
    let mut dst = zip::ZipWriter::new(out);

    for i in 0..src.len() {
        let mut entry = src
            .by_index(i)
            .map_err(|e| AppError::Io(format!("读取压缩条目失败: {e}")))?;
        let name = entry.name().to_string();
        let options =
            zip::write::SimpleFileOptions::default().compression_method(entry.compression());
        if entry.is_dir() {
            dst.add_directory(name, options)
                .map_err(|e| AppError::Io(format!("写入目录条目失败: {e}")))?;
            continue;
        }
        dst.start_file(name.clone(), options)
            .map_err(|e| AppError::Io(format!("写入条目 {name} 失败: {e}")))?;
        if name == "docProps/core.xml" {
            let mut text = String::new();
            entry
                .read_to_string(&mut text)
                .map_err(|e| AppError::Io(format!("读取文档属性失败: {e}")))?;
            let patched = text.replace(">unknown<", "><");
            dst.write_all(patched.as_bytes())
                .map_err(|e| AppError::Io(format!("写回文档属性失败: {e}")))?;
        } else {
            std::io::copy(&mut entry, &mut dst)
                .map_err(|e| AppError::Io(format!("复制条目 {name} 失败: {e}")))?;
        }
    }

    dst.finish()
        .map_err(|e| AppError::Io(format!("收尾 docx 失败: {e}")))?;
    drop(src);
    std::fs::rename(&tmp, path)
        .map_err(|e| AppError::Io(format!("替换 {} 失败: {e}", path.display())))?;
    Ok(())
}

/// 正文字体描述：四个槽位全部写宋体
///
/// 只写 `ascii` 时，中文会走 `eastAsia` 槽位并回落到主题字体；
/// 只写 `eastAsia` 时，英文/数字会走 `ascii` 槽位同样回落。
fn font() -> RunFonts {
    RunFonts::new()
        .ascii(FONT_NAME)
        .hi_ansi(FONT_NAME)
        .east_asia(FONT_NAME)
        .cs(FONT_NAME)
}

/// 标题字体描述：四个槽位全部写黑体
fn heading_font() -> RunFonts {
    RunFonts::new()
        .ascii(FONT_HEADING)
        .hi_ansi(FONT_HEADING)
        .east_asia(FONT_HEADING)
        .cs(FONT_HEADING)
}

/// 按版式角色取字体与字号：层级只靠字体和字号，不加 `w:b`/`w:i`
fn text_run(text: &str, style: ParaStyle) -> Run {
    let (fonts, size) = match style {
        ParaStyle::Heading1 => (heading_font(), SIZE_HEADING1),
        ParaStyle::Heading2 => (heading_font(), SIZE_HEADING2),
        ParaStyle::Heading3 | ParaStyle::Heading4 => (heading_font(), SIZE_HALF_POINTS),
        ParaStyle::Caption | ParaStyle::Cell | ParaStyle::Code => (font(), SIZE_SMALL),
        ParaStyle::Body | ParaStyle::ListItem | ParaStyle::Figure => {
            (font(), SIZE_HALF_POINTS)
        }
    };
    Run::new()
        .fonts(fonts)
        .size(size)
        .color(TEXT_COLOR)
        .add_text(text)
}

/// 图片按像素算 EMU，超过可用宽度就等比缩小
fn emu_size(width_px: u32, height_px: u32) -> (u32, u32) {
    let w = width_px.saturating_mul(EMU_PER_PX);
    let h = height_px.saturating_mul(EMU_PER_PX);
    if w <= MAX_IMAGE_WIDTH_EMU {
        return (w, h);
    }
    let ratio = MAX_IMAGE_WIDTH_EMU as f64 / w as f64;
    (MAX_IMAGE_WIDTH_EMU, (h as f64 * ratio).round() as u32)
}

/// 把一串片段拼成一个段落；没有任何可见内容时返回 None
fn build_paragraph(inlines: Vec<Inline>, style: ParaStyle, stats: &mut Stats) -> Option<Paragraph> {
    // 独占一段的图片按图版式居中，不能跟着正文首行缩进
    let style = if matches!(style, ParaStyle::Body)
        && !inlines.is_empty()
        && inlines
            .iter()
            .all(|inline| matches!(inline, Inline::Image { .. }))
    {
        ParaStyle::Figure
    } else {
        style
    };
    let mut para = Paragraph::new();
    let mut used = false;
    for inline in inlines {
        match inline {
            Inline::Text(text) => {
                stats.chars += text.chars().count();
                let mut lines = text.split('\n').peekable();
                while let Some(line) = lines.next() {
                    // add_text 会把 \n 直接删掉，所以换行必须显式拆成 Break
                    if !line.is_empty() {
                        para = para.add_run(text_run(line, style));
                        used = true;
                    }
                    if lines.peek().is_some() {
                        para = para.add_run(Run::new().add_break(BreakType::TextWrapping));
                        used = true;
                    }
                }
            }
            Inline::Break => {
                para = para.add_run(Run::new().add_break(BreakType::TextWrapping));
                used = true;
            }
            Inline::Image {
                png,
                width_px,
                height_px,
            } => {
                let (w, h) = emu_size(width_px, height_px);
                let pic = Pic::new_with_dimensions(png, width_px, height_px).size(w, h);
                para = para.add_run(Run::new().add_image(pic));
                stats.images += 1;
                used = true;
            }
        }
    }
    if !used {
        return None;
    }
    Some(apply_style(para, style))
}

/// 按版式角色设置段落格式（字体与字号在 [`text_run`] 里）
fn apply_style(para: Paragraph, style: ParaStyle) -> Paragraph {
    let one_half = || {
        LineSpacing::new()
            .line(LINE_SPACING_ONE_HALF)
            .line_rule(LineSpacingType::Auto)
    };
    let single = || {
        LineSpacing::new()
            .line(LINE_SPACING_SINGLE)
            .line_rule(LineSpacingType::Auto)
    };
    match style {
        // 一级标题：居中，段前 12pt、段后 6pt，与下段同页
        ParaStyle::Heading1 => para
            .align(AlignmentType::Center)
            .keep_next(true)
            .line_spacing(one_half().before(240).after(120)),
        // 二级标题：左对齐，段前 9pt、段后 3pt
        ParaStyle::Heading2 => para
            .keep_next(true)
            .line_spacing(one_half().before(180).after(60)),
        // 三级标题：左对齐，段前 6pt、段后 3pt
        ParaStyle::Heading3 => para
            .keep_next(true)
            .line_spacing(one_half().before(120).after(60)),
        ParaStyle::Heading4 => para
            .keep_next(true)
            .line_spacing(one_half().before(60)),
        // 正文：两端对齐 + 首行缩进 2 字符 + 1.5 倍行距
        ParaStyle::Body => para
            .align(AlignmentType::Both)
            .indent(
                None,
                Some(SpecialIndentType::FirstLine(FIRST_LINE_INDENT_TWIPS)),
                None,
                None,
            )
            .line_spacing(one_half()),
        ParaStyle::ListItem => para.align(AlignmentType::Both).line_spacing(one_half()),
        // 图表标题：五号、居中、单倍行距，不缩进
        ParaStyle::Caption => para.align(AlignmentType::Center).line_spacing(single()),
        // 图片段：居中，不缩进
        ParaStyle::Figure => para.align(AlignmentType::Center).line_spacing(one_half()),
        ParaStyle::Code | ParaStyle::Cell => para.line_spacing(single()),
    }
}

/// 是不是图表标题：以「表 / 图 / Table / Figure」开头且紧跟编号
///
/// 学术版式里表标题在表上方居中、图标题在图下方居中，都不带首行缩进。
/// 判定要严：`图书馆的开放时间…` 这种正文句首不能误伤。
fn is_caption(inlines: &[Inline]) -> bool {
    let text: String = inlines
        .iter()
        .find_map(|inline| match inline {
            Inline::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() || text.chars().count() > 60 {
        return false;
    }
    let rest = if let Some(rest) = text.strip_prefix("表") {
        rest
    } else if let Some(rest) = text.strip_prefix("图") {
        rest
    } else if let Some(rest) = text
        .strip_prefix("Table")
        .or_else(|| text.strip_prefix("Figure"))
        .or_else(|| text.strip_prefix("Fig."))
    {
        rest
    } else {
        return false;
    };
    let rest = rest.trim_start();
    // 编号：阿拉伯数字、中文数字或「一」
    matches!(
        rest.chars().next(),
        Some(c) if c.is_ascii_digit() || ('一'..='九').contains(&c)
    )
}

/// 三线表边框：顶线与底线是粗线，其余全部置空（含内部横线/竖线）
fn three_line_borders() -> TableBorders {
    TableBorders::new().clear_all()
}

/// 单元格边框：三线表靠单元格级边框精确控制
///
/// **不能只调 `TableCell::set_border`**：它是在 `TableCellBorders::default()` 上合并，
/// 而 default 是「六条边全为 single sz=2」，会给每个格子画成方框，
/// 反过来盖掉表格级的「无竖线/无内横线」。所以这里每次都给完整集合。
fn cell_borders(is_first_row: bool, is_last_row: bool, is_header: bool) -> TableCellBorders {
    let borders = TableCellBorders::new().clear_all();
    let borders = if is_first_row {
        borders.set(
            TableCellBorder::new(TableCellBorderPosition::Top)
                .size(TABLE_BORDER_THICK)
                .color(TEXT_COLOR),
        )
    } else {
        borders
    };
    if is_last_row {
        borders.set(
            TableCellBorder::new(TableCellBorderPosition::Bottom)
                .size(TABLE_BORDER_THICK)
                .color(TEXT_COLOR),
        )
    } else if is_header {
        // 三线表的第三线：表头行底部细横线
        borders.set(
            TableCellBorder::new(TableCellBorderPosition::Bottom)
                .size(TABLE_BORDER_THIN)
                .color(TEXT_COLOR),
        )
    } else {
        borders
    }
}

/// 每个单元格里的一层文本（表格单元格至少要有段落，否则 Word 里是空壳）
fn cell_paragraph(inlines: Vec<Inline>, align: Alignment, stats: &mut Stats) -> Paragraph {
    let para = match build_paragraph(inlines, ParaStyle::Cell, stats) {
        Some(para) => para,
        None => apply_style(Paragraph::new(), ParaStyle::Cell),
    };
    let align = match align {
        Alignment::Center => AlignmentType::Center,
        Alignment::Right => AlignmentType::Right,
        _ => AlignmentType::Left,
    };
    para.align(align)
}

/// 列宽：按各列最长内容分配，保留最小宽度，总和严格等于可用宽度
fn column_widths(rows: &[TableRowData], cols: usize) -> Vec<usize> {
    if cols == 0 {
        return Vec::new();
    }
    let mut need = vec![2usize; cols];
    for row in rows {
        for (i, cell) in row.cells.iter().enumerate().take(cols) {
            let chars: usize = cell
                .iter()
                .map(|inline| match inline {
                    Inline::Text(text) => text.chars().count(),
                    _ => 0,
                })
                .sum();
            if chars > need[i] {
                need[i] = chars;
            }
        }
    }
    let total: usize = need.iter().sum::<usize>().max(1);
    let mut widths: Vec<usize> = need
        .iter()
        .map(|n| (USABLE_WIDTH_TWIPS * n / total).max(TABLE_MIN_COL_TWIPS))
        .collect();
    let used: usize = widths.iter().sum();
    if used != USABLE_WIDTH_TWIPS {
        let last = cols - 1;
        let delta = USABLE_WIDTH_TWIPS as isize - used as isize;
        let target = widths[last] as isize + delta;
        widths[last] = target.max(TABLE_MIN_COL_TWIPS as isize) as usize;
    }
    widths
}

/// 把表格数据渲染成真正的 Word 表格
fn build_table(data: TableData, stats: &mut Stats) -> Option<Table> {
    if data.rows.is_empty() {
        return None;
    }
    let cols = data.rows.iter().map(|row| row.cells.len()).max().unwrap_or(0);
    if cols == 0 {
        return None;
    }
    let widths = column_widths(&data.rows, cols);
    let row_count = data.rows.len();

    let mut rows: Vec<TableRow> = Vec::with_capacity(row_count);
    for (row_index, row) in data.rows.into_iter().enumerate() {
        let header = row.header;
        let is_first_row = row_index == 0;
        let is_last_row = row_index + 1 == row_count;
        let mut cells: Vec<TableCell> = Vec::with_capacity(cols);
        let mut iter = row.cells.into_iter();
        for (i, width) in widths.iter().enumerate().take(cols) {
            let inlines = iter.next().unwrap_or_default();
            let align = data.aligns.get(i).copied().unwrap_or(Alignment::Left);
            cells.push(
                TableCell::new()
                    .width(*width, WidthType::Dxa)
                    .vertical_align(VAlignType::Center)
                    .set_borders(cell_borders(is_first_row, is_last_row, header))
                    .add_paragraph(cell_paragraph(inlines, align, stats)),
            );
        }
        rows.push(TableRow::new(cells));
    }

    Some(
        Table::new(rows)
            .set_grid(widths)
            .set_borders(three_line_borders())
            .align(TableAlignmentType::Center),
    )
}

/// 解析 Markdown 成「段落 / 表格」块序列
fn parse_blocks(markdown: &str, base_dir: Option<&Path>) -> Result<Vec<Block>> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut current: Vec<Inline> = Vec::new();
    let mut lists: Vec<Option<u64>> = Vec::new();
    // 图片的 alt 文本会以 Text 事件夹在 Image 起止之间，必须整体丢弃
    let mut image_depth = 0usize;
    let mut style = ParaStyle::Body;

    // 表格状态
    let mut in_table = false;
    let mut table_aligns: Vec<Alignment> = Vec::new();
    let mut table_rows: Vec<TableRowData> = Vec::new();
    let mut row_cells: Vec<Vec<Inline>> = Vec::new();
    let mut cell_inlines: Vec<Inline> = Vec::new();

    // GFM 表格是扩展语法：`Parser::new` 用的是空 Options，`| a | b |` 只会被当成普通段落文本，
    // 表格事件（Tag::Table / TableHead / TableCell）永远不会出现——表格转出来自然不成表。
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    for event in Parser::new_ext(markdown, options) {
        match event {
            Event::Start(Tag::Paragraph) => {
                flush(&mut blocks, &mut current, style);
                style = ParaStyle::Body;
            }
            Event::Start(Tag::Heading { level, .. }) => {
                flush(&mut blocks, &mut current, style);
                style = match level as u8 {
                    1 => ParaStyle::Heading1,
                    2 => ParaStyle::Heading2,
                    3 => ParaStyle::Heading3,
                    _ => ParaStyle::Heading4,
                };
            }
            Event::Start(Tag::Item) => {
                flush(&mut blocks, &mut current, style);
                style = ParaStyle::ListItem;
                push_list_marker(&mut current, &mut lists);
            }
            Event::End(TagEnd::Paragraph) | Event::End(TagEnd::Heading(_)) | Event::End(TagEnd::Item) => {
                flush(&mut blocks, &mut current, style);
                style = ParaStyle::Body;
            }
            Event::Start(Tag::CodeBlock(_)) => {
                flush(&mut blocks, &mut current, style);
                style = ParaStyle::Code;
            }
            Event::End(TagEnd::CodeBlock) => {
                flush(&mut blocks, &mut current, style);
                style = ParaStyle::Body;
            }
            Event::Start(Tag::List(start)) => lists.push(start),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                image_depth += 1;
                let path = resolve_image_path(&dest_url, base_dir)?;
                let (png, width_px, height_px) = load_png(&path)?;
                let inline = Inline::Image {
                    png,
                    width_px,
                    height_px,
                };
                if in_table {
                    cell_inlines.push(inline);
                } else {
                    current.push(inline);
                }
            }
            Event::End(TagEnd::Image) => image_depth = image_depth.saturating_sub(1),
            Event::Start(Tag::Table(aligns)) => {
                flush(&mut blocks, &mut current, style);
                in_table = true;
                table_aligns = aligns;
                table_rows.clear();
                row_cells.clear();
                cell_inlines.clear();
            }
            Event::Start(Tag::TableHead) => {
                // pulldown-cmark 的表头行不带 TableRow 事件，TableHead 本身就是行边界
                row_cells.clear();
                cell_inlines.clear();
            }
            Event::End(TagEnd::TableHead) => {
                if !row_cells.is_empty() {
                    table_rows.push(TableRowData {
                        header: true,
                        cells: std::mem::take(&mut row_cells),
                    });
                }
            }
            Event::Start(Tag::TableRow) => {
                row_cells.clear();
                cell_inlines.clear();
            }
            Event::End(TagEnd::TableRow) => {
                if !row_cells.is_empty() {
                    table_rows.push(TableRowData {
                        header: false,
                        cells: std::mem::take(&mut row_cells),
                    });
                }
            }
            Event::Start(Tag::TableCell) => cell_inlines.clear(),
            Event::End(TagEnd::TableCell) => {
                row_cells.push(std::mem::take(&mut cell_inlines));
            }
            Event::End(TagEnd::Table) => {
                in_table = false;
                if !table_rows.is_empty() {
                    blocks.push(Block::Table(TableData {
                        aligns: std::mem::take(&mut table_aligns),
                        rows: std::mem::take(&mut table_rows),
                    }));
                }
            }
            Event::Text(text) | Event::Code(text) => {
                if image_depth > 0 {
                    continue;
                }
                if in_table {
                    cell_inlines.push(Inline::Text(text.to_string()));
                } else {
                    current.push(Inline::Text(text.to_string()));
                }
            }
            // HTML 标签、脚注引用、任务列表标记都不进文档：需求要求正文只有纯文字
            Event::Html(_) | Event::InlineHtml(_) => {}
            Event::SoftBreak => {
                if in_table {
                    cell_inlines.push(Inline::Text(" ".into()));
                } else {
                    current.push(Inline::Text(" ".into()));
                }
            }
            Event::HardBreak => {
                if in_table {
                    cell_inlines.push(Inline::Break);
                } else {
                    current.push(Inline::Break);
                }
            }
            Event::Rule => flush(&mut blocks, &mut current, style),
            _ => {}
        }
    }
    flush(&mut blocks, &mut current, style);
    Ok(blocks)
}

fn flush(blocks: &mut Vec<Block>, current: &mut Vec<Inline>, style: ParaStyle) {
    if current.is_empty() {
        return;
    }
    blocks.push(Block::Paragraph {
        inlines: std::mem::take(current),
        style,
    });
}

fn push_list_marker(current: &mut Vec<Inline>, lists: &mut [Option<u64>]) {
    let marker = match lists.last_mut() {
        Some(Some(next)) => {
            let marker = format!("{next}. ");
            *next += 1;
            marker
        }
        _ => "· ".to_string(),
    };
    current.push(Inline::Text(marker));
}

/// 图片路径：只接受本地文件，HTTP 等远程地址直接报错
///
/// 工具在提交流程里运行，静默跳过一张图会让作业缺内容；宁可失败让上游重试。
fn resolve_image_path(dest: &str, base_dir: Option<&Path>) -> Result<PathBuf> {
    let decoded = percent_encoding::percent_decode_str(dest)
        .decode_utf8()
        .map_err(|e| AppError::Io(format!("图片路径不是合法 UTF-8: {dest} ({e})")))?
        .to_string();
    let raw = decoded.strip_prefix("file://").unwrap_or(&decoded);
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return Err(AppError::Io(format!(
            "Word 工具只接受本地图片，收到远程地址: {raw}"
        )));
    }
    let path = Path::new(raw);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(base) = base_dir {
        base.join(path)
    } else {
        path.to_path_buf()
    };
    if !path.is_file() {
        return Err(AppError::Io(format!("图片不存在: {}", path.display())));
    }
    Ok(path)
}

/// 解码并统一转 PNG：docx 里只放 PNG，避免扩展名与内容不一致
fn load_png(path: &Path) -> Result<(Vec<u8>, u32, u32)> {
    let bytes = std::fs::read(path)
        .map_err(|e| AppError::Io(format!("读取图片 {} 失败: {e}", path.display())))?;
    // 已经是 PNG 就原样使用：Word 支持任意 PNG 色彩类型。
    // 再走一遍 `image` 解码 + zlib 重编码在安卓 debug 构建（ARM 转译）上要几十秒，
    // 实测会把 60s 的工具预算吃光，`markdown_to_docx` 直接超时。
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        let (width, height) = png_size(&bytes)
            .ok_or_else(|| AppError::Io(format!("PNG 头损坏: {}", path.display())))?;
        if width == 0 || height == 0 {
            return Err(AppError::Io(format!("图片尺寸非法: {}", path.display())));
        }
        return Ok((bytes, width, height));
    }
    let image = image::load_from_memory(&bytes)
        .map_err(|e| AppError::Io(format!("解码图片 {} 失败: {e}", path.display())))?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err(AppError::Io(format!("图片尺寸非法: {}", path.display())));
    }
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| AppError::Io(format!("转码图片 {} 失败: {e}", path.display())))?;
    Ok((png, width, height))
}

/// 从 IHDR 读尺寸：签名 8 字节 + 块长 4 + "IHDR" 4 + 宽 4 + 高 4
fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已经是 PNG 的图必须原样进 docx：重编码一趟在安卓 debug 构建上要几十秒
    #[test]
    fn keeps_png_bytes_without_reencoding() {
        let dir = std::env::temp_dir().join("qingqian_png_fast");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tiny.png");
        let img = image::RgbaImage::from_pixel(7, 5, image::Rgba([1, 2, 3, 255]));
        img.save(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        let (bytes, width, height) = load_png(&path).unwrap();
        assert_eq!((width, height), (7, 5), "IHDR 尺寸解析错误");
        assert_eq!(bytes, original, "PNG 不应被重新编码");
    }
    use std::io::Read;

    fn document_xml(path: &Path) -> String {
        let file = std::fs::File::open(path).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut document = String::new();
        zip.by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut document)
            .unwrap();
        document
    }

    #[test]
    fn songti_xiaosi_black_and_content_preserved() {
        let dir = std::env::temp_dir().join("qingqian_docx_test");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("sample.docx");
        let markdown = "# 第一章\n\n正文**加粗**与*斜体*都要变成普通宋体。\n\n- 第一项\n- 第二项\n\n```python\nprint(1)\nprint(2)\n```\n";
        let report = markdown_to_docx(markdown, None, &out).unwrap();
        assert_eq!(report.paragraphs, 5, "段落数异常: {report:?}");
        assert_eq!(report.images, 0);
        assert_eq!(report.tables, 0);
        assert!(report.chars > 20);

        let file = std::fs::File::open(&out).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();

        // 文档属性里不能留 docx-rs 的默认作者 "unknown"
        let mut core = String::new();
        zip.by_name("docProps/core.xml")
            .unwrap()
            .read_to_string(&mut core)
            .unwrap();
        assert!(!core.contains("unknown"), "文档属性仍有生成器痕迹: {core}");

        let mut styles = String::new();
        zip.by_name("word/styles.xml")
            .unwrap()
            .read_to_string(&mut styles)
            .unwrap();
        assert!(styles.contains(FONT_NAME), "styles.xml 缺宋体: {styles}");
        assert!(
            styles.contains(r#"w:sz w:val="24""#),
            "styles.xml 缺小四: {styles}"
        );

        let mut document = String::new();
        zip.by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut document)
            .unwrap();
        assert!(document.contains(r#"w:eastAsia="宋体""#), "正文缺中文字体");
        assert!(
            document.contains(r#"w:color w:val="000000""#),
            "正文缺纯黑颜色"
        );
        assert!(document.contains(r#"w:sz w:val="24""#), "正文缺小四字号");
        // 需求禁止加粗/斜体：Markdown 的 ** 和 * 不能被转成 w:b / w:i
        assert!(!document.contains("<w:b />") && !document.contains("<w:b/>"));
        assert!(!document.contains("<w:i />") && !document.contains("<w:i/>"));
        // 加粗/斜体的原文要保留成普通文字
        assert!(document.contains("加粗") && document.contains("斜体"));
        assert!(document.contains("print(1)") && document.contains("print(2)"));
        // 学术版式：正文首行缩进 2 字符 + 1.5 倍行距
        assert!(
            document.contains(r#"w:firstLine="480""#),
            "正文缺首行缩进 2 字符: {document}"
        );
        assert!(
            document.contains(r#"w:line="360""#),
            "正文缺 1.5 倍行距: {document}"
        );
    }

    #[test]
    fn markdown_table_becomes_a_real_word_table() {
        let dir = std::env::temp_dir().join("qingqian_docx_table");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("table.docx");
        let markdown = "下表给出实验数据。\n\n| 组别 | 样本量 | 平均耗时 |\n| :-- | :-: | --: |\n| 对照组 | 30 | 12.5 |\n| 实验组 | 32 | 9.8 |\n\n表后正文。\n";
        let report = markdown_to_docx(markdown, None, &out).unwrap();
        assert_eq!(report.tables, 1, "表格没有被渲染成 Word 表格: {report:?}");
        assert_eq!(report.paragraphs, 2, "表格前后各一段: {report:?}");

        let document = document_xml(&out);
        // 真表格：w:tbl + 网格 + 三列
        assert!(document.contains("<w:tbl>"), "缺 w:tbl: {document}");
        assert_eq!(
            document.matches("<w:gridCol").count(),
            3,
            "表格应为 3 列: {document}"
        );
        // 三线表：表格级边框为空，由单元格级边框画三条线
        assert!(document.contains("<w:tblBorders>"), "缺表格边框定义");
        assert!(
            document.contains(r#"<w:insideV w:val="nil""#),
            "三线表不应有竖线: {document}"
        );
        assert!(
            document.contains(r#"<w:insideH w:val="nil""#),
            "三线表不应有内部横线: {document}"
        );
        // 顶线 1.5 磅（sz=12）、表头下横线 0.75 磅（sz=6）
        assert!(
            document.contains(r#"<w:top w:val="single" w:sz="12""#),
            "缺三线表顶线: {document}"
        );
        assert!(
            document.contains(r#"<w:bottom w:val="single" w:sz="6""#),
            "缺表头下横线: {document}"
        );
        // 任何格子都不许留六边方框（docx-rs 的 TableCellBorders 默认值是全 single sz=2）
        assert!(
            !document.contains(r#"w:val="single" w:sz="2""#),
            "出现了默认方框边框，三线表被盖掉: {document}"
        );
        // 单元格文字原样保留，且不出现两空格拍平的痕迹
        for cell in ["组别", "样本量", "平均耗时", "对照组", "实验组", "9.8"] {
            assert!(document.contains(cell), "表格丢了单元格内容 {cell}");
        }
        // 表格不引入加粗
        assert!(!document.contains("<w:b />") && !document.contains("<w:b/>"));
    }

    #[test]
    fn caption_paragraphs_are_centered_and_body_is_not() {
        let dir = std::env::temp_dir().join("qingqian_docx_caption");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("caption.docx");
        let markdown = "表 1 三组样本的平均耗时对比\n\n图书馆的开放时间比较长，正文句首的「图」不构成标题。\n\n图 3-2 系统总体流程\n";
        markdown_to_docx(markdown, None, &out).unwrap();
        let document = document_xml(&out);
        // 两个标题段落居中（jc=center），正文段落只有首行缩进不居中
        assert_eq!(
            document.matches(r#"<w:jc w:val="center""#).count(),
            2,
            "图表标题应居中: {document}"
        );
        assert!(!document.contains(r#"<w:spacing w:before="180""#));
    }

    /// 学术版式：标题黑体分级、正文两端对齐、图表题注五号、页脚页码
    #[test]
    fn academic_heading_and_caption_layout() {
        let dir = std::env::temp_dir().join("qingqian_docx_academic");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("academic.docx");
        let markdown = "# 1 引言\n\n## 1.1 研究背景\n\n### 1.1.1 数据来源\n\n这是正文段落，用来确认两端对齐与首行缩进。\n\n图 1 系统总体结构\n";
        markdown_to_docx(markdown, None, &out).unwrap();
        let document = document_xml(&out);
        // 标题用黑体，正文用宋体
        assert!(
            document.contains(r#"w:eastAsia="黑体""#),
            "标题没有使用黑体: {document}"
        );
        assert!(document.contains(r#"w:eastAsia="宋体""#), "正文缺宋体");
        // 三号 32 / 四号 28 / 小四 24；图题五号 21
        assert!(document.contains(r#"w:sz w:val="32""#), "一级标题不是三号");
        assert!(document.contains(r#"w:sz w:val="28""#), "二级标题不是四号");
        assert!(document.contains(r#"w:sz w:val="21""#), "图题不是五号");
        // 正文两端对齐、首行缩进两字符
        assert!(
            document.contains(r#"<w:jc w:val="both""#),
            "正文没有两端对齐: {document}"
        );
        assert!(document.contains(r#"w:firstLine="480""#));
        // 层级仍靠字体区分，不加 w:b
        assert!(!document.contains("<w:b />") && !document.contains("<w:b/>"));

        // 页脚页码：footer1.xml 里必须有 PAGE 域
        let file = std::fs::File::open(&out).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut footer = String::new();
        zip.by_name("word/footer1.xml")
            .expect("缺少页脚文件")
            .read_to_string(&mut footer)
            .unwrap();
        assert!(footer.contains("PAGE"), "页脚缺少页码域: {footer}");
    }

    #[test]
    fn table_column_widths_follow_content_and_fit_the_page() {
        let rows = vec![
            TableRowData {
                header: true,
                cells: vec![
                    vec![Inline::Text("组别".into())],
                    vec![Inline::Text("平均耗时（毫秒）".into())],
                ],
            },
            TableRowData {
                header: false,
                cells: vec![
                    vec![Inline::Text("对照组".into())],
                    vec![Inline::Text("12.5".into())],
                ],
            },
        ];
        let widths = column_widths(&rows, 2);
        assert_eq!(widths.iter().sum::<usize>(), USABLE_WIDTH_TWIPS);
        assert!(
            widths[1] > widths[0],
            "长内容列应该更宽: {widths:?}"
        );
        assert!(widths.iter().all(|w| *w >= TABLE_MIN_COL_TWIPS));
    }
}
