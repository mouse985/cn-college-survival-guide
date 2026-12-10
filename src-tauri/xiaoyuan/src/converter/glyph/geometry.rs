//! 笔画几何：重采样、平滑、签名（折点/方向/长度）、投影、按 t 取点。
//!
//! 这里的每个函数都与 `deta/stroke_compose.py` 同口径——合成器靠「源笔画和
//! 目标笔画用完全相同的预处理」才能让折点数、起止方向可比。

use std::f64::consts::PI;

pub type Pt = [f64; 2];

pub const SAMPLES: usize = 64;          // 中心线等弧长重采样点数
pub const CANVAS: usize = 240;          // 字形画布边长（px）
pub const BODY: f64 = 200.0;            // 字身像素边长（留 20px 余量）
pub const CORNER_DEG: f64 = 50.0;       // 相邻段方向差超过它算一个折点
pub const SEG_COUNT: usize = 8;         // 折点检测的分段数
pub const DIR_WINDOW: f64 = 0.20;       // 起止方向取前/后 20% 弧长的弦

/// 笔画签名：折点数量与位置、起止方向、长度、直线度。
#[derive(Clone, Debug)]
pub struct Signature {
    pub corners: usize,
    pub corner_ts: Vec<f64>,
    pub start: f64,
    pub end: f64,
    pub length: f64,
    pub straight: f64,
}

/// 目标笔画（骨架里的某一笔）预处理后的形态。
pub struct Target {
    pub signature: Signature,
    pub points: Vec<Pt>,
    pub tangents: Vec<Pt>,
    pub length: f64,
}

pub fn norm(v: Pt) -> f64 {
    (v[0] * v[0] + v[1] * v[1]).sqrt()
}

fn sub(a: Pt, b: Pt) -> Pt {
    [a[0] - b[0], a[1] - b[1]]
}

/// 等弧长重采样，返回 (点, 单位切向, 总长)；退化线段返回 None。
pub fn resample(points: &[Pt], count: usize) -> Option<(Vec<Pt>, Vec<Pt>, f64)> {
    if points.len() < 2 {
        return None;
    }
    let mut cumulative = Vec::with_capacity(points.len());
    cumulative.push(0.0);
    for i in 1..points.len() {
        cumulative.push(cumulative[i - 1] + norm(sub(points[i], points[i - 1])));
    }
    let total = *cumulative.last().unwrap();
    if total < 1e-6 {
        return None;
    }

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let target = total * i as f64 / (count - 1) as f64;
        out.push(interp(points, &cumulative, target));
    }
    let tangents = gradient_normalized(&out);
    Some((out, tangents, total))
}

/// 与 np.interp 一致：落在首尾之外取端点，区间内线性插值。
fn interp(points: &[Pt], cumulative: &[f64], x: f64) -> Pt {
    let last = cumulative.len() - 1;
    if x <= cumulative[0] {
        return points[0];
    }
    if x >= cumulative[last] {
        return points[last];
    }
    let mut low = 0usize;
    let mut high = last;
    while high - low > 1 {
        let mid = (low + high) / 2;
        if cumulative[mid] <= x {
            low = mid;
        } else {
            high = mid;
        }
    }
    let span = cumulative[high] - cumulative[low];
    let frac = if span > 1e-12 { (x - cumulative[low]) / span } else { 0.0 };
    [
        points[low][0] + (points[high][0] - points[low][0]) * frac,
        points[low][1] + (points[high][1] - points[low][1]) * frac,
    ]
}

/// 与 np.gradient(axis=0) 一致：内部中心差分、两端单侧差分，再逐点归一化。
pub(crate) fn gradient_normalized(points: &[Pt]) -> Vec<Pt> {
    let n = points.len();
    let mut out = vec![[0.0, 0.0]; n];
    if n < 2 {
        return out;
    }
    for i in 0..n {
        let (a, b) = if i == 0 {
            (0, 1)
        } else if i == n - 1 {
            (n - 2, n - 1)
        } else {
            (i - 1, i + 1)
        };
        let denom = (b - a) as f64;
        out[i] = [
            (points[b][0] - points[a][0]) / denom,
            (points[b][1] - points[a][1]) / denom,
        ];
    }
    for item in &mut out {
        let len = norm(*item) + 1e-9;
        item[0] /= len;
        item[1] /= len;
    }
    out
}

/// 移动平均去抖动，首尾 window/2 点保持原样（起笔/收笔是笔锋）。
pub fn smooth_points(points: &[Pt], window: usize) -> Vec<Pt> {
    let n = points.len();
    if n < window + 2 {
        return points.to_vec();
    }
    let pad = window / 2;
    let mut padded = Vec::with_capacity(n + 2 * pad);
    for _ in 0..pad {
        padded.push(points[0]);
    }
    padded.extend_from_slice(points);
    for _ in 0..pad {
        padded.push(points[n - 1]);
    }

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut x = 0.0;
        let mut y = 0.0;
        for j in 0..window {
            x += padded[i + j][0];
            y += padded[i + j][1];
        }
        out.push([x / window as f64, y / window as f64]);
    }
    for i in 0..pad {
        out[i] = points[i];
        out[n - pad + i] = points[n - pad + i];
    }
    out
}

fn bounds(n: usize) -> Vec<usize> {
    let last = (n - 1) as f64;
    (0..=SEG_COUNT)
        .map(|i| (last * i as f64 / SEG_COUNT as f64).round() as usize)
        .collect()
}

fn chord_angle(points: &[Pt], fallback: f64) -> f64 {
    let k = ((points.len() as f64) * DIR_WINDOW).trunc() as usize;
    let k = k.max(2).min(points.len() - 1);
    let delta = sub(points[k], points[0]);
    let len = norm(delta);
    if len > 1e-9 {
        delta[1].atan2(delta[0])
    } else {
        fallback
    }
}

pub fn signature(points: &[Pt], tangents: &[Pt], length: f64) -> Signature {
    let n = points.len();
    let angles: Vec<f64> = tangents.iter().map(|t| t[1].atan2(t[0])).collect();
    let chord = norm(sub(points[n - 1], points[0]));
    let edge = bounds(n);

    let mut seg_angles = Vec::with_capacity(SEG_COUNT);
    for pair in edge.windows(2) {
        let delta = sub(points[pair[1]], points[pair[0]]);
        seg_angles.push(delta[1].atan2(delta[0]));
    }

    let mut corner_ts = vec![0.0];
    let mut corners = 0usize;
    let threshold = CORNER_DEG.to_radians();
    for i in 0..seg_angles.len().saturating_sub(1) {
        let delta = seg_angles[i + 1] - seg_angles[i];
        let turn = ((delta + PI).rem_euclid(2.0 * PI) - PI).abs();
        if turn > threshold {
            corners += 1;
            corner_ts.push(edge[i + 1] as f64 / (n - 1) as f64);
        }
    }
    corner_ts.push(1.0);

    let reversed: Vec<Pt> = points.iter().rev().copied().collect();
    Signature {
        corners,
        corner_ts,
        start: chord_angle(points, angles[0]),
        end: chord_angle(&reversed, angles[n - 1]),
        length,
        straight: chord / length.max(1e-6),
    }
}

/// 骨架笔画 → 与实例库同口径的签名与采样点。
pub fn prepare_target(polyline: &[Pt]) -> Option<Target> {
    let (resampled, _, length) = resample(polyline, SAMPLES)?;
    let points = smooth_points(&resampled, 5);
    let tangents = gradient_normalized(&points);
    Some(Target {
        signature: signature(&points, &tangents, length),
        points,
        tangents,
        length,
    })
}

/// 点集 → (t 沿弧长 0..1, 带符号法向距离)。
pub fn project(points: &[Pt], polyline: &[Pt]) -> (Vec<f64>, Vec<f64>) {
    let n = points.len();
    let mut best = vec![f64::INFINITY; n];
    let mut best_t = vec![0.0; n];
    let mut best_d = vec![0.0; n];
    let total: f64 = polyline
        .windows(2)
        .map(|w| norm(sub(w[1], w[0])))
        .sum::<f64>()
        .max(1e-9);

    let mut travelled = 0.0;
    for w in polyline.windows(2) {
        let a = w[0];
        let ab = sub(w[1], a);
        let seg = norm(ab);
        if seg < 1e-9 {
            continue;
        }
        for i in 0..n {
            let ap = sub(points[i], a);
            let local_t = ((ap[0] * ab[0] + ap[1] * ab[1]) / (seg * seg)).clamp(0.0, 1.0);
            let projected = [a[0] + local_t * ab[0], a[1] + local_t * ab[1]];
            let distance = norm(sub(points[i], projected));
            if distance < best[i] {
                let cross = ab[0] * ap[1] - ab[1] * ap[0];
                best[i] = distance;
                best_t[i] = (travelled + local_t * seg) / total;
                best_d[i] = if cross >= 0.0 { distance } else { -distance };
            }
        }
        travelled += seg;
    }
    (best_t, best_d)
}

/// 按 t（0..1）在折线上取位置与切向。
pub fn sample_path(points: &[Pt], tangents: &[Pt], t: &[f64]) -> (Vec<Pt>, Vec<Pt>) {
    let n = points.len();
    let mut positions = Vec::with_capacity(t.len());
    let mut directions = Vec::with_capacity(t.len());
    for &value in t {
        let pos = value * (n - 1) as f64;
        let low = (pos.floor() as isize).clamp(0, (n - 1) as isize) as usize;
        let high = (low + 1).min(n - 1);
        let frac = pos - low as f64;
        positions.push([
            points[low][0] * (1.0 - frac) + points[high][0] * frac,
            points[low][1] * (1.0 - frac) + points[high][1] * frac,
        ]);
        let mut dir = [
            tangents[low][0] * (1.0 - frac) + tangents[high][0] * frac,
            tangents[low][1] * (1.0 - frac) + tangents[high][1] * frac,
        ];
        let len = norm(dir) + 1e-9;
        dir[0] /= len;
        dir[1] /= len;
        directions.push(dir);
    }
    (positions, directions)
}

/// numpy 默认（linear）分位数。
pub fn percentile(values: &[f64], q: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pos = (sorted.len() - 1) as f64 * q;
    let low = pos.floor() as usize;
    let high = pos.ceil() as usize;
    if low == high {
        sorted[low]
    } else {
        sorted[low] + (sorted[high] - sorted[low]) * (pos - low as f64)
    }
}

pub fn angle_gap(a: f64, b: f64) -> f64 {
    let d = (a - b).abs().rem_euclid(2.0 * PI);
    d.min(2.0 * PI - d)
}
