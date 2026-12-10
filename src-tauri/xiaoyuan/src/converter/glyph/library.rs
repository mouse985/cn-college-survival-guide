//! 笔画实例库：把 AI 基础笔画的位图参数化成 (中心线, 带符号法向距离)。
//!
//! 每个条目同时放一份「反向副本」：hanzi-writer 骨架里有些笔画点序是从右往左的，
//! 不建反向副本会被起笔方向硬约束挡掉。

use std::path::Path;

use serde::Deserialize;

use super::geometry::{self, Pt, Signature, SAMPLES};
use crate::{Error, Result};

#[derive(Deserialize)]
#[allow(dead_code)]
struct RawEntry {
    file: String,
    w: f64,
    h: f64,
    anchor: f64,
    median: Vec<[f64; 2]>,
}

pub struct StrokeItem {
    pub media: Vec<Pt>,
    pub signature: Signature,
    pub local: Vec<Pt>,
    pub alpha: Vec<f32>,
    pub anchor: f64,
    pub flip: bool,
    pub source: String,
    projected: Option<(Vec<f64>, Vec<f64>)>,
}

pub struct StrokeLibrary {
    pub items: Vec<StrokeItem>,
}

impl StrokeLibrary {
    pub fn load(library: &Path, stroke_dir: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(library).map_err(|e| crate::error::io(library, e))?;
        let entries: Vec<RawEntry> =
            serde_json::from_str(&text).map_err(|e| crate::error::json(library, e))?;

        let mut items = Vec::new();
        for entry in entries {
            let Some((points, _, length)) = geometry::resample(&entry.median, SAMPLES) else {
                continue;
            };
            let points = geometry::smooth_points(&points, 5);
            let tangents = geometry::gradient_normalized(&points);
            let signature = geometry::signature(&points, &tangents, length);

            let path = stroke_dir.join(&entry.file);
            let rgba = image::open(&path)
                .map_err(|e| crate::error::image(&path, e))?
                .to_rgba8();

            // 源像素 → 字身单位：x 以字身中心为 0，y 以基线为 0（y 向上）
            let anchor = entry.anchor;
            let mut local = Vec::new();
            let mut alpha = Vec::new();
            for (x, y, pixel) in rgba.enumerate_pixels() {
                let a = pixel[3];
                if a > 96 {
                    local.push([
                        (x as f64 - entry.w / 2.0) / anchor,
                        (anchor - y as f64) / anchor,
                    ]);
                    alpha.push((a as f32 / 255.0).clamp(0.0, 1.0));
                }
            }

            // 剔除离中心线过远的像素：Voronoi 分割会把邻笔碎块算进来，
            // 这些点的 |d| 是正常笔宽的 3-5 倍，合成时会在远处长出墨点
            let (_, raw_d) = geometry::project(&local, &points);
            let abs_d: Vec<f64> = raw_d.iter().map(|d| d.abs()).collect();
            let limit = (geometry::percentile(&abs_d, 0.70) * 2.0).max(0.02);
            let mut keep_local = Vec::new();
            let mut keep_alpha = Vec::new();
            for (index, point) in local.iter().enumerate() {
                if raw_d[index].abs() <= limit {
                    keep_local.push(*point);
                    keep_alpha.push(alpha[index]);
                }
            }
            if keep_local.len() < 12 {
                continue;
            }

            items.push(StrokeItem {
                media: points.clone(),
                signature: signature.clone(),
                local: keep_local.clone(),
                alpha: keep_alpha.clone(),
                anchor,
                flip: false,
                source: entry.file.clone(),
                projected: None,
            });

            let reverse_media: Vec<Pt> = points.iter().rev().copied().collect();
            let reverse_tangents: Vec<Pt> = tangents
                .iter()
                .rev()
                .map(|t| [-t[0], -t[1]])
                .collect();
            items.push(StrokeItem {
                media: reverse_media.clone(),
                signature: geometry::signature(&reverse_media, &reverse_tangents, length),
                local: keep_local,
                alpha: keep_alpha,
                anchor,
                flip: true,
                source: entry.file,
                projected: None,
            });
        }

        if items.is_empty() {
            return Err(Error::Convert(format!(
                "笔画库为空：{}",
                library.display()
            )));
        }
        Ok(Self { items })
    }

    pub fn item(&self, index: usize) -> &StrokeItem {
        &self.items[index]
    }

    /// 段结构 + 起笔方向做硬约束，其余按软代价取最近邻。
    pub fn choose(&self, target: &Signature) -> Result<usize> {
        let mut best = None;
        let mut best_cost = f64::INFINITY;
        for (index, item) in self.items.iter().enumerate() {
            let source = &item.signature;
            if source.corner_ts.len() != target.corner_ts.len() {
                continue;
            }
            if geometry::angle_gap(source.start, target.start) > 65f64.to_radians() {
                continue;
            }
            let cost = (source.length.max(1e-3) / target.length.max(1e-3)).ln().abs()
                + 6.0 * geometry::angle_gap(source.start, target.start)
                + 2.0 * geometry::angle_gap(source.end, target.end)
                + 2.0 * (source.straight - target.straight).abs();
            if cost < best_cost {
                best = Some(index);
                best_cost = cost;
            }
        }
        best.ok_or_else(|| {
            Error::NoStrokeMatch(format!(
                "目标折点 {} 个、起角 {:.0}°、长度 {:.2}；候选池 {} 条",
                target.corners,
                target.start.to_degrees(),
                target.length,
                self.items.len()
            ))
        })
    }

    /// (t, d) 只依赖实例自身，按需算一次后缓存。
    pub fn projected(&mut self, index: usize) -> (Vec<f64>, Vec<f64>) {
        let item = &mut self.items[index];
        if item.projected.is_none() {
            item.projected = Some(geometry::project(&item.local, &item.media));
        }
        item.projected.clone().unwrap()
    }
}
