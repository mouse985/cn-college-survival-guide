//! document.xml → [`Doc`]。
//!
//! 只处理正文层：段落、run、表格、图片、分页、OMML 公式。页眉页脚、脚注、
//! 批注不进入手写稿，直接忽略。

use super::ast::{
    Align, Block, Doc, ImageRun, Inline, MathExpr, MathRun, Paragraph, Section, Table, TableCell,
    TableRow, TextRun,
};
use super::xml::XNode;
use crate::{Error, Result};

/// 文档默认字号（pt）：中文 Word 的「五号」16 → 10.5pt。
const DEFAULT_SIZE_PT: f32 = 10.5;
/// 缺 extent 时内联图片的兜底尺寸（pt）
const DEFAULT_IMAGE_PT: f32 = 100.0;

pub fn read_document(root: &XNode) -> Result<Doc> {
    let document = root
        .child("w:document")
        .ok_or_else(|| Error::Parse("document.xml 缺少 w:document".to_owned()))?;
    let body = document
        .child("w:body")
        .ok_or_else(|| Error::Parse("document.xml 缺少 w:body".to_owned()))?;

    let section = body
        .child("w:sectPr")
        .map(read_section)
        .unwrap_or_default();

    Ok(Doc {
        section,
        blocks: read_blocks(body),
    })
}

fn read_section(node: &XNode) -> Section {
    let mut section = Section::default();
    if let Some(size) = node.child("w:pgSz") {
        // w:orient="landscape" 时 Word 允许 w < h，按横向交换
        let width = size.attr("w:w").and_then(twips).unwrap_or(section.width_pt);
        let height = size.attr("w:h").and_then(twips).unwrap_or(section.height_pt);
        section.width_pt = width;
        section.height_pt = height;
    }
    if let Some(margin) = node.child("w:pgMar") {
        if let Some(value) = margin.attr("w:left").and_then(twips) {
            section.margin_left = value;
        }
        if let Some(value) = margin.attr("w:right").and_then(twips) {
            section.margin_right = value;
        }
        if let Some(value) = margin.attr("w:top").and_then(twips) {
            section.margin_top = value;
        }
        if let Some(value) = margin.attr("w:bottom").and_then(twips) {
            section.margin_bottom = value;
        }
    }
    section
}

fn read_blocks(parent: &XNode) -> Vec<Block> {
    let mut blocks = Vec::new();
    for child in &parent.children {
        match child.name.as_str() {
            "w:p" => blocks.push(Block::Paragraph(read_paragraph(child))),
            "w:tbl" => blocks.push(Block::Table(read_table(child))),
            "w:sdt" => {
                if let Some(content) = child.child("w:sdtContent") {
                    blocks.extend(read_blocks(content));
                }
            }
            "w:customXml" => blocks.extend(read_blocks(child)),
            _ => {}
        }
    }
    blocks
}

fn read_paragraph(node: &XNode) -> Paragraph {
    let mut paragraph = Paragraph::default();
    if let Some(props) = node.child("w:pPr") {
        if let Some(align) = props.child("w:jc").and_then(|jc| jc.attr("w:val")) {
            paragraph.align = match align {
                "center" => Align::Center,
                "right" | "end" => Align::Right,
                _ => Align::Left,
            };
        }
        if let Some(indent) = props.child("w:ind") {
            paragraph.indent_left = indent
                .attr("w:left")
                .or_else(|| indent.attr("w:start"))
                .and_then(twips)
                .unwrap_or(0.0);
            paragraph.indent_right = indent
                .attr("w:right")
                .or_else(|| indent.attr("w:end"))
                .and_then(twips)
                .unwrap_or(0.0);
            let hanging = indent.attr("w:hanging").and_then(twips);
            paragraph.first_line = match hanging {
                Some(value) => -value,
                None => indent.attr("w:firstLine").and_then(twips).unwrap_or(0.0),
            };
        }
        if let Some(spacing) = props.child("w:spacing") {
            paragraph.space_before = spacing.attr("w:before").and_then(twips).unwrap_or(0.0);
            paragraph.space_after = spacing.attr("w:after").and_then(twips).unwrap_or(0.0);
            if let Some(line) = spacing.attr("w:line").and_then(parse_i32) {
                let rule = spacing.attr("w:lineRule").unwrap_or("auto");
                if rule == "auto" && line > 0 {
                    paragraph.line_spacing = Some(line as f32 / 240.0);
                }
            }
        }
    }
    paragraph.inlines = read_inlines(node);
    paragraph
}

fn read_inlines(parent: &XNode) -> Vec<Inline> {
    let mut inlines = Vec::new();
    for child in &parent.children {
        match child.name.as_str() {
            "w:r" => inlines.extend(read_run(child)),
            "w:hyperlink" | "w:ins" | "w:smartTag" | "w:customXml" => {
                inlines.extend(read_inlines(child));
            }
            "w:sdt" => {
                if let Some(content) = child.child("w:sdtContent") {
                    inlines.extend(read_inlines(content));
                }
            }
            "w:oMath" => inlines.push(Inline::Math(read_math(child))),
            "w:oMathPara" => inlines.push(Inline::Math(read_math(child))),
            _ => {}
        }
    }
    inlines
}

fn read_run(node: &XNode) -> Vec<Inline> {
    let mut run = TextRun::plain(String::new(), DEFAULT_SIZE_PT);
    if let Some(props) = node.child("w:rPr") {
        if let Some(size) = props.child("w:sz").and_then(|sz| sz.attr("w:val")) {
            if let Some(half) = parse_i32(size) {
                // w:sz 是半点：21 → 10.5pt
                run.size_pt = half as f32 / 2.0;
            }
        }
        run.bold = props.child("w:b").map(is_on).unwrap_or(false);
        run.italic = props.child("w:i").map(is_on).unwrap_or(false);
        run.underline = props
            .child("w:u")
            .map(|u| {
                !matches!(
                    u.attr("w:val").unwrap_or("single"),
                    "none" | "nil"
                )
            })
            .unwrap_or(false);
        if let Some(color) = props.child("w:color").and_then(|c| c.attr("w:val")) {
            if let Some(rgb) = parse_hex_color(color) {
                run.color = rgb;
            }
        }
        if let Some(highlight) = props
            .child("w:highlight")
            .and_then(|h| h.attr("w:val"))
        {
            run.highlight = highlight_color(highlight);
        }
    }

    let mut inlines = Vec::new();
    for child in &node.children {
        match child.name.as_str() {
            "w:t" => {
                if !child.text.is_empty() {
                    let mut text_run = run.clone();
                    text_run.text = child.text.clone();
                    inlines.push(Inline::Text(text_run));
                }
            }
            "w:tab" => inlines.push(Inline::Tab),
            "w:br" => {
                let page = child.attr("w:type") == Some("page");
                inlines.push(Inline::Break { page });
            }
            "w:cr" => inlines.push(Inline::Break { page: false }),
            "w:noBreakHyphen" => {
                let mut text_run = run.clone();
                text_run.text = "-".to_owned();
                inlines.push(Inline::Text(text_run));
            }
            "w:sym" => {
                if let Some(code) = child
                    .attr("w:char")
                    .and_then(|value| u32::from_str_radix(value, 16).ok())
                {
                    if let Some(ch) = char::from_u32(code) {
                        let mut text_run = run.clone();
                        text_run.text = ch.to_string();
                        inlines.push(Inline::Text(text_run));
                    }
                }
            }
            "w:drawing" => {
                if let Some(image) = read_drawing(child) {
                    inlines.push(Inline::Image(image));
                }
            }
            "w:pict" => {
                if let Some(image) = read_vml_picture(child) {
                    inlines.push(Inline::Image(image));
                }
            }
            _ => {}
        }
    }
    inlines
}

fn read_drawing(node: &XNode) -> Option<ImageRun> {
    let blip = find_descendant(node, "a:blip")?;
    let rid = blip.attr("r:embed").or_else(|| blip.attr("r:link"))?;
    let extent = find_descendant(node, "wp:extent");
    let (width_pt, height_pt) = match extent {
        Some(extent) => {
            let cx = extent.attr("cx").and_then(parse_i32).unwrap_or(0);
            let cy = extent.attr("cy").and_then(parse_i32).unwrap_or(0);
            if cx <= 0 || cy <= 0 {
                (DEFAULT_IMAGE_PT, DEFAULT_IMAGE_PT)
            } else {
                (cx as f32 / 12700.0, cy as f32 / 12700.0)
            }
        }
        None => (DEFAULT_IMAGE_PT, DEFAULT_IMAGE_PT),
    };
    Some(ImageRun {
        rid: rid.to_owned(),
        width_pt,
        height_pt,
    })
}

/// VML 老式图片：`v:imagedata r:id` + `v:shape style="width:..pt;height:..pt"`。
fn read_vml_picture(node: &XNode) -> Option<ImageRun> {
    let data = find_descendant(node, "v:imagedata")?;
    let rid = data.attr("r:id")?;
    let shape = find_descendant(node, "v:shape");
    let (mut width_pt, mut height_pt) = (DEFAULT_IMAGE_PT, DEFAULT_IMAGE_PT);
    if let Some(style) = shape.and_then(|shape| shape.attr("style")) {
        for part in style.split(';') {
            let Some((key, value)) = part.split_once(':') else {
                continue;
            };
            let value = value.trim();
            if let Some(number) = value.strip_suffix("pt") {
                if let Ok(parsed) = number.trim().parse::<f32>() {
                    match key.trim() {
                        "width" => width_pt = parsed,
                        "height" => height_pt = parsed,
                        _ => {}
                    }
                }
            }
        }
    }
    Some(ImageRun {
        rid: rid.to_owned(),
        width_pt,
        height_pt,
    })
}

fn read_table(node: &XNode) -> Table {
    let grid_pt = node
        .child("w:tblGrid")
        .map(|grid| {
            grid.children_named("w:gridCol")
                .filter_map(|col| col.attr("w:w").and_then(twips))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let borders = node
        .child("w:tblPr")
        .and_then(|props| props.child("w:tblBorders"))
        .map(|borders| {
            borders.children.iter().any(|border| {
                !matches!(
                    border.attr("w:val").unwrap_or("single"),
                    "nil" | "none"
                )
            })
        })
        .unwrap_or(false);

    let mut rows = Vec::new();
    for row in node.children_named("w:tr") {
        let mut cells = Vec::new();
        for cell in row.children_named("w:tc") {
            let span = cell
                .child("w:tcPr")
                .and_then(|props| props.child("w:gridSpan"))
                .and_then(|span| span.attr("w:val"))
                .and_then(parse_i32)
                .unwrap_or(1)
                .max(1) as u32;
            let blocks = read_blocks(cell);
            cells.push(TableCell { span, blocks });
        }
        rows.push(TableRow { cells });
    }

    Table {
        grid_pt,
        rows,
        borders,
    }
}

// ---------------------------------------------------------------------------
// OMML
// ---------------------------------------------------------------------------

fn read_math(node: &XNode) -> MathExpr {
    match node.local() {
        "oMath" | "oMathPara" | "e" | "num" | "den" | "sub" | "sup" | "deg" | "lim" | "fName" => {
            MathExpr::Row(math_children(node))
        }
        "r" => {
            let mut text = String::new();
            for child in node.children_named("m:t") {
                text.push_str(&child.text);
            }
            let mut run = MathRun {
                text,
                scale: 1.0,
                italic: false,
                bold: false,
                upright: false,
            };
            if let Some(props) = node.child("m:rPr") {
                if let Some(style) = props.child("m:sty").and_then(|sty| sty.attr("m:val")) {
                    run.bold = style.contains('b');
                    run.italic = style.contains('i');
                    run.upright = style == "p";
                }
                if props.child("m:nor").is_some() {
                    run.upright = true;
                }
            }
            // Word 默认把变量排成斜体；这里只用来影响栅格观感，不影响手写落笔。
            if !run.upright && !run.bold && run.italic == false && is_variable(&run.text) {
                run.italic = true;
            }
            MathExpr::Run(run)
        }
        "f" => {
            let bar = node
                .child("m:fPr")
                .and_then(|props| props.child("m:type"))
                .and_then(|kind| kind.attr("m:val"))
                != Some("noBar");
            MathExpr::Frac {
                num: Box::new(child_math(node, "num")),
                den: Box::new(child_math(node, "den")),
                bar,
            }
        }
        "sSub" => MathExpr::Script {
            base: Box::new(child_math(node, "e")),
            sub: Some(Box::new(child_math(node, "sub"))),
            sup: None,
        },
        "sSup" => MathExpr::Script {
            base: Box::new(child_math(node, "e")),
            sub: None,
            sup: Some(Box::new(child_math(node, "sup"))),
        },
        "sSubSup" => MathExpr::Script {
            base: Box::new(child_math(node, "e")),
            sub: Some(Box::new(child_math(node, "sub"))),
            sup: Some(Box::new(child_math(node, "sup"))),
        },
        "sPre" => MathExpr::Script {
            base: Box::new(child_math(node, "e")),
            sub: Some(Box::new(child_math(node, "sub"))),
            sup: Some(Box::new(child_math(node, "sup"))),
        },
        "rad" => {
            let hide = node
                .child("m:radPr")
                .and_then(|props| props.child("m:degHide"))
                .map(is_on)
                .unwrap_or(false);
            let degree = if hide {
                None
            } else {
                node.child("m:deg").map(|deg| Box::new(read_math(deg)))
            };
            MathExpr::Radical {
                degree,
                body: Box::new(child_math(node, "e")),
            }
        }
        "nary" => {
            let mut chr = '∫';
            if let Some(value) = node
                .child("m:naryPr")
                .and_then(|props| props.child("m:chr"))
                .and_then(|chr| chr.attr("m:val"))
            {
                if let Some(parsed) = value.chars().next() {
                    chr = parsed;
                }
            }
            MathExpr::Nary {
                chr,
                sub: node.child("m:sub").map(|sub| Box::new(read_math(sub))),
                sup: node.child("m:sup").map(|sup| Box::new(read_math(sup))),
                body: Box::new(child_math(node, "e")),
            }
        }
        "d" => {
            let props = node.child("m:dPr");
            let open = props
                .and_then(|props| props.child("m:begChr"))
                .and_then(|chr| chr.attr("m:val"))
                .and_then(|value| value.chars().next())
                .unwrap_or('(');
            let close = props
                .and_then(|props| props.child("m:endChr"))
                .and_then(|chr| chr.attr("m:val"))
                .and_then(|value| value.chars().next())
                .unwrap_or(')');
            let mut parts = Vec::new();
            for child in &node.children {
                if child.local() == "e" {
                    parts.push(read_math(child));
                }
            }
            MathExpr::Delim { open, close, parts }
        }
        "m" => {
            let mut rows = Vec::new();
            for row in node.children_named("m:mr") {
                let mut cells = Vec::new();
                for cell in &row.children {
                    if cell.local() == "e" {
                        cells.push(read_math(cell));
                    }
                }
                rows.push(cells);
            }
            MathExpr::Matrix(rows)
        }
        "acc" => {
            let chr = node
                .child("m:accPr")
                .and_then(|props| props.child("m:chr"))
                .and_then(|chr| chr.attr("m:val"))
                .and_then(|value| value.chars().next())
                .unwrap_or('ˆ');
            MathExpr::Accent {
                chr,
                body: Box::new(child_math(node, "e")),
            }
        }
        "bar" => {
            let top = node
                .child("m:barPr")
                .and_then(|props| props.child("m:pos"))
                .and_then(|pos| pos.attr("m:val"))
                .map(|value| value != "bot")
                .unwrap_or(true);
            MathExpr::Bar {
                top,
                body: Box::new(child_math(node, "e")),
            }
        }
        "func" => MathExpr::Func {
            name: Box::new(child_math(node, "fName")),
            arg: Box::new(child_math(node, "e")),
        },
        "limLow" => MathExpr::Limit {
            above: false,
            base: Box::new(child_math(node, "e")),
            limit: Box::new(child_math(node, "lim")),
        },
        "limUpp" => MathExpr::Limit {
            above: true,
            base: Box::new(child_math(node, "e")),
            limit: Box::new(child_math(node, "lim")),
        },
        "eqArr" => {
            let mut parts = Vec::new();
            for child in &node.children {
                if child.local() == "e" {
                    parts.push(read_math(child));
                }
            }
            MathExpr::EqArr(parts)
        }
        // box / borderBox / phant / groupChr：只保留内容
        "box" | "borderBox" | "phant" | "groupChr" => MathExpr::Row(math_children(node)),
        _ => MathExpr::Row(math_children(node)),
    }
}

/// 收集节点下所有数学子元素（跳过属性节点）。
fn math_children(node: &XNode) -> Vec<MathExpr> {
    let mut items = Vec::new();
    for child in &node.children {
        let local = child.local();
        if local.ends_with("Pr") {
            continue;
        }
        match local {
            "r" | "f" | "sSub" | "sSup" | "sSubSup" | "sPre" | "rad" | "nary" | "d" | "m"
            | "acc" | "bar" | "func" | "limLow" | "limUpp" | "eqArr" | "box" | "borderBox"
            | "phant" | "groupChr" | "e" | "num" | "den" | "sub" | "sup" | "deg" | "lim"
            | "fName" | "oMath" => items.push(read_math(child)),
            _ => {}
        }
    }
    items
}

fn child_math(node: &XNode, name: &str) -> MathExpr {
    node.children
        .iter()
        .find(|child| child.local() == name)
        .map(read_math)
        .unwrap_or_else(|| MathExpr::Row(Vec::new()))
}

fn is_variable(text: &str) -> bool {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => ch.is_alphabetic() && ch.is_ascii(),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// 数值与颜色
// ---------------------------------------------------------------------------

fn parse_i32(value: &str) -> Option<i32> {
    value.trim().parse::<i32>().ok()
}

fn twips(value: &str) -> Option<f32> {
    parse_i32(value).map(|value| value as f32 / 20.0)
}

fn is_on(node: &XNode) -> bool {
    match node.attr("w:val") {
        None => true,
        Some(value) => !matches!(value, "0" | "false" | "off"),
    }
}

pub(crate) fn parse_hex_color(value: &str) -> Option<[u8; 3]> {
    if value.eq_ignore_ascii_case("auto") {
        return Some([0, 0, 0]);
    }
    let value = value.trim_start_matches('#');
    if value.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&value[0..2], 16).ok()?;
    let g = u8::from_str_radix(&value[2..4], 16).ok()?;
    let b = u8::from_str_radix(&value[4..6], 16).ok()?;
    Some([r, g, b])
}

fn highlight_color(name: &str) -> Option<[u8; 3]> {
    Some(match name {
        "yellow" => [255, 255, 0],
        "green" => [0, 255, 0],
        "cyan" => [0, 255, 255],
        "magenta" => [255, 0, 255],
        "blue" => [0, 0, 255],
        "red" => [255, 0, 0],
        "darkBlue" => [0, 0, 128],
        "darkCyan" => [0, 128, 128],
        "darkGreen" => [0, 128, 0],
        "darkMagenta" => [128, 0, 128],
        "darkRed" => [128, 0, 0],
        "darkYellow" => [128, 128, 0],
        "darkGray" => [128, 128, 128],
        "lightGray" => [192, 192, 192],
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        _ => return None,
    })
}

/// 深度优先找第一个同名后代。
fn find_descendant<'a>(node: &'a XNode, name: &str) -> Option<&'a XNode> {
    if node.name == name {
        return Some(node);
    }
    for child in &node.children {
        if let Some(found) = find_descendant(child, name) {
            return Some(found);
        }
    }
    None
}
