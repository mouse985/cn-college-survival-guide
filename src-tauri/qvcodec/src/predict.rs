//! 帧内预测与帧间运动补偿。
//!
//! 帧内预测（4 种模式，宏块级 16x16 / 色度 8x8）：
//! - DC：上、左邻居均值，适合平坦区域；
//! - Vertical：复制上方一行，适合水平边缘（表格、代码行）；
//! - Horizontal：复制左方一列，适合垂直边缘（窗口边框）；
//! - TrueMotion：`left + top - top_left`，适合渐变背景。
//!
//! 帧间补偿：1/2 像素精度双线性插值。运动估计出来的 MV 以 1/2 亮度
//! 像素为单位，整数部分做平移，小数部分做 (a+b+1)>>1 的双线性混合。
//!
//! 边界处理：帧尺寸已补齐到宏块边界，左右/上下按平面边界 clamp。

use crate::frame::Plane;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IntraMode {
    Dc = 0,
    Vertical = 1,
    Horizontal = 2,
    TrueMotion = 3,
}

impl IntraMode {
    pub const ALL: [IntraMode; 4] = [
        IntraMode::Dc,
        IntraMode::Vertical,
        IntraMode::Horizontal,
        IntraMode::TrueMotion,
    ];

    #[inline]
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(IntraMode::Dc),
            1 => Some(IntraMode::Vertical),
            2 => Some(IntraMode::Horizontal),
            3 => Some(IntraMode::TrueMotion),
            _ => None,
        }
    }
}

/// 预测所需的邻居样本。
pub struct Neighbors {
    pub top: [u8; 16],
    pub left: [u8; 16],
    pub tl: u8,
    pub has_top: bool,
    pub has_left: bool,
}

/// 采集 (x, y) 处 `size x size` 块的预测邻居。
pub fn gather(plane: &Plane, x: usize, y: usize, size: usize) -> Neighbors {
    debug_assert!(size <= 16);
    let mut top = [0u8; 16];
    let mut left = [0u8; 16];
    let has_top = y > 0;
    let has_left = x > 0;

    if has_top {
        for i in 0..size {
            top[i] = plane.at(x + i, y - 1);
        }
    }
    if has_left {
        for i in 0..size {
            left[i] = plane.at(x - 1, y + i);
        }
    }
    let tl = match (has_left, has_top) {
        (true, true) => plane.at(x - 1, y - 1),
        (true, false) => left[0],
        (false, true) => top[0],
        (false, false) => 128,
    };
    if !has_left {
        let v = if has_top { top[0] } else { 128 };
        left[..size].fill(v);
    }
    if !has_top {
        let v = if has_left { left[0] } else { 128 };
        top[..size].fill(v);
    }
    Neighbors {
        top,
        left,
        tl,
        has_top,
        has_left,
    }
}

/// 把预测结果写入 `dst`。`dst` 指向块左上角，行跨度 `dst_stride`。
pub fn predict_into(
    dst: &mut [u8],
    dst_stride: usize,
    nb: &Neighbors,
    size: usize,
    mode: IntraMode,
) {
    match mode {
        IntraMode::Dc => {
            let v = dc_value(nb, size);
            for r in 0..size {
                let row = &mut dst[r * dst_stride..r * dst_stride + size];
                row.fill(v);
            }
        }
        IntraMode::Vertical => {
            for r in 0..size {
                let row = &mut dst[r * dst_stride..r * dst_stride + size];
                row.copy_from_slice(&nb.top[..size]);
            }
        }
        IntraMode::Horizontal => {
            for r in 0..size {
                let v = nb.left[r];
                let row = &mut dst[r * dst_stride..r * dst_stride + size];
                row.fill(v);
            }
        }
        IntraMode::TrueMotion => {
            let tl = nb.tl as i32;
            for r in 0..size {
                let l = nb.left[r] as i32;
                for c in 0..size {
                    let t = nb.top[c] as i32;
                    let v = (l + t - tl).clamp(0, 255) as u8;
                    dst[r * dst_stride + c] = v;
                }
            }
        }
    }
}

#[inline]
fn dc_value(nb: &Neighbors, size: usize) -> u8 {
    match (nb.has_top, nb.has_left) {
        (true, true) => {
            let mut sum = 0u32;
            for i in 0..size {
                sum += nb.top[i] as u32 + nb.left[i] as u32;
            }
            ((sum + size as u32) / (2 * size as u32)) as u8
        }
        (true, false) => {
            let mut sum = 0u32;
            for i in 0..size {
                sum += nb.top[i] as u32;
            }
            ((sum + size as u32 / 2) / size as u32) as u8
        }
        (false, true) => {
            let mut sum = 0u32;
            for i in 0..size {
                sum += nb.left[i] as u32;
            }
            ((sum + size as u32 / 2) / size as u32) as u8
        }
        (false, false) => 128,
    }
}

/// 直接在帧平面上完成一次帧内预测。
pub fn intra_predict(plane: &mut Plane, x: usize, y: usize, size: usize, mode: IntraMode) {
    let nb = gather(plane, x, y, size);
    let stride = plane.stride;
    let data = plane.data_mut();
    predict_into(&mut data[y * stride + x..], stride, &nb, size, mode);
}

#[inline]
fn fetch(p: &Plane, x: i32, y: i32) -> i32 {
    let cx = x.clamp(0, p.width as i32 - 1) as usize;
    let cy = y.clamp(0, p.height as i32 - 1) as usize;
    p.at(cx, cy) as i32
}

#[inline]
fn interp_pixel(p: &Plane, sx: i32, sy: i32, fx: i32, fy: i32) -> u8 {
    if fx == 0 && fy == 0 {
        return fetch(p, sx, sy) as u8;
    }
    if fx == 0 {
        // 只做垂直方向半像素：两次取样即可。
        let a = fetch(p, sx, sy);
        let c = fetch(p, sx, sy + 1);
        return ((a * (2 - fy) + c * fy + 1) >> 1) as u8;
    }
    if fy == 0 {
        // 只做水平方向半像素。
        let a = fetch(p, sx, sy);
        let b = fetch(p, sx + 1, sy);
        return ((a * (2 - fx) + b * fx + 1) >> 1) as u8;
    }
    let a = fetch(p, sx, sy);
    let b = fetch(p, sx + 1, sy);
    let c = fetch(p, sx, sy + 1);
    let d = fetch(p, sx + 1, sy + 1);
    let top = a * (2 - fx) + b * fx;
    let bot = c * (2 - fx) + d * fx;
    (((top * (2 - fy) + bot * fy) + 2) >> 2) as u8
}

/// 用参考帧和运动矢量预测一个块，写入 `dst`。
///
/// `mvx/mvy` 单位是 1/2 像素；`x/y` 是目标块在 `dst` 中的坐标。
pub fn mc_block(
    dst: &mut Plane,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    refp: &Plane,
    mvx: i32,
    mvy: i32,
) {
    let sx0 = x as i32 + (mvx >> 1);
    let sy0 = y as i32 + (mvy >> 1);
    let fx = mvx & 1;
    let fy = mvy & 1;
    // 整数 MV 且完全落在参考帧内部：整行 memcpy，是帧间最热的路径。
    if fx == 0 && fy == 0 && sx0 >= 0 && sy0 >= 0 {
        let sx = sx0 as usize;
        let sy = sy0 as usize;
        if sx + w <= refp.width && sy + h <= refp.height {
            for r in 0..h {
                let so = (sy + r) * refp.stride + sx;
                let dof = (y + r) * dst.stride + x;
                dst.data_mut()[dof..dof + w]
                    .copy_from_slice(&refp.data()[so..so + w]);
            }
            return;
        }
    }
    let stride = dst.stride;
    let data = dst.data_mut();
    for r in 0..h {
        for c in 0..w {
            let v = interp_pixel(refp, sx0 + c as i32, sy0 + r as i32, fx, fy);
            data[(y + r) * stride + x + c] = v;
        }
    }
}

/// 不落盘的运动补偿 SAD：直接比较插值后的参考块与源块。
pub fn mc_sad(
    refp: &Plane,
    x: usize,
    y: usize,
    src: &[u8],
    src_stride: usize,
    mvx: i32,
    mvy: i32,
    w: usize,
    h: usize,
) -> u32 {
    let sx0 = x as i32 + (mvx >> 1);
    let sy0 = y as i32 + (mvy >> 1);
    let fx = mvx & 1;
    let fy = mvy & 1;
    let mut sum = 0u32;
    for r in 0..h {
        let so = r * src_stride;
        for c in 0..w {
            let p = interp_pixel(refp, sx0 + c as i32, sy0 + r as i32, fx, fy);
            let d = p as i32 - src[so + c] as i32;
            sum += d.unsigned_abs();
        }
    }
    sum
}

/// 隔行隔列采样的 MC SAD，用于 1/2 像素细化的候选排序。
///
/// 细化只需要在 8 个候选里挑相对最优，不需要绝对精确；4 倍采样
/// 能把这一步的开销压到原来的 1/4。
pub fn mc_sad_fast(
    refp: &Plane,
    x: usize,
    y: usize,
    src: &[u8],
    src_stride: usize,
    mvx: i32,
    mvy: i32,
    w: usize,
    h: usize,
) -> u32 {
    let sx0 = x as i32 + (mvx >> 1);
    let sy0 = y as i32 + (mvy >> 1);
    let fx = mvx & 1;
    let fy = mvy & 1;
    let mut sum = 0u32;
    let mut r = 0usize;
    while r < h {
        let so = r * src_stride;
        let mut c = 0usize;
        while c < w {
            let p = interp_pixel(refp, sx0 + c as i32, sy0 + r as i32, fx, fy);
            let d = p as i32 - src[so + c] as i32;
            sum += d.unsigned_abs();
            c += 2;
        }
        r += 2;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dc_and_directional_prediction() {
        let mut p = Plane::new(32, 32);
        for y in 0..32 {
            for x in 0..32 {
                p.set(x, y, 100);
            }
        }
        // 让 (8,8) 块的左邻居变成 50，上方仍是 100。
        for y in 8..16 {
            p.set(7, y, 50);
        }
        let nb = gather(&p, 8, 8, 8);
        let mut dst = [0u8; 64];
        predict_into(&mut dst, 8, &nb, 8, IntraMode::Vertical);
        assert!(dst.iter().all(|&v| v == 100));
        predict_into(&mut dst, 8, &nb, 8, IntraMode::TrueMotion);
        // left=50, top=100, tl=100 -> 50
        assert!(dst.iter().all(|&v| v == 50));
    }

    #[test]
    fn half_pel_interpolation_averages() {
        let mut r = Plane::new(16, 16);
        r.set(0, 0, 100);
        let mut d = Plane::new(16, 16);
        mc_block(&mut d, 0, 0, 16, 16, &r, 1, 0);
        // 第一行在半像素处取 (100+0+1)/2 = 50
        assert_eq!(d.at(0, 0), 50);
    }
}
