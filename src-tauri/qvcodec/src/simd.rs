//! 像素级 SIMD 内核。
//!
//! 目前只实现最热的 SAD（绝对差之和）：
//! - 运动估计每个宏块要比较几十个候选，SAD 是绝对热点；
//! - x86_64 用 SSE2（不依赖运行时探测，架构基线自带）；
//! - 其他架构走标量实现，结果完全一致。
//!
//! 后续里程碑会把 DCT 蝶形、插值、去块滤波搬到这里做 AVX2/NEON 版本。

/// 计算两个 `w x h` 块的 SAD（绝对差之和）。
///
/// `a` / `b` 是完整平面切片，`a_stride` / `b_stride` 是行跨度。
/// 调用方需保证从切片起点起至少 `(h-1)*stride + w` 字节可读。
#[inline]
pub fn sad(a: &[u8], a_stride: usize, b: &[u8], b_stride: usize, w: usize, h: usize) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        if w == 16 && h == 16 {
            // SAFETY: 调用方保证块内像素可读；SSE2 是 x86_64 基线特性。
            return unsafe { sad16_sse2(a.as_ptr(), b.as_ptr(), a_stride, b_stride) };
        }
        if w == 8 && h == 8 {
            // SAFETY: 同上，8x8 只读取每行 8 字节。
            return unsafe { sad8_sse2(a.as_ptr(), b.as_ptr(), a_stride, b_stride) };
        }
    }
    sad_scalar(a, a_stride, b, b_stride, w, h)
}

/// 标量 SAD，作为所有平台的正确性基准。
pub fn sad_scalar(
    a: &[u8],
    a_stride: usize,
    b: &[u8],
    b_stride: usize,
    w: usize,
    h: usize,
) -> u32 {
    let mut sum = 0u32;
    for y in 0..h {
        let ao = y * a_stride;
        let bo = y * b_stride;
        for x in 0..w {
            let d = a[ao + x] as i32 - b[bo + x] as i32;
            sum += d.unsigned_abs();
        }
    }
    sum
}

/// 平方差之和，用于 PSNR/MSE 计算。
pub fn ssd(a: &[u8], a_stride: usize, b: &[u8], b_stride: usize, w: usize, h: usize) -> u64 {
    let mut sum = 0u64;
    for y in 0..h {
        let ao = y * a_stride;
        let bo = y * b_stride;
        for x in 0..w {
            let d = a[ao + x] as i64 - b[bo + x] as i64;
            sum += (d * d) as u64;
        }
    }
    sum
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn sad16_sse2(a: *const u8, b: *const u8, a_stride: usize, b_stride: usize) -> u32 {
    use std::arch::x86_64::*;
    let mut acc = _mm_setzero_si128();
    for i in 0..16 {
        let va = _mm_loadu_si128(a.add(i * a_stride) as *const __m128i);
        let vb = _mm_loadu_si128(b.add(i * b_stride) as *const __m128i);
        acc = _mm_add_epi64(acc, _mm_sad_epu8(va, vb));
    }
    let lo = _mm_cvtsi128_si64(acc) as u64;
    let hi = _mm_cvtsi128_si64(_mm_srli_si128(acc, 8)) as u64;
    (lo + hi) as u32
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn sad8_sse2(a: *const u8, b: *const u8, a_stride: usize, b_stride: usize) -> u32 {
    use std::arch::x86_64::*;
    let mut acc = _mm_setzero_si128();
    for i in 0..8 {
        let va = _mm_loadl_epi64(a.add(i * a_stride) as *const __m128i);
        let vb = _mm_loadl_epi64(b.add(i * b_stride) as *const __m128i);
        acc = _mm_add_epi64(acc, _mm_sad_epu8(va, vb));
    }
    let lo = _mm_cvtsi128_si64(acc) as u64;
    let hi = _mm_cvtsi128_si64(_mm_srli_si128(acc, 8)) as u64;
    (lo + hi) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simd_matches_scalar() {
        let mut a = vec![0u8; 32 * 32];
        let mut b = vec![0u8; 32 * 32];
        for i in 0..a.len() {
            a[i] = (i * 37 % 251) as u8;
            b[i] = (i * 53 % 241) as u8;
        }
        let s16 = sad(&a, 32, &b, 32, 16, 16);
        assert_eq!(s16, sad_scalar(&a, 32, &b, 32, 16, 16));
        let s8 = sad(&a, 32, &b, 32, 8, 8);
        assert_eq!(s8, sad_scalar(&a, 32, &b, 32, 8, 8));
    }
}
