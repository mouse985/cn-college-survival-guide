//! hanzi-writer 骨架（每字的中线笔画），按固定 1024 网格映射到字身，
//! 只平移、不逐字缩放——字与字之间的相对大小和留白由网格本身决定。
//!
//! 不能按每个字自己的 bbox 最长边归一化：那样「日、了、口」会被放大到
//! 和「永、十」一样大，整页看起来像每个格子都塞满一个字。

use std::collections::HashMap;
use std::path::PathBuf;

use serde::Deserialize;

use super::geometry::{Pt, BODY};
use crate::{Error, Result};

/// 与 `deta/stroke_compose.py` 的 EM_GRID / EM_FILL 必须完全一致：
/// 一个 1024 网格映射到 240 画布后的像素边长取 232，最大字仍接近 BODY。
const EM_GRID: f64 = 1024.0;
const EM_FILL: f64 = 232.0;

#[derive(Deserialize)]
struct RawSkeleton {
    medians: Vec<Vec<[f64; 2]>>,
}

pub struct SkeletonStore {
    dir: PathBuf,
    cache: HashMap<char, Vec<Vec<Pt>>>,
}

impl SkeletonStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, cache: HashMap::new() }
    }

    pub fn strokes(&mut self, ch: char) -> Result<Vec<Vec<Pt>>> {
        if let Some(cached) = self.cache.get(&ch) {
            return Ok(cached.clone());
        }
        let path = self.dir.join(format!("{ch}.json"));
        if !path.exists() {
            return Err(Error::MissingSkeleton(ch));
        }
        let text = std::fs::read_to_string(&path).map_err(|e| crate::error::io(&path, e))?;
        let raw: RawSkeleton =
            serde_json::from_str(&text).map_err(|e| crate::error::json(&path, e))?;
        if raw.medians.is_empty() {
            return Err(Error::Parse(format!("{ch} 骨架没有 medians")));
        }

        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for stroke in &raw.medians {
            for point in stroke {
                min[0] = min[0].min(point[0]);
                min[1] = min[1].min(point[1]);
                max[0] = max[0].max(point[0]);
                max[1] = max[1].max(point[1]);
            }
        }
        let span = (max[0] - min[0]).max(max[1] - min[1]);
        if span < 1.0 {
            return Err(Error::Parse(format!("{ch} 骨架退化（bbox 边长 {span:.1}）")));
        }

        // 网格单位 → 画布单位；compose 铺点时还会乘 BODY，所以这里先除掉
        let divisor = EM_GRID * BODY / EM_FILL;
        // 水平按 bbox 居中；垂直让底边落在同一位置（小字不能浮在基线上方）。
        // 骨架的 y 是 y-up：min[1] 才是视觉底边。
        let x_center = (min[0] + max[0]) / 2.0;
        let y_ref = min[1] + 0.5 * divisor;
        let normalized: Vec<Vec<Pt>> = raw
            .medians
            .iter()
            .map(|stroke| {
                stroke
                    .iter()
                    .map(|p| [(p[0] - x_center) / divisor, (p[1] - y_ref) / divisor])
                    .collect()
            })
            .collect();
        self.cache.insert(ch, normalized.clone());
        Ok(normalized)
    }
}
