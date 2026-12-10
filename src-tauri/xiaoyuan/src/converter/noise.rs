//! 涂改字库（脏字）：加密包 `dirt.bin`。
//!
//! 每个脏字 = 某个真实字 + 7~8 道涂改痕迹，由离线工具生成；
//! 索引记录 `{char, file, anchor}`，运行时按需解码，与正常字库完全分开。
//!
//! 渲染策略（见 render.rs）：选中某个字时，先在它的位置写一个「同字的脏字」，
//! 再在其后写正确的字，形成“写错了、划掉、改成正确的”效果。

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use super::glyph::pack::GlyphPack;
use crate::converter::glyph::Glyph;
use crate::Result;

/// 涂改与书写观感参数。
#[derive(Clone, Copy, Debug)]
pub struct NoiseParams {
    /// 整篇插入脏字的次数；0 = 不涂改。
    pub frequency: u32,
    /// 整齐度 0.0（整齐）~1.0（凌乱），控制字形抖动与脏字的偏移/角度。
    pub neatness: f32,
    /// 文字对比度 0.0~1.0：越高抗锯齿边缘越实，墨色越重。
    pub contrast: f32,
    /// 墨水浸蚀 0.0~1.0：越高字缘渗出的细碎墨线越多。
    pub bleed: f32,
}

impl NoiseParams {
    pub fn active(&self) -> bool {
        self.frequency > 0
    }
}

pub struct DirtStore {
    pack: Option<GlyphPack>,
    loaded: HashMap<char, Rc<Glyph>>,
}

impl DirtStore {
    /// 空库：涂改关闭时使用，不触碰 dirt.bin。
    pub fn empty() -> Self {
        Self { pack: None, loaded: HashMap::new() }
    }

    /// 加载 dirt.bin；文件不存在时返回空库。
    pub fn load(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("dirt.bin");
        if !path.is_file() {
            return Ok(Self::empty());
        }
        Ok(Self {
            pack: Some(GlyphPack::open(&path)?),
            loaded: HashMap::new(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.pack.as_ref().map_or(true, |pack| pack.is_empty())
    }

    pub fn len(&self) -> usize {
        self.pack.as_ref().map_or(0, |pack| pack.len())
    }

    /// 该字是否有对应的脏字（渲染时只会挑库内匹配的字）。
    pub fn contains(&self, ch: char) -> bool {
        self.pack.as_ref().map_or(false, |pack| pack.entry(ch).is_some())
    }

    /// 按需解码脏字；库内没有该字时返回 None。
    pub fn glyph(&mut self, ch: char) -> Result<Option<Rc<Glyph>>> {
        if let Some(cached) = self.loaded.get(&ch) {
            return Ok(Some(cached.clone()));
        }
        let Some(pack) = self.pack.as_mut() else {
            return Ok(None);
        };
        let Some(entry) = pack.entry(ch) else {
            return Ok(None);
        };
        let alpha = pack.read_alpha(ch, entry)?;
        let glyph = Rc::new(Glyph {
            width: entry.width,
            height: entry.height,
            anchor: entry.anchor,
            alpha,
        });
        self.loaded.insert(ch, glyph.clone());
        Ok(Some(glyph))
    }
}
