//! 笔画拼装：目标字骨架定布局，笔画实例定笔迹（保形变形）。
//!
//! 流程与 `deta/stroke_compose.py` 一致：
//!   1. 骨架每一笔 → `prepare_target`（重采样/平滑/签名）；
//!   2. 按折点数 + 起止方向 + 长度 + 直线度选实例；
//!   3. 实例的 (t, d) 通过折点对齐映射到目标路径，法向偏移后铺成墨点；
//!   4. 3×3 闭运算补掉放大采样留下的针孔，输出 240×240 alpha。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::geometry::{self, BODY, CANVAS};
use super::library::StrokeLibrary;
use super::skeleton::SkeletonStore;
use crate::{Error, Result};

pub struct Composer {
    library: StrokeLibrary,
    skeletons: SkeletonStore,
    cache: HashMap<char, Vec<u8>>,
}

impl Composer {
    pub fn new(library: &Path, stroke_dir: &Path, skeleton_dir: PathBuf) -> Result<Self> {
        Ok(Self {
            library: StrokeLibrary::load(library, stroke_dir)?,
            skeletons: SkeletonStore::new(skeleton_dir),
            cache: HashMap::new(),
        })
    }

    /// 合成一个汉字的 alpha 图（0..=255，240×240）。
    pub fn compose(&mut self, ch: char) -> Result<Vec<u8>> {
        if let Some(cached) = self.cache.get(&ch) {
            return Ok(cached.clone());
        }

        let strokes = self.skeletons.strokes(ch)?;
        let mut canvas = vec![0f32; CANVAS * CANVAS];
        let origin = CANVAS as f64 / 2.0;

        for polyline in &strokes {
            let Some(target) = geometry::prepare_target(polyline) else {
                continue;
            };
            let index = self.library.choose(&target.signature)?;
            let (t, mut d) = self.library.projected(index);
            let item = self.library.item(index);
            if item.flip {
                for value in &mut d {
                    *value = -*value;
                }
            }

            // 折点对齐：源笔画折点的弧长映射到目标折点，避免折角被压成斜线
            let mapped: Vec<f64> = t
                .iter()
                .map(|value| {
                    interp1(
                        &item.signature.corner_ts,
                        &target.signature.corner_ts,
                        *value,
                    )
                })
                .collect();
            let (positions, directions) =
                geometry::sample_path(&target.points, &target.tangents, &mapped);

            let reach = ((BODY / item.anchor).ceil() as usize).max(1);
            for k in 0..t.len() {
                let normal = [-directions[k][1], directions[k][0]];
                let placed = [
                    positions[k][0] + normal[0] * d[k],
                    positions[k][1] + normal[1] * d[k],
                ];
                let px = (origin + placed[0] * BODY).round() as isize;
                let py = (origin - placed[1] * BODY).round() as isize;
                let alpha = item.alpha[k];
                for ox in 0..reach {
                    for oy in 0..reach {
                        let qx = px + ox as isize;
                        let qy = py + oy as isize;
                        if qx >= 0 && qx < CANVAS as isize && qy >= 0 && qy < CANVAS as isize {
                            let slot = qy as usize * CANVAS + qx as usize;
                            if alpha > canvas[slot] {
                                canvas[slot] = alpha;
                            }
                        }
                    }
                }
            }
        }

        let closed = morph_close(&canvas, CANVAS, CANVAS, 1);
        let alpha: Vec<u8> = closed
            .iter()
            .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect();
        if alpha.iter().all(|v| *v == 0) {
            return Err(Error::Convert(format!("{ch} 合成结果为空")));
        }
        self.cache.insert(ch, alpha.clone());
        Ok(alpha)
    }
}

/// 与 np.interp 一致的一维线性插值（端点外取端值）。
fn interp1(xp: &[f64], fp: &[f64], x: f64) -> f64 {
    if xp.is_empty() {
        return 0.0;
    }
    if x <= xp[0] {
        return fp[0];
    }
    if x >= *xp.last().unwrap() {
        return *fp.last().unwrap();
    }
    let mut low = 0usize;
    let mut high = xp.len() - 1;
    while high - low > 1 {
        let mid = (low + high) / 2;
        if xp[mid] <= x {
            low = mid;
        } else {
            high = mid;
        }
    }
    let span = xp[high] - xp[low];
    let frac = if span > 1e-12 { (x - xp[low]) / span } else { 0.0 };
    fp[low] + (fp[high] - fp[low]) * frac
}

/// 3×3 闭运算（先膨胀后腐蚀），边界按中性值处理（与 OpenCV 一致）。
fn morph_close(source: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
    let dilated = morph(source, width, height, radius, true);
    morph(&dilated, width, height, radius, false)
}

fn morph(source: &[f32], width: usize, height: usize, radius: usize, maximum: bool) -> Vec<f32> {
    let mut out = vec![0f32; source.len()];
    for y in 0..height {
        for x in 0..width {
            let mut value = if maximum { 0.0f32 } else { f32::INFINITY };
            for dy in -(radius as isize)..=(radius as isize) {
                for dx in -(radius as isize)..=(radius as isize) {
                    let sx = x as isize + dx;
                    let sy = y as isize + dy;
                    if sx < 0 || sy < 0 || sx >= width as isize || sy >= height as isize {
                        continue;
                    }
                    let sample = source[sy as usize * width + sx as usize];
                    value = if maximum { value.max(sample) } else { value.min(sample) };
                }
            }
            out[y * width + x] = value;
        }
    }
    out
}
