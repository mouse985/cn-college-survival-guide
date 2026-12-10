//! 熵编码语法：概率模型、指数哥伦布码、变换系数编码。
//!
//! 上下文设计原则：只保留对压缩率真正有用的邻域信息，避免模型爆炸。
//! - `skip` / `intra`：按左、上相邻宏块类型分 4 个上下文；
//! - `has_coeff`：按左、上变换块是否非零分 4 个上下文；
//! - 系数显著性：按之字形频带（4 档）× 已出现非零系数个数（0..3）分 16 个；
//! - 幅值：指数哥伦布码，前缀/后缀各 8 个自适应上下文；
//! - EOB（块内最后一个非零系数位置）：复用指数哥伦布码。

use crate::entropy::{RangeDecoder, RangeEncoder, PROB_INIT};
use crate::error::{CodecError, Result};
use crate::transform::{LEVEL_LIMIT, ZIGZAG};

// ---- 模型上下文起始下标 ----
pub const M_SKIP: usize = 0; // 4
pub const M_INTRA: usize = 4; // 4
pub const M_MODE: usize = 8; // 2
pub const M_HAS: usize = 10; // 4
pub const M_SIG: usize = 14; // 16
pub const M_SIGN: usize = 30; // 2
pub const M_EOB: usize = 32; // 8（保留，当前 EOB 走 EG）
pub const M_EG_PREFIX: usize = 40; // 8
pub const M_EG_REST: usize = 48; // 8
pub const N_MODELS: usize = 56;

/// 一帧使用的全部自适应概率。
///
/// 用定长数组而不是 Vec：索引下标是编译期常量，固定长度能省掉一层
/// 指针间接，并让边界检查更容易被优化掉。
pub struct Models {
    probs: [u16; N_MODELS],
}

impl Default for Models {
    fn default() -> Self {
        Self::new()
    }
}

impl Models {
    pub fn new() -> Self {
        Self {
            probs: [PROB_INIT; N_MODELS],
        }
    }

    #[inline]
    pub fn bit(&mut self, idx: usize) -> &mut u16 {
        debug_assert!(idx < N_MODELS);
        &mut self.probs[idx]
    }
}

#[inline]
pub fn put_bit(enc: &mut RangeEncoder, m: &mut Models, idx: usize, bit: u8) {
    enc.encode_bit(bit, m.bit(idx));
}

#[inline]
pub fn get_bit(dec: &mut RangeDecoder<'_>, m: &mut Models, idx: usize) -> Result<u8> {
    dec.decode_bit(m.bit(idx))
}

/// 指数哥伦布码（无符号，v >= 1）。
///
/// 结构：`floor(log2 v)` 个 1 + 1 个 0 + 低位余数。
/// 例：v=1 -> `0`；v=2 -> `10 0`；v=5 -> `11 0 01`。
#[inline]
pub fn put_eg(enc: &mut RangeEncoder, m: &mut Models, v: u32) {
    debug_assert!(v >= 1);
    let n = 31 - v.leading_zeros() as usize; // floor(log2 v)
    for i in 0..n {
        put_bit(enc, m, M_EG_PREFIX + i.min(7), 1);
    }
    put_bit(enc, m, M_EG_PREFIX + n.min(7), 0);
    let rest = v - (1 << n);
    for i in (0..n).rev() {
        let b = ((rest >> i) & 1) as u8;
        put_bit(enc, m, M_EG_REST + (n - 1 - i).min(7), b);
    }
}

/// 解码指数哥伦布码。前缀长度上限 20，防止损坏码流造成超大值。
pub fn get_eg(dec: &mut RangeDecoder<'_>, m: &mut Models) -> Result<u32> {
    let mut n = 0usize;
    loop {
        let b = get_bit(dec, m, M_EG_PREFIX + n.min(7))?;
        if b == 0 {
            break;
        }
        n += 1;
        if n > 20 {
            return Err(CodecError::CorruptStream("exp-golomb prefix too long"));
        }
    }
    let mut rest = 0u32;
    for i in 0..n {
        let b = get_bit(dec, m, M_EG_REST + i.min(7))?;
        rest = (rest << 1) | b as u32;
    }
    Ok((1u32 << n) | rest)
}

/// 有符号值 → 无符号映射：0,1,-1,2,-2... -> 0,2,1,4,3...
#[inline]
pub fn signed_to_code(v: i32) -> u32 {
    if v >= 0 {
        (v as u32) << 1
    } else {
        (((-v) as u32) << 1) - 1
    }
}

#[inline]
pub fn code_to_signed(u: u32) -> i32 {
    if u & 1 == 1 {
        -(((u + 1) / 2) as i32)
    } else {
        (u / 2) as i32
    }
}

#[inline]
pub fn put_signed(enc: &mut RangeEncoder, m: &mut Models, v: i32) {
    put_eg(enc, m, signed_to_code(v) + 1);
}

pub fn get_signed(dec: &mut RangeDecoder<'_>, m: &mut Models) -> Result<i32> {
    let u = get_eg(dec, m)? - 1;
    Ok(code_to_signed(u.min(1 << 20)))
}

/// 编码一个 4x4 变换块。返回该块是否非零（供邻域上下文使用）。
///
/// `left_nz` / `top_nz` 是相邻块的非零标志。
pub fn encode_coeffs(
    enc: &mut RangeEncoder,
    m: &mut Models,
    levels: &[i32; 16],
    left_nz: u8,
    top_nz: u8,
) -> bool {
    let has = levels.iter().any(|&v| v != 0);
    let ctx = (left_nz as usize + top_nz as usize).min(3);
    put_bit(enc, m, M_HAS + ctx, has as u8);
    if !has {
        return false;
    }

    // 最后一个非零系数的扫描位置。
    let mut last = 0usize;
    for i in 1..16 {
        if levels[ZIGZAG[i]] != 0 {
            last = i;
        }
    }
    put_eg(enc, m, (last + 1) as u32);

    // DC 可能为 0（高频块），必须单独编码显著性。
    let dc = levels[ZIGZAG[0]];
    let dc_sig = (dc != 0) as u8;
    put_bit(enc, m, M_SIG, dc_sig);
    let mut prev_nz = 0u8;
    if dc_sig == 1 {
        put_bit(enc, m, M_SIGN, (dc < 0) as u8);
        put_eg(enc, m, dc.unsigned_abs());
        prev_nz = 1;
    }

    for i in 1..=last {
        let v = levels[ZIGZAG[i]];
        let sig = (v != 0) as u8;
        let band = (i / 4).min(3);
        let ctx = band * 4 + prev_nz.min(3) as usize;
        put_bit(enc, m, M_SIG + ctx, sig);
        if sig == 1 {
            put_bit(enc, m, M_SIGN + 1, (v < 0) as u8);
            put_eg(enc, m, v.unsigned_abs());
            prev_nz = (prev_nz + 1).min(3);
        }
    }
    true
}

/// 解码一个 4x4 变换块，返回自然顺序的量化系数。
pub fn decode_coeffs(
    dec: &mut RangeDecoder<'_>,
    m: &mut Models,
    left_nz: u8,
    top_nz: u8,
) -> Result<[i32; 16]> {
    let mut levels = [0i32; 16];
    let ctx = (left_nz as usize + top_nz as usize).min(3);
    let has = get_bit(dec, m, M_HAS + ctx)?;
    if has == 0 {
        return Ok(levels);
    }

    let last = get_eg(dec, m)? as usize - 1;
    if last >= 16 {
        return Err(CodecError::CorruptStream("eob out of range"));
    }

    let dc_sig = get_bit(dec, m, M_SIG)?;
    let mut prev_nz = 0u8;
    if dc_sig == 1 {
        let sign = get_bit(dec, m, M_SIGN)?;
        let mag = get_eg(dec, m)?.min(LEVEL_LIMIT as u32) as i32;
        levels[ZIGZAG[0]] = if sign == 1 { -mag } else { mag };
        prev_nz = 1;
    }
    for i in 1..=last {
        let band = (i / 4).min(3);
        let ctx = band * 4 + prev_nz.min(3) as usize;
        let sig = get_bit(dec, m, M_SIG + ctx)?;
        if sig == 1 {
            let sign = get_bit(dec, m, M_SIGN + 1)?;
            let mag = get_eg(dec, m)?.min(LEVEL_LIMIT as u32) as i32;
            levels[ZIGZAG[i]] = if sign == 1 { -mag } else { mag };
            prev_nz = (prev_nz + 1).min(3);
        }
    }
    Ok(levels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_mapping_roundtrip() {
        for v in -1000..=1000 {
            let u = signed_to_code(v);
            assert_eq!(code_to_signed(u), v);
        }
    }

    #[test]
    fn coeff_block_roundtrip() {
        let mut levels = [0i32; 16];
        levels[0] = -37;
        levels[1] = 5;
        levels[6] = 2;
        levels[15] = 1;

        let mut enc = RangeEncoder::new();
        let mut m = Models::new();
        assert!(encode_coeffs(&mut enc, &mut m, &levels, 0, 1));
        let buf = enc.finish();

        let mut dec = RangeDecoder::new(&buf).unwrap();
        let mut dm = Models::new();
        let got = decode_coeffs(&mut dec, &mut dm, 0, 1).unwrap();
        assert_eq!(got, levels);
    }

    #[test]
    fn zero_block_roundtrip() {
        let levels = [0i32; 16];
        let mut enc = RangeEncoder::new();
        let mut m = Models::new();
        assert!(!encode_coeffs(&mut enc, &mut m, &levels, 0, 0));
        let buf = enc.finish();
        let mut dec = RangeDecoder::new(&buf).unwrap();
        let mut dm = Models::new();
        assert_eq!(decode_coeffs(&mut dec, &mut dm, 0, 0).unwrap(), levels);
    }
}
