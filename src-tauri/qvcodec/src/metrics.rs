//! 客观质量指标与统计工具。
//!
//! 只实现考评规范真正会用到的部分：
//! - PSNR（Y/U/V 分量分别计算）；
//! - SSIM（8x8 窗口，对 UI 文字比 PSNR 更贴近人眼）；
//! - 百分位数（P50/P95/P99）与标准差。
//!
//! VMAF 需要训练模型与外部素材库，v1 不实现；报告中明确标注为未覆盖，
//! 不用近似值冒充。

use crate::frame::Plane;
use crate::simd;

/// 单平面 PSNR（dB）。完全相同时返回 99.0。
pub fn psnr_plane(a: &Plane, b: &Plane, w: usize, h: usize) -> f64 {
    let sse = simd::ssd(a.data(), a.stride, b.data(), b.stride, w, h);
    let n = (w * h) as f64;
    if sse == 0 {
        return 99.0;
    }
    let mse = sse as f64 / n;
    10.0 * ((255.0 * 255.0) / mse).log10()
}

/// 单平面 SSIM（8x8 窗口均值）。窗口不足 8x8 时返回 1.0（不参与统计）。
pub fn ssim_plane(a: &Plane, b: &Plane, w: usize, h: usize) -> f64 {
    if w < 8 || h < 8 {
        return 1.0;
    }
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);
    let blocks_x = w / 8;
    let blocks_y = h / 8;
    let mut sum = 0.0f64;
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let mut sa = 0.0f64;
            let mut sb = 0.0f64;
            let mut saa = 0.0f64;
            let mut sbb = 0.0f64;
            let mut sab = 0.0f64;
            for y in 0..8 {
                for x in 0..8 {
                    let pa = a.at(bx * 8 + x, by * 8 + y) as f64;
                    let pb = b.at(bx * 8 + x, by * 8 + y) as f64;
                    sa += pa;
                    sb += pb;
                    saa += pa * pa;
                    sbb += pb * pb;
                    sab += pa * pb;
                }
            }
            let n = 64.0f64;
            let ma = sa / n;
            let mb = sb / n;
            let va = saa / n - ma * ma;
            let vb = sbb / n - mb * mb;
            let cov = sab / n - ma * mb;
            let num = (2.0 * ma * mb + C1) * (2.0 * cov + C2);
            let den = (ma * ma + mb * mb + C1) * (va + vb + C2);
            sum += if den == 0.0 { 1.0 } else { num / den };
        }
    }
    sum / (blocks_x * blocks_y) as f64
}

/// 已排序序列的百分位（p 取 0.0~1.0）。
pub fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p.clamp(0.0, 1.0)).round() as usize;
    sorted[idx]
}

/// 均值与标准差（输入单位 ns）。
pub fn mean_std(vals: &[u64]) -> (f64, f64) {
    if vals.is_empty() {
        return (0.0, 0.0);
    }
    let n = vals.len() as f64;
    let mean = vals.iter().map(|&v| v as f64).sum::<f64>() / n;
    let var = vals
        .iter()
        .map(|&v| {
            let d = v as f64 - mean;
            d * d
        })
        .sum::<f64>()
        / n;
    (mean, var.sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psnr_identical_is_max() {
        let a = Plane::new(16, 16);
        let b = Plane::new(16, 16);
        assert_eq!(psnr_plane(&a, &b, 16, 16), 99.0);
    }

    #[test]
    fn psnr_known_difference() {
        let mut a = Plane::new(16, 16);
        let mut b = Plane::new(16, 16);
        for y in 0..16 {
            for x in 0..16 {
                a.set(x, y, 100);
                b.set(x, y, 101);
            }
        }
        // MSE = 1 -> PSNR = 10*log10(65025) ≈ 48.13
        let p = psnr_plane(&a, &b, 16, 16);
        assert!((p - 48.1308).abs() < 0.01, "psnr={p}");
    }

    #[test]
    fn percentiles() {
        let v: Vec<u64> = (1..=100).collect();
        assert_eq!(percentile(&v, 0.5), 51);
        assert_eq!(percentile(&v, 0.95), 95);
        assert_eq!(percentile(&v, 0.99), 99);
    }
}
