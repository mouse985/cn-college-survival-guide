//! 解析产物（转换器的输入形态）：一份 PDF + 每页 200dpi 栅格 + 文本行 JSON。
//!
//! 落盘结构（前端直接可用这套文件显示与框选）：
//!   <bundle>/source.pdf             Word 导出的 PDF（或直接输入的 PDF 副本）
//!   <bundle>/pages/page-N.png       200dpi 页面栅格（框选底图，坐标与 PDF 点成比例）
//!   <bundle>/pages/lines.json       每页文本行：text + bbox(pt) + 字号(pt)
//!   <bundle>/meta.json              页数、页面尺寸(pt)、DPI、PDF 文件名
//!
//! 转换器既可以直接吃内存里的 [`ParsedDoc`]，也可以从这里 [`ParsedBundle::load`]
//! 还原——保证「解析一次、转换多次」时不重复跑 Word。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{CharBox, ParsedDoc, ParsedPage, RectPt, TextLine, DPI};
use crate::{Error, Result};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PageMeta {
    pub page: usize,
    pub width_pt: f32,
    pub height_pt: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CharRecord {
    pub ch: char,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub size: f32,
    pub baseline: f32,
    /// 原文该字的墨色；解析不到时是黑色。
    pub color: [u8; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LineRecord {
    pub text: String,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub size: f32,
    /// 字符级几何；旧 bundle 没有这个字段时为空，公式识别会自动跳过。
    #[serde(default)]
    pub chars: Vec<CharRecord>,
    /// 含行内公式的行：必须按 chars 落笔，不能整行重排。
    #[serde(default)]
    pub irregular: bool,
    /// 整行落笔用的墨色。
    pub color: [u8; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PageLines {
    pub page: usize,
    pub lines: Vec<LineRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BundleMeta {
    pub pdf: String,
    pub dpi: f64,
    /// 原始输入文件名（前端展示用）
    #[allow(dead_code)]
    pub source: String,
    pub pages: Vec<PageMeta>,
}

#[derive(Serialize, Deserialize)]
struct LinesFile {
    pages: Vec<PageLines>,
}

pub struct ParsedBundle {
    pub dir: PathBuf,
    pub pdf: PathBuf,
    pub pages: Vec<ParsedPage>,
}

impl ParsedBundle {
    /// 文档 → PDF → 栅格/行位 → 落盘。
    pub fn parse(input: &Path, out_dir: &Path) -> Result<Self> {
        let source_name = input
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let document = super::parse(input, out_dir)?;
        Self::from_document(document, out_dir, &source_name)
    }

    /// 已解析好的文档 → bundle 目录（复制/校验 PDF、写栅格与行位 JSON）。
    ///
    /// 纯 Rust docx 路径（安卓）与测试入口共用这里，避免两套落盘逻辑。
    pub fn from_document(document: ParsedDoc, out_dir: &Path, source_name: &str) -> Result<Self> {
        std::fs::create_dir_all(out_dir).map_err(|e| crate::error::io(out_dir, e))?;

        // 输入本身就是 PDF 时，也复制一份到 bundle，保证目录自洽
        let target_pdf = out_dir.join("source.pdf");
        let pdf = if document.pdf_path == target_pdf {
            target_pdf
        } else {
            std::fs::copy(&document.pdf_path, &target_pdf)
                .map_err(|e| crate::error::io(&document.pdf_path, e))?;
            target_pdf
        };

        let bundle = Self {
            dir: out_dir.to_path_buf(),
            pdf,
            pages: document.pages,
        };
        bundle.save(source_name)?;
        Ok(bundle)
    }

    /// 从已有 bundle 还原解析结果（不再启动 Word）。
    pub fn load(dir: &Path) -> Result<Self> {
        let meta_path = dir.join("meta.json");
        let meta_text =
            std::fs::read_to_string(&meta_path).map_err(|e| crate::error::io(&meta_path, e))?;
        let meta: BundleMeta =
            serde_json::from_str(&meta_text).map_err(|e| crate::error::json(&meta_path, e))?;

        let lines_path = dir.join("pages").join("lines.json");
        let lines_text =
            std::fs::read_to_string(&lines_path).map_err(|e| crate::error::io(&lines_path, e))?;
        let lines: LinesFile =
            serde_json::from_str(&lines_text).map_err(|e| crate::error::json(&lines_path, e))?;

        let pdf = dir.join(&meta.pdf);
        if !pdf.exists() {
            return Err(Error::Parse(format!("bundle 缺少 PDF: {}", pdf.display())));
        }

        let mut pages = Vec::with_capacity(meta.pages.len());
        for info in &meta.pages {
            let image_path = dir
                .join("pages")
                .join(format!("page-{}.png", info.page));
            let raster = image::open(&image_path)
                .map_err(|e| crate::error::image(&image_path, e))?
                .to_rgb8();

            let page_lines = lines
                .pages
                .iter()
                .find(|entry| entry.page == info.page)
                .ok_or_else(|| {
                    Error::Parse(format!("lines.json 缺少第 {} 页", info.page))
                })?;

            pages.push(ParsedPage {
                width_pt: info.width_pt,
                height_pt: info.height_pt,
                raster,
                lines: page_lines
                    .lines
                    .iter()
                    .map(|line| TextLine {
                        text: line.text.clone(),
                        bbox: RectPt {
                            x0: line.x0,
                            y0: line.y0,
                            x1: line.x1,
                            y1: line.y1,
                        },
                        size: line.size,
                        irregular: line.irregular,
                        color: line.color,
                        chars: line
                            .chars
                            .iter()
                            .map(|ch| CharBox {
                                ch: ch.ch,
                                quad: RectPt {
                                    x0: ch.x0,
                                    y0: ch.y0,
                                    x1: ch.x1,
                                    y1: ch.y1,
                                },
                                size: ch.size,
                                baseline: ch.baseline,
                                color: ch.color,
                            })
                            .collect(),
                    })
                    .collect(),
            });
        }

        Ok(Self { dir: dir.to_path_buf(), pdf, pages })
    }

    pub fn into_doc(self) -> ParsedDoc {
        ParsedDoc {
            pdf_path: self.pdf,
            pages: self.pages,
        }
    }

    fn save(&self, source_name: &str) -> Result<()> {
        let pages_dir = self.dir.join("pages");
        std::fs::create_dir_all(&pages_dir).map_err(|e| crate::error::io(&pages_dir, e))?;

        let mut metas = Vec::with_capacity(self.pages.len());
        let mut line_pages = Vec::with_capacity(self.pages.len());

        for (index, page) in self.pages.iter().enumerate() {
            let number = index + 1;
            let image_path = pages_dir.join(format!("page-{number}.png"));
            page.raster
                .save(&image_path)
                .map_err(|e| crate::error::image(&image_path, e))?;

            metas.push(PageMeta {
                page: number,
                width_pt: page.width_pt,
                height_pt: page.height_pt,
            });
            line_pages.push(PageLines {
                page: number,
                lines: page
                    .lines
                    .iter()
                    .map(|line| LineRecord {
                        text: line.text.clone(),
                        x0: line.bbox.x0,
                        y0: line.bbox.y0,
                        x1: line.bbox.x1,
                        y1: line.bbox.y1,
                        size: line.size,
                        irregular: line.irregular,
                        color: line.color,
                        chars: line
                            .chars
                            .iter()
                            .map(|ch| CharRecord {
                                ch: ch.ch,
                                x0: ch.quad.x0,
                                y0: ch.quad.y0,
                                x1: ch.quad.x1,
                                y1: ch.quad.y1,
                                size: ch.size,
                                baseline: ch.baseline,
                                color: ch.color,
                            })
                            .collect(),
                    })
                    .collect(),
            });
        }

        let meta = BundleMeta {
            pdf: "source.pdf".to_owned(),
            dpi: DPI,
            source: source_name.to_owned(),
            pages: metas,
        };
        write_json(&self.dir.join("meta.json"), &meta)?;
        write_json(
            &pages_dir.join("lines.json"),
            &LinesFile { pages: line_pages },
        )?;
        Ok(())
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| Error::Convert(format!("序列化 {} 失败: {e}", path.display())))?;
    std::fs::write(path, text).map_err(|e| crate::error::io(path, e))
}
