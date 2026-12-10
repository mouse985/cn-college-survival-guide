//! 运动估计。
//!
//! 算法：菱形搜索（Diamond Search）+ 1/2 像素细化。
//!
//! 为什么不用全搜索：4K 下每个宏块全搜索 ±16 需要 1089 次 SAD，
//! 8160 个宏块就是 890 万次 16x16 SAD，单帧无法实时。菱形搜索从预测
//! MV 出发，每轮只测 8 个邻居，通常 3~8 轮收敛，计算量降一个数量级。
//!
//! MV 单位是 1/2 亮度像素：整数部分决定平移，奇偶决定是否半像素插值。

use crate::predict::mc_sad_fast;
use crate::simd;
use crate::MB_SIZE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeResult {
    /// 水平 MV，单位 1/2 像素。
    pub mvx: i32,
    /// 垂直 MV，单位 1/2 像素。
    pub mvy: i32,
    /// 最优匹配的 SAD（1/2 像素位置）。
    pub sad: u32,
}

#[inline]
fn clamp_ref_origin(v: i32, limit: usize) -> i32 {
    v.clamp(0, limit as i32 - MB_SIZE as i32)
}

/// 对 `(mb_x, mb_y)` 宏块做运动估计。
///
/// `pred` 是来自左/上/右上的 MV 预测（1/2 像素）。
pub fn estimate(
    cur: &crate::frame::Plane,
    refp: &crate::frame::Plane,
    mb_x: usize,
    mb_y: usize,
    pred: (i32, i32),
    range: i32,
    half_pel: bool,
) -> MeResult {
    let px = (mb_x * MB_SIZE) as i32;
    let py = (mb_y * MB_SIZE) as i32;
    let range = range.max(1);

    let sad_at = |ix: i32, iy: i32| -> u32 {
        // 源块固定在 (px, py)，只移动参考块。
        let rx = clamp_ref_origin(px + ix, refp.width);
        let ry = clamp_ref_origin(py + iy, refp.height);
        let so = py as usize * cur.stride + px as usize;
        let ro = (ry as usize) * refp.stride + rx as usize;
        simd::sad(
            &cur.data()[so..],
            cur.stride,
            &refp.data()[ro..],
            refp.stride,
            MB_SIZE,
            MB_SIZE,
        )
    };

    let mut best_x = (pred.0 >> 1).clamp(-range, range);
    let mut best_y = (pred.1 >> 1).clamp(-range, range);
    let mut best_sad = sad_at(best_x, best_y);
    if best_sad == 0 {
        return MeResult {
            mvx: best_x * 2,
            mvy: best_y * 2,
            sad: 0,
        };
    }

    const DIAMOND: [(i32, i32); 8] = [
        (0, -1),
        (1, 0),
        (0, 1),
        (-1, 0),
        (1, -1),
        (1, 1),
        (-1, 1),
        (-1, -1),
    ];

    // 菱形迭代，最多 32 轮，防止在极端纹理上绕圈。
    for _ in 0..32 {
        let mut improved = false;
        let mut next_x = best_x;
        let mut next_y = best_y;
        let mut next_sad = best_sad;
        for (dx, dy) in DIAMOND {
            let cx = (best_x + dx).clamp(-range, range);
            let cy = (best_y + dy).clamp(-range, range);
            if cx == best_x && cy == best_y {
                continue;
            }
            let s = sad_at(cx, cy);
            if s < next_sad {
                next_sad = s;
                next_x = cx;
                next_y = cy;
                improved = true;
            }
        }
        best_x = next_x;
        best_y = next_y;
        best_sad = next_sad;
        if !improved || best_sad == 0 {
            break;
        }
    }

    // 1/2 像素细化：围绕最优整数位置再做 9 点搜索。
    // 快速档关闭细化后，MC 可以走整数整行 memcpy 的快路径。
    if half_pel {
        let src_off = (py as usize) * cur.stride + px as usize;
        let src = &cur.data()[src_off..];
        let mut best_mvx = best_x * 2;
        let mut best_mvy = best_y * 2;
        let mut best = best_sad;
        for dy in -1..=1 {
            for dx in -1..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let mvx = best_x * 2 + dx;
                let mvy = best_y * 2 + dy;
                let s = mc_sad_fast(
                    refp, px as usize, py as usize, src, cur.stride, mvx, mvy, MB_SIZE, MB_SIZE,
                );
                if s < best {
                    best = s;
                    best_mvx = mvx;
                    best_mvy = mvy;
                }
            }
        }
        return MeResult {
            mvx: best_mvx,
            mvy: best_mvy,
            sad: best,
        };
    }

    MeResult {
        mvx: best_x * 2,
        mvy: best_y * 2,
        sad: best_sad,
    }
}

/// 由左、上、右上三个 MV 计算中值预测。
pub fn median_predictor(left: Option<(i32, i32)>, top: Option<(i32, i32)>, top_right: Option<(i32, i32)>) -> (i32, i32) {
    match (left, top, top_right) {
        (Some(a), Some(b), Some(c)) => (
            median3(a.0, b.0, c.0),
            median3(a.1, b.1, c.1),
        ),
        (Some(a), Some(b), None) => ((a.0 + b.0) / 2, (a.1 + b.1) / 2),
        (Some(a), None, None) | (None, Some(a), None) | (None, None, Some(a)) => a,
        (Some(a), None, Some(c)) => (median3(a.0, 0, c.0), median3(a.1, 0, c.1)),
        (None, Some(b), Some(c)) => (median3(0, b.0, c.0), median3(0, b.1, c.1)),
        (None, None, None) => (0, 0),
    }
}

#[inline]
fn median3(a: i32, b: i32, c: i32) -> i32 {
    a + b + c - a.max(b).max(c) - a.min(b).min(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Plane;

    #[test]
    fn finds_translation() {
        let w = 64usize;
        let h = 64usize;
        let mut cur = Plane::new(w, h);
        // 二维正弦纹理：平滑、非周期对齐，SAD 曲面有唯一零点。
        for y in 0..h {
            for x in 0..w {
                let fx = x as f64 * 0.35;
                let fy = y as f64 * 0.27;
                let v = 128.0 + 70.0 * fx.sin() + 50.0 * fy.sin();
                cur.set(x, y, v.clamp(0.0, 255.0) as u8);
            }
        }
        // ref(x, y) = cur(x + 3, y + 2)
        let mut refp = Plane::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let sx = (x + 3).min(w - 1);
                let sy = (y + 2).min(h - 1);
                refp.set(x, y, cur.at(sx, sy));
            }
        }
        let r = estimate(&cur, &refp, 2, 2, (0, 0), 16, true);
        assert_eq!((r.mvx, r.mvy), (-6, -4));
        assert_eq!(r.sad, 0);
    }

    #[test]
    fn median_predictor_works() {
        assert_eq!(median_predictor(Some((2, 4)), Some((10, 2)), Some((6, 8))), (6, 4));
        assert_eq!(median_predictor(None, None, None), (0, 0));
    }
}
