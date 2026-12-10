//! 系统字库加载与字形栅格化。
//!
//! 只依赖 ttf-parser（纯 Rust 解析 TTF/OTF/TTC），轮廓到像素由本模块完成：
//! 贝塞尔离散成折线 → 扫描线求交 → 非零环绕填充，纵向 4 次采样做抗锯齿。
//! 安卓与 Windows 用同一套代码，只是字体路径不同。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use ttf_parser::{Face, GlyphId, OutlineBuilder};

use crate::{Error, Result};

/// 栅格化后的字形位图。
pub struct GlyphMask {
    pub width: u32,
    pub height: u32,
    /// 位图左边缘相对落笔点的偏移（像素，可负）
    pub left: f32,
    /// 位图顶边相对基线的偏移（像素，y 向下，通常为负）
    pub top: f32,
    pub alpha: Vec<u8>,
}

pub struct Font {
    face: Face<'static>,
    em: f32,
    cache: RefCell<HashMap<(char, u16), Option<GlyphMask>>>,
}

impl Font {
    pub fn load() -> Result<Self> {
        let (path, index) = locate_system_font()?;
        let bytes = std::fs::read(&path).map_err(|e| crate::error::io(Path::new(&path), e))?;
        // Face 借用字库字节；把字节泄漏成 'static，换取整个进程只解析一次。
        // 一份 CJK 字库约 10~20MB，进程生命周期内不释放，换实现简单。
        let data: &'static [u8] = Box::leak(bytes.into_boxed_slice());
        let face = Face::parse(data, index).map_err(|e| {
            Error::Parse(format!("字库 {path} 解析失败（index {index}）: {e}"))
        })?;
        let em = face.units_per_em().max(1) as f32;
        Ok(Self {
            face,
            em,
            cache: RefCell::new(HashMap::new()),
        })
    }

    /// 字距（pt）：优先取字库真实 advance，缺字形时按 CJK/ASCII 的常用比例兜底。
    ///
    /// 不能统一用 0.55em 近似：`i/l/E` 的真实步进差一倍，会把 English 排成
    /// 「Engl i sh」这种字间距。
    pub fn advance_pt(&self, ch: char, size_pt: f32) -> f32 {
        if let Some(glyph) = self.face.glyph_index(ch) {
            if let Some(advance) = self.face.glyph_hor_advance(glyph) {
                if advance > 0 {
                    return advance as f32 / self.em * size_pt;
                }
            }
        }
        if ch.is_whitespace() {
            size_pt * 0.5
        } else if ch.is_ascii() {
            size_pt * 0.55
        } else {
            size_pt * 1.05
        }
    }

    /// 取字形位图；`size_px` 是像素字号（pt × DPI/72）。
    pub fn mask(&self, ch: char, size_px: f32) -> Option<GlyphMask> {
        if ch.is_whitespace() || size_px <= 0.0 {
            return None;
        }
        // 量化到 0.5px：同样的字在不同段落里字号常只差零点几像素，复用缓存。
        let quantized = (size_px * 2.0).round().clamp(1.0, 8192.0) as u16;
        let key = (ch, quantized);
        if let Some(cached) = self.cache.borrow().get(&key) {
            return cached.as_ref().map(clone_mask);
        }
        let size = quantized as f32 / 2.0;
        let mask = self.rasterize(ch, size);
        self.cache.borrow_mut().insert(key, mask.as_ref().map(clone_mask));
        mask
    }

    fn rasterize(&self, ch: char, size_px: f32) -> Option<GlyphMask> {
        let glyph_id: GlyphId = self.face.glyph_index(ch)?;
        let scale = size_px / self.em;
        let mut builder = OutlineFlattener::new(scale);
        self.face.outline_glyph(glyph_id, &mut builder)?;
        builder.finish();

        let contours = builder.contours;
        if contours.is_empty() {
            return None;
        }

        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for contour in &contours {
            for &(x, y) in contour {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
        if !min_x.is_finite() || !min_y.is_finite() || max_x <= min_x || max_y <= min_y {
            return None;
        }

        // 像素原点向外取整，再各留 1px，避免抗锯齿边缘被裁掉。
        let ox = min_x.floor() as i32 - 1;
        let oy = min_y.floor() as i32 - 1;
        let width = (max_x.ceil() as i32 + 1 - ox).max(1) as u32;
        let height = (max_y.ceil() as i32 + 1 - oy).max(1) as u32;
        if width > 4096 || height > 4096 {
            return None;
        }

        let alpha = rasterize_polygons(&contours, width, height, ox as f32, oy as f32);
        Some(GlyphMask {
            width,
            height,
            left: ox as f32,
            top: oy as f32,
            alpha,
        })
    }
}

fn clone_mask(mask: &GlyphMask) -> GlyphMask {
    GlyphMask {
        width: mask.width,
        height: mask.height,
        left: mask.left,
        top: mask.top,
        alpha: mask.alpha.clone(),
    }
}

/// 各平台的系统 CJK 字体。找不到直接报错，不做「没字就跳过」的兜底。
fn locate_system_font() -> Result<(String, u32)> {
    #[cfg(target_os = "android")]
    let candidates = [
        "/system/fonts/NotoSansCJK-Regular.ttc",
        "/system/fonts/NotoSansCJKsc-Regular.otf",
        "/system/fonts/NotoSansSC-Regular.otf",
        "/system/fonts/DroidSansFallback.ttf",
    ];

    #[cfg(windows)]
    let candidates = [
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\msyh.ttf",
        "C:\\Windows\\Fonts\\simsun.ttc",
        "C:\\Windows\\Fonts\\simhei.ttf",
    ];

    #[cfg(all(not(target_os = "android"), not(windows)))]
    let candidates = [
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ];

    for path in candidates {
        if Path::new(path).is_file() {
            let index = default_collection_index(path);
            return Ok((path.to_owned(), index));
        }
    }
    Err(Error::Parse(
        "找不到可用的系统中文字库（安卓需 /system/fonts/NotoSansCJK-Regular.ttc）".to_owned(),
    ))
}

/// TTC 里取第 0 个字体：常见 CJK 合集第 0 个都含完整汉字与数学符号。
fn default_collection_index(path: &str) -> u32 {
    if !path.to_ascii_lowercase().ends_with(".ttc") {
        return 0;
    }
    0
}

struct OutlineFlattener {
    scale: f32,
    contours: Vec<Vec<(f32, f32)>>,
    current: Vec<(f32, f32)>,
}

impl OutlineFlattener {
    fn new(scale: f32) -> Self {
        Self {
            scale,
            contours: Vec::new(),
            current: Vec::new(),
        }
    }

    fn push(&mut self, x: f32, y: f32) {
        // 字体坐标 y 向上，像素坐标 y 向下，这里直接翻转
        self.current.push((x * self.scale, -y * self.scale));
    }

    fn flush(&mut self) {
        if self.current.len() >= 3 {
            let contour = std::mem::take(&mut self.current);
            self.contours.push(contour);
        } else {
            self.current.clear();
        }
    }

    fn finish(&mut self) {
        self.flush();
    }
}

impl OutlineBuilder for OutlineFlattener {
    fn move_to(&mut self, x: f32, y: f32) {
        self.flush();
        self.push(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.push(x, y);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let Some(&(x0, y0)) = self.current.last() else {
            self.push(x, y);
            return;
        };
        // 二次贝塞尔离散：8 段足够 40px 以内的字形平滑
        let steps = 8;
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let mt = 1.0 - t;
            let px = mt * mt * x0 + 2.0 * mt * t * (x1 * self.scale) + t * t * (x * self.scale);
            let py = mt * mt * y0 + 2.0 * mt * t * (-y1 * self.scale) + t * t * (-y * self.scale);
            self.current.push((px, py));
        }
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let Some(&(x0, y0)) = self.current.last() else {
            self.push(x, y);
            return;
        };
        let steps = 12;
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let mt = 1.0 - t;
            let px = mt * mt * mt * x0
                + 3.0 * mt * mt * t * (x1 * self.scale)
                + 3.0 * mt * t * t * (x2 * self.scale)
                + t * t * t * (x * self.scale);
            let py = mt * mt * mt * y0
                + 3.0 * mt * mt * t * (-y1 * self.scale)
                + 3.0 * mt * t * t * (-y2 * self.scale)
                + t * t * t * (-y * self.scale);
            self.current.push((px, py));
        }
    }

    fn close(&mut self) {
        self.flush();
    }
}

/// 非零环绕扫描线填充，纵向 4 倍采样。
fn rasterize_polygons(
    contours: &[Vec<(f32, f32)>],
    width: u32,
    height: u32,
    ox: f32,
    oy: f32,
) -> Vec<u8> {
    const SUB: usize = 4;
    let width_usize = width as usize;
    let mut coverage = vec![0.0f32; width_usize * height as usize];

    // 展开成边表，坐标平移到位图局部坐标
    let mut edges: Vec<(f32, f32, f32, f32)> = Vec::new();
    for contour in contours {
        let points: Vec<(f32, f32)> = contour
            .iter()
            .map(|&(x, y)| (x - ox, y - oy))
            .collect();
        if points.len() < 3 {
            continue;
        }
        for index in 0..points.len() {
            let (x0, y0) = points[index];
            let (x1, y1) = points[(index + 1) % points.len()];
            if (y0 - y1).abs() < 1e-4 {
                continue;
            }
            edges.push((x0, y0, x1, y1));
        }
    }
    if edges.is_empty() {
        return vec![0; width_usize * height as usize];
    }

    let mut crossings: Vec<(f32, i32)> = Vec::new();
    let weight = 1.0 / SUB as f32;

    for row in 0..height as usize {
        for sub in 0..SUB {
            let sy = row as f32 + (sub as f32 + 0.5) * weight;
            crossings.clear();
            for &(x0, y0, x1, y1) in &edges {
                let (ymin, ymax) = if y0 < y1 { (y0, y1) } else { (y1, y0) };
                if sy < ymin || sy >= ymax {
                    continue;
                }
                let t = (sy - y0) / (y1 - y0);
                let x = x0 + (x1 - x0) * t;
                let dir = if y1 > y0 { 1 } else { -1 };
                crossings.push((x, dir));
            }
            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

            let mut winding = 0i32;
            for index in 0..crossings.len() - 1 {
                winding += crossings[index].1;
                if winding == 0 {
                    continue;
                }
                let start = crossings[index].0.max(0.0);
                let end = crossings[index + 1].0.min(width as f32);
                if end <= start {
                    continue;
                }
                let first = start.floor() as usize;
                let last = (end.ceil() as usize).min(width_usize);
                for pixel in first..last {
                    let left = (pixel as f32).max(start);
                    let right = ((pixel + 1) as f32).min(end);
                    if right > left {
                        coverage[row * width_usize + pixel] += (right - left) * weight;
                    }
                }
            }
        }
    }

    coverage
        .into_iter()
        .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8)
        .collect()
}
