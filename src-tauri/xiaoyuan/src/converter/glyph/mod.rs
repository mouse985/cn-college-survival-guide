//! 字形来源：运行期只读加密字形包（synth.bin / synth2.bin）。
//!
//! 缺字不再现场拼笔画：字库不全时该字直接留白，由渲染层用纸色覆盖原稿，
//! 并计入 missing_chars。`compose` / `skeleton` / `library` 是生成 bin 字库
//! 的离线算法，运行期不读取 strokes/、skeleton/、ai-strokes.json 等明文数据库。

pub mod compose;
pub mod geometry;
pub mod library;
pub mod pack;
pub mod skeleton;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use pack::GlyphPack;
use crate::{Error, Result};

/// 已解码的字形：只存 alpha（墨色恒为黑），240×240 约 57KB，整篇几百字也扛得住。
pub struct Glyph {
    pub width: u32,
    pub height: u32,
    pub anchor: f32,
    pub alpha: Vec<u8>,
}

pub struct GlyphStore {
    pack: GlyphPack,
    loaded: HashMap<char, Rc<Glyph>>,
    /// 字库里没有而留白的字（去重）；缺字不该让整篇转换中断
    missing: HashSet<char>,
    /// 逐设备水印种子；0 表示关闭
    watermark: u64,
}

impl GlyphStore {
    pub fn new(data_dir: &Path, library: u8, watermark: u64) -> Result<Self> {
        let pack = GlyphPack::open(&data_dir.join(library_pack(library)))?;
        Ok(Self {
            pack,
            loaded: HashMap::new(),
            missing: HashSet::new(),
            watermark,
        })
    }

    pub fn glyph(&mut self, ch: char) -> Result<Rc<Glyph>> {
        if let Some(cached) = self.loaded.get(&ch) {
            return Ok(cached.clone());
        }
        let glyph = if let Some(entry) = self.pack.entry(ch) {
            let mut alpha = self.pack.read_alpha(ch, entry)?;
            pack::watermark_alpha(&mut alpha, self.watermark, ch);
            Glyph {
                width: entry.width,
                height: entry.height,
                anchor: entry.anchor,
                alpha,
            }
        } else {
            // 字库不全：运行期只认 bin，不用笔画库现场拼字。
            // 留一个空字形并计数，渲染层会把该字所在的槽位用纸色盖掉，
            // 宁可留白也不把原稿的印刷字露出来。
            self.missing.insert(ch);
            eprintln!("[xiaoyuan] 缺字 {ch}：字库无此字形，用纸色留白");
            let mut alpha = vec![0u8; geometry::CANVAS * geometry::CANVAS];
            pack::watermark_alpha(&mut alpha, self.watermark, ch);
            Glyph {
                width: geometry::CANVAS as u32,
                height: geometry::CANVAS as u32,
                anchor: geometry::BODY as f32,
                alpha,
            }
        };
        let shared = Rc::new(glyph);
        self.loaded.insert(ch, shared.clone());
        Ok(shared)
    }

    /// 留白字数（去重）；0 表示整篇都渲染出来了。
    pub fn missing_count(&self) -> usize {
        self.missing.len()
    }

    /// 这个字是否因为字库没有而被留白。
    pub fn is_missing(&self, ch: char) -> bool {
        self.missing.contains(&ch)
    }
}

/// 字库编号 → 字形包文件名：1 = 原有合成字库，2 = 手写字库（默认）。
pub fn library_pack(library: u8) -> &'static str {
    if library == 1 { "synth.bin" } else { "synth2.bin" }
}

pub fn ensure_data_dir(data_dir: &Path, library: u8) -> Result<()> {
    let pack = library_pack(library);
    if !data_dir.join(pack).is_file() {
        return Err(Error::Convert(format!(
            "数据目录缺少 {pack}：{}",
            data_dir.join(pack).display()
        )));
    }
    Ok(())
}
