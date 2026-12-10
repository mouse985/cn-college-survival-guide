//! 转换器：解析结果 + 正/反选表 → 手写稿 PDF。
//!
//! 两表互斥；都为空时按「正选全文」处理，即整篇手写。

pub mod glyph;
pub mod math;
pub mod noise;
pub mod output;
pub mod render;
pub mod vectors;

use std::path::Path;

use crate::converter::glyph::GlyphStore;
use crate::converter::noise::{DirtStore, NoiseParams};
use crate::model::{ConvertStats, ParsedDoc, SelectionTables};
use crate::Result;

pub struct Converter {
    glyphs: GlyphStore,
    data_dir: std::path::PathBuf,
}

impl Converter {
    /// `watermark` 是逐设备水印种子，0 表示关闭（校验/对比时用）。
    pub fn new(data_dir: &Path, library: u8, watermark: u64) -> Result<Self> {
        glyph::ensure_data_dir(data_dir, library)?;
        Ok(Self {
            glyphs: GlyphStore::new(data_dir, library, watermark)?,
            data_dir: data_dir.to_path_buf(),
        })
    }

    pub fn convert(
        &mut self,
        parsed: &ParsedDoc,
        tables: &SelectionTables,
        output: &Path,
        noise: &NoiseParams,
    ) -> Result<ConvertStats> {
        // 涂改关闭时不碰 dirt/ 目录；开了但库里没图由渲染层报错
        let mut dirt = if noise.active() {
            DirtStore::load(&self.data_dir)?
        } else {
            DirtStore::empty()
        };
        let (pages, stats) =
            render::render_document(parsed, tables, &mut self.glyphs, noise, &mut dirt)?;
        let out_pages: Vec<output::OutPage> = pages
            .iter()
            .map(|page| output::OutPage {
                width_pt: page.width_pt,
                height_pt: page.height_pt,
                image: &page.image,
            })
            .collect();
        output::write_pdf(&out_pages, output)?;
        write_previews(&pages, output)?;
        Ok(stats)
    }
}

/// 顺手把转换后的页面存成 PNG：前端右栏直接显示图片，不依赖 WebView 的 PDF 插件。
fn write_previews(pages: &[render::RenderedPage], output: &Path) -> Result<()> {
    let dir = output
        .parent()
        .map(|parent| parent.join("preview"))
        .unwrap_or_else(|| std::path::PathBuf::from("preview"));
    std::fs::create_dir_all(&dir).map_err(|e| crate::error::io(&dir, e))?;
    for (index, page) in pages.iter().enumerate() {
        let path = dir.join(format!("page-{}.png", index + 1));
        page.image
            .save(&path)
            .map_err(|e| crate::error::image(&path, e))?;
    }
    Ok(())
}

pub fn parse_selection(path: &Path) -> Result<SelectionTables> {
    let text = std::fs::read_to_string(path).map_err(|e| crate::error::io(path, e))?;
    serde_json::from_str(&text).map_err(|e| crate::error::json(path, e))
}
