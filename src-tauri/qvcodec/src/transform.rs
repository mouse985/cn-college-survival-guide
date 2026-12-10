//! 4x4 整数 DCT 与量化。
//!
//! 选择 4x4 而不是 8x8/16x16：
//! - 屏幕内容（文字、细线）在小块上残差更集中，4x4 的低频泄漏小；
//! - 整数蝶形运算简单，编解码两侧容易做到逐位一致；
//! - 与宏块 16x16 组合后，一个宏块正好 16 个亮度变换块。
//!
//! 变换矩阵（H.264 同源的整数核心矩阵）：
//! ```text
//! F = [1  1  1  1]
//!     [2  1 -1 -2]
//!     [1 -1 -1  1]
//!     [1 -2  2 -1]
//! ```
//! 二维变换为 `C = F * X * F^T`。F 不是正交矩阵：`F^T F = diag(4,10,4,10)`，
//! 所以正交基下的系数是 `D[i][j] = C[i][j] / (w_i * w_j)`，
//! 其中 `w = [2, sqrt(10), 2, sqrt(10)]`。
//!
//! 量化直接作用在正交系数 D 上：
//! ```text
//! 编码: L = round(D / Qstep)
//! 解码: D' = L * Qstep
//!       C' = D' / (w_i * w_j)
//!       X  = F^T * C' * F
//! ```
//! 解码侧的 `1 / (w_i * w_j)` 折叠进定点表 `DQP`，每帧只算一次。

use std::sync::OnceLock;

/// 4x4 之字形扫描顺序：扫描序号 -> 自然位置。
pub const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// 量化系数上限。正常 8bit 输入在 QP=0 时最大约 1632，这里留足余量，
/// 同时防止损坏码流把解码器算溢出。
pub const LEVEL_LIMIT: i32 = 8191;

/// w_i * w_j，与 F 的行范数对应。
const WW: [f64; 16] = [
    4.0,
    6.324555320336759,
    4.0,
    6.324555320336759,
    6.324555320336759,
    10.0,
    6.324555320336759,
    10.0,
    4.0,
    6.324555320336759,
    4.0,
    6.324555320336759,
    6.324555320336759,
    10.0,
    6.324555320336759,
    10.0,
];

/// H.264 Qstep 表的 6 个基准值，放大 256 倍。
const QSTEP_BASE_Q8: [u32; 6] = [160, 176, 208, 224, 256, 288];

/// QP(0..=63) 对应的量化步长，单位 1/256。
#[inline]
pub fn qstep_q8(qp: u8) -> u32 {
    let qp = qp.min(63);
    QSTEP_BASE_Q8[(qp % 6) as usize] << (qp / 6)
}

/// Qstep 的浮点值，供编码器做率失真估算。
#[inline]
pub fn qstep(qp: u8) -> f32 {
    qstep_q8(qp) as f32 / 256.0
}

#[inline]
fn fwd_vec(x: [i32; 4]) -> [i32; 4] {
    let s0 = x[0] + x[3];
    let s1 = x[1] + x[2];
    let s2 = x[1] - x[2];
    let s3 = x[0] - x[3];
    [s0 + s1, 2 * s3 + s2, s0 - s1, s3 - 2 * s2]
}

#[inline]
fn inv_vec(x: [i32; 4]) -> [i32; 4] {
    [
        x[0] + 2 * x[1] + x[2] + x[3],
        x[0] + x[1] - x[2] - 2 * x[3],
        x[0] - x[1] - x[2] + 2 * x[3],
        x[0] - 2 * x[1] + x[2] - x[3],
    ]
}

/// 正向 4x4 DCT：C = F * X * F^T。
pub fn fdct4x4(block: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    // 行变换
    for r in 0..4 {
        let v = fwd_vec([
            block[r * 4],
            block[r * 4 + 1],
            block[r * 4 + 2],
            block[r * 4 + 3],
        ]);
        t[r * 4..r * 4 + 4].copy_from_slice(&v);
    }
    // 列变换
    let mut c = [0i32; 16];
    for col in 0..4 {
        let v = fwd_vec([t[col], t[4 + col], t[8 + col], t[12 + col]]);
        for r in 0..4 {
            c[r * 4 + col] = v[r];
        }
    }
    c
}

/// 逆向 4x4 DCT：X = F^T * C' * F。
pub fn idct4x4(coef: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    for r in 0..4 {
        let v = inv_vec([
            coef[r * 4],
            coef[r * 4 + 1],
            coef[r * 4 + 2],
            coef[r * 4 + 3],
        ]);
        t[r * 4..r * 4 + 4].copy_from_slice(&v);
    }
    let mut x = [0i32; 16];
    for col in 0..4 {
        let v = inv_vec([t[col], t[4 + col], t[8 + col], t[12 + col]]);
        for r in 0..4 {
            x[r * 4 + col] = v[r];
        }
    }
    x
}

/// 量化：输入是正向 DCT 后的 C，内部先归一化成 D=C/ww 再除以 Qstep。
///
/// `deadzone` 为 true 时对小幅值更狠地压到 0，用于低码率档；
/// 高质量档用四舍五入，偏保守。
///
/// 实现上用定点倒数表 `inv = 65536 / (ww * Qstep)`，避免每系数一次
/// 浮点除法（4K 下每帧有十几万次量化，f32 除法会直接吃掉几毫秒）。
pub fn quantize(coef: &[i32; 16], qp: u8, deadzone: bool) -> [i32; 16] {
    let inv = &inv_table()[qp.min(63) as usize];
    let bias: u64 = if deadzone { 19_661 } else { 32_768 }; // 0.3 / 0.5 * 65536
    let mut out = [0i32; 16];
    for i in 0..16 {
        let a = coef[i].unsigned_abs() as u64;
        let q = ((a * inv[i] as u64 + bias) >> 16) as i32;
        let q = if coef[i] < 0 { -q } else { q };
        out[i] = q.clamp(-LEVEL_LIMIT, LEVEL_LIMIT);
    }
    out
}

/// 解码侧反量化表：`C' = (L * DQP) >> 16`。
///
/// 每个 QP 一张 16 项表，启动时生成一次，解码每帧只查表。
fn dequant_table() -> &'static [[i32; 16]; 64] {
    static TABLE: OnceLock<[[i32; 16]; 64]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [[0i32; 16]; 64];
        for qp in 0..64usize {
            let qs = qstep_q8(qp as u8) as f64;
            for pos in 0..16 {
                // DQP = 65536 * Qstep / ww = 65536 * (qs/256) / ww
                let v = 65536.0 * (qs / 256.0) / WW[pos];
                t[qp][pos] = v.round() as i32;
            }
        }
        t
    })
}

/// 量化倒数表：`inv = 65536 / (ww * Qstep)`。
fn inv_table() -> &'static [[u32; 16]; 64] {
    static TABLE: OnceLock<[[u32; 16]; 64]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [[0u32; 16]; 64];
        for qp in 0..64usize {
            let qs = qstep_q8(qp as u8) as f64;
            for pos in 0..16 {
                let step = qs / 256.0;
                let v = 65536.0 / (WW[pos] * step);
                t[qp][pos] = v.round().max(1.0) as u32;
            }
        }
        t
    })
}

/// 反量化：输出的是逆变换直接可用的 C'。
pub fn dequantize(level: &[i32; 16], qp: u8) -> [i32; 16] {
    let table = &dequant_table()[qp.min(63) as usize];
    let mut out = [0i32; 16];
    for i in 0..16 {
        let l = level[i].clamp(-LEVEL_LIMIT, LEVEL_LIMIT) as i64;
        let v = (l * table[i] as i64 + 32768) >> 16;
        out[i] = v.clamp(-2_000_000, 2_000_000) as i32;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_block_roundtrip() {
        let mut block = [0i32; 16];
        block.fill(128);
        let c = fdct4x4(&block);
        assert_eq!(c[0], 2048);
        assert!(c[1..].iter().all(|&v| v == 0));
        let lev = quantize(&c, 4, false);
        assert_eq!(lev[0], 512);
        let dq = dequantize(&lev, 4);
        let x = idct4x4(&dq);
        assert!(x.iter().all(|&v| v == 128), "got {x:?}");
    }

    #[test]
    fn random_block_roundtrip_error_bounded() {
        let mut block = [0i32; 16];
        for i in 0..16 {
            block[i] = ((i * 37 + 11) % 200) as i32 - 100;
        }
        let c = fdct4x4(&block);
        let lev = quantize(&c, 4, false);
        let dq = dequantize(&lev, 4);
        let x = idct4x4(&dq);
        for i in 0..16 {
            let d = (x[i] - block[i]).abs();
            assert!(d <= 6, "block[{i}] {} vs {} (diff {d})", x[i], block[i]);
        }
    }

    #[test]
    fn quantize_deadzone_kills_small_noise() {
        let mut c = [0i32; 16];
        c[0] = 8;
        let lev = quantize(&c, 40, true);
        assert_eq!(lev[0], 0);
    }
}
