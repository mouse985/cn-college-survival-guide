//! docx 正文的中间表示：只保留排版需要的信息。
//!
//! 单位统一成 pt：OOXML 的 twips（1/20 pt）、half-point（w:sz）、EMU（1/12700 pt）
//! 在读取阶段就换算好，排版层不再关心原始单位。

#[derive(Clone, Debug)]
pub struct Doc {
    pub section: Section,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Copy, Debug)]
pub struct Section {
    pub width_pt: f32,
    pub height_pt: f32,
    pub margin_left: f32,
    pub margin_right: f32,
    pub margin_top: f32,
    pub margin_bottom: f32,
}

impl Default for Section {
    fn default() -> Self {
        // A4 + 1 英寸页边距：docx 缺 sectPr 时的 Word 默认值
        Self {
            width_pt: 595.3,
            height_pt: 841.9,
            margin_left: 72.0,
            margin_right: 72.0,
            margin_top: 72.0,
            margin_bottom: 72.0,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Block {
    Paragraph(Paragraph),
    Table(Table),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug)]
pub struct Paragraph {
    pub align: Align,
    pub indent_left: f32,
    pub indent_right: f32,
    /// 首行缩进（可为负 = 悬挂缩进）
    pub first_line: f32,
    pub space_before: f32,
    pub space_after: f32,
    /// 行距倍数；None 用 1.3
    pub line_spacing: Option<f32>,
    pub inlines: Vec<Inline>,
}

impl Default for Paragraph {
    fn default() -> Self {
        Self {
            align: Align::Left,
            indent_left: 0.0,
            indent_right: 0.0,
            first_line: 0.0,
            space_before: 0.0,
            space_after: 0.0,
            line_spacing: None,
            inlines: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Inline {
    Text(TextRun),
    /// 强制换行；page = true 时换页
    Break { page: bool },
    Tab,
    Image(ImageRun),
    Math(MathExpr),
}

#[derive(Clone, Debug)]
pub struct TextRun {
    pub text: String,
    pub size_pt: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub color: [u8; 3],
    pub highlight: Option<[u8; 3]>,
}

impl TextRun {
    pub fn plain(text: String, size_pt: f32) -> Self {
        Self {
            text,
            size_pt,
            bold: false,
            italic: false,
            underline: false,
            color: [0, 0, 0],
            highlight: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ImageRun {
    pub rid: String,
    pub width_pt: f32,
    pub height_pt: f32,
}

#[derive(Clone, Debug)]
pub struct Table {
    pub grid_pt: Vec<f32>,
    pub rows: Vec<TableRow>,
    pub borders: bool,
}

#[derive(Clone, Debug)]
pub struct TableRow {
    pub cells: Vec<TableCell>,
}

#[derive(Clone, Debug)]
pub struct TableCell {
    pub span: u32,
    pub blocks: Vec<Block>,
}

// ---------------------------------------------------------------------------
// OMML
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum MathExpr {
    Row(Vec<MathExpr>),
    Run(MathRun),
    Frac {
        num: Box<MathExpr>,
        den: Box<MathExpr>,
        bar: bool,
    },
    Script {
        base: Box<MathExpr>,
        sub: Option<Box<MathExpr>>,
        sup: Option<Box<MathExpr>>,
    },
    Radical {
        degree: Option<Box<MathExpr>>,
        body: Box<MathExpr>,
    },
    Nary {
        chr: char,
        sub: Option<Box<MathExpr>>,
        sup: Option<Box<MathExpr>>,
        body: Box<MathExpr>,
    },
    Delim {
        open: char,
        close: char,
        parts: Vec<MathExpr>,
    },
    Matrix(Vec<Vec<MathExpr>>),
    Accent {
        chr: char,
        body: Box<MathExpr>,
    },
    Bar {
        top: bool,
        body: Box<MathExpr>,
    },
    Func {
        name: Box<MathExpr>,
        arg: Box<MathExpr>,
    },
    Limit {
        above: bool,
        base: Box<MathExpr>,
        limit: Box<MathExpr>,
    },
    EqArr(Vec<MathExpr>),
}

#[derive(Clone, Debug)]
pub struct MathRun {
    pub text: String,
    /// 相对正文的缩放（Word 里公式默认与正文同号）
    pub scale: f32,
    pub italic: bool,
    pub bold: bool,
    pub upright: bool,
}

impl MathExpr {
    pub fn row(items: Vec<MathExpr>) -> Self {
        MathExpr::Row(items)
    }
}
